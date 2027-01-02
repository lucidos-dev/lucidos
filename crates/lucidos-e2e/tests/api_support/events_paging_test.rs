use crate::support::{base_url, db_url, http_client, seed_chat_thread_summary};
use serde_json::Value;
use uuid::Uuid;

async fn pool() -> sqlx::PgPool {
    sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to e2e DB")
}

async fn seed_thread(pool: &sqlx::PgPool, n: i32) -> Uuid {
    let thread_id = Uuid::new_v4();
    seed_chat_thread_summary(pool, thread_id, "idle").await;
    for i in 0..n {
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, created, aggregate_id, aggregate, thread_id) \
             VALUES ($1, 'MessageReceived', $2, NOW() + ($4 || ' seconds')::interval, $3::text, 'thread', $3)",
        )
        .bind(Uuid::new_v4())
        .bind(serde_json::json!({ "text": format!("message {i}"), "channel": "chat" }))
        .bind(thread_id)
        .bind(i.to_string())
        .execute(pool)
        .await
        .expect("seed MessageReceived");
    }
    thread_id
}

async fn snapshot(thread_id: Uuid, params: &[(&str, String)]) -> Value {
    let url = format!("{}/api/v1/threads/{}/events", base_url(), thread_id);
    let res = http_client()
        .get(&url)
        .query(params)
        .send()
        .await
        .expect("snapshot request");
    assert!(
        res.status().is_success(),
        "snapshot status {}",
        res.status()
    );
    res.json().await.expect("snapshot json")
}

#[tokio::test]
async fn snapshot_normalizes_only_model_call_providers_without_rewriting_history() {
    let pool = pool().await;
    let thread_id = seed_thread(&pool, 0).await;
    for event_type in ["ContextCaptured", "ModelCallFailed", "MessageReceived"] {
        let providers = [
            None,
            Some(Value::from("legacy-provider")),
            Some(Value::from("claude-gateway")),
            Some(Value::Null),
        ];
        for (index, provider) in providers.into_iter().enumerate() {
            let mut payload = serde_json::json!({"model": "test-model", "fixture": index});
            if let Some(provider) = provider {
                payload["provider"] = provider;
            }
            sqlx::query(
                "INSERT INTO events (id, event_type, payload, aggregate_id, aggregate, thread_id) \
                 VALUES ($1, $2, $3, $4::text, 'thread', $4)",
            )
            .bind(Uuid::new_v4())
            .bind(event_type)
            .bind(payload)
            .bind(thread_id)
            .execute(&pool)
            .await
            .expect("seed a historical event");
        }
    }

    let paged = [("limit", "50".into())];
    let delta = [("after", "0".into())];
    for (params, failed_count) in [(&[][..], 4), (paged.as_slice(), 0), (delta.as_slice(), 4)] {
        let body = snapshot(thread_id, params).await;
        let events = body["events"].as_array().expect("events array");
        assert_eq!(events.len(), 8 + failed_count);
        assert_eq!(
            events
                .iter()
                .filter(|row| row["event_type"] == "ModelCallFailed")
                .count(),
            failed_count
        );
        for row in events {
            let payload = &row["payload"];
            assert_eq!(payload["model"], "test-model");
            let unrelated = row["event_type"] == "MessageReceived";
            let provider = match payload["fixture"].as_u64().unwrap() {
                1 if unrelated => Some(Value::from("legacy-provider")),
                1 => Some(Value::from("unknown")),
                2 => Some(Value::from("claude-gateway")),
                3 if unrelated => Some(Value::Null),
                0 | 3 => None,
                other => panic!("unexpected fixture: {other}"),
            };
            assert_eq!(payload.get("provider"), provider.as_ref());
        }
    }

    let stored_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 AND payload->>'provider' = 'legacy-provider'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_count, 3);
}

#[tokio::test]
async fn a_short_thread_is_served_whole_with_nothing_older() {
    let pool = pool().await;
    let thread_id = seed_thread(&pool, 5).await;

    let body = snapshot(thread_id, &[("limit", "50".into())]).await;
    let events = body["events"].as_array().expect("events array");
    assert_eq!(events.len(), 5, "the whole thread fits in the page");
    assert!(
        body.get("hasMore").is_none() || body["hasMore"] == Value::Bool(false),
        "nothing older to fetch: {:?}",
        body.get("hasMore")
    );
}

#[tokio::test]
async fn a_short_thread_reads_the_same_paged_or_not() {
    let pool = pool().await;
    let thread_id = seed_thread(&pool, 5).await;

    let unpaged = snapshot(thread_id, &[]).await;
    let paged = snapshot(thread_id, &[("limit", "50".into())]).await;
    assert_eq!(
        unpaged["events"], paged["events"],
        "a thread that fits must read identically either way"
    );
}

#[tokio::test]
async fn a_long_thread_answers_with_its_newest_page() {
    let pool = pool().await;
    let thread_id = seed_thread(&pool, 12).await;

    let body = snapshot(thread_id, &[("limit", "4".into())]).await;
    let events = body["events"].as_array().expect("events array");
    assert_eq!(events.len(), 4, "one page");
    assert_eq!(body["hasMore"], Value::Bool(true), "eight older remain");
    assert_eq!(events[0]["payload"]["text"], "message 8");
    assert_eq!(events[3]["payload"]["text"], "message 11");
}

