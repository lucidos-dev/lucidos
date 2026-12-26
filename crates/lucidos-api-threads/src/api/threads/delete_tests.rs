use super::*;
use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::thread_events::{ActorMode, EventChannel, EventMeta, ThreadEvent};
use crate::memory::MemorySource;
use crate::test_support::{setup_test_db, teardown_test_db};
use sqlx::PgPool;

const BODY_MARKER: &str = "zebra-quilt-marker";

async fn seed_thread(bus: &EventBus, parent: Option<uuid::Uuid>) -> (Uuid, Uuid) {
    let thread_id = Uuid::new_v4();
    let event_id = bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: format!("please remember {BODY_MARKER}"),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: parent,
                spawning_event_id: None,
                mode: ActorMode::Human,
                model: None,
                reasoning_effort: None,
                origin: None,
            },
            meta: EventMeta {
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap()
        .expect("MessageReceived is persisted, so it has an id")
        .event_id;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ResponseGenerated {
            text: "noted".into(),
            images: vec![],
            model: None,
            reasoning_effort: None,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    (thread_id, event_id)
}

async fn index_fact(pool: &PgPool, event_id: Uuid, summary: &str) -> Uuid {
    crate::core::store::ensure_memory_entries_table(pool)
        .await
        .unwrap();
    let id = Uuid::new_v4();
    let source = serde_json::to_value(MemorySource::Event { id: event_id }).unwrap();
    let entities = serde_json::json!(["marker"]);
    let vec_literal = format!("[{}]", vec!["0.01"; 384].join(","));
    sqlx::query(
        "INSERT INTO memory_entries \
           (id, source, topic, summary, importance, entities, embedding, embedding_model, created_at, src_created_at, extractor_version) \
         VALUES ($1, $2, 'topic', $3, 0.5, $4, $5::vector, 'test-embedder', now(), now(), 1)",
    )
    .bind(id)
    .bind(source)
    .bind(summary)
    .bind(entities)
    .bind(vec_literal)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn memory_exists(pool: &PgPool, id: Uuid) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM memory_entries WHERE id = $1)")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn count(pool: &PgPool, sql: &str, id: Uuid) -> i64 {
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn delete_family(pool: &PgPool, ids: &[Uuid]) -> DeletedCounts {
    let mut tx = pool.begin().await.unwrap();
    let counts = delete_family_rows(&mut tx, ids).await.unwrap();
    tx.commit().await.unwrap();
    counts
}

#[tokio::test]
async fn memory_rows_are_gone_after_a_delete() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let (doomed, doomed_event) = seed_thread(&bus, None).await;
    let (_kept, kept_event) = seed_thread(&bus, None).await;
    let doomed_fact = index_fact(&pool, doomed_event, "the doomed thread said this").await;
    let kept_fact = index_fact(&pool, kept_event, "the kept thread said this").await;

    let counts = delete_family(&pool, &[doomed]).await;
    assert_eq!(counts.memory, 1, "exactly the doomed thread's fact");

    assert!(
        !memory_exists(&pool, doomed_fact).await,
        "the fact sourced to the deleted thread must be gone"
    );
    assert!(
        memory_exists(&pool, kept_fact).await,
        "and a bystander's fact must be untouched"
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn deleting_a_source_removes_its_card_relays_from_surviving_ancestors() {
    use crate::engine::event_bus::{SubThreadCardKind, SystemEvent};

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (root, _) = seed_thread(&bus, None).await;
    let (doomed, doomed_event) = seed_thread(&bus, Some(root)).await;
    let (kept, kept_event) = seed_thread(&bus, Some(root)).await;
    for (child, source_event_id) in [(doomed, doomed_event), (kept, kept_event)] {
        bus.emit(BusEvent::System(SystemEvent::SubThreadCardOpened {
            ancestor_thread_id: root,
            child_thread_id: child,
            source_thread_id: child,
            source_event_id,
            card_kind: SubThreadCardKind::Question,
        }))
        .await
        .unwrap()
        .unwrap();
    }

    delete_family(&pool, &[doomed]).await;
    let sources: Vec<String> = sqlx::query_scalar(
        "SELECT payload#>>'{data,source_thread_id}' FROM events WHERE aggregate = $1",
    )
    .bind(SystemEvent::SUB_THREAD_CARD_AGGREGATE)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(sources, vec![kept.to_string()]);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_busy_ancestor_does_not_block_deleting_a_sub_thread_with_a_card() {
    use crate::engine::event_bus::{SubThreadCardKind, THREAD_APPEND_LOCK_CLASS};

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (root, _) = seed_thread(&bus, None).await;
    let (doomed, source_event_id) = seed_thread(&bus, Some(root)).await;
    bus.emit(BusEvent::System(SystemEvent::SubThreadCardOpened {
        ancestor_thread_id: root,
        child_thread_id: doomed,
        source_thread_id: doomed,
        source_event_id,
        card_kind: SubThreadCardKind::Question,
    }))
    .await
    .unwrap()
    .unwrap();

    let mut parent_append = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2::text))")
        .bind(THREAD_APPEND_LOCK_CLASS)
        .bind(root.to_string())
        .execute(&mut *parent_append)
        .await
        .unwrap();

    let mut tx = pool.begin().await.unwrap();
    let deleted = delete_family_rows(&mut tx, &[doomed]).await;
    assert!(
        deleted.is_ok(),
        "a card row adds nothing to the ancestor's turn state, so its append lock is not needed"
    );
    tx.commit().await.unwrap();
    parent_append.rollback().await.unwrap();
    teardown_test_db(&db_name).await;
}

#[test]
fn the_memory_statement_precedes_the_events_statement() {
    const SRC: &str = include_str!("delete.rs");
    let memory = SRC
        .find("DELETE FROM memory_entries")
        .expect("the memory sweep must still be here");
    let events = SRC
        .find("DELETE FROM events")
        .expect("the events sweep must still be here");
    assert!(
        memory < events,
        "memory_entries must be deleted BEFORE events. Its `source` is an event \
         id, so the events are the only way to find the rows; swap these and \
         every fact the thread taught is orphaned forever."
    );
}

#[tokio::test]
async fn nothing_survives_a_delete() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let (parent, parent_event) = seed_thread(&bus, None).await;
    let (child, _) = seed_thread(&bus, Some(parent)).await;
    index_fact(&pool, parent_event, "something learned").await;

    sqlx::query(
        "INSERT INTO notifications (id, task_id, title, message, thread_id, event_id) \
         VALUES ($1, $2, 'test', 'a notification', $3, $4)",
    )
    .bind(Uuid::new_v4())
    .bind(Uuid::new_v4())
    .bind(parent)
    .bind(parent_event)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO changes (id, request_id, branch_name, repo_root, description, \
         file_count, files, requires_restart, status, thread_id) \
         VALUES ($1, $2, 'b', '/tmp', 'd', 0, ARRAY[]::text[], false, 'applied', $3)",
    )
    .bind(Uuid::new_v4())
    .bind(Uuid::new_v4())
    .bind(child)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO thread_queue (id, kind, thread_id, request) \
         VALUES ($1, 'sub-thread', $2, '{}'::jsonb)",
    )
    .bind(Uuid::new_v4())
    .bind(child)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO standing_applies (thread_id) VALUES ($1)")
        .bind(child)
        .execute(&pool)
        .await
        .unwrap();

    delete_family(&pool, &[parent, child]).await;

    for id in [parent, child] {
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM events WHERE thread_id = $1",
                id
            )
            .await,
            0,
            "events.thread_id"
        );
        let by_aggregate: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM events WHERE aggregate = 'thread' AND aggregate_id = $1",
        )
        .bind(id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(by_aggregate, 0, "events.aggregate_id");
        for table in [
            "thread_summaries",
            "notifications",
            "changes",
            "thread_queue",
            "standing_applies",
        ] {
            let left: i64 = sqlx::query_scalar(&format!(
                "SELECT COUNT(*) FROM {table} WHERE thread_id = $1"
            ))
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(left, 0, "a row survived in {table}");
        }
    }
    let orphan_memory: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_entries WHERE source->>'type' = 'event'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(orphan_memory, 0, "memory_entries");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_workspace_with_no_memory_table_still_deletes() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (thread_id, _) = seed_thread(&bus, None).await;

    let counts = delete_family(&pool, &[thread_id]).await;
    assert_eq!(counts.memory, 0);
    assert!(counts.events > 0, "the events still went");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_failed_delete_rolls_everything_back() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let (thread_id, event_id) = seed_thread(&bus, None).await;
    let fact = index_fact(&pool, event_id, "a fact that must survive a rollback").await;

    let mut tx = pool.begin().await.unwrap();
    let counts = delete_family_rows(&mut tx, &[thread_id]).await.unwrap();
    assert!(counts.memory > 0 && counts.events > 0, "it really deleted");
    tx.rollback().await.unwrap();

    assert!(
        memory_exists(&pool, fact).await,
        "the memory row must come back, or the ordering invariant is unrecoverable"
    );
    assert!(
        count(
            &pool,
            "SELECT COUNT(*) FROM events WHERE thread_id = $1",
            thread_id
        )
        .await
            > 0,
        "and so must the events"
    );
    assert_eq!(
        count(
            &pool,
            "SELECT COUNT(*) FROM thread_summaries WHERE thread_id = $1",
            thread_id
        )
        .await,
        1,
        "and the row the drawer reads"
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_audit_record_carries_no_content() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let (thread_id, _) = seed_thread(&bus, None).await;
    let counts = delete_family(&pool, &[thread_id]).await;
    bus.emit(BusEvent::System(SystemEvent::ThreadsDeleted {
        thread_ids: vec![thread_id],
        event_count: counts.events,
        memory_count: counts.memory,
        worktrees_removed: 0,
        widgets_removed: 0,
        actor: None,
    }))
    .await
    .unwrap();

    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE event_type = 'ThreadsDeleted' ORDER BY sequence DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let text = payload.to_string();
    assert!(
        !text.contains(BODY_MARKER),
        "the thread's own words must not survive in the record that it was deleted: {text}"
    );
    for forbidden in ["title", "summary", "message", "text"] {
        assert!(
            !text.contains(forbidden),
            "the payload names a content field '{forbidden}': {text}"
        );
    }
    assert!(text.contains(&thread_id.to_string()), "but the id is there");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_later_delete_cannot_reach_an_earlier_record() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let (first, _) = seed_thread(&bus, None).await;
    let (second, _) = seed_thread(&bus, None).await;

    delete_family(&pool, &[first]).await;
    bus.emit(BusEvent::System(SystemEvent::ThreadsDeleted {
        thread_ids: vec![first],
        event_count: 2,
        memory_count: 0,
        worktrees_removed: 0,
        widgets_removed: 0,
        actor: None,
    }))
    .await
    .unwrap();

    delete_family(&pool, &[second]).await;

    let records: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE event_type = 'ThreadsDeleted'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        records, 1,
        "the first delete's record must survive the second delete"
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_surviving_parent_is_read_before_the_row_goes() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let (grandparent, _) = seed_thread(&bus, None).await;
    let (parent, _) = seed_thread(&bus, Some(grandparent)).await;
    let (child, _) = seed_thread(&bus, Some(parent)).await;

    let mut tx = pool.begin().await.unwrap();
    assert_eq!(
        parent_outside_family(&mut tx, parent).await.unwrap(),
        Some(grandparent)
    );
    assert_eq!(
        parent_outside_family(&mut tx, child).await.unwrap(),
        Some(parent),
        "a member inside the family still answers; the handler only asks about \
         the target"
    );
    assert_eq!(
        parent_outside_family(&mut tx, grandparent).await.unwrap(),
        None,
        "a top thread has nothing to repair"
    );
    tx.commit().await.unwrap();

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_surviving_parent_stops_counting_the_deleted_subtree() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let (parent, _) = seed_thread(&bus, None).await;
    let child = Uuid::new_v4();
    bus.emit(BusEvent::Thread {
        thread_id: child,
        event: ThreadEvent::MessageReceived {
            provider: None,
            reaction_event_id: None,
            voice_session_id: None,
            wake_mode: None,
            text: "work".into(),
            user_image_hashes: vec![],
            device_id: None,
            image_description: None,
            parent_thread_id: Some(parent),
            spawning_event_id: None,
            mode: ActorMode::Human,
            model: None,
            reasoning_effort: None,
            origin: None,
        },
        meta: EventMeta {
            channel: Some(EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();

    let (blocking, active): (i32, i32) = sqlx::query_as(
        "SELECT blocking_descendant_count, active_children_count \
         FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(parent)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (blocking, active),
        (1, 1),
        "the parent starts out counting it"
    );

    delete_family(&pool, &[child]).await;
    EventBus::rebuild_children_counts(&pool).await.unwrap();
    EventBus::rebuild_blocking_descendant_count(&pool)
        .await
        .unwrap();

    let (blocking, active): (i32, i32) = sqlx::query_as(
        "SELECT blocking_descendant_count, active_children_count \
         FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(parent)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (blocking, active),
        (0, 0),
        "a stale blocking count hides the parent's own Archive and Delete for good"
    );

    teardown_test_db(&db_name).await;
}

#[test]
fn the_delete_asks_for_the_branch_whatever_it_holds() {
    const SRC: &str = include_str!("delete.rs");
    assert!(
        SRC.contains("BranchDisposal::Always"),
        "delete must pass BranchDisposal::Always. With WhenMerged the branch \
         survives the thread, and once the events are gone nothing can resolve \
         it back to one."
    );
    assert!(
        !SRC.contains("BranchDisposal::WhenMerged"),
        "the reclamation default has no business on this path"
    );
}

#[tokio::test]
async fn a_coding_agent_members_branch_is_read_before_the_events_go() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let (thread_id, _) = seed_thread(&bus, None).await;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::SessionStarted {
            sandbox: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            session_id: "sid-1".into(),
            branch: "lucidos-claude-code-first".into(),
            repo_id: None,
            coding_agent_kind: Default::default(),
            coding_agent_folder: String::new(),
            app_id: None,
            integrated: false,
            fork_sha: None,
            review: None,
            auto_compact_window: None,
            auto_compact_arm: None,
            continuity: None,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::SessionStarted {
            sandbox: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            session_id: "sid-2".into(),
            branch: "lucidos-claude-code-second".into(),
            repo_id: None,
            coding_agent_kind: Default::default(),
            coding_agent_folder: String::new(),
            app_id: None,
            integrated: false,
            fork_sha: None,
            review: None,
            auto_compact_window: None,
            auto_compact_arm: None,
            continuity: None,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();

    let mut tx = pool.begin().await.unwrap();
    let members = recorded_branches(&mut tx, &[thread_id]).await.unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(
        members[0].branch.as_deref(),
        Some("lucidos-claude-code-second")
    );

    delete_family_rows(&mut tx, &[thread_id]).await.unwrap();
    let after = recorded_branches(&mut tx, &[thread_id]).await.unwrap();
    assert_eq!(after[0].branch, None, "the handle is gone with the events");
    tx.commit().await.unwrap();

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_thread_that_never_started_a_session_records_no_branch() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let (thread_id, _) = seed_thread(&bus, None).await;
    let mut tx = pool.begin().await.unwrap();
    let members = recorded_branches(&mut tx, &[thread_id]).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(members[0].branch, None);

    teardown_test_db(&db_name).await;
}

#[test]
fn a_missing_worktree_still_chases_the_branch() {
    const SRC: &str = include_str!("delete.rs");
    let skip = SRC
        .find("if !worktree.exists() {")
        .expect("the reclaim must still test for the worktree");
    let after = &SRC[skip..skip + 200];
    assert!(
        after.contains("delete_orphaned_branch"),
        "a missing worktree must fall through to the recorded branch, not \
         `continue`. The worker reclaims a spent tree while KEEPING a branch \
         that holds unmerged commits, so that is the state an old coding-agent \
         thread reaches delete in."
    );
}

fn repo_with_thread_worktree() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let worktree = tmp.path().join("wt");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "root"]);
    git(&repo, &["branch", "user-feature"]);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "thread-branch",
            worktree.to_str().unwrap(),
        ],
    );
    (tmp, repo, worktree)
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn the_delete_never_takes_a_branch_the_agent_checked_out() {
    use crate::engine::worktree_cleanup::remove_worktree_and_optionally_delete_branch;

    let (_tmp, repo, worktree) = repo_with_thread_worktree();
    git(&worktree, &["checkout", "-q", "user-feature"]);
    git(
        &worktree,
        &["commit", "-q", "--allow-empty", "-m", "user work"],
    );

    let on_recorded = detach_unless_on_recorded_branch(&worktree, Some("thread-branch"))
        .await
        .expect("a clean tree detaches");
    assert!(!on_recorded, "the tree sits on someone else's branch");

    let outcome =
        remove_worktree_and_optionally_delete_branch(&worktree, Some(0), BranchDisposal::Always)
            .await
            .expect("the repo root resolves");
    assert!(!worktree.exists(), "the tree still goes");
    assert!(!outcome.branch_deleted, "a detached tree names no branch");
    git(&repo, &["rev-parse", "--verify", "refs/heads/user-feature"]);
}

#[tokio::test]
async fn a_tree_on_its_recorded_branch_stays_attached() {
    let (_tmp, _repo, worktree) = repo_with_thread_worktree();

    let on_recorded = detach_unless_on_recorded_branch(&worktree, Some("thread-branch"))
        .await
        .expect("nothing to detach");
    assert!(on_recorded);
    assert_eq!(
        crate::engine::git_ops::worktree_current_branch(&worktree)
            .await
            .as_deref(),
        Some("thread-branch")
    );
}

#[tokio::test]
async fn a_surviving_parent_stops_counting_children_it_no_longer_has() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let (parent, _) = seed_thread(&bus, None).await;
    let (child, _) = seed_thread(&bus, Some(parent)).await;

    let before: i32 = sqlx::query_scalar(
        "SELECT total_children_count FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(parent)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(before, 1, "the parent starts out counting it");

    delete_family(&pool, &[child]).await;
    sqlx::query(
        "UPDATE thread_summaries p SET total_children_count = ( \
             SELECT COUNT(*) FROM thread_summaries c WHERE c.parent_thread_id = p.thread_id \
         ) WHERE p.thread_id = $1",
    )
    .bind(parent)
    .execute(&pool)
    .await
    .unwrap();

    let after: i32 = sqlx::query_scalar(
        "SELECT total_children_count FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(parent)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(after, 0, "or the chevron expands to nothing, for good");

    teardown_test_db(&db_name).await;
}

#[test]
fn the_audit_frame_is_the_last_thing_the_handler_does() {
    const SRC: &str = include_str!("delete.rs");
    let emit = SRC
        .find("SystemEvent::ThreadsDeleted {")
        .expect("the emit must still be here");
    for earlier in [
        "drop_live_subscriptions(&state, &ids)",
        "reclaim_worktrees(&state, &coding_agents)",
        "remove_owned_widgets(&state, &ids, &actor)",
        "repair_ancestor_counts(&state, parent)",
    ] {
        let at = SRC
            .find(earlier)
            .unwrap_or_else(|| panic!("{earlier} must still be called"));
        assert!(
            at < emit,
            "{earlier} must run before the ThreadsDeleted emit: the frame is \
             what makes every client re-read"
        );
    }
}

#[test]
fn dropping_a_deleted_threads_waits_records_nothing() {
    const SRC: &str =
        include_str!("../../../../lucidos-event-wait/src/engine/event_wait/dispatcher.rs");
    let start = SRC
        .find("pub async fn drop_waits_for_thread(")
        .expect("the drop-only path must still exist");
    let body = &SRC[start..];
    let end = body.find("\n    }\n").expect("the function must close");
    let body = &body[..end];
    assert!(
        !body.contains("emit"),
        "drop_waits_for_thread must not emit. An EventWaitCanceled on a deleted \
         thread resurrects it through the projection's upsert:\n{body}"
    );
    assert!(
        body.contains("live_waits.take("),
        "it must still take the entries out of the live set"
    );
}

#[tokio::test]
async fn the_delete_purges_the_family_from_every_summary_tree() {
    use crate::engine::summary_tree::store::StoredNode;
    use crate::engine::summary_tree::{NodeAddr, SummaryScope};

    async fn insert_node(pool: &PgPool, scope: SummaryScope, addr: NodeAddr, node: &StoredNode) {
        sqlx::query(
            "INSERT INTO summary_tree_nodes \
               (scope, start, span, text, model, source_event_id, source_thread_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) \
             ON CONFLICT (scope, span, start) DO NOTHING",
        )
        .bind(scope.as_db())
        .bind(addr.start as i64)
        .bind(addr.span as i64)
        .bind(&node.text)
        .bind(&node.model)
        .bind(node.source_event_id)
        .bind(node.source_thread_id)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn load_addrs(pool: &PgPool, scope: SummaryScope) -> Vec<NodeAddr> {
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT start, span FROM summary_tree_nodes WHERE scope = $1 ORDER BY start, span",
        )
        .bind(scope.as_db())
        .fetch_all(pool)
        .await
        .unwrap();
        rows.into_iter()
            .map(|(start, span)| NodeAddr {
                start: start as u64,
                span: span as u64,
            })
            .collect()
    }

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (kept, kept_event) = seed_thread(&bus, None).await;
    let (doomed, doomed_event) = seed_thread(&bus, None).await;

    let leaf = |text: &str, event: Uuid, thread: Option<Uuid>| StoredNode {
        text: text.to_string(),
        model: None,
        source_event_id: Some(event),
        source_thread_id: thread,
    };
    let merge = |text: &str| StoredNode {
        text: text.to_string(),
        model: Some("echo-model".to_string()),
        source_event_id: None,
        source_thread_id: None,
    };
    for (scope, event) in [(kept, kept_event), (doomed, doomed_event)] {
        let node = leaf(&format!("user: {BODY_MARKER}"), event, None);
        insert_node(&pool, SummaryScope::Thread(scope), NodeAddr::leaf(0), &node).await;
    }
    let workspace = SummaryScope::Workspace;
    let kept_leaf = leaf("turn: kept", kept_event, Some(kept));
    insert_node(&pool, workspace, NodeAddr::leaf(0), &kept_leaf).await;
    let doomed_leaf = leaf(&format!("turn: {BODY_MARKER}"), doomed_event, Some(doomed));
    insert_node(&pool, workspace, NodeAddr::leaf(1), &doomed_leaf).await;
    let both = NodeAddr { start: 0, span: 2 };
    insert_node(&pool, workspace, both, &merge(BODY_MARKER)).await;

    delete_family(&pool, &[doomed]).await;

    assert!(load_addrs(&pool, SummaryScope::Thread(doomed))
        .await
        .is_empty());
    assert_eq!(load_addrs(&pool, SummaryScope::Thread(kept)).await.len(), 1);
    let left: Vec<NodeAddr> = load_addrs(&pool, workspace).await;
    assert_eq!(left, vec![NodeAddr::leaf(0)]);

    teardown_test_db(&db_name).await;
}

fn function_body<'a>(src: &'a str, signature: &str) -> &'a str {
    let start = src
        .find(signature)
        .unwrap_or_else(|| panic!("{signature} must still exist"));
    let rest = &src[start..];
    let end = rest.find("\n}\n").expect("the function must close");
    &rest[..end]
}

