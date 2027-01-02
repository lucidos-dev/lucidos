mod common;

use serde_json::{json, Value};
use uuid::Uuid;

#[tokio::test]
async fn open_cards_backfill_keeps_only_current_cards_in_post_order() {
    let (pool, db) = common::setup_test_db().await;
    let mut tx = pool.begin().await.unwrap();
    let thread = Uuid::new_v4();
    sqlx::query("INSERT INTO thread_summaries (thread_id) VALUES ($1)")
        .bind(thread)
        .execute(&mut *tx)
        .await
        .unwrap();
    for (event_type, payload) in [
        ("UserQuestionAsked", json!({"tool_use_id": "overtaken"})),
        (
            "UserQuestionAsked",
            json!({"tool_use_id": "engine", "permission_request": {}}),
        ),
        (
            "UserQuestionAsked",
            json!({"tool_use_id": "hook", "hook_input": {}}),
        ),
        ("CodingAgentIdled", json!({})),
        (
            "UserQuestionAsked",
            json!({"tool_use_id": "answered", "permission_request": {}}),
        ),
        ("UserQuestionAnswered", json!({"tool_use_id": "answered"})),
        ("UserQuestionAsked", json!({"tool_use_id": "own-result"})),
        (
            "CodingAgentToolResult",
            json!({"tool_use_id": "own-result"}),
        ),
        ("UserQuestionAsked", json!({"tool_use_id": "agent"})),
        ("CodingAgentToolResult", json!({"tool_use_id": "unrelated"})),
        (
            "UserQuestionAsked",
            json!({"tool_use_id": "prepared", "permission_request": {"prepared": {}}}),
        ),
        (
            "CommandPermissionResolved",
            json!({"request_id": "already-resolved"}),
        ),
        (
            "CommandPermissionRequested",
            json!({"request_id": "already-resolved"}),
        ),
        (
            "CodingAgentPermissionRequest",
            json!({"request_id": "resolved"}),
        ),
        (
            "CodingAgentPermissionResolved",
            json!({"request_id": "resolved"}),
        ),
        (
            "McpPermissionRequested",
            json!({"request_id": "mcp", "tool_name": "read", "input": "not projected"}),
        ),
        ("UserQuestionQueued", json!({"tool_use_id": "queued"})),
    ] {
        sqlx::query(
            "INSERT INTO events (id, aggregate, aggregate_id, thread_id, event_type, payload)
             VALUES (gen_random_uuid(), 'thread', $1::uuid::text, $1, $2, $3)",
        )
        .bind(thread)
        .bind(event_type)
        .bind(payload)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    sqlx::raw_sql("ALTER TABLE thread_summaries DROP COLUMN open_cards; DROP FUNCTION open_card_summary(text, bigint, jsonb);")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261213105748_add_open_cards_to_thread_summaries.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    let cards: Value =
        sqlx::query_scalar("SELECT open_cards FROM thread_summaries WHERE thread_id = $1")
            .bind(thread)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let cards = cards.as_array().unwrap();
    assert_eq!(
        cards
            .iter()
            .map(|card| (card["id"].as_str().unwrap(), card["kind"].as_str().unwrap()))
            .collect::<Vec<_>>(),
        [
            ("engine", "engine_request"),
            ("hook", "hook_input"),
            ("agent", "agent_question"),
            ("prepared", "prepared_request"),
            ("mcp", "permission_prompt"),
        ]
    );
    assert_eq!(
        cards[4]["payload"],
        json!({"request_id": "mcp", "tool_name": "read"})
    );
    tx.rollback().await.unwrap();
    common::teardown_test_db(&db).await;
}
