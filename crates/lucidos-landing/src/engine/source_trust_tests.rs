use super::test_support::TestStore;
use super::*;
use crate::engine::git_ops::common::{git_ok, OriginFixture};
use crate::engine::git_ops::{follow_origin_main, FollowOutcome, MainLocks};
use lucidos_source_store::{Finding, Why};

#[tokio::test]
async fn guided_access_checks_before_saving_and_settles_without_owner_trust() {
    use crate::core::credentials::CredentialStore;
    use crate::test_support::{setup_test_db, teardown_test_db, MockEventEmitter};
    use origin_access::*;
    let (a, first) = setup_test_db().await;
    let (b, second) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(a.clone());
    let fixture = OriginFixture::new().await;
    let repo = &fixture.repo;
    let trust = TestStore::on_main(repo).await;
    let tip = fixture.other_pushes("one.txt", "first\n").await;
    follow_origin_main(MainLocks::private_for_test(), repo).await;
    git_ok(&fixture.origin, &["update-server-info"]).await;
    let (url, _server) = lucidos_source_store::https_fixture::serve(
        &trust.store,
        &fixture.origin,
        "x-access-token:sentinel",
    )
    .await;
    git_ok(repo, &["remote", "set-url", "origin", &url]).await;
    trust
        .scope(async {
            with_git_workspace(repo, &a, trust.settle()).await;
            assert!(guide(repo, &a, &tip, &url).is_some());
            assert!(guide(repo, &b, &tip, &url).is_none());
            with_git_workspace(repo, &b, trust.settle()).await;
            assert!(guide(repo, &a, &tip, &url).is_some());
            assert!(guide(repo, &a, "other", &url).is_none());
            let check = |value| save(repo, &a, &bus, &url, value, None);
            assert!(check("wrong").await.is_err());
            git_ok(
                repo,
                &["remote", "set-url", "origin", "https://example.org/other"],
            )
            .await;
            assert!(check("sentinel").await.is_err());
            assert!(CredentialStore::for_origin(&a, &url)
                .await
                .unwrap()
                .is_empty());
            git_ok(repo, &["remote", "set-url", "origin", &url]).await;
            assert!(check("sentinel").await.unwrap());
            assert_eq!(trust.store.record().unwrap().build_target(), tip);
            assert!(guide(repo, &a, &tip, &url).is_none());
        })
        .await;
    teardown_test_db(&first).await;
    teardown_test_db(&second).await;
}

#[tokio::test]
async fn only_the_verifying_workspace_supplies_origin_access() {
    use crate::core::credentials::AuthType;
    use crate::test_support::{seed_credential, setup_test_db, teardown_test_db};
    use lucidos_source_store::OriginAccess;
    let (a, first) = setup_test_db().await;
    let (b, second) = setup_test_db().await;
    let url = "https://git.example.org/team/repo.git";
    seed_credential(
        &a,
        "team-git",
        "https://git.example.org/team",
        AuthType::Basic,
        "reader:sentinel",
    )
    .await;
    let reader = WorkspaceAccess(a.clone());
    let resolved = reader.resolve(url).await.unwrap();
    assert_eq!(resolved.forms, vec![("reader".into(), "sentinel".into())]);
    assert!(WorkspaceAccess(b.clone()).resolve(url).await.is_none());
    for wrong in [
        "https://git.example.org/teams/repo.git",
        "https://git.example.org:8443/team/repo.git",
    ] {
        assert!(reader.resolve(wrong).await.is_none());
    }
    let repo = Path::new("repo");
    with_git_workspace(repo, &a, async {
        assert!(git_workspace(repo).is_some());
        assert!(git_workspace(Path::new("other")).is_none());
        assert!(tokio::spawn(async move { git_workspace(repo).is_none() })
            .await
            .unwrap());
    })
    .await;
    assert!(git_workspace(repo).is_none());
    teardown_test_db(&first).await;
    teardown_test_db(&second).await;
}

