use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use super::background_tasks::{child_reports_json, require_own_thread_agent};
use super::parse_thread_id;
use crate::api::AppState;

/// INVARIANT: Shared zero-sized extension marker using a tier-4 type so the
/// middleware in `lucidos-api` and handlers here observe the exact same
/// `TypeId`.
pub(in crate::api) type ChildReportsCarried =
    std::marker::PhantomData<crate::engine::child_report_channel::ChildReport>;

pub(in crate::api) async fn take_child_reports(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let thread_id = parse_thread_id(&thread_id)?;
    require_own_thread_agent(&headers, thread_id)?;
    let taken = state
        .engine
        .take_child_reports(thread_id, crate::api::actor::user_actor(&headers, None))
        .await;
    let message = if taken.is_empty() {
        "No child report is waiting. One that arrives while your turn runs is \
         announced on your next `lucidos` call."
    } else {
        "Your children's reports, oldest first."
    };
    let mut response = Json(serde_json::json!({
        "child_reports": child_reports_json(&taken),
        "message": message,
    }))
    .into_response();
    response
        .extensions_mut()
        .insert(ChildReportsCarried::default());
    Ok(response)
}

#[derive(Deserialize)]
pub(in crate::api) struct AckRequest {
    card_ids: Vec<Uuid>,
}

pub(in crate::api) async fn ack_child_reports(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<AckRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    let thread_id = parse_thread_id(&thread_id)?;
    require_own_thread_agent(&headers, thread_id)?;
    state
        .engine
        .ack_child_reports(thread_id, request.card_ids)
        .await
        .map_err(|e| {
            crate::log_legacy!("[ChildReports] Acknowledgment for {thread_id} failed: {e}");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Could not record the acknowledgment. Unacknowledged reports can arrive again."
                    .to_string(),
            )
        })?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::subprocess_origin::{
        init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
    };
    use crate::test_support::{boot_mock_engine, setup_test_db, teardown_test_db};
    use tower::ServiceExt;

    #[tokio::test]
    async fn child_report_ack_requires_its_own_agent_and_uuid_card_ids() {
        let (pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_mock_engine(&db).await;
        let state =
            crate::test_support::test_state(engine.clone(), workspace.path().to_path_buf()).await;
        let router = super::super::router().with_state(state);
        let thread = Uuid::new_v4();
        let card = Uuid::new_v4();
        init_agent_origin_secret("harden-test-secret".to_string());
        for (caller, card_id, status) in [
            (Uuid::new_v4(), card.to_string(), StatusCode::FORBIDDEN),
            (
                thread,
                "not-a-uuid".to_string(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (thread, card.to_string(), StatusCode::NO_CONTENT),
        ] {
            let token = mint_agent_origin_token(Some(caller), 0, None).unwrap();
            let request = axum::http::Request::builder()
                .method("POST")
                .uri(format!("/threads/{thread}/child-reports/ack"))
                .header("content-type", "application/json")
                .header(HEADER_AGENT_ORIGIN_TOKEN, token)
                .body(axum::body::Body::from(
                    serde_json::json!({"card_ids": [card_id]}).to_string(),
                ))
                .unwrap();
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), status);
        }
        engine.pool().close().await;
        pool.close().await;
        teardown_test_db(&db).await;
    }
}
