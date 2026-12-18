use crate::support::{base_url, db_url, poll_thread_summary_by_marker, unique_marker, user_client};
use lucidos_engine::llm::mock::{
    MOCK_PROSE_HANDOFF_PLAIN_SENTINEL, MOCK_PROSE_HANDOFF_REPLY, MOCK_PROSE_HANDOFF_SENTINEL,
    MOCK_PROSE_NUDGE_REASON,
};
use serde_json::{json, Value};

#[tokio::test]
async fn prose_handoff_beside_a_read_decision_parks_on_one_card() {
    assert_handoff_parks_on_one_card(MOCK_PROSE_HANDOFF_SENTINEL).await;
}

#[tokio::test]
async fn prose_handoff_in_a_plain_reply_parks_on_one_card() {
    assert_handoff_parks_on_one_card(MOCK_PROSE_HANDOFF_PLAIN_SENTINEL).await;
}

async fn assert_handoff_parks_on_one_card(sentinel: &str) {
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let client = user_client().await;
    let marker = unique_marker("api-prose-handoff");
    let message = format!(
        "{marker} One step at a time, first keys into my clipboard. {sentinel}\n\
         MOCK_TOOL_CALL: terminal_suggestions {}",
        json!({"action": "suggest", "command": "true"}),
    );
    let resp = client
        .post(format!("{}/api/v1/chat/stream", base_url()))
        .json(&json!({"message": message, "mode": "human"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let thread_id = poll_thread_summary_by_marker(&pool, &marker, 25)
        .await
        .thread_id;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    let (outcome, payload): (String, Value) = loop {
        if let Some(row) = sqlx::query_as(
            "SELECT event_type, payload FROM events WHERE thread_id = $1 \
               AND event_type IN ('UserQuestionAsked', 'ResponseGenerated', 'ResponseFailed', 'ResponseAborted') \
               ORDER BY sequence LIMIT 1",
        )
        .bind(thread_id)
        .fetch_optional(&pool)
        .await
        .unwrap()
        {
            break row;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no card or turn end"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    assert_eq!(
        outcome, "UserQuestionAsked",
        "no card after the handoff: {payload}"
    );
    assert_eq!(payload["question"], "Is the key saved?");

    let events: Vec<String> = sqlx::query_scalar(
        "SELECT CASE WHEN event_type = 'ContextCaptured'
                THEN COALESCE(payload->>'purpose', payload->>'producer') ELSE event_type END
           FROM events WHERE thread_id = $1 AND (
             event_type = 'UserQuestionAsked' OR (event_type = 'ContextCaptured' AND
               (payload->>'purpose' = 'prose_handoff' OR payload->>'producer' = 'main_llm'))
           ) ORDER BY sequence",
    )
    .bind(thread_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    let judgment = events
        .iter()
        .position(|event| event == "prose_handoff")
        .unwrap();
    assert_eq!(
        events[judgment..],
        ["prose_handoff", "main_llm", "UserQuestionAsked"]
    );
    let draft: Vec<String> = sqlx::query_scalar(
        "SELECT payload->>'text' FROM events WHERE thread_id = $1 AND event_type = 'TextStreamed' \
           ORDER BY sequence",
    )
    .bind(thread_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(draft
        .concat()
        .split_whitespace()
        .eq(MOCK_PROSE_HANDOFF_REPLY.split_whitespace()));

    let resp = client
        .post(format!(
            "{}/api/v1/threads/{thread_id}/answer-question",
            base_url()
        ))
        .json(&json!({
            "tool_use_id": payload["tool_use_id"],
            "answer": {"kind": "Canceled"},
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn a_declined_prose_nudge_ends_on_the_draft_and_shows_nothing_more() {
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("connect to the e2e workspace database");
    let client = user_client().await;

    let marker = unique_marker("api-prose-nudge");
    let question = "Who wouldn't want fewer flaky tests?";

    let resp = client
        .post(format!("{}/api/v1/chat/stream", base_url()))
        .json(&json!({
            "message": format!("{marker} MOCK_ASK_IN_PROSE: {question}"),
            "mode": "human",
        }))
        .send()
        .await
        .expect("chat request failed");
    assert_eq!(resp.status(), 200, "chat/stream should accept the message");

    let thread_id = poll_thread_summary_by_marker(&pool, &marker, 25)
        .await
        .thread_id;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let terminal: (String, serde_json::Value) = loop {
        let row: Option<(String, serde_json::Value)> = sqlx::query_as(
            "SELECT event_type, payload FROM events \
              WHERE aggregate = 'thread' AND aggregate_id = $1 \
                AND event_type IN ('ResponseGenerated', 'ResponseFailed', 'ResponseAborted') \
              ORDER BY sequence LIMIT 1",
        )
        .bind(thread_id.to_string())
        .fetch_optional(&pool)
        .await
        .expect("DB query failed");
        if let Some(row) = row {
            break row;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the nudged turn never terminated"
        );
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    };
    assert_eq!(terminal.0, "ResponseGenerated", "{terminal:?}");
    assert_eq!(
        terminal.1["text"].as_str(),
        Some(question),
        "the turn must end on the draft the user already saw"
    );

    let rounds: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events \
          WHERE aggregate = 'thread' AND aggregate_id = $1 \
            AND event_type = 'ContextCaptured' AND payload->>'producer' = 'main_llm'",
    )
    .bind(thread_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("DB query failed");
    assert_eq!(
        rounds, 2,
        "the nudge must have sent the turn back once, or this test proves nothing"
    );

    let streamed: Vec<String> = sqlx::query_scalar(
        "SELECT payload->>'text' FROM events \
          WHERE aggregate = 'thread' AND aggregate_id = $1 \
            AND event_type = 'TextStreamed' \
          ORDER BY sequence",
    )
    .bind(thread_id.to_string())
    .fetch_all(&pool)
    .await
    .expect("DB query failed");
    let streamed = streamed.concat();
    assert_eq!(
        streamed, question,
        "the user sees the question once, and never the model's reason \
         ({MOCK_PROSE_NUDGE_REASON:?})"
    );

    let thinking_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events \
          WHERE aggregate = 'thread' AND aggregate_id = $1 \
            AND event_type = 'ThoughtStreamed'",
    )
    .bind(thread_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("DB query failed");
    assert_eq!(
        thinking_rows, 1,
        "the held-back round must not open a Thinking row under the draft"
    );
}