#[tokio::test]
async fn the_cursor_walks_back_over_every_event_once() {
    let pool = pool().await;
    let thread_id = seed_thread(&pool, 12).await;

    let mut seen: Vec<String> = Vec::new();
    let mut params: Vec<(&str, String)> = vec![("limit", "5".into())];
    loop {
        let body = snapshot(thread_id, &params).await;
        let events = body["events"].as_array().expect("events array").clone();
        let mut texts: Vec<String> = events
            .iter()
            .map(|e| {
                e["payload"]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        texts.append(&mut seen);
        seen = texts;
        if body["hasMore"] != Value::Bool(true) {
            break;
        }
        let oldest = &events[0];
        params = vec![
            ("limit", "5".into()),
            (
                "before_created",
                oldest["created"].as_str().expect("created").to_string(),
            ),
            (
                "before_seq",
                oldest["sequence"].as_i64().expect("sequence").to_string(),
            ),
        ];
    }

    let expected: Vec<String> = (0..12).map(|i| format!("message {i}")).collect();
    assert_eq!(seen, expected, "every event once, oldest to newest");
}

#[tokio::test]
async fn after_and_limit_together_are_refused() {
    let pool = pool().await;
    let thread_id = seed_thread(&pool, 3).await;

    let url = format!(
        "{}/api/v1/threads/{}/events?after=1&limit=2",
        base_url(),
        thread_id
    );
    let res = http_client().get(&url).send().await.expect("request");
    assert_eq!(res.status(), 400, "the two are mutually exclusive");
}

#[tokio::test]
async fn half_a_cursor_is_refused() {
    let pool = pool().await;
    let thread_id = seed_thread(&pool, 3).await;

    let url = format!(
        "{}/api/v1/threads/{}/events?limit=2&before_seq=5",
        base_url(),
        thread_id
    );
    let res = http_client().get(&url).send().await.expect("request");
    assert_eq!(
        res.status(),
        400,
        "before_created and before_seq travel together"
    );
}

#[tokio::test]
async fn a_page_carries_the_pair_stamped_behind_it() {
    let pool = pool().await;
    let thread_id = seed_thread(&pool, 12).await;
    sqlx::query(
        "UPDATE events SET payload = payload || '{\"model\":\"model-old\",\"reasoning_effort\":\"high\"}'::jsonb \
         WHERE thread_id = $1 AND payload->>'text' = 'message 0'",
    )
    .bind(thread_id)
    .execute(&pool)
    .await
    .expect("stamp the oldest message");

    let body = snapshot(thread_id, &[("limit", "4".into())]).await;
    let stamps = body["pairStamps"].as_array().expect("pairStamps on a page");
    assert_eq!(
        stamps.len(),
        2,
        "the newest applied stamp, plus one that covers model and effort"
    );
    assert_eq!(stamps[0]["model"], "model-old");
    assert_eq!(stamps[0]["reasoning_effort"], "high");
    assert_eq!(stamps[1]["model"], "", "the newest message names no model");

    let unpaged = snapshot(thread_id, &[]).await;
    assert!(unpaged.get("pairStamps").is_none(), "unpaged sends none");
}

#[tokio::test]
async fn a_page_carries_the_card_size_picked_behind_it() {
    let pool = pool().await;
    let thread_id = seed_thread(&pool, 12).await;
    sqlx::query(
        "UPDATE events SET event_type = 'InlineWidgetSized', \
         payload = '{\"app_id\":\"player\",\"params\":{\"clip\":\"a.mp3\"},\"size\":\"large\"}'::jsonb \
         WHERE thread_id = $1 AND payload->>'text' = 'message 0'",
    )
    .bind(thread_id)
    .execute(&pool)
    .await
    .expect("turn the oldest event into a card size");

    let body = snapshot(thread_id, &[("limit", "4".into())]).await;
    let sizes = body["cardSizes"].as_array().expect("cardSizes on a page");
    assert_eq!(sizes.len(), 1);
    assert_eq!(sizes[0]["app_id"], "player");
    assert_eq!(sizes[0]["params"]["clip"], "a.mp3");
    assert_eq!(sizes[0]["size"], "large");

    let unpaged = snapshot(thread_id, &[]).await;
    assert!(unpaged.get("cardSizes").is_none(), "unpaged sends none");
}

#[tokio::test]
async fn a_page_carries_the_last_coding_agent_started_behind_it() {
    let pool = pool().await;
    let thread_id = seed_thread(&pool, 12).await;
    sqlx::query(
        "UPDATE events SET event_type = 'SessionStarted', \
         payload = '{\"coding_agent\":\"claude-code\"}'::jsonb \
         WHERE thread_id = $1 AND payload->>'text' = 'message 0'",
    )
    .bind(thread_id)
    .execute(&pool)
    .await
    .expect("first session");
    sqlx::query(
        "UPDATE events SET event_type = 'SessionStarted', \
         payload = '{\"coding_agent\":\"pi\"}'::jsonb \
         WHERE thread_id = $1 AND payload->>'text' = 'message 5'",
    )
    .bind(thread_id)
    .execute(&pool)
    .await
    .expect("second session behind page");

    let body = snapshot(thread_id, &[("limit", "4".into())]).await;
    assert_eq!(body["priorCodingAgent"], "pi");

    let unpaged = snapshot(thread_id, &[]).await;
    assert!(
        unpaged.get("priorCodingAgent").is_none(),
        "unpaged sends none"
    );
}
