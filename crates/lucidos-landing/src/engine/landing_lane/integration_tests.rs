use super::*;
use crate::engine::change_ops::revert_landing_merge;
use crate::engine::landing_lane::landing::{publish_clean_pass, LandingInput, LandingStep};
use crate::engine::landing_lane::landing_check::test_scope;
use std::path::PathBuf;

async fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_cmd(args, dir).await.unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

async fn full_certificate_at(worktree: &Path) -> Option<HardenCertificate> {
    Some(HardenCertificate::new(
        git(worktree, &["rev-parse", "HEAD"]).await,
        HardenTier::Full,
    ))
}

async fn git_conflicts(dir: &Path, args: &[&str]) {
    let out = git_cmd(args, dir).await.unwrap();
    assert!(!out.status.success(), "git {args:?} should conflict");
}

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    workspace: PathBuf,
}

async fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let workspace = tmp.path().join("ws");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    git(&repo, &["init", "-b", "main"]).await;
    git(&repo, &["config", "user.email", "test@example.com"]).await;
    git(&repo, &["config", "user.name", "Test"]).await;
    for f in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"] {
        std::fs::write(repo.join(f), "base\n").unwrap();
    }
    git(&repo, &["add", "."]).await;
    git(&repo, &["commit", "-m", "init"]).await;
    Fixture {
        _tmp: tmp,
        repo,
        workspace,
    }
}

impl Fixture {
    async fn member(&self, branch: &str, file: &str, text: &str) -> String {
        git(&self.repo, &["branch", branch, "main"]).await;
        let wt = self.workspace.join(format!("src-{branch}"));
        git(
            &self.repo,
            &["worktree", "add", wt.to_str().unwrap(), branch],
        )
        .await;
        std::fs::write(wt.join(file), text).unwrap();
        git(&wt, &["commit", "-am", &format!("{branch}: write {file}")]).await;
        git(&wt, &["rev-parse", "HEAD"]).await
    }

    async fn main_writes(&self, files: &[&str], text: &str) -> String {
        for f in files {
            std::fs::write(self.repo.join(f), text).unwrap();
        }
        git(&self.repo, &["commit", "-am", "main moves on"]).await;
        git(&self.repo, &["rev-parse", "main"]).await
    }

    async fn lane(&self) -> (LaneWorktree, String) {
        let base = git(&self.repo, &["rev-parse", "main"]).await;
        let lane = LaneWorktree::of(&self.workspace, Uuid::new_v4());
        let sandbox = crate::core::agent_sandbox::Sandbox::unsandboxed();
        ensure_lane_worktree(&self.repo, &self.workspace, &lane, &base, Some(&sandbox))
            .await
            .expect("lane worktree");
        (lane, base)
    }
}

fn member(n: u8, snapshot: &str) -> LaneMember {
    LaneMember {
        change_id: Uuid::from_bytes([n; 16]),
        snapshot_sha: snapshot.to_string(),
        remote: None,
    }
}

async fn land_conflicting(lane: &Path, snapshot: &str, title: &str, file: &str, resolved: &str) {
    git_conflicts(
        lane,
        &[
            "merge",
            "--no-ff",
            snapshot,
            "-m",
            &format!("Land: {title}"),
        ],
    )
    .await;
    std::fs::write(lane.join(file), resolved).unwrap();
    git(lane, &["add", file]).await;
    git(lane, &["commit", "--no-edit"]).await;
}

fn read(dir: &Path, file: &str) -> String {
    std::fs::read_to_string(dir.join(file)).unwrap()
}

#[tokio::test]
async fn a_conflicted_batch_lands_as_one_landing_merge_per_member() {
    let fx = fixture().await;
    let s1 = fx.member("b1", "a.txt", "m1\n").await;
    let s2 = fx.member("b2", "b.txt", "m2\n").await;
    let s3 = fx.member("b3", "c.txt", "m3\n").await;
    fx.main_writes(&["a.txt", "b.txt", "c.txt"], "main\n").await;
    let (lane, base) = fx.lane().await;
    land_conflicting(&lane.path, &s1, "one", "a.txt", "main+m1\n").await;
    land_conflicting(&lane.path, &s2, "two", "b.txt", "main+m2\n").await;
    land_conflicting(&lane.path, &s3, "three", "c.txt", "main+m3\n").await;

    let members = [member(1, &s1), member(2, &s2), member(3, &s3)];
    let merges = verify_integration(&lane.path, &base, &members)
        .await
        .expect("a complete integration branch");
    let landed = land_integration(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        &LandingOrder::OriginFirst,
        &lane.path,
        full_certificate_at(&lane.path).await,
        None,
    )
    .await
    .unwrap();
    let head = git(&lane.path, &["rev-parse", "HEAD"]).await;
    assert_eq!(
        landed,
        IntegrationLanding::Landed {
            pre: base.clone(),
            post: head.clone(),
            asked: None,
        },
        "main had not moved, so no catch-up"
    );
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, head);

    let line = git(&fx.repo, &["log", "--first-parent", "--format=%H", "main"]).await;
    let line: Vec<&str> = line.lines().take(4).collect();
    let shas: Vec<&str> = merges.iter().map(|(_, m)| m.merge_sha.as_str()).collect();
    assert_eq!(line, vec![shas[2], shas[1], shas[0], base.as_str()]);
    assert_eq!(merges[0].1.first_parent, base);
    assert_eq!(merges[1].1.first_parent, merges[0].1.merge_sha);
    assert_eq!(merges[2].1.first_parent, merges[1].1.merge_sha);
    for ((change_id, merge), (snapshot, n)) in merges.iter().zip([(&s1, 1u8), (&s2, 2), (&s3, 3)]) {
        assert_eq!(*change_id, Uuid::from_bytes([n; 16]));
        let parents = git(&fx.repo, &["log", "-1", "--format=%P", &merge.merge_sha]).await;
        assert_eq!(parents, format!("{} {}", merge.first_parent, snapshot));
    }
    assert_eq!(
        git(
            &fx.repo,
            &["log", "-1", "--format=%s", &merges[1].1.merge_sha]
        )
        .await,
        "Land: two"
    );

    revert_landing_merge(
        &crate::core::repository_lock::held_for_test(),
        &fx.repo,
        &merges[1].1.merge_sha,
    )
    .await
    .unwrap();
    assert_eq!(read(&fx.repo, "a.txt"), "main+m1\n");
    assert_eq!(
        read(&fx.repo, "b.txt"),
        "main\n",
        "the middle change is undone"
    );
    assert_eq!(read(&fx.repo, "c.txt"), "main+m3\n");
}

#[tokio::test]
async fn a_pass_through_lands_mid_resolution_and_the_batch_catches_up() {
    let fx = fixture().await;
    let s1 = fx.member("b1", "a.txt", "m1\n").await;
    fx.main_writes(&["a.txt"], "main\n").await;
    let (lane, base) = fx.lane().await;
    land_conflicting(&lane.path, &s1, "one", "a.txt", "main+m1\n").await;

    let pass = fx.member("p", "d.txt", "pass\n").await;
    let members = [member(1, &s1)];
    let published = publish_clean_pass(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        test_scope(),
        &LandingOrder::OriginFirst,
        &[LandingInput {
            change_id: Uuid::new_v4(),
            snapshot_sha: pass.clone(),
            subject: "Land: pass".into(),
            body: String::new(),
        }],
    )
    .await
    .unwrap()
    .published();
    let LandingStep::Landed(pass_merge) = &published.chain.steps[0].1 else {
        panic!("the clean change lands at once");
    };

    verify_integration(&lane.path, &base, &members)
        .await
        .unwrap();
    let landed = land_integration(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        &LandingOrder::OriginFirst,
        &lane.path,
        full_certificate_at(&lane.path).await,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        landed,
        IntegrationLanding::NeedsHardening {
            caught_up: true,
            head: git(&lane.path, &["rev-parse", "HEAD"]).await,
        }
    );
    assert_eq!(
        git(&fx.repo, &["rev-parse", "main"]).await,
        pass_merge.merge_sha
    );
    let certification = full_certificate_at(&lane.path).await;
    let landed = land_integration(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        &LandingOrder::OriginFirst,
        &lane.path,
        certification,
        None,
    )
    .await
    .unwrap();
    let IntegrationLanding::Landed { pre, post, .. } = landed else {
        panic!("the hardened catch-up lands: {landed:?}");
    };
    assert_eq!(
        pre, pass_merge.merge_sha,
        "main as the pass-through left it"
    );
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, post);
    assert_eq!(
        git(&fx.repo, &["log", "-1", "--format=%s", &post]).await,
        CATCH_UP_SUBJECT
    );
    assert_eq!(
        git(&fx.repo, &["log", "-1", "--format=%P", &post]).await,
        format!(
            "{} {}",
            git(&lane.path, &["rev-parse", "HEAD^1"]).await,
            pass_merge.merge_sha
        )
    );
    assert_eq!(read(&fx.repo, "a.txt"), "main+m1\n");
    assert_eq!(read(&fx.repo, "d.txt"), "pass\n");
}

