pub use lucidos_engine::api_shared::{
    actor, batch_query, bootstrap_slice, browser_origin, error, gateway_stamp, internal_faults,
    local_auth, mutating_gate, owner_door, request_caller, secret_reveal, socket_ticket,
    thread_reach, workspace_operations, ApiError, ApiResult, AppState, ChatCancelResponse,
    CronPreview, FileContext, ModelProxyInfo, ModelProxyProtocol, PendingOAuthFlows,
    RepoFileContext, COMPOSE_VERB, PERMISSION_REQUIRED,
};
pub use lucidos_engine::api_shared::{
    available_thread_actions_for, change_action_refusal, is_agent_caller, match_repository,
    parse_optional_uuid_trimmed, parse_unix_ts, refuse_off_ladder, resolve_repo_in_nav_payload,
    resolve_thread_id_in_nav_payload, split_repo_locator, store_inline_images, ChangeActionRefusal,
};
pub use lucidos_engine::engine::sse_connections;

pub(crate) mod changes;
pub mod chat;
pub(crate) mod history;
mod history_checkpoint;
pub(crate) mod thread_queue;
pub(crate) mod threads;
pub(crate) mod threads_compose;
pub(crate) mod user_only_messages;

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api_shared::bootstrap_slice::{SliceReader, SliceResult};
use crate::core::SessionMessage;
use crate::engine::{AppContext, ChatImage, UrlContext};

pub(super) fn parse_optional_uuid(opt: Option<&str>) -> Result<Option<Uuid>, StatusCode> {
    opt.map(Uuid::parse_str)
        .transpose()
        .map_err(|_| StatusCode::BAD_REQUEST)
}

#[derive(Serialize, Deserialize)]
pub struct ChatRequest {
    pub message: String,
    #[serde(
        default,
        skip_serializing_if = "crate::core::event_hooks::HookArgs::is_empty"
    )]
    pub hook_args: crate::core::event_hooks::HookArgs,
    pub mode: crate::engine::thread_events::ActorMode,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub app_context: Option<AppContext>,
    #[serde(default)]
    pub file_context: Option<FileContext>,
    #[serde(default)]
    pub url_context: Option<UrlContext>,
    #[serde(default)]
    pub repo_file_context: Option<RepoFileContext>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// INVARIANT: Backend to serve the model on this turn, when it has more than one
    /// route. Honoured or refused, never substituted: a value naming an
    /// unconfigured backend errors rather than running somewhere else. Absent
    /// lets the model's own preferred provider decide.
    #[serde(default)]
    pub provider: Option<String>,
    /// INVARIANT: Images sent inline, for a caller that cannot upload first. A
    /// cross-workspace spawn is one, since the mutating gate refuses it the
    /// upload route. Each is stored exactly as an upload is, and a refused one
    /// fails the request with the upload's 415. Ignored when `image_hashes` is
    /// set.
    #[serde(default)]
    pub images: Option<Vec<ChatImage>>,
    #[serde(default)]
    pub image_hashes: Option<Vec<String>>,
    #[serde(default)]
    pub device_id: Option<String>,
    /// INVARIANT: True when this request spawns / continues a *coding-agent thread* (any
    /// backend), as opposed to a chat thread answered by the Lucidos Agent.
    /// The `coding_agent` field below picks the backend. Aliased to the legacy
    /// `use_claude_code` key so payloads persisted before the rename (queued
    /// `ThreadQueueRequest` rows, in-flight clients) still deserialize.
    #[serde(default, alias = "use_claude_code")]
    pub use_coding_agent: Option<bool>,
    #[serde(default)]
    pub cc_model: Option<String>,
    #[serde(default)]
    pub coding_agent: Option<crate::runtime::CodingAgent>,
    #[serde(default, alias = "message_id")]
    pub event_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub input_chain: Option<String>,
    #[serde(default)]
    pub input_seq: Option<i64>,
    /// INVARIANT: Compose epoch captured with the device's send intent. An accepted
    /// retry retains this value; it is never refreshed from today's draft.
    #[serde(default)]
    pub compose_epoch: Option<i64>,
    /// INVARIANT: `true` when `thread_id` names a thread expected not to exist yet,
    /// because this request is creating it.
    ///
    /// Threads exist only via events, and `MessageReceived` upserts. Without this
    /// flag, a missing `thread_id` looked like a follow-up and silently created a
    /// thread on the wrong engine. Omitted or `false` requires an existing thread
    /// (404 otherwise). `parent_thread_id` or `caller_workspace` is an equivalent
    /// create signal.
    #[serde(default)]
    pub new_thread: Option<bool>,
    #[serde(default)]
    pub parent_thread_id: Option<String>,
    #[serde(default)]
    pub spawning_event_id: Option<String>,
    #[serde(default)]
    pub wake_mode: Option<String>,
    #[serde(default)]
    pub caller_workspace: Option<String>,
    #[serde(default)]
    pub caller_thread_id: Option<String>,
    #[serde(default)]
    pub caller_event_id: Option<String>,
    #[serde(default)]
    pub conflict_change_id: Option<String>,
    #[serde(default)]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub integrated: bool,
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub agent_mentioned: bool,
}