fn position(body: &str, needle: &str) -> usize {
    body.find(needle)
        .unwrap_or_else(|| panic!("{needle} must still be called"))
}

#[test]
fn the_delete_handler_orders_its_locks_checks_reads_and_best_effort_steps() {
    const SRC: &str = include_str!("delete.rs");
    let handler = function_body(SRC, "async fn delete_thread_family(");
    let delete = position(handler, "delete_family_rows(&mut tx, &ids)");

    assert!(
        position(handler, "pg_advisory_xact_lock")
            < position(handler, "load_family(&mut tx, thread_uuid)"),
        "the notice lock comes before the family row locks"
    );

    let classify = position(handler, "classify_family(");
    let live = position(handler, "blocking_members(&state, &family, thread_uuid");
    assert!(
        classify < live && live < delete,
        "the live-session check runs after the row classifier and before the delete"
    );

    for read in [
        "parent_outside_family(&mut tx, thread_uuid)",
        "recorded_branches(&mut tx, &coding_agent_members(&family))",
    ] {
        assert!(
            position(handler, read) < delete,
            "{read} reads rows the delete removes, so it runs first"
        );
    }

    let commit = handler.rfind("tx.commit()").expect("the handler commits");
    let after_commit = handler[commit..]
        .split_once(";\n")
        .expect("the commit is a statement")
        .1;
    assert!(
        !after_commit.contains("?;") && !after_commit.contains("map_err"),
        "after the commit nothing may propagate an error: a 500 says the delete did not happen"
    );
    let drop_waits = position(after_commit, "drop_live_subscriptions(&state, &ids)");
    for later in ["reclaim_worktrees(", "remove_owned_widgets("] {
        assert!(
            drop_waits < position(after_commit, later),
            "live event waits are dropped before {later}"
        );
    }
}