#[tokio::test]
async fn a_catch_up_conflict_goes_back_to_the_lane_thread_and_never_fails() {
    let fx = fixture().await;
    let s1 = fx.member("b1", "a.txt", "m1\n").await;
    fx.main_writes(&["a.txt"], "main\n").await;
    let (lane, base) = fx.lane().await;
    land_conflicting(&lane.path, &s1, "one", "a.txt", "main+m1\n").await;
    let members = [member(1, &s1)];

    let pass = fx.member("p", "e.txt", "pass\n").await;
    publish_clean_pass(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        test_scope(),
        &LandingOrder::OriginFirst,
        &[LandingInput {
            change_id: Uuid::new_v4(),
            snapshot_sha: pass.clone(),
            subject: "Land: pass".into(),
            body: String::new(),
        }],
    )
    .await
    .unwrap()
    .published();
    let main_after_pass = git(&fx.repo, &["rev-parse", "main"]).await;

    std::fs::write(lane.path.join("e.txt"), "resolver\n").unwrap();
    git(&lane.path, &["commit", "-am", "harden: fix e"]).await;

    verify_integration(&lane.path, &base, &members)
        .await
        .unwrap();
    let head_before = git(&lane.path, &["rev-parse", "HEAD"]).await;
    let landed = land_integration(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        &LandingOrder::OriginFirst,
        &lane.path,
        full_certificate_at(&lane.path).await,
        None,
    )
    .await
    .unwrap();
    let IntegrationLanding::CatchUpConflict { main_sha, commits } = landed else {
        panic!("the catch-up must conflict: {landed:?}");
    };
    assert_eq!(main_sha, main_after_pass);
    assert!(
        commits.iter().any(|c| c.contains("Land: pass")),
        "the follow-up names what main gained: {commits:?}"
    );
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, main_after_pass);
    assert_eq!(git(&lane.path, &["rev-parse", "HEAD"]).await, head_before);
    assert_eq!(
        git_answer(
            &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"],
            &lane.path
        )
        .await,
        GitAnswer::No,
        "the catch-up merge was aborted"
    );

    git_conflicts(
        &lane.path,
        &["merge", "--no-ff", &main_sha, "-m", CATCH_UP_SUBJECT],
    )
    .await;
    std::fs::write(lane.path.join("e.txt"), "resolver+pass\n").unwrap();
    git(&lane.path, &["add", "e.txt"]).await;
    git(&lane.path, &["commit", "--no-edit"]).await;
    verify_integration(&lane.path, &base, &members)
        .await
        .unwrap();
    let landed = land_integration(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        &LandingOrder::OriginFirst,
        &lane.path,
        full_certificate_at(&lane.path).await,
        None,
    )
    .await
    .unwrap();
    assert!(
        matches!(landed, IntegrationLanding::Landed { .. }),
        "{landed:?}"
    );
    assert_eq!(read(&fx.repo, "e.txt"), "resolver+pass\n");
    assert_eq!(read(&fx.repo, "a.txt"), "main+m1\n");
}

#[tokio::test]
async fn the_completion_check_refuses_a_half_done_branch() {
    let fx = fixture().await;
    let s1 = fx.member("b1", "a.txt", "m1\n").await;
    let s2 = fx.member("b2", "b.txt", "m2\n").await;
    fx.main_writes(&["a.txt"], "main\n").await;
    let (lane, base) = fx.lane().await;
    let members = [member(1, &s1), member(2, &s2)];

    git_conflicts(&lane.path, &["merge", "--no-ff", &s1, "-m", "Land: one"]).await;
    let open = verify_integration(&lane.path, &base, &members).await;
    assert_eq!(
        open,
        Err(VerifyIntegrationError::DirtyWorktree(
            "a merge is still in progress".into()
        ))
    );

    std::fs::write(lane.path.join("a.txt"), "main+m1\n").unwrap();
    git(&lane.path, &["add", "a.txt"]).await;
    git(&lane.path, &["commit", "--no-edit"]).await;
    let missing = verify_integration(&lane.path, &base, &members).await;
    assert_eq!(
        missing,
        Err(VerifyIntegrationError::IncompleteMerges {
            missing: vec![MissingMemberMerge {
                change_id: members[1].change_id,
                snapshot_sha: s2.clone(),
            }],
            duplicates: vec![],
        })
    );

    std::fs::write(lane.path.join("c.txt"), "stray\n").unwrap();
    git(&lane.path, &["merge", "--no-ff", &s2, "-m", "Land: two"]).await;
    let dirty = verify_integration(&lane.path, &base, &members).await;
    assert_eq!(
        dirty,
        Err(VerifyIntegrationError::DirtyWorktree(
            "the integration branch has uncommitted edits".into()
        ))
    );
    git(&lane.path, &["checkout", "--", "c.txt"]).await;
    assert!(verify_integration(&lane.path, &base, &members)
        .await
        .is_ok());
}

#[tokio::test]
async fn verify_integration_collects_all_missing_and_duplicate_members() {
    let fx = fixture().await;
    let s1 = fx.member("b1", "a.txt", "m1\n").await;
    let s2 = fx.member("b2", "b.txt", "m2\n").await;
    let s3 = fx.member("b3", "c.txt", "m3\n").await;
    let (lane, base) = fx.lane().await;
    let m1 = member(1, &s1);
    let m2 = member(2, &s2);
    let m3 = member(3, &s3);
    let members = [m1.clone(), m2.clone(), m3.clone()];

    let all_missing = verify_integration(&lane.path, &base, &members)
        .await
        .unwrap_err();
    assert_eq!(
        all_missing,
        VerifyIntegrationError::IncompleteMerges {
            missing: vec![
                MissingMemberMerge {
                    change_id: m1.change_id,
                    snapshot_sha: s1.clone(),
                },
                MissingMemberMerge {
                    change_id: m2.change_id,
                    snapshot_sha: s2.clone(),
                },
                MissingMemberMerge {
                    change_id: m3.change_id,
                    snapshot_sha: s3.clone(),
                },
            ],
            duplicates: vec![],
        }
    );
    assert_eq!(all_missing.retryable_missing().map(<[_]>::len), Some(3));
    let display = all_missing.to_string();
    assert!(display.contains(&m1.change_id.to_string()), "{display}");
    assert!(display.contains(&m2.change_id.to_string()), "{display}");
    assert!(display.contains(&m3.change_id.to_string()), "{display}");

    // Merge m1 twice via commit-tree to create two landing merges on the first-parent line,
    // while leaving m2 and m3 missing.
    git(&lane.path, &["merge", "--no-ff", &s1, "-m", "Land: one"]).await;
    let head = git(&lane.path, &["rev-parse", "HEAD"]).await;
    let tree = git(&lane.path, &["rev-parse", "HEAD^{tree}"]).await;
    let dup = git(
        &lane.path,
        &[
            "commit-tree",
            &tree,
            "-p",
            &head,
            "-p",
            &s1,
            "-m",
            "Land: one again",
        ],
    )
    .await;
    git(&lane.path, &["reset", "--hard", &dup]).await;

    let mixed = verify_integration(&lane.path, &base, &members)
        .await
        .unwrap_err();
    assert_eq!(
        mixed,
        VerifyIntegrationError::IncompleteMerges {
            missing: vec![
                MissingMemberMerge {
                    change_id: m2.change_id,
                    snapshot_sha: s2.clone(),
                },
                MissingMemberMerge {
                    change_id: m3.change_id,
                    snapshot_sha: s3.clone(),
                },
            ],
            duplicates: vec![DuplicateMemberMerge {
                change_id: m1.change_id,
                snapshot_sha: s1.clone(),
                count: 2,
            }],
        }
    );
    assert_eq!(mixed.retryable_missing(), None);
    let mixed_display = mixed.to_string();
    assert!(
        mixed_display.contains(&m1.change_id.to_string()),
        "{mixed_display}"
    );
    assert!(
        mixed_display.contains(&m2.change_id.to_string()),
        "{mixed_display}"
    );
    assert!(
        mixed_display.contains(&m3.change_id.to_string()),
        "{mixed_display}"
    );
    assert!(
        mixed_display.contains("2 landing merges"),
        "{mixed_display}"
    );
}

