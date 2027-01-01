//! What the landing lane and Revert tell the checkout's source store.

use std::path::Path;

use lucidos_source_store::{Standing, Why};
use uuid::Uuid;

use super::integration::{
    ensure_lane_worktree, land_integration, verify_integration, IntegrationLanding,
    LaneLandingContext, LaneWorktree,
};
use super::landing::{publish_clean_pass, CleanPass, LandingInput, LandingStep};
use super::landing_check::test_scope;
use super::remote::{push_queue, read_queue, QueueNote};
use super::LaneMember;
use crate::engine::change_ops::{revert_on_main, RevertTarget};
use crate::engine::event_bus::EventBus;
use crate::engine::git_ops::common::{git_ok, OriginFixture};
use crate::engine::git_ops::{HardenCertificate, HardenTier, LandingOrder, MainLocks};
use crate::engine::source_trust::test_support::TestStore;
use crate::test_support::{setup_test_db, teardown_test_db};

/// Commit `text` to `file` on a new branch off `main`, leaving `main` checked out.
async fn snapshot(repo: &Path, branch: &str, file: &str, text: &str) -> String {
    git_ok(repo, &["checkout", "-q", "-b", branch, "main"]).await;
    std::fs::write(repo.join(file), text).unwrap();
    git_ok(repo, &["add", "."]).await;
    git_ok(repo, &["commit", "-qm", branch]).await;
    let commit = git_ok(repo, &["rev-parse", "HEAD"]).await;
    git_ok(repo, &["checkout", "-q", "main"]).await;
    commit
}

fn input(change_id: Uuid, snapshot: &str) -> LandingInput {
    LandingInput {
        change_id,
        snapshot_sha: snapshot.to_string(),
        subject: "Land: a change".into(),
        body: "Branch: work".into(),
    }
}

