//! The build-watch routes. The e2e engine serves the checkout's `dist/`, so
//! no test here may start a real restart: only refusals reach the restart
//! route.

use crate::support::{base_url, db_url, http_client, user_client};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn url(path: &str) -> String {
    format!("{}/api/v1/engine/build-watch/{path}", base_url())
}

#[tokio::test]
async fn both_build_watch_writes_refuse_a_caller_that_named_nobody() {
    let client = http_client();
    for (path, body) in [
        ("restart", json!({})),
        ("ack", json!({ "notice_id": "restart:nobody" })),
    ] {
        let resp = client
            .post(url(path))
            .json(&body)
            .send()
            .await
            .expect("build-watch request failed");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "{path} must refuse a caller that named nobody"
        );
    }
}

#[tokio::test]
async fn an_ack_refuses_an_id_that_is_not_a_build_watch_notice() {
    let client = user_client().await;
    let too_long = format!("stop:{}", "9".repeat(300));
    for notice_id in ["", "stop:", "release:0.1.0", "restart", too_long.as_str()] {
        let resp = client
            .post(url("ack"))
            .json(&json!({ "notice_id": notice_id }))
            .send()
            .await
            .expect("ack request failed");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "{notice_id:?} is not a notice id"
        );
    }
}

#[tokio::test]
async fn an_ack_records_the_notice_for_every_device() {
    let notice_id = format!("restart:e2e-{}", uuid::Uuid::new_v4());
    let client = user_client().await;
    let resp = client
        .post(url("ack"))
        .json(&json!({ "notice_id": notice_id }))
        .send()
        .await
        .expect("ack request failed");
    assert_eq!(resp.status(), reqwest::StatusCode::NO_CONTENT);

    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let data: Value = loop {
        let found: Option<Value> = sqlx::query_scalar(
            "SELECT payload->'data' FROM events \
             WHERE event_type = 'FrontendBuildWatchNoticeAcknowledged' \
             AND payload->'data'->>'notice_id' = $1",
        )
        .bind(&notice_id)
        .fetch_optional(&pool)
        .await
        .unwrap();
        if let Some(data) = found {
            break data;
        }
        assert!(Instant::now() < deadline, "no ack event for {notice_id}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(
        data["actor"].is_object(),
        "the ack names who pressed OK: {data}"
    );
}

#[tokio::test]
async fn the_build_watch_log_returns_bounded_text_or_explicit_absence() {
    let resp = http_client()
        .get(url("log"))
        .send()
        .await
        .expect("build-watch log request failed");
    let status = resp.status();
    assert!(
        status.is_success() || status == reqwest::StatusCode::NOT_FOUND,
        "unexpected status: {status}"
    );
    if status.is_success() {
        assert_eq!(resp.headers()["cache-control"], "no-store");
    }
    let text = resp.text().await.unwrap();
    assert!(text.len() <= 3 * 64 * 1024);
}