#[tokio::test]
async fn a_fast_forwarded_member_has_no_landing_merge() {
    let fx = fixture().await;
    let s1 = fx.member("b1", "a.txt", "m1\n").await;
    let (lane, base) = fx.lane().await;
    git(&lane.path, &["merge", "--ff-only", &s1]).await;
    let ff = verify_integration(&lane.path, &base, &[member(1, &s1)]).await;
    assert!(ff.is_err_and(|e| e.to_string().contains("no landing merge")));
}

#[tokio::test]
async fn the_lane_worktree_opens_once_and_goes_with_its_branch() {
    let fx = fixture().await;
    let base = git(&fx.repo, &["rev-parse", "main"]).await;
    let batch_id = Uuid::new_v4();
    let lane = LaneWorktree::of(&fx.workspace, batch_id);
    assert!(lane
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("lane-"));
    assert_eq!(lane.branch, format!("lane/{batch_id}"));

    create_lane_branch(&fx.repo, &lane.branch, &base)
        .await
        .unwrap();
    create_lane_branch(&fx.repo, &lane.branch, &base)
        .await
        .unwrap();
    ensure_lane_worktree(&fx.repo, &fx.workspace, &lane, &base, None)
        .await
        .unwrap();
    std::fs::write(lane.path.join("a.txt"), "work\n").unwrap();
    git(&lane.path, &["commit", "-am", "work"]).await;
    let head = git(&lane.path, &["rev-parse", "HEAD"]).await;
    ensure_lane_worktree(&fx.repo, &fx.workspace, &lane, &base, None)
        .await
        .unwrap();
    assert_eq!(
        git(&lane.path, &["rev-parse", "HEAD"]).await,
        head,
        "a second open keeps the work"
    );
    assert_eq!(
        read(
            &lane.path,
            crate::engine::worktree_artifacts::WORKTREE_WORKSPACE_MARKER
        ),
        fx.workspace.to_string_lossy(),
        "tagged for orphan recovery"
    );

    let marker = lane
        .path
        .join(crate::engine::worktree_artifacts::WORKTREE_WORKSPACE_MARKER);
    let outside = fx.workspace.join("outside-file");
    std::fs::write(&outside, "outside").unwrap();
    std::fs::remove_file(&marker).unwrap();
    std::os::unix::fs::symlink(&outside, &marker).unwrap();
    ensure_lane_worktree(&fx.repo, &fx.workspace, &lane, &base, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside");
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap(),
        fx.workspace.to_string_lossy(),
        "a planted link is replaced by the marker"
    );

    let listed = lane_worktrees(&fx.repo, &fx.workspace).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, batch_id);
    remove_lane_worktree(&fx.repo, &listed[0].1).await;
    assert!(!lane.path.exists());
    assert!(lane_worktrees(&fx.repo, &fx.workspace)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_live_lane_worktree_on_no_branch_is_kept_with_its_work() {
    let fx = fixture().await;
    let (lane, base) = fx.lane().await;
    std::fs::write(lane.path.join("a.txt"), "resolved\n").unwrap();
    git(&lane.path, &["commit", "-am", "resolve"]).await;
    git(&lane.path, &["checkout", "--detach"]).await;
    let head = git(&lane.path, &["rev-parse", "HEAD"]).await;
    std::fs::write(lane.path.join("b.txt"), "in progress\n").unwrap();

    ensure_lane_worktree(&fx.repo, &fx.workspace, &lane, &base, None)
        .await
        .expect("a live tree on no branch is kept");
    assert_eq!(git(&lane.path, &["rev-parse", "HEAD"]).await, head);
    assert_eq!(read(&lane.path, "b.txt"), "in progress\n");

    git(&lane.path, &["checkout", "-b", "elsewhere"]).await;
    let refused = ensure_lane_worktree(&fx.repo, &fx.workspace, &lane, &base, None).await;
    assert!(
        refused.is_err_and(|e| e.contains("elsewhere")),
        "another branch is not the lane's"
    );
    assert_eq!(
        read(&lane.path, "b.txt"),
        "in progress\n",
        "the refusal touches nothing"
    );
}

#[tokio::test]
async fn the_lane_worktree_gets_the_cached_generated_files() {
    let fx = fixture().await;
    std::fs::create_dir_all(fx.repo.join("scripts")).unwrap();
    std::fs::write(
        fx.repo.join("scripts/codegen.sh"),
        "printf '%s' \"$1\" > generated.out\n",
    )
    .unwrap();
    git(&fx.repo, &["add", "scripts/codegen.sh"]).await;
    git(&fx.repo, &["commit", "-m", "codegen"]).await;
    let (lane, _) = fx.lane().await;
    assert_eq!(read(&lane.path, "generated.out"), "--cached-only");
}

#[tokio::test]
async fn a_lane_worktree_goes_aside_and_keeps_a_branch_that_is_not_the_lanes() {
    let fx = fixture().await;
    let (lane, _) = fx.lane().await;
    git(&lane.path, &["checkout", "-b", "elsewhere"]).await;
    std::fs::write(lane.path.join("a.txt"), "work\n").unwrap();
    git(&lane.path, &["commit", "-am", "work elsewhere"]).await;

    assert!(
        remove_lane_worktree(&fx.repo, &lane).await,
        "the lane branch is gone"
    );
    assert!(!lane.path.exists());
    let aside = lane.path.with_file_name(format!(
        "{}{}",
        lucidos_core::engine::worktree_removal::RECLAIMING_PREFIX,
        lane.path.file_name().unwrap().to_string_lossy()
    ));
    assert!(!aside.exists(), "the moved-aside tree was deleted");
    let refname = format!("refs/heads/{}", lane.branch);
    assert_eq!(
        git_answer(&["rev-parse", "--verify", "--quiet", &refname], &fx.repo).await,
        GitAnswer::No
    );
    assert_eq!(
        git_answer(
            &["rev-parse", "--verify", "--quiet", "refs/heads/elsewhere"],
            &fx.repo
        )
        .await,
        GitAnswer::Yes,
        "a branch the lane did not make, with work on it, stays"
    );
    assert!(
        remove_lane_worktree(&fx.repo, &lane).await,
        "removing it again finds nothing and says gone"
    );
}

#[tokio::test]
async fn a_restart_retires_only_this_workspaces_closed_lane_worktrees() {
    let fx = fixture().await;
    let (closed, _) = fx.lane().await;
    let (open, _) = fx.lane().await;
    let (foreign, _) = fx.lane().await;
    let batch = |lane: &LaneWorktree| lane_branch_batch(&lane.branch).unwrap();
    let opened_here = std::collections::HashSet::from([batch(&closed), batch(&open)]);

    let listed = lane_worktrees(&fx.repo, &fx.workspace).await.unwrap();
    assert_eq!(listed.len(), 3);
    let retired: Vec<&LaneWorktree> =
        closed_lanes_opened_here(&listed, &opened_here, Some(batch(&open))).collect();
    let retired_branches: Vec<&str> = retired.iter().map(|l| l.branch.as_str()).collect();
    assert_eq!(retired_branches, vec![closed.branch.as_str()]);

    for lane in retired {
        assert!(remove_lane_worktree(&fx.repo, lane).await);
    }
    let left: Vec<Uuid> = lane_worktrees(&fx.repo, &fx.workspace)
        .await
        .unwrap()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(left.len(), 2);
    assert!(left.contains(&batch(&open)) && left.contains(&batch(&foreign)));
    assert!(
        foreign.path.exists(),
        "another workspace's lane worktree stays"
    );
}

#[tokio::test]
async fn main_before_the_last_move_comes_from_the_reflog() {
    let fx = fixture().await;
    let before = git(&fx.repo, &["rev-parse", "main"]).await;
    fx.main_writes(&["a.txt"], "moved\n").await;
    assert_eq!(main_before_last_move(&fx.repo).await, Some(before));
}

impl Fixture {
    async fn with_origin(&self) -> (PathBuf, PathBuf) {
        let root = self.repo.parent().unwrap();
        let origin = root.join("origin.git");
        let other = root.join("other");
        git(
            root,
            &["init", "--bare", "-b", "main", origin.to_str().unwrap()],
        )
        .await;
        git(
            &self.repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        )
        .await;
        git(&self.repo, &["push", "origin", "main"]).await;
        git(
            root,
            &["clone", origin.to_str().unwrap(), other.to_str().unwrap()],
        )
        .await;
        git(&other, &["config", "user.email", "test@example.com"]).await;
        git(&other, &["config", "user.name", "Test"]).await;
        (origin, other)
    }
}

async fn other_pushes(other: &Path, file: &str, text: &str) -> String {
    std::fs::write(other.join(file), text).unwrap();
    git(other, &["commit", "-am", &format!("other: write {file}")]).await;
    git(other, &["push", "origin", "main"]).await;
    git(other, &["rev-parse", "HEAD"]).await
}

#[tokio::test]
async fn a_batch_catches_up_with_origin_and_pushes_before_main_moves() {
    let fx = fixture().await;
    let (origin, other) = fx.with_origin().await;
    let s1 = fx.member("b1", "a.txt", "m1\n").await;
    fx.main_writes(&["a.txt"], "main\n").await;
    git(&fx.repo, &["push", "origin", "main"]).await;
    git(&other, &["pull", "--ff-only", "origin", "main"]).await;
    let (lane, base) = fx.lane().await;
    land_conflicting(&lane.path, &s1, "one", "a.txt", "main+m1\n").await;
    verify_integration(&lane.path, &base, &[member(1, &s1)])
        .await
        .unwrap();
    let theirs = other_pushes(&other, "d.txt", "other\n").await;

    let landed = land_integration(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        &LandingOrder::OriginFirst,
        &lane.path,
        full_certificate_at(&lane.path).await,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        landed,
        IntegrationLanding::NeedsHardening {
            caught_up: true,
            head: git(&lane.path, &["rev-parse", "HEAD"]).await,
        }
    );
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, base);
    assert_eq!(git(&origin, &["rev-parse", "main"]).await, theirs);
    let certification = full_certificate_at(&lane.path).await;
    let landed = land_integration(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        &LandingOrder::OriginFirst,
        &lane.path,
        certification,
        None,
    )
    .await
    .unwrap();
    let IntegrationLanding::Landed { pre, post, .. } = landed else {
        panic!("the batch lands: {landed:?}");
    };
    assert_eq!(pre, theirs, "the batch built on origin/main");
    assert_eq!(git(&origin, &["rev-parse", "main"]).await, post);
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, post);
    assert_eq!(read(&fx.repo, "d.txt"), "other\n");
    assert_eq!(read(&fx.repo, "a.txt"), "main+m1\n");
}

