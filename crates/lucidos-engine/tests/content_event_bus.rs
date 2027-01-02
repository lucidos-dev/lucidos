use lucidos_core::test_support::{setup_test_db, teardown_test_db};
use lucidos_engine::core::repository_lock::{lock_workspace_repo, WORKSPACE_REPO_MUTEX};
use lucidos_engine::core::{AppKind, AppManager, ArtifactManager, EventStore, NewAppKind};
use lucidos_engine::engine::event_bus::EventBus;
use lucidos_engine::engine::git_ops::{common::make_test_repo, ff_main_to_locked, git_cmd};

#[tokio::test]
async fn get_filter_facets_labels_apps_and_widgets_including_removed_ones() {
    let (pool, db) = setup_test_db().await;
    let store = EventStore::new(pool.clone());
    let (bus, _rx) = EventBus::new(pool.clone());
    let ws = tempfile::tempdir().unwrap();
    let apps = AppManager::create_for_test(ws.path()).unwrap();
    apps.create_app(
        &bus,
        "habit-tracker",
        "Habit Tracker",
        "Habits",
        "<h1>app",
        NewAppKind::App,
    )
    .await
    .unwrap();
    apps.create_app(
        &bus,
        "fare-grid",
        "Fare grid",
        "Fares by date",
        "<h1>widget",
        NewAppKind::Widget {
            origin_thread_id: uuid::Uuid::from_u128(1),
            sizes: None,
        },
    )
    .await
    .unwrap();
    for id in ["removed-widget", "owned-widget"] {
        apps.create_app(
            &bus,
            id,
            "Removed",
            "",
            "<h1>w",
            NewAppKind::Widget {
                origin_thread_id: uuid::Uuid::from_u128(2),
                sizes: None,
            },
        )
        .await
        .unwrap();
    }
    apps.delete_app(&bus, "removed-widget", None).await.unwrap();
    let note = ws.path().join("data/apps/notes.md");
    std::fs::write(&note, "mine").unwrap();
    assert!(apps.delete_app(&bus, "notes.md", None).await.is_err());
    assert_eq!(std::fs::read_to_string(&note).unwrap(), "mine");
    std::fs::remove_file(&note).unwrap();
    apps.delete_widgets(&bus, &["owned-widget".to_string()], None)
        .await
        .unwrap();
    for id in [
        "habit-tracker",
        "fare-grid",
        "removed-widget",
        "owned-widget",
        "never-recorded",
    ] {
        let tid = uuid::Uuid::new_v4();
        let folder = format!("/ws/data/apps/{id}");
        let activity = chrono::Utc::now() - chrono::Duration::minutes(30);
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, title, source, message_count, last_activity, last_user_action, \
              last_agent_action, has_response, is_saved, archive_state, coding_agent_kind, \
              coding_agent_folder) \
             VALUES ($1, 'App', 'claude_code', 1, $2, $2, $2, TRUE, FALSE, 'inbox', 'app', $3)",
        )
        .bind(tid)
        .bind(activity)
        .bind(&folder)
        .execute(&pool)
        .await
        .unwrap();
    }

    let facets = store.get_filter_facets(&apps).await.expect("facets");
    let label = |id: &str| {
        let f = facets.apps.iter().find(|f| f.id == id).expect(id);
        (f.name.as_deref(), f.kind, f.deleted)
    };
    assert_eq!(
        label("habit-tracker"),
        (Some("Habit Tracker"), Some(AppKind::App), false)
    );
    assert_eq!(
        label("fare-grid"),
        (Some("Fare grid"), Some(AppKind::Widget), false)
    );
    assert_eq!(label("removed-widget"), (None, Some(AppKind::Widget), true));
    assert_eq!(label("owned-widget"), (None, Some(AppKind::Widget), true));
    assert_eq!(label("never-recorded"), (None, None, true));

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn backfill_broadcasts_inserted_rows_to_event_bus_subscribers() {
    use lucidos_engine::core::image_described_backfill::backfill_image_described_from_legacy_payload;
    use lucidos_engine::engine::event_bus::{BusEvent, SystemEvent};
    use serde_json::json;
    use uuid::Uuid;

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let mut rx = bus.subscribe();

    let source = Uuid::new_v4();
    let thread = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, thread_id) \
         VALUES ($1, 'thread', $2::text, 'MessageReceived', $3, $4)",
    )
    .bind(source)
    .bind(thread)
    .bind(json!({
        "text": "hi",
        "user_image_hashes": ["h1", "h2"],
        "image_description": "Two cats",
    }))
    .bind(thread)
    .execute(&pool)
    .await
    .unwrap();

    let inserted = backfill_image_described_from_legacy_payload(&pool, &bus)
        .await
        .unwrap();
    assert_eq!(inserted, 2);

    let mut observed_hashes: std::collections::HashSet<String> = Default::default();
    for _ in 0..2 {
        let emitted = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
            .await
            .expect("subscriber must observe the replay within 200ms")
            .expect("recv ok");
        match emitted.typed {
            BusEvent::System(SystemEvent::DomainEvent {
                event_type,
                payload,
                ..
            }) => {
                assert_eq!(event_type, "ImageDescribed");
                let h = payload["hash"].as_str().unwrap().to_string();
                observed_hashes.insert(h);
            }
            other => panic!("expected DomainEvent broadcast, got {:?}", other),
        }
    }
    assert_eq!(
        observed_hashes,
        ["h1".to_string(), "h2".to_string()].into_iter().collect(),
        "subscriber saw both hashes"
    );

    let second = backfill_image_described_from_legacy_payload(&pool, &bus)
        .await
        .unwrap();
    assert_eq!(second, 0);
    let no_more = tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await;
    assert!(
        no_more.is_err(),
        "re-run with ON CONFLICT skip must not re-broadcast"
    );

    drop(pool);
    teardown_test_db(&db_name).await;
}

