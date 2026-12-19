use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::api::error::ApiError;
use crate::api::AppState;
use crate::core::draft_submission::{DraftSubmissionReceipt, SubmitDraftRequest};
use crate::core::subprocess_origin::SubprocessOrigin;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api) struct SubmitDraftBody {
    expected_revision: i64,
    expected_epoch: i64,
    #[serde(default)]
    retry_key: Option<Uuid>,
}

pub(in crate::api) async fn submit_draft(
    State(state): State<AppState>,
    Path(thread_id): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<SubmitDraftBody>, JsonRejection>,
) -> Result<(StatusCode, Json<DraftSubmissionReceipt>), ApiError> {
    let caller = submitting_agent(&headers)?;
    let Json(body) =
        body.map_err(|e| ApiError::bad_request(format!("Invalid submit-draft request: {e}")))?;
    let request = SubmitDraftRequest {
        thread_id,
        expected_revision: body.expected_revision,
        expected_epoch: body.expected_epoch,
        retry_key: body.retry_key.unwrap_or_else(Uuid::new_v4),
    };
    let receipt = state
        .engine
        .agent_loop_port()
        .expect("agent loop port registered")
        .submit_saved_draft_for_http(&state.engine, caller, request)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(receipt)))
}

fn submitting_agent(headers: &HeaderMap) -> Result<Uuid, ApiError> {
    match crate::core::subprocess_origin::subprocess_origin(headers) {
        SubprocessOrigin::Subprocess {
            source_thread_id: Some(caller),
            ..
        } => Ok(caller),
        _ => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Only an agent inside a thread submits a saved draft here. The owner sends \
             their own draft from the composer.",
        )),
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "submit_draft_tests.rs"]
pub(crate) mod tests;
