use super::*;
use crate::core::secret_store::{OAuthAccessToken, OAuthRefreshToken, Secret};
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use serde_json::{json, Value};
use tower::ServiceExt;

const ACCESS: &str = "fixture-opaque-access-value";
const REFRESH: &str = "fixture-opaque-refresh-value";

#[tokio::test]
async fn oauth_history_readers_mask_legacy_rows_and_fail_closed() {
    let (pool, db) = crate::test_support::setup_test_db().await;
    let (engine, workspace) = crate::test_support::boot_mock_engine(&db).await;
    let state = crate::test_support::test_state(engine, workspace.path().to_path_buf()).await;
    let bus = state.engine.event_bus.clone();
    let app = axum::Router::new()
        .merge(router())
        .merge(crate::api::threads::router())
        .with_state(state);
    let thread = uuid::Uuid::new_v4();
    let message = uuid::Uuid::new_v4();
    let tool = uuid::Uuid::new_v4();
    let result = uuid::Uuid::new_v4();
    let context = uuid::Uuid::new_v4();
    let submission = uuid::Uuid::new_v4();
    let bash = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO oauth_accounts (provider, access_token, refresh_token, scopes) VALUES ('fixture', $1, $2, '')")
        .bind(Secret::<OAuthAccessToken>::new(ACCESS))
        .bind(Secret::<OAuthRefreshToken>::new(REFRESH))
        .execute(&pool).await.unwrap();
    // Simulate rows from before ingress masking; no provider and no real credentials.
    for (id, kind, payload) in [
        (
            message,
            "MessageReceived",
            json!({"text": format!("start {ACCESS} {REFRESH} end"), "request_id": message,
                   "origin": {"kind":"thread_link", "title":ACCESS, "thread_id":thread},
                   "actor": {"kind":"api", "user_agent":REFRESH, "source_thread_id":thread}}),
        ),
        (
            tool,
            "ToolCalled",
            json!({"name": "example", "args": {(REFRESH): ACCESS}, "request_id": message}),
        ),
        (
            result,
            "ToolResult",
            json!({"name": "example", "result": format!("result {REFRESH}"), "request_id": message}),
        ),
        (
            context,
            "ContextCaptured",
            json!({"sections": [{"heading":"fixture", "content":REFRESH, "char_count": 42}]}),
        ),
        (
            submission,
            "OrdinarySubmissionAccepted",
            json!({"type":"OrdinarySubmissionAccepted","data":{
                "thread_id":thread, "intent":{"request":{"text":ACCESS}},
                "request":{"text":ACCESS}
            }}),
        ),
        (
            bash,
            "ToolCalled",
            json!({"name":"run_bash","args":{"command":format!("{}{}{}", "a".repeat(18), REFRESH, "z".repeat(30))}}),
        ),
    ] {
        sqlx::query("INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) VALUES ($1, $2, $3, $4, 'thread', $5)")
            .bind(id).bind(kind).bind(payload).bind(thread).bind(thread.to_string())
            .execute(&pool).await.unwrap();
    }

    // Put the token across the display-title cut, so masking the rendered title
    // rather than its source would leave a visible prefix behind.
    sqlx::query("INSERT INTO thread_summaries (thread_id, first_message, has_response) VALUES ($1, $2, true)")
        .bind(thread)
        .bind(format!("{pad}{REFRESH} needle", pad = "a".repeat(29)))
        .execute(&pool).await.unwrap();

    let get = |path: String| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let bytes = to_bytes(response.into_body(), 100_000).await.unwrap();
            (status, String::from_utf8(bytes.to_vec()).unwrap())
        }
    };
    let routes = [
        format!("/events/query?thread_id={thread}"),
        format!("/events/query?event_id={message}"),
        format!("/events/query?thread_id={thread}&after_event_id={message}"),
        format!("/events/query?thread_id={thread}&after_restore=true&after_sequence=0"),
        format!("/threads/{thread}/events?limit=4"),
        format!("/threads/{thread}/messages"),
        format!("/events/{tool}/tool-args"),
        format!("/events/{result}/tool-result"),
        "/messages?limit=1".into(),
        format!("/session/messages?id={message}"),
        format!("/history?event={message}"),
        "/threads/list".into(),
        format!("/events/{context}/context"),
    ];
    let mut failures = Vec::new();
    for route in &routes {
        let (status, body) = get(route.clone()).await;
        if status != StatusCode::OK
            || !body.contains("[REDACTED]")
            || body.contains(ACCESS)
            || body.contains(REFRESH)
            || body.contains("fixture-op")
        {
            failures.push(("masking", route.as_str(), status));
        }
    }
    let (_, body) = get(routes[4].clone()).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["events"].as_array().map(Vec::len), Some(4));
    assert!(body["maxSequence"].is_number());
    let event = |kind: &str| {
        &body["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["event_type"] == kind)
            .unwrap()["payload"]
    };
    let acceptance = event("OrdinarySubmissionAccepted");
    assert_eq!(
        acceptance["data"]["intent"]["request"]["text"],
        "[REDACTED]"
    );
    assert_eq!(acceptance["data"]["thread_id"], thread.to_string());
    assert!(body["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["payload"]["description"]
            .as_str()
            .is_some_and(|label| label.contains("[REDACTED]"))));
    let (_, body) = get(routes[1].clone()).await;
    assert!(!body.contains(ACCESS) && !body.contains(REFRESH));
    assert!(body.contains(&thread.to_string()));
    let untouched: Value = sqlx::query_scalar("SELECT payload FROM events WHERE id = $1")
        .bind(submission)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(untouched["data"]["intent"]["request"]["text"], ACCESS);
    let durable =
        crate::test_support::seed_chat_thread(&bus, &format!("new message {REFRESH}")).await;
    sqlx::query("UPDATE oauth_accounts SET refresh_token = $1 WHERE provider = 'fixture'")
        .bind(Secret::<OAuthRefreshToken>::new(
            "fixture-rotated-refresh-value",
        ))
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = get(format!("/threads/{durable}/events")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("new message [REDACTED]"));
    assert!(!body.contains(REFRESH));
    sqlx::query("ALTER TABLE oauth_accounts RENAME TO unavailable_oauth_accounts")
        .execute(&pool)
        .await
        .unwrap();
    for route in &routes {
        let (status, body) = get(route.clone()).await;
        if !status.is_server_error() || body.contains(ACCESS) || body.contains(REFRESH) {
            failures.push(("lookup failure", route.as_str(), status));
        }
    }
    drop(bus);
    drop(app);
    pool.close().await;
    crate::test_support::teardown_test_db(&db).await;
    assert!(
        failures.is_empty(),
        "unprotected or missing routes: {failures:?}"
    );
}