#[tokio::test]
async fn a_batch_with_a_protected_path_is_refused_before_the_push() {
    use crate::core::git::test_support::with_checkout_policy;
    let fx = fixture().await;
    let (origin, _other) = fx.with_origin().await;
    let (lane, base) = fx.lane().await;
    std::fs::create_dir(lane.path.join(".lucidos")).unwrap();
    std::fs::write(lane.path.join(".lucidos/protected"), "x").unwrap();
    git(&lane.path, &["add", "-f", ".lucidos/protected"]).await;
    git(&lane.path, &["commit", "-m", "work"]).await;

    let refused = with_checkout_policy(
        &fx.repo,
        land_integration(
            &[],
            MainLocks::private_for_test(),
            &fx.repo,
            &LandingOrder::OriginFirst,
            &lane.path,
            full_certificate_at(&lane.path).await,
            None,
        ),
    )
    .await;

    let why = refused.expect_err("the batch must not land");
    assert!(why.contains(".lucidos/protected"), "{why}");
    assert_eq!(git(&origin, &["rev-parse", "main"]).await, base);
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, base);
}

#[tokio::test]
async fn an_outside_push_that_conflicts_goes_back_to_the_lane_thread() {
    let fx = fixture().await;
    let (origin, other) = fx.with_origin().await;
    let s1 = fx.member("b1", "a.txt", "m1\n").await;
    let (lane, base) = fx.lane().await;
    git(&lane.path, &["merge", "--no-ff", &s1, "-m", "Land: one"]).await;
    verify_integration(&lane.path, &base, &[member(1, &s1)])
        .await
        .unwrap();
    let theirs = other_pushes(&other, "a.txt", "other\n").await;

    let landed = land_integration(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        &LandingOrder::OriginFirst,
        &lane.path,
        full_certificate_at(&lane.path).await,
        None,
    )
    .await
    .unwrap();
    let IntegrationLanding::CatchUpConflict { main_sha, .. } = landed else {
        panic!("the catch-up conflicts: {landed:?}");
    };
    assert_eq!(main_sha, theirs);
    assert_eq!(git(&origin, &["rev-parse", "main"]).await, theirs);
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, base);
}

#[tokio::test]
async fn an_unreachable_origin_keeps_the_batch_waiting() {
    let fx = fixture().await;
    let (origin, _other) = fx.with_origin().await;
    let s1 = fx.member("b1", "a.txt", "m1\n").await;
    let (lane, base) = fx.lane().await;
    git(&lane.path, &["merge", "--no-ff", &s1, "-m", "Land: one"]).await;
    let gone = origin.with_file_name("gone.git");
    git(
        &fx.repo,
        &["remote", "set-url", "origin", gone.to_str().unwrap()],
    )
    .await;

    let landed = land_integration(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        &LandingOrder::OriginFirst,
        &lane.path,
        full_certificate_at(&lane.path).await,
        None,
    )
    .await
    .unwrap();
    assert!(
        matches!(&landed, IntegrationLanding::WaitingForOrigin { reason, attempted_tips } if reason.contains("could not fetch") && attempted_tips.is_empty()),
        "{landed:?}"
    );
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, base);
    assert_eq!(git(&origin, &["rev-parse", "main"]).await, base);
}

#[tokio::test]
async fn an_unhardened_integration_never_moves_main() {
    let fx = fixture().await;
    let snapshot = fx.member("source", "a.txt", "source\n").await;
    fx.main_writes(&["a.txt"], "main\n").await;
    let (lane, base) = fx.lane().await;
    land_conflicting(&lane.path, &snapshot, "source", "a.txt", "resolved\n").await;
    verify_integration(&lane.path, &base, &[member(1, &snapshot)])
        .await
        .unwrap();
    use crate::engine::git_ops::{record_hardened, HardenTier};
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let head = git(&lane.path, &["rev-parse", "HEAD"]).await;
    for marker in [
        None,
        Some((&head, HardenTier::Fast)),
        Some((&base, HardenTier::Full)),
    ] {
        if let Some((sha, tier)) = marker {
            record_hardened(&pool, &fx.repo, &lane.branch, sha, tier)
                .await
                .unwrap();
        }
        let certification = HardenCertificate::load(&pool, &fx.repo, &lane.branch).await;
        let outcome = land_integration(
            &[],
            MainLocks::private_for_test(),
            &fx.repo,
            &LandingOrder::LocalFirst,
            &lane.path,
            certification,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            outcome,
            IntegrationLanding::NeedsHardening {
                caught_up: false,
                head: head.clone(),
            }
        );
        assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, base);
    }
    record_hardened(&pool, &fx.repo, &lane.branch, &head, HardenTier::Full)
        .await
        .unwrap();
    let certification = HardenCertificate::load(&pool, &fx.repo, &lane.branch).await;
    let outcome = land_integration(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        &LandingOrder::LocalFirst,
        &lane.path,
        certification,
        None,
    )
    .await
    .unwrap();
    assert!(matches!(outcome, IntegrationLanding::Landed { .. }));
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, head);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn disjoint_catch_up_carries_and_announces_full_certificate() {
    assert_catch_up_certificate(true, false).await;
}

