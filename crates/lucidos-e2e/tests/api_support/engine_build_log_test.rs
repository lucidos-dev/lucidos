use crate::support::{base_url, http_client, unattested_user_client, user_client};

#[tokio::test]
async fn engine_rebuild_rejects_unknown_mode_without_starting_a_build() {
    let response = user_client()
        .await
        .post(format!("{}/api/v1/engine/rebuild?mode=invalid", base_url()))
        .send()
        .await
        .expect("rebuild request");
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn engine_build_log_returns_bounded_text_or_explicit_absence() {
    let response = http_client()
        .get(format!("{}/api/v1/engine/build-log", base_url()))
        .send()
        .await
        .expect("build log request");
    let status = response.status();
    assert!(
        status.is_success() || status == reqwest::StatusCode::NOT_FOUND,
        "unexpected status: {status}"
    );
    assert!(response.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/plain"));
    if status.is_success() {
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    let text = response.text().await.unwrap();
    assert!(text.len() <= 3 * 64 * 1024);
    if status == reqwest::StatusCode::NOT_FOUND {
        assert_eq!(text, "Build output is not available yet.");
    }
}

#[tokio::test]
async fn only_the_owner_may_check_origin_access_with_protected_builds() {
    let url = format!("{}/api/v1/engine/origin-access", base_url());
    for (client, status) in [
        (http_client(), reqwest::StatusCode::UNAUTHORIZED),
        (
            unattested_user_client().await,
            reqwest::StatusCode::FORBIDDEN,
        ),
        (user_client().await, reqwest::StatusCode::CONFLICT),
    ] {
        let response = client
            .post(&url)
            .json(&serde_json::json!({"address":"https://example.org/repo", "value":"sentinel"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert!(!response.text().await.unwrap().contains("sentinel"));
    }
}

/// The harness builds in place, so it has no source store to trust into.
#[tokio::test]
async fn only_the_owner_may_trust_main_and_only_with_protected_builds() {
    let url = format!(
        "{}/api/v1/engine/rebuild?trust={}",
        base_url(),
        "a".repeat(40)
    );
    for (client, status) in [
        (http_client(), reqwest::StatusCode::UNAUTHORIZED),
        (
            unattested_user_client().await,
            reqwest::StatusCode::FORBIDDEN,
        ),
    ] {
        let refused = client.post(&url).send().await.expect("trust request");
        assert_eq!(refused.status(), status);
    }
    let client = user_client().await;
    let owner = client.post(&url).send().await.expect("trust request");
    assert_eq!(owner.status(), reqwest::StatusCode::CONFLICT);
    let why = owner.text().await.unwrap();
    assert!(why.contains("no protected builds yet"), "{why}");
}