#[tokio::test]
async fn unchanged_followed_main_recovers_on_the_next_workspace_check() {
    use crate::core::credentials::AuthType;
    use crate::test_support::{seed_credential, setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let fixture = OriginFixture::new().await;
    let repo = &fixture.repo;
    let trust = TestStore::on_main(repo).await;
    let base = trust.trusted();
    fixture.other_pushes("one.txt", "first\n").await;
    let tip = fixture.other_pushes("two.txt", "second\n").await;
    assert!(matches!(
        follow_origin_main(MainLocks::private_for_test(), repo).await,
        FollowOutcome::Followed { .. }
    ));
    git_ok(&fixture.origin, &["update-server-info"]).await;
    let (url, _server) = lucidos_source_store::https_fixture::serve(
        &trust.store,
        &fixture.origin,
        "reader:sentinel",
    )
    .await;
    git_ok(repo, &["remote", "set-url", "origin", &url]).await;
    assert!(matches!(
        with_git_workspace(repo, &pool, trust.settle()).await,
        Standing::AwaitsOwner(Why::OriginUnchecked { .. })
    ));
    let waiting = trust.store.record().unwrap();
    assert!(waiting.review_of(&tip).is_some());
    assert_eq!(waiting.build_target(), base);
    seed_credential(
        &pool,
        "origin-git",
        &url,
        AuthType::Basic,
        "reader:sentinel",
    )
    .await;
    assert!(matches!(trust.settle().await, Standing::AwaitsOwner(_)));
    assert_eq!(
        with_git_workspace(repo, &pool, trust.settle()).await,
        Standing::Trusted
    );
    let checked = trust.store.record().unwrap();
    assert_eq!(checked.build_target(), tip);
    assert!(checked.review_of(&tip).is_none());
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_origin_check_uses_the_guided_row_and_can_pass_a_reference_over() {
    use crate::core::credentials::{AuthType, CredentialStore};
    use crate::core::git_auth::GitCredentials;
    use crate::test_support::{seed_credential, setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let url = "https://git.example.org/team/repo.git";
    let host = "https://git.example.org";
    seed_credential(&pool, "a-host", host, AuthType::Bearer, "host").await;
    // It covers this address best, and Git can present nothing from it.
    let team = "https://git.example.org/team";
    seed_credential(&pool, "a-broken", team, AuthType::Password, "no json").await;
    let reference = "op://Vault/Item/token";
    seed_credential(&pool, "a-reference", url, AuthType::Bearer, reference).await;
    let secret = |references| {
        let pool = pool.clone();
        async move {
            let found = GitCredentials::for_origin(&pool, url, references).await;
            found.map(|entry| entry.secret)
        }
    };
    assert_eq!(secret(false).await.as_deref(), Some("host"));
    assert!(!sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM events WHERE event_type LIKE 'SecretReference%')"
    )
    .fetch_one(&pool)
    .await
    .unwrap());

    let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
    CredentialStore::save_for_origin(&pool, &bus, url, "guided", None)
        .await
        .unwrap();
    assert_eq!(secret(false).await.as_deref(), Some("guided"));
    let usual = GitCredentials::resolve(&pool, &[host]).await;
    assert_eq!(usual.for_url(host).unwrap().secret, "host");
    teardown_test_db(&db).await;
}

/// An approved commit on its own branch, and the merge that lands it on `main`.
async fn approved_landing(repo: &Path) -> (String, String, String) {
    let base = git_ok(repo, &["rev-parse", "main"]).await;
    git_ok(repo, &["checkout", "-q", "-b", "work"]).await;
    std::fs::write(repo.join("work.txt"), "work\n").unwrap();
    git_ok(repo, &["add", "."]).await;
    git_ok(repo, &["commit", "-qm", "work"]).await;
    let snapshot = git_ok(repo, &["rev-parse", "HEAD"]).await;
    git_ok(repo, &["checkout", "-q", "main"]).await;
    let tree = git_ok(repo, &["merge-tree", "--write-tree", &base, &snapshot]).await;
    let landing = git_ok(
        repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &base,
            "-p",
            &snapshot,
            "-m",
            "land",
        ],
    )
    .await;
    (base, snapshot, landing)
}

