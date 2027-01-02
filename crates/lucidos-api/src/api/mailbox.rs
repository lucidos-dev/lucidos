//! INVARIANT: Configured-account mailbox operations for scripts, with normal
//! attribution and owner confirmation on drafts.
use super::*;
use crate::api::error::ApiError;
use crate::core::email::{
    mail_command::{MailCommand, MailSendDraft},
    mailbox::MailboxRequest,
};
use crate::engine::tools::email::EmailExt;

async fn execute(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<MailboxRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let actor = actor::require_user_actor(&headers, &state.pool, None).await?;
    state
        .engine
        .execute_mailbox(request, actor)
        .await
        .map(Json)
        .map_err(|e| ApiError::bad_request(e.to_string()))
}

async fn command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(action): Path<String>,
    Json(mut body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let actor = actor::require_user_actor(&headers, &state.pool, None).await?;
    let object = body
        .as_object_mut()
        .ok_or_else(|| ApiError::bad_request("Expected a mail command object"))?;
    if object.contains_key("action") {
        return Err(ApiError::bad_request("The route selects the mail action"));
    }
    object.insert("action".into(), action.into());
    let command: MailCommand = serde_json::from_value(body)
        .map_err(|_| ApiError::bad_request("Invalid mail command; use lucidos mail --help"))?;
    state
        .engine
        .execute_mailbox(command.into(), actor)
        .await
        .map(Json)
        .map_err(|e| ApiError::bad_request(e.to_string()))
}

async fn draft(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(draft): Json<MailSendDraft>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use crate::engine::thread_events::{EventMeta, MessageOrigin, ThreadEvent};
    let actor = actor::require_user_actor(&headers, &state.pool, None).await?;
    // INVARIANT: A script cannot route a confirmation into an arbitrary thread.
    // Only its authenticated calling thread receives the send form.
    let thread_id = match &actor {
        MessageOrigin::Api { source_thread_id: Some(id), .. } => *id,
        _ => return Err(ApiError::bad_request("Mail send needs a calling thread for the user confirmation form; use send_email in chat")),
    };
    let payload = state
        .engine
        .prepare_mail_draft(&draft)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let request_id = uuid::Uuid::new_v4();
    let event = ThreadEvent::EmailConfirmRequested {
        request_id,
        payload: payload.to_string(),
    };
    crate::engine::form_requests::supersede_same_subject(
        &state.pool,
        &state.engine.event_bus,
        thread_id,
        &event,
    )
    .await;
    state
        .engine
        .event_bus
        .emit(crate::engine::event_bus::BusEvent::Thread {
            thread_id,
            event,
            meta: EventMeta::with_actor(Some(actor)),
        })
        .await
        .map_err(|_| {
            ApiError::bad_request("Could not persist the mail confirmation form; no email was sent")
        })?;
    Ok(Json(
        serde_json::json!({"status":"awaiting-confirmation", "request_id":request_id, "sent":false}),
    ))
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/email/mailbox", post(execute))
        .route("/email/mail/:action", post(command))
        .route("/email/mail/send", post(draft))
}

#[cfg(test)]
#[path = "mailbox_tests.rs"]
mod tests;