#[tokio::test]
async fn overlapping_catch_up_requires_hardening() {
    assert_catch_up_certificate(true, true).await;
}

#[tokio::test]
async fn review_coverage_follows_the_lanes_verified_origin_catch_up() {
    use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
    use crate::engine::git_ops::CoverageState;
    use crate::engine::review_coverage::review_coverage;
    use crate::test_support::{setup_test_db, teardown_test_db};

    let fx = fixture().await;
    fx.main_writes(&["a.txt"], "first\nmiddle\nlast\n").await;
    let (_, other) = fx.with_origin().await;
    let snapshot = fx.member("source", "a.txt", "source\nmiddle\nlast\n").await;
    let (lane, base) = fx.lane().await;
    let batch_id = lane_branch_batch(&lane.branch).unwrap();
    let lane_thread_id = Uuid::new_v4();
    let members = vec![member(1, &snapshot)];
    git(
        &lane.path,
        &["merge", "--no-ff", &snapshot, "-m", "Land: source"],
    )
    .await;
    let merges = verify_integration(&lane.path, &base, &members)
        .await
        .unwrap();
    let (pool, db) = setup_test_db().await;
    let (bus, _callbacks) = EventBus::new(pool.clone());
    bus.emit(BusEvent::System(SystemEvent::LaneBatchStarted {
        batch_id,
        members,
        base_sha: base.clone(),
        lane_thread_id,
    }))
    .await
    .unwrap();
    let incoming = other_pushes(&other, "a.txt", "first\nmiddle\nupstream\n").await;
    let snapshots = vec![snapshot];
    let outcome = land_integration(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        &LandingOrder::OriginFirst,
        &lane.path,
        full_certificate_at(&lane.path).await,
        Some(LaneLandingContext {
            landing_check: test_scope(),
            bus: &bus,
            batch_id,
            lane_thread_id,
            branch: &lane.branch,
            member_snapshots: &snapshots,
            merges: &merges,
            covered: true,
        }),
    )
    .await
    .unwrap();
    let IntegrationLanding::NeedsHardening {
        caught_up: true,
        head,
    } = outcome
    else {
        panic!("overlap still requires suites: {outcome:?}");
    };
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, base);
    assert_eq!(git(&lane.path, &["rev-parse", "HEAD^2"]).await, incoming);
    git(&fx.repo, &["update-ref", "-d", "refs/remotes/origin/main"]).await;
    let proof = review_coverage(&pool, &fx.repo, &lane.branch, &head, None, &snapshots, None).await;
    assert_eq!(proof.state, CoverageState::Covered, "{proof:?}");
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn uncovered_catch_up_requires_hardening() {
    assert_catch_up_certificate(false, false).await;
}

#[tokio::test]
async fn a_disjoint_catch_up_the_landing_check_fails_requires_hardening() {
    use crate::engine::event_bus::EventBus;
    use crate::engine::git_ops::{record_hardened, HardenTier};
    use crate::engine::landing_lane::landing_check::{LandingCheckScope, LANDING_CHECK_PATH};
    use crate::test_support::{setup_test_db, teardown_test_db};
    use std::os::unix::fs::PermissionsExt;

    let fx = fixture().await;
    let record = fx.workspace.join("check-args");
    let check = fx.repo.join(LANDING_CHECK_PATH);
    std::fs::create_dir_all(check.parent().unwrap()).unwrap();
    std::fs::write(
        &check,
        format!(
            "#!/bin/sh\nprintf '%s %s %s' \"$1\" \"$2\" \"$3\" > '{}'\necho over budget\nexit 1\n",
            record.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&check, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(&fx.repo, &["add", LANDING_CHECK_PATH]).await;
    git(&fx.repo, &["commit", "-m", "add a landing check"]).await;
    let snapshot = fx.member("source", "a.txt", "source\n").await;
    let (lane, base) = fx.lane().await;
    git(
        &lane.path,
        &["merge", "--no-ff", &snapshot, "-m", "Land: source"],
    )
    .await;
    let merges = verify_integration(&lane.path, &base, &[member(1, &snapshot)])
        .await
        .unwrap();
    let before = git(&lane.path, &["rev-parse", "HEAD"]).await;
    let main = fx.main_writes(&["b.txt"], "main\n").await;

    let (pool, db) = setup_test_db().await;
    let (bus, _callbacks) = EventBus::new(pool.clone());
    record_hardened(&pool, &fx.repo, &lane.branch, &before, HardenTier::Full)
        .await
        .unwrap();
    let certification = HardenCertificate::load(&pool, &fx.repo, &lane.branch).await;
    let member_snapshots = vec![snapshot.clone()];
    let scope = LandingCheckScope::of_workspace(&fx.workspace);
    let outcome = land_integration(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        &LandingOrder::LocalFirst,
        &lane.path,
        certification,
        Some(LaneLandingContext {
            landing_check: &scope,
            bus: &bus,
            batch_id: Uuid::new_v4(),
            lane_thread_id: Uuid::new_v4(),
            branch: &lane.branch,
            member_snapshots: &member_snapshots,
            merges: &merges,
            covered: true,
        }),
    )
    .await
    .unwrap();

    let head = git(&lane.path, &["rev-parse", "HEAD"]).await;
    assert_eq!(
        outcome,
        IntegrationLanding::NeedsHardening {
            caught_up: true,
            head: head.clone(),
        }
    );
    assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, main);
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        format!("{main} {before} {head}"),
        "main side, certified head, caught-up head"
    );
    teardown_test_db(&db).await;
}

async fn assert_catch_up_certificate(covered: bool, overlapping: bool) {
    use crate::engine::event_bus::EventBus;
    use crate::engine::git_ops::{harden_marker, record_hardened, HardenMarker, HardenTier};
    use crate::test_support::{setup_test_db, teardown_test_db};

    let fx = fixture().await;
    fx.main_writes(&["a.txt"], "first\nmiddle\nlast\n").await;
    let snapshot = fx.member("source", "a.txt", "source\nmiddle\nlast\n").await;
    let (lane, base) = fx.lane().await;
    git(
        &lane.path,
        &["merge", "--no-ff", &snapshot, "-m", "Land: source"],
    )
    .await;
    let merges = verify_integration(&lane.path, &base, &[member(1, &snapshot)])
        .await
        .unwrap();
    let before = git(&lane.path, &["rev-parse", "HEAD"]).await;
    let main = if overlapping {
        fx.main_writes(&["a.txt"], "first\nmiddle\nmain\n").await
    } else {
        fx.main_writes(&["b.txt"], "main\n").await
    };

    let (pool, db) = setup_test_db().await;
    let (bus, _callbacks) = EventBus::new(pool.clone());
    record_hardened(&pool, &fx.repo, &lane.branch, &before, HardenTier::Full)
        .await
        .unwrap();
    let certification = HardenCertificate::load(&pool, &fx.repo, &lane.branch).await;
    let member_snapshots = vec![snapshot.clone()];
    let outcome = land_integration(
        &[],
        MainLocks::private_for_test(),
        &fx.repo,
        &LandingOrder::LocalFirst,
        &lane.path,
        certification,
        Some(LaneLandingContext {
            landing_check: test_scope(),
            bus: &bus,
            batch_id: Uuid::new_v4(),
            lane_thread_id: Uuid::new_v4(),
            branch: &lane.branch,
            member_snapshots: &member_snapshots,
            merges: &merges,
            covered,
        }),
    )
    .await
    .unwrap();

    if !covered || overlapping {
        assert_eq!(
            outcome,
            IntegrationLanding::NeedsHardening {
                caught_up: true,
                head: git(&lane.path, &["rev-parse", "HEAD"]).await,
            }
        );
        assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, main);
        assert_eq!(
            harden_marker(&pool, &fx.repo, &lane.branch).await,
            HardenMarker::Recorded {
                head_sha: before,
                fresh: false,
                tier: HardenTier::Full
            },
        );
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type = 'HardenCertificateCarried'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 0);
        teardown_test_db(&db).await;
        return;
    }

    let IntegrationLanding::Landed { post, .. } = outcome else {
        panic!("expected to land the disjoint catch-up, got {outcome:?}");
    };
    assert_eq!(
        harden_marker(&pool, &fx.repo, &lane.branch).await,
        HardenMarker::Recorded {
            head_sha: post.clone(),
            fresh: true,
            tier: HardenTier::Full
        },
    );
    let heads: (String, String) = sqlx::query_as(
        "SELECT payload->'data'->>'from_sha', payload->'data'->>'to_sha' FROM events
         WHERE event_type = 'HardenCertificateCarried'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(heads, (before, post));
    teardown_test_db(&db).await;
}