#[derive(Deserialize)]
pub struct ChangesListQuery {
    pub limit: Option<i64>,
    pub before: Option<f64>,
    pub sub_threads_of: Option<Uuid>,
    #[serde(default)]
    pub include_history: Option<bool>,
}

#[derive(Deserialize)]
pub(super) struct EventQuery {
    pub event: Uuid,
}

#[derive(Deserialize)]
pub(super) struct SessionMessagesQuery {
    pub id: String,
}

#[derive(Deserialize)]
pub struct EmitEventRequest {
    pub event_type: String,
    pub payload: serde_json::Value,
    #[serde(default)]
    pub transient: bool,
}

pub fn thread_routes() -> Router<AppState> {
    Router::new()
        .merge(history_checkpoint::router())
        .merge(history::router())
        .merge(chat::router())
        .merge(threads::router())
        .merge(changes::router())
        .merge(thread_queue::router())
        .merge(user_only_messages::router())
}

pub fn workspace_op_receive_routes() -> Router<AppState> {
    Router::new()
        .merge(threads::router())
        .merge(history::router())
        .merge(chat::router())
}

pub fn workspace_op_act_routes() -> Router<AppState> {
    Router::new()
        .merge(threads::router())
        .merge(chat::router())
        .merge(changes::router())
}

macro_rules! slice {
    ($key:literal, |$context:ident| $read:expr) => {
        SliceReader {
            key: $key,
            read: |$context| Box::pin(async move { $read }),
        }
    };
}

const BOOTSTRAP_SLICES: &[SliceReader] = &[
    slice!("thread_queue", |context| SliceResult::of(
        thread_queue::read_thread_queue(&context.state).await
    )
    .await),
    slice!("filter_facets", |context| SliceResult::of(
        threads::read_filter_facets(&context.state).await
    )
    .await),
    slice!("changes_state", |context| {
        let query = ChangesListQuery {
            limit: None,
            before: None,
            sub_threads_of: None,
            include_history: context.query.include_changes_history,
        };
        SliceResult::of(changes::read_changes(&context.state, &query).await).await
    }),
    slice!("engine_version_status", |context| SliceResult::data(
        &history::read_engine_version_status(&context.state).await
    )),
];

pub fn bootstrap_slices() -> &'static [SliceReader] {
    BOOTSTRAP_SLICES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emit_event_request_parses_transient_true() {
        let body = serde_json::json!({
            "event_type": "SlidePresenterPing",
            "payload": {"timestamp": 123},
            "transient": true,
        });
        let req: EmitEventRequest = serde_json::from_value(body).unwrap();
        assert!(req.transient);
        assert_eq!(req.event_type, "SlidePresenterPing");
    }

    #[test]
    fn emit_event_request_transient_defaults_to_false() {
        let body = serde_json::json!({
            "event_type": "Anything",
            "payload": {},
        });
        let req: EmitEventRequest = serde_json::from_value(body).unwrap();
        assert!(
            !req.transient,
            "omitted transient must default to false so existing callers persist"
        );
    }
}