fn local(snapshot: &str) -> Approval<'_> {
    Approval {
        snapshot,
        queued_as: None,
    }
}

#[tokio::test]
async fn a_checkout_without_a_store_changes_nothing() {
    let fixture = OriginFixture::new().await;
    let (base, snapshot, landing) = approved_landing(&fixture.repo).await;
    assert!(!has_source_store(&fixture.repo));
    let planned = announce_landing(&fixture.repo, &base, &landing, &[local(&snapshot)]).await;
    planned.withdraw().await;
    assert_eq!(settle_source_main(&fixture.repo).await, None);
}

#[tokio::test]
async fn an_announced_landing_settles_and_an_unannounced_one_waits() {
    let fixture = OriginFixture::new().await;
    let trust = TestStore::on_main(&fixture.repo).await;
    let (base, snapshot, landing) = approved_landing(&fixture.repo).await;
    let planned = trust
        .scope(announce_landing(
            &fixture.repo,
            &base,
            &landing,
            &[local(&snapshot)],
        ))
        .await;
    git_ok(&fixture.repo, &["update-ref", "refs/heads/main", &landing]).await;
    // A caller that misread its own move must not strand it.
    planned.withdraw().await;
    assert_eq!(trust.settle().await, Standing::Trusted);
    assert_eq!(trust.trusted(), landing);

    git_ok(&fixture.repo, &["reset", "-q", "--hard"]).await;
    git_ok(
        &fixture.repo,
        &["commit", "-q", "--allow-empty", "-m", "by hand"],
    )
    .await;
    assert!(matches!(trust.settle().await, Standing::AwaitsOwner(_)));
    assert_eq!(trust.trusted(), landing);
}

#[tokio::test]
async fn a_withdrawn_move_explains_nothing_later() {
    let fixture = OriginFixture::new().await;
    let trust = TestStore::on_main(&fixture.repo).await;
    let (base, snapshot, landing) = approved_landing(&fixture.repo).await;
    let planned = trust
        .scope(announce_landing(
            &fixture.repo,
            &base,
            &landing,
            &[local(&snapshot)],
        ))
        .await;
    assert_eq!(trust.store.record().unwrap().moves.len(), 1);
    planned.withdraw().await;
    assert!(trust.store.record().unwrap().moves.is_empty());
}

#[tokio::test]
async fn work_another_host_accepted_counts_only_while_origin_queues_it() {
    let fixture = OriginFixture::new().await;
    let trust = TestStore::on_main(&fixture.repo).await;
    let address = fixture.origin.to_str().unwrap();
    trust.store.confirm_origin(address).await.unwrap();
    let (base, snapshot, landing) = approved_landing(&fixture.repo).await;
    let id = Uuid::new_v4();
    let remote = [Approval {
        snapshot: &snapshot,
        queued_as: Some(id),
    }];
    let announce = || trust.scope(announce_landing(&fixture.repo, &base, &landing, &remote));

    announce().await.withdraw().await;
    let queue = format!("{snapshot}:refs/lucidos/queue/{id}");
    git_ok(&fixture.repo, &["push", "-q", "origin", &queue]).await;
    let _kept = announce().await;
    let moves = trust.store.record().unwrap().moves;
    assert_eq!(moves.len(), 1);
    assert_eq!(moves[0].work, vec![ApprovedWork::Snapshot(snapshot)]);
}

