use super::*;
use crate::core::raw_credential_grants::RawCredentialGrantStore;
use crate::engine::thread_events::{AnswerKind, MessageOrigin};
use crate::engine::LucidosEngine;
use crate::test_support::{seed_device, setup_test_db};
use std::sync::Arc;
use uuid::Uuid;

fn phone() -> MessageOrigin {
    MessageOrigin::Device {
        device_id: "phone".into(),
    }
}

async fn card_option(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    label: &str,
) -> Option<(String, String)> {
    let row: Option<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT q.payload->>'tool_use_id', q.payload->'options' FROM events q \
         WHERE q.thread_id = $1 AND q.event_type = 'UserQuestionAsked' \
           AND NOT EXISTS (SELECT 1 FROM events a \
                           WHERE a.thread_id = $1 AND a.event_type = 'UserQuestionAnswered' \
                             AND a.payload->>'tool_use_id' = q.payload->>'tool_use_id') \
         ORDER BY q.sequence DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .unwrap();
    let (card_id, options) = row?;
    let option_id = options.as_array()?.iter().find(|o| o["label"] == label)?["id"]
        .as_str()?
        .to_string();
    Some((card_id, option_id))
}

async fn tap_when_asked(engine: &Arc<LucidosEngine>, thread_id: Uuid, label: &str) {
    for _ in 0..200 {
        if let Some((card_id, option_id)) = card_option(engine.pool(), thread_id, label).await {
            let answered = crate::engine::agent_question::answer_pending_question(
                engine,
                thread_id,
                card_id,
                AnswerKind::Selected { option_id },
                Some(phone()),
            )
            .await;
            assert!(
                matches!(
                    answered,
                    crate::engine::agent_question::AnswerResult::Resumed
                ),
                "{answered:?}"
            );
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("no card was raised on {thread_id}");
}

#[test]
fn app_retries_share_one_card_and_the_owner_can_grant_it() {
    crate::test_support::run_on_engine_runtime(
        "engine::raw_credential_ask::tests::app_retries_share_one_card_and_the_owner_can_grant_it",
        app_card_case,
    );
}

async fn app_card_case() {
    let (pool, db) = setup_test_db().await;
    let (engine, _workspace) = crate::engine_test_support::boot_mock_engine(&db).await;
    seed_device(&pool, "phone", None, Some("Test iPhone")).await;
    let bus = &engine.event_bus;
    let (first, retry) = tokio::join!(
        request_app_access(bus, "spotify", "music-player", "Music Player"),
        request_app_access(bus, "spotify", "music-player", "Music Player"),
    );
    first.unwrap();
    retry.unwrap();
    let home = crate::engine::home_thread::ensure_home_thread(bus, &pool)
        .await
        .unwrap();
    let cards: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE event_type = 'UserQuestionAsked' AND thread_id = $1",
    )
    .bind(home)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(cards, 1, "concurrent retries share a card");
    tap_when_asked(&engine, home, "Always for this app").await;
    assert!(
        RawCredentialGrantStore::app_allowed(&pool, "spotify", "music-player")
            .await
            .unwrap()
    );
    assert!(
        !RawCredentialGrantStore::app_allowed(&pool, "spotify", "another-app")
            .await
            .unwrap()
    );
    let actor: serde_json::Value =
        sqlx::query_scalar("SELECT actor FROM raw_credential_grants WHERE app_id = 'music-player'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(actor.to_string().contains("phone"));
}