async fn ff_main_to(
    repo_root: &std::path::Path,
    branch_sha: &str,
    main_sha: &str,
) -> Result<(String, String), Box<dyn std::error::Error + Send + Sync>> {
    let held = lock_workspace_repo().await;
    ff_main_to_locked(&held, repo_root, branch_sha, main_sha).await
}

#[tokio::test]
async fn a_timed_out_auto_commit_snapshot_still_excludes_a_concurrent_publish() {
    let (_tmp, repo) = make_test_repo().await;
    let artifacts = ArtifactManager::create_for_test(repo.clone()).unwrap();

    let _ = git_cmd(&["checkout", "-b", "feature"], &repo).await;
    tokio::fs::write(repo.join("feature.txt"), "new feature")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "add feature"], &repo).await;

    let main_sha =
        String::from_utf8_lossy(&git_cmd(&["rev-parse", "main"], &repo).await.unwrap().stdout)
            .trim()
            .to_string();
    let feature_sha = String::from_utf8_lossy(
        &git_cmd(&["rev-parse", "feature"], &repo)
            .await
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    let _ = git_cmd(&["checkout", "main"], &repo).await;

    let repo_handle = artifacts.repo_handle_for_test();
    let (held_tx, held_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let stall = tokio::task::spawn_blocking(move || {
        let _repo = repo_handle.lock().unwrap();
        held_tx.send(()).unwrap();
        let _ = release_rx.recv();
    });
    held_rx.await.expect("the stall task must take the handle");

    let mut snapshot = Box::pin(artifacts.commit_all_dirty("Script task output"));

    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(500), &mut snapshot)
            .await
            .is_err(),
        "the stalled snapshot must still be in flight when its caller's timeout fires"
    );
    drop(snapshot);

    let merge_repo = repo.clone();
    let merge_branch = feature_sha.clone();
    let merge_main = main_sha.clone();
    let merging =
        tokio::spawn(async move { ff_main_to(&merge_repo, &merge_branch, &merge_main).await });

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let during =
        String::from_utf8_lossy(&git_cmd(&["rev-parse", "main"], &repo).await.unwrap().stdout)
            .trim()
            .to_string();
    assert_eq!(
        during, main_sha,
        "main must not advance while an abandoned snapshot is still writing the index"
    );

    release_tx.send(()).unwrap();
    stall.await.expect("stall task panicked");
    merging
        .await
        .expect("merge task panicked")
        .expect("ff_main_to should succeed once the snapshot has really finished");

    let after =
        String::from_utf8_lossy(&git_cmd(&["rev-parse", "main"], &repo).await.unwrap().stdout)
            .trim()
            .to_string();
    assert_eq!(
        after, feature_sha,
        "main must advance once the lock is free"
    );
    assert!(
        repo.join("feature.txt").exists(),
        "the merged file must be in the working tree once the merge completes"
    );
}

#[tokio::test]
async fn an_auto_commit_snapshot_waits_for_the_workspace_repo_lock() {
    let (_tmp, repo) = make_test_repo().await;
    let artifacts = ArtifactManager::create_for_test(repo.clone()).unwrap();
    tokio::fs::create_dir_all(repo.join("data")).await.unwrap();
    tokio::fs::write(repo.join("data/output.txt"), "script output")
        .await
        .unwrap();

    let reader = git2::Repository::open(&repo).unwrap();
    let before = reader.refname_to_id("HEAD").unwrap();
    let writer = WORKSPACE_REPO_MUTEX.lock().await;
    let mut snapshot = std::pin::pin!(artifacts.commit_all_dirty("Script task output"));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut snapshot)
            .await
            .is_err(),
        "the snapshot cannot finish while a writer holds the repo lock"
    );
    assert_eq!(reader.refname_to_id("HEAD").unwrap(), before);
    drop(writer);

    let commit = snapshot.await.unwrap();
    assert!(commit.is_some(), "the snapshot commits the dirty file");
}