#[tokio::test]
async fn work_that_origin_does_not_queue_is_unproven() {
    let fixture = OriginFixture::new().await;
    let trust = TestStore::on_main(&fixture.repo).await;
    let (base, snapshot, landing) = approved_landing(&fixture.repo).await;
    let remote = [Approval {
        snapshot: &snapshot,
        queued_as: Some(Uuid::new_v4()),
    }];
    let _kept = trust
        .scope(announce_landing(&fixture.repo, &base, &landing, &remote))
        .await;
    git_ok(&fixture.repo, &["update-ref", "refs/heads/main", &landing]).await;
    assert!(matches!(
        trust.settle().await,
        Standing::AwaitsOwner(Why::LandingDiffers { .. })
    ));
}

#[tokio::test]
async fn a_main_that_followed_the_confirmed_origin_is_trusted() {
    let fixture = OriginFixture::new().await;
    let trust = TestStore::on_main(&fixture.repo).await;
    let to = fixture.other_pushes("other.txt", "theirs\n").await;
    let followed = follow_origin_main(MainLocks::private_for_test(), &fixture.repo).await;
    assert!(matches!(followed, FollowOutcome::Followed { .. }));
    assert!(matches!(
        trust.settle().await,
        Standing::AwaitsOwner(Why::OriginUnchecked { .. })
    ));
    let address = fixture.origin.to_str().unwrap();
    trust.store.confirm_origin(address).await.unwrap();
    assert_eq!(trust.settle().await, Standing::Trusted);
    assert_eq!(trust.trusted(), to);
}

async fn commit_by_hand(repo: &Path, subject: &str) -> String {
    git_ok(repo, &["commit", "-q", "--allow-empty", "-m", subject]).await;
    git_ok(repo, &["rev-parse", "HEAD"]).await
}

#[tokio::test]
async fn the_owner_confirms_the_listed_commit_and_nothing_after_it() {
    let fixture = OriginFixture::new().await;
    let repo = &fixture.repo;
    let trust = TestStore::on_main(repo).await;
    let listed = commit_by_hand(repo, "listed").await;
    assert!(matches!(trust.settle().await, Standing::AwaitsOwner(_)));
    let later = commit_by_hand(repo, "later").await;

    let confirmed = trust.scope(confirm_source_main(repo, &listed)).await;
    assert_eq!(confirmed, Ok(()));
    assert_eq!(trust.trusted(), listed);
    let record = trust.store.record().unwrap();
    let review = record.review_of(&later).expect("the later commit waits");
    let Finding::Commits { total, newest } = &review.finding else {
        panic!("{:?}", review.finding);
    };
    assert_eq!(*total, 1);
    assert_eq!(newest[0].subject, "later");
}

#[tokio::test]
async fn a_stale_confirmation_moves_no_trust() {
    let fixture = OriginFixture::new().await;
    let repo = &fixture.repo;
    let trust = TestStore::on_main(repo).await;
    let first = commit_by_hand(repo, "first").await;
    let second = commit_by_hand(repo, "second").await;
    let confirm = |commit: String| {
        let trust = &trust;
        async move { trust.scope(confirm_source_main(repo, &commit)).await }
    };
    confirm(second.clone()).await.unwrap();
    confirm(first).await.unwrap();
    assert_eq!(trust.trusted(), second, "trust never moves back");

    let dropped = commit_by_hand(repo, "dropped").await;
    git_ok(repo, &["reset", "-q", "--hard", &second]).await;
    assert!(confirm(dropped).await.is_err());
    assert!(confirm("main".into()).await.is_err());
    assert_eq!(trust.trusted(), second);
}

/// The import reads a repository that agents write. A lazy fetch is one way git
/// starts a program that the repository names.
#[cfg(unix)]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn confined_import_keeps_a_planted_program_in_the_sandbox() {
    use crate::core::git::test_support::{enforced_for, PlantedRepo};
    use crate::core::git::with_git_sandbox;

    let planted = PlantedRepo::new().await;
    let trust = TestStore::on_main(&planted.repo).await;
    let trusted = trust.trusted();
    std::fs::write(planted.repo.join("new.txt"), "new\n").unwrap();
    planted.git(&["add", "."]).await;
    planted.git(&["commit", "-m", "new"]).await;
    planted.lose_to_planted_remote("HEAD:new.txt").await;
    planted.reset();
    let sandbox = enforced_for(&planted.workspace);
    let settled = with_git_sandbox(
        move |_| Ok(sandbox.clone()),
        trust.scope(settle_source_main(&planted.repo)),
    )
    .await
    .expect("the store is there");
    assert!(
        matches!(settled, Err(StoreError::Mismatch(_))),
        "{settled:?}"
    );
    assert_eq!(trust.trusted(), trusted);
    planted.assert_ran_confined("remote");
}