mod lane_landing_hook_tests {
    use super::*;
    use crate::core::event_hooks::{
        EventHookAsker, HookArmMode, HookAsk, HookVerdict, PendingEvent, Refusal, RefusalCause,
        ReturnedEvent, LANE_LANDING_REQUESTED_EVENT,
    };
    use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
    use crate::engine::git_ops::record_hardened;
    use crate::test_support::{setup_test_db, teardown_test_db};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    async fn arm_lane_hook(bus: &EventBus, slug: &str, mode: HookArmMode) {
        bus.emit(BusEvent::System(SystemEvent::EventHookArmed {
            slug: slug.into(),
            event_type: LANE_LANDING_REQUESTED_EVENT.into(),
            content_hash: "h1".into(),
            mode,
            actor: None,
        }))
        .await
        .unwrap();
    }

    async fn wait_for_observed(pool: &sqlx::PgPool, expected: i64) -> Vec<serde_json::Value> {
        for _ in 0..100 {
            let rows: Vec<serde_json::Value> = sqlx::query_scalar(
                "SELECT payload FROM events WHERE event_type = 'EventHookObserved' ORDER BY sequence",
            )
            .fetch_all(pool)
            .await
            .unwrap();
            if rows.len() as i64 >= expected {
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for {expected} EventHookObserved rows");
    }

    #[tokio::test]
    async fn lane_landing_hook_runs_outside_main_locks() {
        struct LockAcquiringAsker {
            locks: &'static MainLocks,
            asked: Mutex<Vec<PendingEvent>>,
        }

        #[async_trait::async_trait]
        impl EventHookAsker for LockAcquiringAsker {
            async fn ask(&self, ask: HookAsk<'_>) -> HookVerdict {
                self.asked.lock().unwrap().push(ask.pending.clone());
                let _merge = self.locks.lock_merge_named("test_hook_merge").await;
                let _repo = self.locks.lock_repo_named("test_hook_repo").await;
                HookVerdict::Allowed {
                    events: Vec::new(),
                    knowhow: None,
                    trace: None,
                }
            }
        }

        let fx = fixture().await;
        let s1 = fx.member("b1", "a.txt", "m1\n").await;
        let (lane, base) = fx.lane().await;
        git(&lane.path, &["merge", "--no-ff", &s1, "-m", "Land: one"]).await;
        let merges = verify_integration(&lane.path, &base, &[member(1, &s1)])
            .await
            .unwrap();
        let head = git(&lane.path, &["rev-parse", "HEAD"]).await;

        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let locks = MainLocks::private_for_test();
        let asker = Arc::new(LockAcquiringAsker {
            locks,
            asked: Mutex::new(Vec::new()),
        });
        bus.install_event_hook_asker(asker.clone()).await.unwrap();
        arm_lane_hook(&bus, "lock-check", HookArmMode::Enforcing).await;

        record_hardened(&pool, &fx.repo, &lane.branch, &head, HardenTier::Full)
            .await
            .unwrap();
        let cert = HardenCertificate::load(&pool, &fx.repo, &lane.branch).await;
        let member_snapshots = vec![s1.clone()];
        let outcome = tokio::time::timeout(
            Duration::from_secs(10),
            land_integration(
                &[],
                locks,
                &fx.repo,
                &LandingOrder::LocalFirst,
                &lane.path,
                cert,
                Some(LaneLandingContext {
                    landing_check: test_scope(),
                    bus: &bus,
                    batch_id: Uuid::new_v4(),
                    lane_thread_id: Uuid::new_v4(),
                    branch: &lane.branch,
                    member_snapshots: &member_snapshots,
                    merges: &merges,
                    covered: true,
                }),
            ),
        )
        .await
        .expect("hook must not deadlock on MAIN_LOCKS")
        .unwrap();

        assert!(matches!(outcome, IntegrationLanding::Landed { .. }));
        let asked = asker.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].payload["commit_sha"], head);
        assert_eq!(asked[0].payload["is_lane_batch"], true);
        assert_eq!(asked[0].payload["remote"], false);
        assert_eq!(
            asked[0].payload["member_snapshots"],
            serde_json::json!([s1])
        );
        assert!(asked[0].payload.get("catch_up").is_none());

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn main_movement_during_hook_reasks_with_exact_catch_up_and_drops_stale_carry() {
        struct MovingMainAsker {
            locks: &'static MainLocks,
            repo: PathBuf,
            asked: Mutex<Vec<PendingEvent>>,
        }

        #[async_trait::async_trait]
        impl EventHookAsker for MovingMainAsker {
            async fn ask(&self, ask: HookAsk<'_>) -> HookVerdict {
                let call = {
                    let mut asked = self.asked.lock().unwrap();
                    asked.push(ask.pending.clone());
                    asked.len()
                };
                if call == 1 {
                    let _merge = self.locks.lock_merge_named("test_move_main").await;
                    std::fs::write(self.repo.join("disjoint.txt"), "from main\n").unwrap();
                    git(&self.repo, &["add", "disjoint.txt"]).await;
                    git(&self.repo, &["commit", "-m", "main moved during hook"]).await;
                    return HookVerdict::Allowed {
                        events: vec![ReturnedEvent {
                            event_type: "StaleCarryEvent".into(),
                            payload: serde_json::json!({
                                "commit_sha": ask.pending.payload["commit_sha"],
                            })
                            .as_object()
                            .unwrap()
                            .clone(),
                        }],
                        knowhow: None,
                        trace: None,
                    };
                }
                HookVerdict::Allowed {
                    events: vec![ReturnedEvent {
                        event_type: "HardeningCarried".into(),
                        payload: serde_json::json!({
                            "commit_sha": ask.pending.payload["commit_sha"],
                            "before_sha": ask.pending.payload["catch_up"]["before_sha"],
                            "base_sha": ask.pending.payload["catch_up"]["base_sha"],
                        })
                        .as_object()
                        .unwrap()
                        .clone(),
                    }],
                    knowhow: None,
                    trace: None,
                }
            }
        }

        let fx = fixture().await;
        let s1 = fx.member("b1", "a.txt", "m1\n").await;
        let (lane, base) = fx.lane().await;
        git(&lane.path, &["merge", "--no-ff", &s1, "-m", "Land: one"]).await;
        let merges = verify_integration(&lane.path, &base, &[member(1, &s1)])
            .await
            .unwrap();
        let before = git(&lane.path, &["rev-parse", "HEAD"]).await;

        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let locks = MainLocks::private_for_test();
        let asker = Arc::new(MovingMainAsker {
            locks,
            repo: fx.repo.clone(),
            asked: Mutex::new(Vec::new()),
        });
        bus.install_event_hook_asker(asker.clone()).await.unwrap();
        arm_lane_hook(&bus, "carry-gate", HookArmMode::Enforcing).await;

        record_hardened(&pool, &fx.repo, &lane.branch, &before, HardenTier::Full)
            .await
            .unwrap();
        let cert = HardenCertificate::load(&pool, &fx.repo, &lane.branch).await;
        let batch_id = Uuid::new_v4();
        let member_snapshots = vec![s1.clone()];
        let outcome = land_integration(
            &[],
            locks,
            &fx.repo,
            &LandingOrder::LocalFirst,
            &lane.path,
            cert,
            Some(LaneLandingContext {
                landing_check: test_scope(),
                bus: &bus,
                batch_id,
                lane_thread_id: Uuid::new_v4(),
                branch: &lane.branch,
                member_snapshots: &member_snapshots,
                merges: &merges,
                covered: true,
            }),
        )
        .await
        .unwrap();

        let IntegrationLanding::Landed { pre, post, asked } = outcome else {
            panic!("expected Landed after re-ask, got {outcome:?}");
        };
        let asked_token = asked.expect("enforcing hook allow returns AskedLaneLanding");
        bus.emit_asked_system(
            asked_token,
            SystemEvent::LaneBatchLanded {
                batch_id,
                pre_sha: pre.clone(),
                post_sha: post.clone(),
            },
        )
        .await
        .unwrap();

        let calls = asker.asked.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "must re-ask after main moved during hook");
        assert_eq!(calls[0].payload["commit_sha"], before);
        assert!(calls[0].payload.get("catch_up").is_none());
        assert_eq!(calls[1].payload["commit_sha"], post);
        assert_eq!(calls[1].payload["catch_up"]["before_sha"], before);
        assert_eq!(calls[1].payload["catch_up"]["base_sha"], pre);
        assert_eq!(calls[1].payload["catch_up"]["disjoint_paths"], true);
        assert_eq!(calls[1].payload["catch_up"]["main_check_covered"], true);

        let stale_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'StaleCarryEvent'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            stale_count, 0,
            "stale verdict carry events must never commit"
        );
        let carried_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'HardeningCarried'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(carried_count, 1, "final enforcing allow carry must commit");

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn observing_hook_has_no_side_effects_and_sees_built_in_refused() {
        struct RefusingAsker {
            asked: Mutex<Vec<PendingEvent>>,
        }

        #[async_trait::async_trait]
        impl EventHookAsker for RefusingAsker {
            async fn ask(&self, ask: HookAsk<'_>) -> HookVerdict {
                self.asked.lock().unwrap().push(ask.pending.clone());
                let mut refusal =
                    Refusal::new(RefusalCause::Refused, "shadow refusal".into(), None);
                refusal.reenter_prompt = Some("/harden".into());
                HookVerdict::Refused(refusal)
            }
        }

        let fx = fixture().await;
        let s1 = fx.member("b1", "a.txt", "m1\n").await;
        let (lane, base) = fx.lane().await;
        git(&lane.path, &["merge", "--no-ff", &s1, "-m", "Land: one"]).await;
        let merges = verify_integration(&lane.path, &base, &[member(1, &s1)])
            .await
            .unwrap();
        let head = git(&lane.path, &["rev-parse", "HEAD"]).await;

        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let asker = Arc::new(RefusingAsker {
            asked: Mutex::new(Vec::new()),
        });
        bus.install_event_hook_asker(asker.clone()).await.unwrap();
        arm_lane_hook(&bus, "shadow-lane", HookArmMode::Observing).await;

        let member_snapshots = vec![s1.clone()];
        let ctx = || LaneLandingContext {
            landing_check: test_scope(),
            bus: &bus,
            batch_id: Uuid::new_v4(),
            lane_thread_id: Uuid::new_v4(),
            branch: &lane.branch,
            member_snapshots: &member_snapshots,
            merges: &merges,
            covered: true,
        };

        // 1. Unhardened HEAD: legacy refuses, observing hook sees built_in_refused=true.
        let unhardened = land_integration(
            &[],
            MainLocks::private_for_test(),
            &fx.repo,
            &LandingOrder::LocalFirst,
            &lane.path,
            None,
            Some(ctx()),
        )
        .await
        .unwrap();
        assert_eq!(
            unhardened,
            IntegrationLanding::NeedsHardening {
                caught_up: false,
                head: head.clone(),
            }
        );
        wait_for_observed(&pool, 1).await;

        // 2. Hardened HEAD: legacy allows, observing hook refuses in shadow mode
        //    with built_in_refused=false, and MUST NOT block landing.
        record_hardened(&pool, &fx.repo, &lane.branch, &head, HardenTier::Full)
            .await
            .unwrap();
        let cert = HardenCertificate::load(&pool, &fx.repo, &lane.branch).await;
        let landed = land_integration(
            &[],
            MainLocks::private_for_test(),
            &fx.repo,
            &LandingOrder::LocalFirst,
            &lane.path,
            cert,
            Some(ctx()),
        )
        .await
        .unwrap();
        assert!(matches!(landed, IntegrationLanding::Landed { .. }));
        wait_for_observed(&pool, 2).await;

        let calls = asker.asked.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].payload["built_in_refused"], true);
        assert_eq!(calls[1].payload["built_in_refused"], false);
        let refused_rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'EventHookRefused'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            refused_rows, 0,
            "observing hook must never emit EventHookRefused"
        );

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn staged_legacy_floor_holds_even_when_enforcing_hook_allows() {
        struct AlwaysAllowAsker {
            asked: Mutex<Vec<PendingEvent>>,
        }

        #[async_trait::async_trait]
        impl EventHookAsker for AlwaysAllowAsker {
            async fn ask(&self, ask: HookAsk<'_>) -> HookVerdict {
                self.asked.lock().unwrap().push(ask.pending.clone());
                HookVerdict::Allowed {
                    events: Vec::new(),
                    knowhow: None,
                    trace: None,
                }
            }
        }

        let fx = fixture().await;
        let s1 = fx.member("b1", "a.txt", "m1\n").await;
        let (lane, base) = fx.lane().await;
        git(&lane.path, &["merge", "--no-ff", &s1, "-m", "Land: one"]).await;
        let merges = verify_integration(&lane.path, &base, &[member(1, &s1)])
            .await
            .unwrap();
        let head = git(&lane.path, &["rev-parse", "HEAD"]).await;

        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let asker = Arc::new(AlwaysAllowAsker {
            asked: Mutex::new(Vec::new()),
        });
        bus.install_event_hook_asker(asker.clone()).await.unwrap();
        arm_lane_hook(&bus, "enforce-allow", HookArmMode::Enforcing).await;

        let member_snapshots = vec![s1.clone()];
        let outcome = land_integration(
            &[],
            MainLocks::private_for_test(),
            &fx.repo,
            &LandingOrder::LocalFirst,
            &lane.path,
            None,
            Some(LaneLandingContext {
                landing_check: test_scope(),
                bus: &bus,
                batch_id: Uuid::new_v4(),
                lane_thread_id: Uuid::new_v4(),
                branch: &lane.branch,
                member_snapshots: &member_snapshots,
                merges: &merges,
                covered: true,
            }),
        )
        .await
        .unwrap();

        assert_eq!(
            outcome,
            IntegrationLanding::NeedsHardening {
                caught_up: false,
                head,
            }
        );
        assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, base);
        assert!(
            asker.asked.lock().unwrap().is_empty(),
            "enforcing hook must not bypass Stage 2 legacy floor"
        );

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn enforcing_hook_refusal_stops_landing_and_returns_reenter_prompt() {
        struct RefusingAsker;

        #[async_trait::async_trait]
        impl EventHookAsker for RefusingAsker {
            async fn ask(&self, _ask: HookAsk<'_>) -> HookVerdict {
                let mut refusal = Refusal::new(
                    RefusalCause::Refused,
                    "This exact snapshot needs a full hardening certificate.".into(),
                    None,
                );
                refusal.reenter_prompt = Some("/harden".into());
                HookVerdict::Refused(refusal)
            }
        }

        let fx = fixture().await;
        let s1 = fx.member("b1", "a.txt", "m1\n").await;
        let (lane, base) = fx.lane().await;
        git(&lane.path, &["merge", "--no-ff", &s1, "-m", "Land: one"]).await;
        let merges = verify_integration(&lane.path, &base, &[member(1, &s1)])
            .await
            .unwrap();
        let head = git(&lane.path, &["rev-parse", "HEAD"]).await;

        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        bus.install_event_hook_asker(Arc::new(RefusingAsker))
            .await
            .unwrap();
        arm_lane_hook(&bus, "enforce-lane", HookArmMode::Enforcing).await;

        record_hardened(&pool, &fx.repo, &lane.branch, &head, HardenTier::Full)
            .await
            .unwrap();
        let cert = HardenCertificate::load(&pool, &fx.repo, &lane.branch).await;
        let member_snapshots = vec![s1.clone()];
        let outcome = land_integration(
            &[],
            MainLocks::private_for_test(),
            &fx.repo,
            &LandingOrder::LocalFirst,
            &lane.path,
            cert,
            Some(LaneLandingContext {
                landing_check: test_scope(),
                bus: &bus,
                batch_id: Uuid::new_v4(),
                lane_thread_id: Uuid::new_v4(),
                branch: &lane.branch,
                member_snapshots: &member_snapshots,
                merges: &merges,
                covered: true,
            }),
        )
        .await
        .unwrap();

        match outcome {
            IntegrationLanding::HookRefused {
                caught_up,
                head: refused_head,
                refusal,
            } => {
                assert!(!caught_up);
                assert_eq!(refused_head, head);
                assert_eq!(refusal.reenter_prompt.as_deref(), Some("/harden"));
            }
            other => panic!("expected HookRefused, got {other:?}"),
        }
        assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, base);

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn integration_head_movement_during_hook_drops_stale_verdict_and_reasks() {
        struct MovingHeadAsker {
            worktree: PathBuf,
            asked: Mutex<Vec<PendingEvent>>,
        }

        #[async_trait::async_trait]
        impl EventHookAsker for MovingHeadAsker {
            async fn ask(&self, ask: HookAsk<'_>) -> HookVerdict {
                let call = {
                    let mut asked = self.asked.lock().unwrap();
                    asked.push(ask.pending.clone());
                    asked.len()
                };
                if call == 1 {
                    std::fs::write(self.worktree.join("extra.txt"), "moved head\n").unwrap();
                    git(&self.worktree, &["add", "extra.txt"]).await;
                    git(&self.worktree, &["commit", "-m", "head moved during hook"]).await;
                    return HookVerdict::Allowed {
                        events: vec![ReturnedEvent {
                            event_type: "StaleHeadCarry".into(),
                            payload: serde_json::json!({ "from": "stale" })
                                .as_object()
                                .unwrap()
                                .clone(),
                        }],
                        knowhow: None,
                        trace: None,
                    };
                }
                HookVerdict::Allowed {
                    events: Vec::new(),
                    knowhow: None,
                    trace: None,
                }
            }
        }

        let fx = fixture().await;
        let s1 = fx.member("b1", "a.txt", "m1\n").await;
        let (lane, base) = fx.lane().await;
        git(&lane.path, &["merge", "--no-ff", &s1, "-m", "Land: one"]).await;
        let merges = verify_integration(&lane.path, &base, &[member(1, &s1)])
            .await
            .unwrap();
        let initial_head = git(&lane.path, &["rev-parse", "HEAD"]).await;

        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let asker = Arc::new(MovingHeadAsker {
            worktree: lane.path.clone(),
            asked: Mutex::new(Vec::new()),
        });
        bus.install_event_hook_asker(asker.clone()).await.unwrap();
        arm_lane_hook(&bus, "head-move-gate", HookArmMode::Enforcing).await;

        record_hardened(
            &pool,
            &fx.repo,
            &lane.branch,
            &initial_head,
            HardenTier::Full,
        )
        .await
        .unwrap();
        let cert = HardenCertificate::load(&pool, &fx.repo, &lane.branch).await;
        let member_snapshots = vec![s1.clone()];
        let outcome = land_integration(
            &[],
            MainLocks::private_for_test(),
            &fx.repo,
            &LandingOrder::LocalFirst,
            &lane.path,
            cert,
            Some(LaneLandingContext {
                landing_check: test_scope(),
                bus: &bus,
                batch_id: Uuid::new_v4(),
                lane_thread_id: Uuid::new_v4(),
                branch: &lane.branch,
                member_snapshots: &member_snapshots,
                merges: &merges,
                covered: true,
            }),
        )
        .await
        .unwrap();

        let new_head = git(&lane.path, &["rev-parse", "HEAD"]).await;
        assert_ne!(new_head, initial_head);
        assert_eq!(
            outcome,
            IntegrationLanding::NeedsHardening {
                caught_up: false,
                head: new_head,
            }
        );
        assert_eq!(git(&fx.repo, &["rev-parse", "main"]).await, base);
        let stale_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'StaleHeadCarry'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            stale_count, 0,
            "stale HEAD verdict events must never commit"
        );

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn push_failure_resets_uncarried_catch_up_so_retry_keeps_certificate() {
        let fx = fixture().await;
        let origin = fx._tmp.path().join("origin.git");
        git(
            fx._tmp.path(),
            &["init", "--bare", "-b", "main", origin.to_str().unwrap()],
        )
        .await;
        git(
            &fx.repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        )
        .await;
        git(&fx.repo, &["push", "-u", "origin", "main"]).await;

        let s1 = fx.member("b1", "a.txt", "m1\n").await;
        let (lane, base) = fx.lane().await;
        git(&lane.path, &["merge", "--no-ff", &s1, "-m", "Land: one"]).await;
        let merges = verify_integration(&lane.path, &base, &[member(1, &s1)])
            .await
            .unwrap();
        let before = git(&lane.path, &["rev-parse", "HEAD"]).await;

        // Advance origin/main on a disjoint file so catch-up merges before push.
        let other = fx._tmp.path().join("other");
        git(
            fx._tmp.path(),
            &["clone", origin.to_str().unwrap(), other.to_str().unwrap()],
        )
        .await;
        git(&other, &["config", "user.email", "t@t"]).await;
        git(&other, &["config", "user.name", "t"]).await;
        std::fs::write(other.join("b.txt"), "from-origin\n").unwrap();
        git(&other, &["add", "."]).await;
        git(&other, &["commit", "-m", "origin disjoint"]).await;
        git(&other, &["push", "origin", "main"]).await;

        // Fail every push via a pre-receive hook so fetch succeeds and push fails.
        let hook = origin.join("hooks/pre-receive");
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        record_hardened(&pool, &fx.repo, &lane.branch, &before, HardenTier::Full)
            .await
            .unwrap();
        let cert = HardenCertificate::load(&pool, &fx.repo, &lane.branch).await;
        let member_snapshots = vec![s1.clone()];
        let outcome = land_integration(
            &[],
            MainLocks::private_for_test(),
            &fx.repo,
            &LandingOrder::OriginFirst,
            &lane.path,
            cert,
            Some(LaneLandingContext {
                landing_check: test_scope(),
                bus: &bus,
                batch_id: Uuid::new_v4(),
                lane_thread_id: Uuid::new_v4(),
                branch: &lane.branch,
                member_snapshots: &member_snapshots,
                merges: &merges,
                covered: true,
            }),
        )
        .await
        .unwrap();

        assert!(
            matches!(outcome, IntegrationLanding::WaitingForOrigin { .. }),
            "expected WaitingForOrigin on failed push, got {outcome:?}"
        );
        assert_eq!(
            git(&lane.path, &["rev-parse", "HEAD"]).await,
            before,
            "uncarried catch-up merge must reset back to the certified HEAD"
        );

        // Remove the rejecting hook: retrying with the original certificate now lands.
        std::fs::remove_file(&hook).unwrap();
        let cert = HardenCertificate::load(&pool, &fx.repo, &lane.branch).await;
        let retry = land_integration(
            &[],
            MainLocks::private_for_test(),
            &fx.repo,
            &LandingOrder::OriginFirst,
            &lane.path,
            cert,
            Some(LaneLandingContext {
                landing_check: test_scope(),
                bus: &bus,
                batch_id: Uuid::new_v4(),
                lane_thread_id: Uuid::new_v4(),
                branch: &lane.branch,
                member_snapshots: &member_snapshots,
                merges: &merges,
                covered: true,
            }),
        )
        .await
        .unwrap();
        assert!(
            matches!(retry, IntegrationLanding::Landed { .. }),
            "retry after transient push failure must land without re-hardening, got {retry:?}"
        );

        pool.close().await;
        teardown_test_db(&db).await;
    }
}

mod guard_tests {
    #[test]
    fn the_lane_never_reports_a_concurrent_main_conflict() {
        use crate::test_support::source_scan::production_sources;
        let marker = "CONCURRENT_MAIN_CONFLICT";
        let lane_files: Vec<String> = production_sources()
            .into_iter()
            .filter(|(rel, source)| {
                rel.starts_with("engine/landing_lane/") && source.contains(marker)
            })
            .map(|(rel, _)| rel)
            .collect();
        assert!(lane_files.is_empty(), "{lane_files:?}");
    }
}