#[test]
fn the_preflight_reads_the_family_once_under_one_lock() {
    const SRC: &str = include_str!("delete.rs");
    let preflight = function_body(SRC, "async fn delete_preflight(");
    assert_eq!(preflight.matches("load_family(").count(), 1);
    assert_eq!(preflight.matches(".begin()").count(), 1);
}

#[test]
fn the_event_delete_removes_the_same_rows_it_snapshots() {
    const SRC: &str = include_str!("delete.rs");
    let predicate = super::FAMILY_EVENT_PREDICATE;
    assert!(predicate.contains("thread_id = ANY($1)"));
    assert!(predicate.contains("aggregate = 'thread' AND aggregate_id = ANY($2)"));
    let delete = function_body(SRC, "async fn delete_family_rows(");
    let snapshot = position(
        delete,
        "SELECT id, event_type, thread_id, aggregate_id FROM events WHERE {FAMILY_EVENT_PREDICATE}",
    );
    let collect = position(delete, "let event_ids: Vec<_> = history.into_iter()");
    let remove = position(
        delete,
        concat!(
            "DELETE FROM events WHERE id = ANY($1)\")",
            "\n        .bind(&event_ids)"
        ),
    );
    let rebuild = position(delete, "turn_state::rebuild_locked(tx, id)");
    assert!(snapshot < collect && collect < remove && remove < rebuild);
    assert!(function_body(SRC, "async fn family_event_ids(")
        .contains("SELECT id FROM events WHERE {FAMILY_EVENT_PREDICATE}"));
}