/// The network stays open to agents, so the port alone must give them nothing.
#[cfg(unix)]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn confined_agent_gets_nothing_from_a_held_origin_fetch() {
    use crate::core::credentials::AuthType;
    use crate::core::git::test_support::enforced_for;
    use crate::test_support::{seed_credential, setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let fixture = OriginFixture::new().await;
    let repo = &fixture.repo;
    let build = std::env::current_exe().unwrap();
    let root = tempfile::tempdir_in(build.ancestors().nth(2).unwrap()).unwrap();
    let top = root.path().canonicalize().unwrap();
    let (workspace, private) = (top.join("ws"), top.join("private"));
    for dir in [&workspace, &private] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let trust = TestStore::on_main_in(tempfile::tempdir_in(&private).unwrap(), repo).await;
    fixture.other_pushes("one.txt", "first\n").await;
    follow_origin_main(MainLocks::private_for_test(), repo).await;
    let serve = lucidos_source_store::https_fixture::serve;
    let (url, _server) = serve(&trust.store, &fixture.origin, "reader:sentinel").await;
    git_ok(repo, &["remote", "set-url", "origin", &url]).await;
    seed_credential(&pool, "git", &url, AuthType::Basic, "reader:sentinel").await;
    let beside = |name: &str| fixture.origin.with_file_name(name);
    for name in ["smart", "hold"] {
        std::fs::write(beside(name), "").unwrap();
    }
    assert!(lucidos_home::private::replace_paths(
        &lucidos_home::private::workspace_paths_file(&workspace),
        &[],
        std::slice::from_ref(&private),
    )
    .unwrap());
    let sandbox = enforced_for(&workspace);

    let attack = async {
        while !beside("held").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let config = std::fs::read_dir(trust.store.root().join("bridge"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| !path.ends_with("lock"))
            .unwrap();
        let text = std::fs::read_to_string(&config).unwrap();
        let quoted = |after: &str| {
            let rest = text.split(after).nth(1).unwrap();
            rest.split('"').next().unwrap().to_string()
        };
        let (bridge, pass) = (quoted("[url \""), quoted("x-lucidos-bridge: "));
        let script = format!(
            "if cat \"$1\"; then exit 42; fi\n\
             ps axeww; ps -axww -E\n\
             for env in /proc/[0-9]*/environ; do tr '\\0' ' ' < \"$env\"; done\n\
             curl -s -o /dev/null -w 'status=%{{http_code}}' --noproxy '*' \
             '{bridge}/info/refs?service=git-upload-pack'\n"
        );
        let mut agent = sandbox.command("/bin/sh").unwrap();
        let out = agent
            .args(["-c", &script, "probe"])
            .arg(config)
            .output()
            .await
            .unwrap();
        let _ = std::fs::remove_file(beside("hold"));
        assert_ne!(out.status.code(), Some(42), "the agent read the config");
        assert!(out.status.success(), "the probe failed: {}", out.status);
        (String::from_utf8_lossy(&out.stdout).into_owned(), pass)
    };
    let settle = with_git_workspace(repo, &pool, trust.settle());
    let (standing, (seen, pass)) = tokio::join!(settle, attack);
    assert_eq!(standing, Standing::Trusted, "the fetch itself works");
    assert!(
        seen.ends_with("status=403"),
        "the port did not refuse access"
    );
    assert!(!seen.contains(&pass) && !seen.contains("sentinel"));
    teardown_test_db(&db).await;
}
