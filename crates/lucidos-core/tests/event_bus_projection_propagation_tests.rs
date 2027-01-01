mod common;
pub use lucidos_core::{core, engine, ports};

use uuid::Uuid;

use lucidos_core::engine::event_bus::{
    hold_parent_recount_lock, reconcile_awaited_from, reconcile_parent_active_children_count,
    EventBus,
};
use lucidos_core::engine::thread_events::{ChildCompletionStatus, EventMeta, ThreadEvent};

use common::{setup_test_db, teardown_test_db, wait_until_blocked_on_locks};
async fn insert_thread(
    pool: &sqlx::PgPool,
    parent: Option<Uuid>,
    status: &str,
    live_waits: i32,
) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO thread_summaries \
         (thread_id, parent_thread_id, status, live_event_wait_count) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(id)
    .bind(parent)
    .bind(status)
    .bind(live_waits)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn counts(pool: &sqlx::PgPool, parent: Uuid) -> (i32, i32) {
    sqlx::query_as(
        "SELECT active_children_count, awaited_children_count \
         FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(parent)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn overlap(
    pool: &sqlx::PgPool,
    first: &str,
    first_child: Uuid,
    second: &str,
    second_child: Uuid,
    reconcile_active: bool,
) {
    let mut a = pool.begin().await.unwrap();
    sqlx::query(first)
        .bind(first_child)
        .execute(&mut *a)
        .await
        .unwrap();
    if reconcile_active {
        reconcile_parent_active_children_count(&mut a, first_child)
            .await
            .unwrap();
    } else {
        reconcile_awaited_from(&mut a, first_child).await.unwrap();
    }

    let pool_b = pool.clone();
    let second = second.to_string();
    let b = tokio::spawn(async move {
        let mut b = pool_b.begin().await.unwrap();
        sqlx::query(&second)
            .bind(second_child)
            .execute(&mut *b)
            .await
            .unwrap();
        if reconcile_active {
            reconcile_parent_active_children_count(&mut b, second_child)
                .await
                .unwrap();
        } else {
            reconcile_awaited_from(&mut b, second_child).await.unwrap();
        }
        b.commit().await.unwrap();
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !b.is_finished(),
        "the second recount must wait for the first to commit, or this test proves nothing"
    );
    a.commit().await.unwrap();
    b.await.unwrap();
}

#[tokio::test]
async fn overlapping_wait_changes_leave_the_true_awaited_count() {
    let (pool, db_name) = setup_test_db().await;
    let parent = insert_thread(&pool, None, "idle", 0).await;
    let arming = insert_thread(&pool, Some(parent), "idle", 0).await;
    let ending = insert_thread(&pool, Some(parent), "idle", 1).await;
    sqlx::query("UPDATE thread_summaries SET awaited_by_parent = TRUE WHERE thread_id = $1")
        .bind(ending)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE thread_summaries SET awaited_children_count = 1 WHERE thread_id = $1")
        .bind(parent)
        .execute(&pool)
        .await
        .unwrap();

    overlap(
        &pool,
        "UPDATE thread_summaries SET live_event_wait_count = 1 WHERE thread_id = $1",
        arming,
        "UPDATE thread_summaries SET live_event_wait_count = 0 WHERE thread_id = $1",
        ending,
        false,
    )
    .await;

    assert_eq!(counts(&pool, parent).await.1, 1);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_climb_racing_a_sibling_terminal_leaves_the_true_awaited_count() {
    let (pool, db_name) = setup_test_db().await;
    let top = insert_thread(&pool, None, "idle", 0).await;
    let child = insert_thread(&pool, Some(top), "idle", 0).await;
    let grandchild = insert_thread(&pool, Some(child), "running", 0).await;
    let sibling = insert_thread(&pool, Some(top), "running", 0).await;
    sqlx::query("UPDATE thread_summaries SET awaited_by_parent = TRUE WHERE thread_id = ANY($1)")
        .bind([child, grandchild, sibling])
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE thread_summaries SET awaited_children_count = \
           CASE WHEN thread_id = $1 THEN 2 ELSE 1 END \
         WHERE thread_id = ANY(ARRAY[$1, $2])",
    )
    .bind(top)
    .bind(child)
    .execute(&pool)
    .await
    .unwrap();

    let idle = "UPDATE thread_summaries SET status = 'idle' WHERE thread_id = $1";
    overlap(&pool, idle, grandchild, idle, sibling, false).await;

    assert_eq!(counts(&pool, child).await.1, 0);
    assert_eq!(counts(&pool, top).await.1, 0);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_stopped_childs_card_racing_an_uncles_terminal_does_not_deadlock() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let grandparent = insert_thread(&pool, None, "idle", 0).await;
    let parent = insert_thread(&pool, Some(grandparent), "running", 0).await;
    let stopped = insert_thread(&pool, Some(parent), "idle", 0).await;
    let uncle = insert_thread(&pool, Some(grandparent), "running", 0).await;
    sqlx::query(
        "UPDATE thread_summaries SET parent_callback_pending = TRUE, is_stopped_child = TRUE \
         WHERE thread_id = $1",
    )
    .bind(stopped)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE thread_summaries SET awaited_by_parent = TRUE WHERE thread_id = $1")
        .bind(uncle)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE thread_summaries SET attention_descendant_count = 1, \
           active_children_count = CASE WHEN thread_id = $1 THEN 1 ELSE 0 END, \
           awaited_children_count = CASE WHEN thread_id = $1 THEN 1 ELSE 0 END \
         WHERE thread_id = ANY(ARRAY[$1, $2])",
    )
    .bind(grandparent)
    .bind(parent)
    .execute(&pool)
    .await
    .unwrap();

    let mut uncle_tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE thread_summaries SET status = 'idle' WHERE thread_id = $1")
        .bind(uncle)
        .execute(&mut *uncle_tx)
        .await
        .unwrap();
    hold_parent_recount_lock(&mut uncle_tx, uncle)
        .await
        .unwrap();

    let card = tokio::spawn({
        let pool = pool.clone();
        async move {
            let mut tx = pool.begin().await.unwrap();
            bus.update_thread_projection(
                &mut tx,
                parent,
                &ThreadEvent::ChildThreadCompleted {
                    never_started: false,
                    child_terminal_event_id: None,
                    child_thread_id: stopped,
                    child_thread_title: None,
                    status: ChildCompletionStatus::Interrupted,
                    summary: "stopped".into(),
                    pending_change_ids: vec![],
                    sub_thread_pending_changes: vec![],
                    integrated_branch: None,
                },
                &EventMeta::NONE,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
    });
    wait_until_blocked_on_locks(&pool, 1).await;

    reconcile_parent_active_children_count(&mut uncle_tx, uncle)
        .await
        .unwrap();
    reconcile_awaited_from(&mut uncle_tx, uncle).await.unwrap();
    uncle_tx.commit().await.unwrap();
    card.await.unwrap();

    assert_eq!(counts(&pool, grandparent).await, (1, 1));
    let attention: i32 = sqlx::query_scalar(
        "SELECT attention_descendant_count FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(grandparent)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attention, 0);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn overlapping_terminals_leave_the_true_active_count() {
    let (pool, db_name) = setup_test_db().await;
    let parent = insert_thread(&pool, None, "idle", 0).await;
    let first = insert_thread(&pool, Some(parent), "running", 0).await;
    let second = insert_thread(&pool, Some(parent), "running", 0).await;
    sqlx::query("UPDATE thread_summaries SET active_children_count = 2 WHERE thread_id = $1")
        .bind(parent)
        .execute(&pool)
        .await
        .unwrap();

    let idle = "UPDATE thread_summaries SET status = 'idle' WHERE thread_id = $1";
    overlap(&pool, idle, first, idle, second, true).await;

    assert_eq!(counts(&pool, parent).await.0, 0);

    pool.close().await;
    teardown_test_db(&db_name).await;
}