#[test]
fn the_reclaim_detaches_before_it_removes_and_the_repair_runs_both_rebuilds() {
    const SRC: &str = include_str!("delete.rs");
    let reclaim = function_body(SRC, "async fn reclaim_worktrees(");
    assert!(
        position(reclaim, "detach_unless_on_recorded_branch(&worktree")
            < position(reclaim, "remove_worktree_and_optionally_delete_branch("),
        "the tree is detached before the removal can take whatever branch it holds"
    );
    let repair = function_body(SRC, "async fn repair_ancestor_counts(");
    assert!(repair.contains("rebuild_children_counts("));
    assert!(repair.contains("rebuild_blocking_descendant_count("));
    assert!(repair.contains("request_archive_recount(surviving_parent)"));
}

#[tokio::test]
async fn a_tree_whose_branch_cannot_be_matched_is_detached() {
    let (_tmp, _repo, worktree) = repo_with_thread_worktree();

    let on_recorded = detach_unless_on_recorded_branch(&worktree, None)
        .await
        .expect("a clean tree detaches");
    assert!(!on_recorded);
    assert_eq!(
        crate::engine::git_ops::worktree_current_branch(&worktree).await,
        None
    );
}

#[tokio::test]
async fn deletion_reconciles_split_turn_keys_and_allows_recreating_the_trigger_thread() {
    use crate::engine::event_bus::HistoricalReplay;

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (deleted, _) = seed_thread(&bus, None).await;
    let (survivor, _) = seed_thread(&bus, None).await;
    let replay = |thread_id: Uuid, aggregate_id: Uuid, event_type: &'static str| {
        let bus = &bus;
        async move {
            let id = Uuid::new_v4();
            bus.replay_historical_event(HistoricalReplay {
                event_id: id,
                aggregate: "thread",
                aggregate_id: Some(&aggregate_id.to_string()),
                event_type,
                payload: &serde_json::json!({}),
                thread_id: Some(thread_id),
                created: None,
                broadcast: false,
            })
            .await
            .unwrap()
            .unwrap();
            id
        }
    };
    let surviving_fire = replay(survivor, survivor, "TriggerStarted").await;
    let deleted_fire = replay(deleted, survivor, "TriggerStarted").await;
    replay(survivor, deleted, "ToolCalled").await;

    async fn fire(pool: &PgPool, thread: Uuid) -> Option<Uuid> {
        sqlx::query_scalar("SELECT fire_id FROM thread_turn_states WHERE thread_id = $1")
            .bind(thread)
            .fetch_optional(pool)
            .await
            .unwrap()
            .flatten()
    }
    assert_eq!(fire(&pool, survivor).await, Some(deleted_fire));
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM open_tool_calls WHERE thread_id = $1",
            survivor
        )
        .await,
        1
    );

    delete_family(&pool, &[deleted]).await;
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM thread_turn_states WHERE thread_id = $1",
            deleted
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM open_tool_calls WHERE thread_id = $1",
            survivor
        )
        .await,
        0
    );
    assert_eq!(fire(&pool, survivor).await, Some(surviving_fire));

    let recreated = replay(deleted, deleted, "TriggerStarted").await;
    assert_eq!(fire(&pool, deleted).await, Some(recreated));
    teardown_test_db(&db_name).await;
}
