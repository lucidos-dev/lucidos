use super::*;
use crate::core::store::{consume_compose_slot, restore_compose_slot};
use crate::test_support::{setup_test_db, teardown_test_db};

async fn draft(pool: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO thread_summaries (thread_id, state, compose_text) VALUES ($1, 'composing', 'copied text')")
        .bind(id).execute(pool).await.unwrap();
    id
}

async fn copy_token(pool: &PgPool, id: Uuid) -> (i64, i64) {
    sqlx::query_as(
        "SELECT draft_revision, compose_epoch FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn discard(bus: &EventBus, id: Uuid, (revision, epoch): (i64, i64)) -> Option<EmitResult> {
    bus.discard_saved_draft(id, revision, epoch, EventMeta::NONE)
        .await
        .unwrap()
}

async fn discarded_events(pool: &PgPool, id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'ThreadDiscarded'",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn edit_send_and_compose_restore_after_copy_preserve_the_draft() {
    let (pool, db) = setup_test_db().await;
    let (bus, _) = EventBus::new(pool.clone());
    for writer in ["edit", "send", "restore"] {
        let id = draft(&pool).await;
        let snapshot = copy_token(&pool, id).await;
        match writer {
            "edit" => {
                sqlx::query(
                    "UPDATE thread_summaries SET compose_text = 'new text' WHERE thread_id = $1",
                )
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
            }
            "send" => {
                assert!(consume_compose_slot(&pool, id, "copied text", &[])
                    .await
                    .unwrap()
                    .is_some());
            }
            _ => {
                let mut tx = pool.begin().await.unwrap();
                restore_compose_slot(&mut tx, id, "restored text", &[])
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
            }
        }
        assert!(discard(&bus, id, snapshot).await.is_none(), "{writer}");
        assert_eq!(discarded_events(&pool, id).await, 0, "{writer}");
        let state: String =
            sqlx::query_scalar("SELECT state FROM thread_summaries WHERE thread_id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, "composing", "{writer}");
    }
    let id = draft(&pool).await;
    let token = copy_token(&pool, id).await;
    assert!(discard(&bus, id, (token.0, token.1 + 1)).await.is_none());
    assert!(discard(&bus, id, token).await.is_some());
    assert_eq!(discarded_events(&pool, id).await, 1);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn edit_racing_discard_can_never_succeed_alongside_it() {
    let (pool, db) = setup_test_db().await;
    let (bus, _) = EventBus::new(pool.clone());
    let id = draft(&pool).await;
    let token = copy_token(&pool, id).await;
    let mut edit = pool.begin().await.unwrap();
    let edited = sqlx::query("UPDATE thread_summaries SET compose_text = 'concurrent edit' WHERE thread_id = $1 AND state = 'composing' AND compose_epoch = $2")
        .bind(id).bind(token.1).execute(&mut *edit).await.unwrap();
    assert_eq!(edited.rows_affected(), 1);
    let discard = discard(&bus, id, token);
    tokio::pin!(discard);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut discard)
            .await
            .is_err(),
        "the discard must wait for the in-flight compose write"
    );
    edit.commit().await.unwrap();
    assert!(discard.await.is_none());
    let (state, text): (String, String) =
        sqlx::query_as("SELECT state, compose_text FROM thread_summaries WHERE thread_id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (state.as_str(), text.as_str()),
        ("composing", "concurrent edit")
    );
    assert_eq!(discarded_events(&pool, id).await, 0);
    pool.close().await;
    teardown_test_db(&db).await;
}