async fn land(
    trust: &TestStore,
    repo: &Path,
    order: LandingOrder,
    remote: &[&LaneMember],
    inputs: &[LandingInput],
) -> CleanPass {
    let locks = MainLocks::private_for_test();
    trust
        .scope(publish_clean_pass(
            remote,
            locks,
            repo,
            test_scope(),
            &order,
            inputs,
        ))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_clean_pass_and_its_revert_need_no_owner() {
    let fixture = OriginFixture::new().await;
    let repo = &fixture.repo;
    // The manager commits its own `.gitignore`, so it comes before the store.
    let artifacts = crate::core::ArtifactManager::new(repo.clone()).unwrap();
    let trust = TestStore::on_main(repo).await;
    let one = snapshot(repo, "one", "one.txt", "1\n").await;
    let two = snapshot(repo, "two", "two.txt", "2\n").await;
    let inputs = [input(Uuid::new_v4(), &one), input(Uuid::new_v4(), &two)];
    let published = land(&trust, repo, LandingOrder::OriginFirst, &[], &inputs)
        .await
        .published();
    assert!(published.moved_main());
    assert_eq!(trust.settle().await, Standing::Trusted);
    assert_eq!(trust.trusted(), fixture.local_main().await);

    let LandingStep::Landed(first) = &published.chain.steps[0].1 else {
        panic!("the first change lands");
    };
    trust
        .scope(revert_on_main(
            MainLocks::private_for_test(),
            &artifacts,
            repo,
            RevertTarget::LandingMerge(&first.merge_sha),
        ))
        .await
        .unwrap();
    assert!(!repo.join("one.txt").exists());
    assert!(repo.join("two.txt").exists());
    assert_eq!(trust.settle().await, Standing::Trusted);
    assert_eq!(trust.trusted(), fixture.local_main().await);
}

#[tokio::test]
async fn a_push_whose_answer_was_lost_strands_no_landing() {
    let fixture = OriginFixture::new().await;
    let repo = &fixture.repo;
    let trust = TestStore::on_main(repo).await;
    let base = fixture.local_main().await;
    let work = snapshot(repo, "work", "work.txt", "1\n").await;
    let inputs = [input(Uuid::new_v4(), &work)];
    fixture.refuse_pushes();
    let waiting = land(&trust, repo, LandingOrder::OriginFirst, &[], &inputs).await;
    assert!(matches!(waiting, CleanPass::WaitingForOrigin { .. }));
    let planned = trust.store.record().unwrap().moves;
    assert_eq!(planned.len(), 1, "origin may hold it after all");
    assert_eq!(trust.settle().await, Standing::Trusted);
    assert_eq!(trust.trusted(), base);

    // The push did arrive, and the engine stopped before it moved `main`.
    std::fs::remove_file(fixture.origin.join("hooks/pre-receive")).unwrap();
    let pushed = format!("{}:refs/heads/main", planned[0].to);
    git_ok(repo, &["push", "-q", "origin", &pushed]).await;
    let again = land(&trust, repo, LandingOrder::OriginFirst, &[], &inputs)
        .await
        .published();
    assert!(matches!(
        again.chain.steps[0].1,
        LandingStep::AlreadyOnMain(_)
    ));
    assert_eq!(fixture.local_main().await, planned[0].to);
    assert_eq!(trust.settle().await, Standing::Trusted);
}

#[tokio::test]
async fn a_landing_does_not_vouch_for_the_hand_made_commit_under_it() {
    let fixture = OriginFixture::new().await;
    let repo = &fixture.repo;
    let trust = TestStore::on_main(repo).await;
    let address = fixture.origin.to_str().unwrap();
    trust.store.confirm_origin(address).await.unwrap();
    let base = fixture.local_main().await;
    let work = snapshot(repo, "work", "work.txt", "1\n").await;
    std::fs::write(repo.join("planted.txt"), "planted\n").unwrap();
    git_ok(repo, &["add", "."]).await;
    git_ok(repo, &["commit", "-qm", "planted"]).await;
    let planted = fixture.local_main().await;

    crate::engine::source_trust::note_own_pushes();
    let inputs = [input(Uuid::new_v4(), &work)];
    let published = land(&trust, repo, LandingOrder::OriginFirst, &[], &inputs)
        .await
        .published();
    assert!(published.moved_main());
    assert_eq!(
        trust.settle().await,
        Standing::AwaitsOwner(Why::MadeByHand { commit: planted })
    );
    assert_eq!(trust.trusted(), base);
}

#[tokio::test]
async fn another_hosts_change_is_trusted_through_origins_queue() {
    for confirmed in [true, false] {
        let fixture = OriginFixture::new().await;
        let lander = &fixture.other;
        let trust = TestStore::on_main(lander).await;
        if confirmed {
            let address = fixture.origin.to_str().unwrap();
            trust.store.confirm_origin(address).await.unwrap();
        }
        let id = Uuid::new_v4();
        let work = snapshot(&fixture.repo, "work", "work.txt", "1\n").await;
        let note = QueueNote {
            title: "Change".into(),
            summary: "A test change".into(),
            branch: "work".into(),
            gateway: None,
        };
        push_queue(&fixture.repo, id, &work, note).await.unwrap();
        let member = read_queue(lander).await.unwrap().pop().unwrap().unwrap();
        let inputs = [input(id, &work)];
        let published = land(
            &trust,
            lander,
            LandingOrder::OriginFirst,
            &[&member],
            &inputs,
        )
        .await
        .published();
        assert!(published.moved_main());
        let standing = trust.settle().await;
        if confirmed {
            assert_eq!(standing, Standing::Trusted);
        } else {
            assert!(matches!(
                standing,
                Standing::AwaitsOwner(Why::LandingDiffers { .. })
            ));
        }
    }
}

#[tokio::test]
async fn a_lane_batch_is_trusted_unless_the_lane_thread_changed_it() {
    let (pool, db) = setup_test_db().await;
    let (bus, _callbacks) = EventBus::new(pool.clone());
    for altered in [false, true] {
        let fixture = OriginFixture::new().await;
        let repo = &fixture.repo;
        let trust = TestStore::on_main(repo).await;
        let base = fixture.local_main().await;
        let work = snapshot(repo, "work", "work.txt", "1\n").await;
        let workspace = tempfile::tempdir().unwrap();
        let lane = LaneWorktree::of(workspace.path(), Uuid::new_v4());
        let sandbox = crate::core::agent_sandbox::Sandbox::unsandboxed();
        ensure_lane_worktree(repo, workspace.path(), &lane, &base, Some(&sandbox))
            .await
            .unwrap();
        git_ok(&lane.path, &["merge", "--no-ff", &work, "-m", "Land: work"]).await;
        if altered {
            std::fs::write(lane.path.join("extra.txt"), "a fix\n").unwrap();
            git_ok(&lane.path, &["add", "extra.txt"]).await;
            git_ok(&lane.path, &["commit", "-qm", "fix the merge"]).await;
        }
        let members = [LaneMember {
            change_id: Uuid::new_v4(),
            snapshot_sha: work.clone(),
            remote: None,
        }];
        let merges = verify_integration(&lane.path, &base, &members)
            .await
            .unwrap();
        let head = git_ok(&lane.path, &["rev-parse", "HEAD"]).await;
        let landed = trust
            .scope(land_integration(
                &[],
                MainLocks::private_for_test(),
                repo,
                &LandingOrder::LocalFirst,
                &lane.path,
                Some(HardenCertificate::new(head.clone(), HardenTier::Full)),
                Some(LaneLandingContext {
                    bus: &bus,
                    batch_id: Uuid::new_v4(),
                    lane_thread_id: Uuid::new_v4(),
                    branch: &lane.branch,
                    member_snapshots: &[work],
                    merges: &merges,
                    covered: false,
                    landing_check: test_scope(),
                }),
            ))
            .await
            .unwrap();
        assert!(matches!(landed, IntegrationLanding::Landed { .. }));
        assert_eq!(fixture.local_main().await, head);
        let expected = if altered {
            Standing::AwaitsOwner(Why::LandingDiffers {
                commit: head,
                files: vec!["extra.txt".into()],
            })
        } else {
            Standing::Trusted
        };
        assert_eq!(trust.settle().await, expected);
    }
    teardown_test_db(&db).await;
}
