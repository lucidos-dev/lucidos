use super::*;
use crate::core::subprocess_origin::{
    init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
};
use serde_json::{json, Value};
use tower::ServiceExt;

#[test]
fn script_mail_drafts_stay_on_the_calling_thread_and_need_owner_confirmation() {
    crate::test_support::run_on_engine_runtime(
        "api::mailbox::tests::script_mail_drafts_stay_on_the_calling_thread_and_need_owner_confirmation",
        draft_case,
    );
}

async fn post(router: Router, path: &str, headers: HeaderMap, body: Value) -> (StatusCode, Value) {
    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    request.headers_mut().extend(headers);
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn draft_case() {
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let pool = engine.pool().clone();
    crate::core::EmailStore::upsert(
        &pool,
        "demo-mail",
        "sender@example.com",
        "127.0.0.1",
        1,
        "127.0.0.1",
        1,
        "sender@example.com",
        false,
        false,
    )
    .await
    .unwrap();
    crate::core::CredentialStore::upsert(
        &pool,
        &engine.event_bus,
        "demo-mail",
        &["smtp://127.0.0.1".into()],
        crate::core::credentials::AuthType::EmailPassword,
        "draft-secret-canary",
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let state = super::super::permission_requests::tests::permission_test_state(
        engine.clone(),
        engine.workspace_path().to_path_buf(),
    )
    .await;
    let router = router()
        .route(
            "/email/send",
            axum::routing::post(super::super::settings::send_email_confirmed),
        )
        .with_state(state);
    let source = uuid::Uuid::new_v4();
    let unrelated = uuid::Uuid::new_v4();
    init_agent_origin_secret("mail-draft-route-tests".into());
    let mut headers = HeaderMap::new();
    headers.insert(
        HEADER_AGENT_ORIGIN_TOKEN,
        mint_agent_origin_token(Some(source), 0, None)
            .unwrap()
            .parse()
            .unwrap(),
    );
    let draft = json!({"account":"demo-mail", "to":["recipient@example.com"],
        "subject":"A draft", "body":"Review before sending"});
    let mut forged = draft.clone();
    forged["thread_id"] = unrelated.to_string().into();
    assert_eq!(
        post(router.clone(), "/email/mail/send", headers.clone(), forged)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (status, result) = post(router.clone(), "/email/mail/send", headers.clone(), draft).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["status"], "awaiting-confirmation");
    assert_eq!(result["sent"], false);
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT aggregate_id, payload FROM events WHERE event_type = 'EmailConfirmRequested'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, source.to_string());
    let meta = crate::engine::thread_events::EventMeta::from_payload(&rows[0].1);
    assert!(matches!(meta.actor,
        Some(crate::engine::thread_events::MessageOrigin::Api { source_thread_id: Some(id), .. }) if id == source));
    assert!(!rows[0].1.to_string().contains("draft-secret-canary"));
    let (status, _) = post(
        router.clone(),
        "/email/send",
        headers,
        json!({
            "request_id":result["request_id"], "thread_id":source,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = post(router, "/email/mail/send",
        crate::api::gateway_stamp::test_support::stamped_device_headers("phone"),
        json!({"account":"demo-mail", "to":["recipient@example.com"], "subject":"Draft", "body":"Body"}),
    ).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let sent: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'EmailSent'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(sent, 0);
}
