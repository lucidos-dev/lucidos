use crate::support::{
    base_url, db_url, poll_thread_summary_by_marker, unique_marker, user_client, with_pool_room,
};
use uuid::Uuid;

async fn read_requested(pool: &sqlx::PgPool, thread_id: Uuid) -> bool {
    sqlx::query_scalar("SELECT read_requested FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .fetch_one(pool)
        .await
        .expect("DB query failed")
}

async fn count_events(pool: &sqlx::PgPool, thread_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE aggregate = 'thread' AND aggregate_id = $1 \
           AND event_type = $2",
    )
    .bind(thread_id.to_string())
    .bind(event_type)
    .fetch_one(pool)
    .await
    .expect("DB query failed")
}

async fn post(url: String, body: serde_json::Value) -> reqwest::Response {
    user_client()
        .await
        .post(url)
        .json(&body)
        .send()
        .await
        .expect("request failed")
}

async fn wait_for_turn_end(pool: &sqlx::PgPool, thread_id: Uuid) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while count_events(pool, thread_id, "ResponseGenerated").await == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the chat turn never ended"
        );
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

async fn held_by_client(pool: &sqlx::PgPool, thread_id: Uuid) -> (i64, i64) {
    sqlx::query_as(
        "SELECT summary_version, read_request_generation FROM thread_summaries \
         WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_one(pool)
    .await
    .expect("DB query failed")
}

async fn see(pool: &sqlx::PgPool, thread_id: Uuid, url: &str) -> reqwest::Response {
    let (summary_version, generation) = held_by_client(pool, thread_id).await;
    post(
        url.to_string(),
        serde_json::json!({
            "summary_version": summary_version,
            "read_request_generation": generation,
        }),
    )
    .await
}

pub(super) async fn finished_chat_thread(pool: &sqlx::PgPool, label: &str) -> Uuid {
    let client = user_client().await;
    let (pool, marker) = (pool.clone(), unique_marker(label));
    with_pool_room(&client.clone(), async move {
        let resp = client
            .post(format!("{}/api/v1/chat/stream", base_url()))
            .json(&serde_json::json!({ "message": marker, "mode": "human" }))
            .send()
            .await
            .expect("chat request failed");
        assert_eq!(resp.status(), 200);
        let thread_id = poll_thread_summary_by_marker(&pool, &marker, 20)
            .await
            .thread_id;
        wait_for_turn_end(&pool, thread_id).await;
        thread_id
    })
    .await
}

#[tokio::test]
async fn a_draft_saved_after_the_request_does_not_refuse_its_sighting() {
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("connect to the e2e workspace database");
    let thread_id = finished_chat_thread(&pool, "api-read-request-draft").await;
    let request_url = format!("{}/api/v1/threads/{}/read-request", base_url(), thread_id);
    let seen_url = format!("{request_url}/seen");

    let resp = post(request_url, serde_json::json!({ "read": true })).await;
    assert_eq!(resp.status(), 200);
    let (held_version, generation) = held_by_client(&pool, thread_id).await;

    let resp = user_client()
        .await
        .put(format!(
            "{}/api/v1/threads/{}/compose",
            base_url(),
            thread_id
        ))
        .json(&serde_json::json!({ "text": "a reply in progress" }))
        .send()
        .await
        .expect("compose request failed");
    assert_eq!(resp.status(), 200);
    assert!(held_by_client(&pool, thread_id).await.0 > held_version);

    let resp = post(
        seen_url.clone(),
        serde_json::json!({ "summary_version": held_version }),
    )
    .await;
    assert_eq!(
        resp.status(),
        409,
        "a client without the generation keeps the version check"
    );

    let resp = post(
        seen_url,
        serde_json::json!({
            "summary_version": held_version,
            "read_request_generation": generation,
        }),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.expect("JSON body");
    assert_eq!(body["seen"], true);
    assert!(!read_requested(&pool, thread_id).await);
}

#[tokio::test]
async fn a_sighting_from_a_client_without_the_generation_still_clears() {
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("connect to the e2e workspace database");
    let thread_id = finished_chat_thread(&pool, "api-read-request-legacy").await;
    let request_url = format!("{}/api/v1/threads/{}/read-request", base_url(), thread_id);

    let resp = post(request_url.clone(), serde_json::json!({ "read": true })).await;
    assert_eq!(resp.status(), 200);
    let (held_version, _) = held_by_client(&pool, thread_id).await;

    let resp = post(
        format!("{request_url}/seen"),
        serde_json::json!({ "summary_version": held_version }),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.expect("JSON body");
    assert_eq!(body["seen"], true);
}

#[tokio::test]
async fn a_read_request_is_set_over_http_and_a_sighting_clears_it_once() {
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("connect to the e2e workspace database");
    let thread_id = finished_chat_thread(&pool, "api-read-request").await;

    let request_url = format!("{}/api/v1/threads/{}/read-request", base_url(), thread_id);
    let seen_url = format!("{request_url}/seen");

    assert_eq!(
        count_events(&pool, thread_id, "ThreadReadNotRequested").await,
        1,
        "the mock's turn decided no, forced at its turn end"
    );
    let resp = see(&pool, thread_id, &seen_url).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.expect("JSON body");
    assert_eq!(body["seen"], false, "nothing was pending yet");

    let resp = post(request_url.clone(), serde_json::json!({})).await;
    assert_eq!(resp.status(), 400, "a decision has no default");

    let no_before = count_events(&pool, thread_id, "ThreadReadNotRequested").await;
    let resp = post(request_url.clone(), serde_json::json!({ "read": false })).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.expect("JSON body");
    assert_eq!(body["status"], "not-requested");
    assert_eq!(
        count_events(&pool, thread_id, "ThreadReadNotRequested").await,
        no_before + 1
    );

    let yes_before = count_events(&pool, thread_id, "ThreadReadRequested").await;
    let resp = post(request_url, serde_json::json!({ "read": true })).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.expect("JSON body");
    assert_eq!(body["status"], "requested");
    assert!(read_requested(&pool, thread_id).await);
    assert_eq!(
        count_events(&pool, thread_id, "ThreadReadRequested").await,
        yes_before + 1
    );

    let resp = see(&pool, thread_id, &seen_url).await;
    let body: serde_json::Value = resp.json().await.expect("JSON body");
    assert_eq!(body["seen"], true);
    assert!(!read_requested(&pool, thread_id).await);

    let resp = see(&pool, thread_id, &seen_url).await;
    let body: serde_json::Value = resp.json().await.expect("JSON body");
    assert_eq!(body["seen"], false, "a second device adds nothing");
    assert_eq!(count_events(&pool, thread_id, "ThreadReplySeen").await, 1);

    let resp = post(
        format!(
            "{}/api/v1/threads/{}/read-request",
            base_url(),
            Uuid::new_v4()
        ),
        serde_json::json!({ "read": true }),
    )
    .await;
    assert_eq!(resp.status(), 404, "an unknown thread asks for nothing");
}
