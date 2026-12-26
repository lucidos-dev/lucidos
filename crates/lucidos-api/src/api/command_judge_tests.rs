use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

use super::*;
use crate::api::gateway_stamp::test_support::stamped_device_headers;
use crate::api::permission_requests::test_fixtures::permission_test_state;
use crate::test_support::{boot_mock_engine, in_engine_child, setup_test_db, teardown_test_db};

async fn put(state: &AppState, body: Value) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("PUT")
        .uri("/command-judge")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    request
        .headers_mut()
        .extend(stamped_device_headers("owner-phone"));
    let response = router()
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_tap_switches_the_judge_only_while_its_provider_still_routes_the_model() {
    if !in_engine_child(
        "api::command_judge::tests::a_tap_switches_the_judge_only_while_its_provider_still_routes_the_model",
    )
    .await
    {
        return;
    }
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let state = permission_test_state(engine, workspace.path().to_path_buf()).await;
    let model = prefs::MODEL_COMMAND_JUDGE.default_text();
    let reach = Reach::configured_on(state.engine.current_provider().as_ref());
    let routed = reach
        .route(state.engine.model_registry(), model)
        .expect("the default judge routes")
        .provider;
    let elsewhere = ProviderKind::ALL
        .iter()
        .copied()
        .find(|kind| *kind != routed)
        .unwrap();

    let (status, body) = put(&state, json!({ "model": model, "provider": elsewhere })).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.get("offer").is_some(),
        "the answer carries the current offer: {body}"
    );
    assert_eq!(prefs::MODEL_COMMAND_JUDGE.stored(&pool).await, None);

    let (status, body) = put(
        &state,
        json!({ "model": model, "provider": routed, "reasoning_effort": "low" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        prefs::MODEL_COMMAND_JUDGE.stored(&pool).await.as_deref(),
        Some(model)
    );
    assert_eq!(
        prefs::REASONING_COMMAND_JUDGE
            .stored(&pool)
            .await
            .as_deref(),
        Some("low")
    );
    teardown_test_db(&db).await;
}
