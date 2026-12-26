use crate::support::{base_url, db_url, user_client};
use serde_json::{json, Value};
use uuid::Uuid;

#[tokio::test]
async fn reaction_chat_tool_completes_without_text_or_a_read_request() {
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let marker = crate::support::unique_marker("api-react");
    let message = format!("{marker}\nMOCK_TOOL_CALL: react {{\"emoji\":\"👍\"}}");
    user_client()
        .await
        .post(format!("{}/api/v1/chat/stream", base_url()))
        .json(&json!({"message": message, "mode": "human"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let thread = crate::support::poll_thread_summary_by_marker(&pool, &marker, 20)
        .await
        .thread_id;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let rows: Vec<(String, Value)> = sqlx::query_as("SELECT event_type,payload FROM events WHERE thread_id=$1 AND event_type IN ('ReactionAdded','ThreadReadRequested','ThreadReadNotRequested','ResponseGenerated','ResponseFailed') ORDER BY sequence")
            .bind(thread).fetch_all(&pool).await.unwrap();
        if rows.iter().any(|(name, _)| name.starts_with("Response")) {
            assert_eq!(
                rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
                [
                    "ReactionAdded",
                    "ThreadReadNotRequested",
                    "ResponseGenerated"
                ],
                "{rows:?}"
            );
            assert_eq!(rows[0].1["emoji"], "👍");
            assert!(rows[2].1.get("text").is_none(), "{rows:?}");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{rows:?}");
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
}

#[tokio::test]
async fn reaction_http_projection_retry_and_removal() {
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let thread = super::read_request_test::finished_chat_thread(&pool, "api-reaction").await;
    let turn: Uuid = sqlx::query_scalar("SELECT id FROM events WHERE thread_id=$1 AND event_type='MessageReceived' ORDER BY sequence LIMIT 1").bind(thread).fetch_one(&pool).await.unwrap();
    let client = user_client().await;
    let root = format!("{}/api/v1/threads/{thread}", base_url());
    let url = format!("{root}/reactions");
    let mut body = json!({"target":{"side":"message","turn_event_id":turn},"emoji":"👍🏽","request_id":Uuid::new_v4()});
    let add = |body: &Value| client.post(&url).json(body).send();
    let response: Value = add(&body)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = &response["reaction_event_id"];
    assert!(id.is_string());
    let projection: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
    let group = &projection["reactions"][0];
    assert_eq!(group["mine"], true);
    assert_eq!(group["reaction_event_ids"], json!([id]));
    client
        .post(format!("{url}/remove"))
        .json(&json!({"reaction_event_ids":[id]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    add(&body).await.unwrap().error_for_status().unwrap();
    body["emoji"] = json!("❤️");
    assert_eq!(add(&body).await.unwrap().status(), 409);
    body["request_id"] = json!(Uuid::new_v4());
    body["target"]["turn_event_id"] = json!(Uuid::new_v4());
    assert_eq!(add(&body).await.unwrap().status(), 404);
    body["emoji"] = json!("ok");
    assert_eq!(add(&body).await.unwrap().status(), 400);
    let snapshot: Value = client
        .get(format!("{root}/events"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let events = snapshot["events"].as_array().unwrap();
    for kind in ["ReactionAdded", "ReactionRemoved", "MessageReceived"] {
        assert_eq!(
            events.iter().filter(|e| e["event_type"] == kind).count(),
            1,
            "{kind}"
        );
    }
}
