use axum::{
    extract::{Query, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};

use super::actor::{owner_attestation, require_user_actor, OwnerAttestation};
use super::error::ApiError;
use super::owner_door::unattested;
use super::permission_requests::{
    calling_agent_thread, ladder_ask, ladder_breadth, permission_required, prepare, restore_spent,
    spend_live_once, LADDER_BREADTH,
};
use super::workspace_operations::OPERATION_NOT_SENT;
use super::{ApiResult, AppState};
use crate::engine::permission::{thread_user, Action};
use crate::engine::thread_events::MessageOrigin;
use crate::runtime::chat_ladder;
use crate::runtime::intelligence_ladder::{
    self, IntelligenceLadder, IntelligenceRung, LadderSurface,
};
use crate::runtime::CodingAgent;

#[derive(Debug, Deserialize)]
pub(super) struct LadderQuery {
    #[serde(default)]
    surface: Option<LadderSurface>,
    #[serde(default)]
    coding_agent: Option<CodingAgent>,
    #[serde(default)]
    thread_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct CurrentIntelligenceRung {
    model: String,
    effort: String,
    position: Option<usize>,
}

#[derive(Debug, Serialize)]
pub(super) struct LadderResponse {
    #[serde(flatten)]
    ladder: IntelligenceLadder,
    current: Option<CurrentIntelligenceRung>,
    other_backend_ladders: Vec<IntelligenceLadder>,
}

fn validate_surface(
    registry: &crate::runtime::AgentRegistry,
    surface: LadderSurface,
) -> Result<LadderSurface, ApiError> {
    if let Some(id) = surface.coding_agent_id() {
        if registry.get(id).is_none() {
            return Err(ApiError::bad_request(format!(
                "Unknown intelligence ladder surface '{}'",
                id.as_str()
            )));
        }
    }
    Ok(surface)
}

async fn intelligence_ladder_route(
    State(state): State<AppState>,
    Query(query): Query<LadderQuery>,
) -> Result<Json<LadderResponse>, ApiError> {
    let thread_id = super::parse_optional_uuid(query.thread_id.as_deref())
        .map_err(|_| ApiError::bad_request("thread_id is not a uuid"))?;
    let surface = match thread_id {
        Some(tid) => LadderSurface::from(
            state
                .engine
                .thread_coding_agent(tid)
                .await
                .map_err(ApiError::db)?
                .agent_id(),
        ),
        None => match (query.surface, query.coding_agent) {
            (Some(surface), _) => validate_surface(state.engine.agent_registry(), surface)?,
            (None, Some(agent)) => LadderSurface::from(agent.agent_id()),
            (None, None) => {
                LadderSurface::from(state.engine.agent_registry().legacy_default_id().clone())
            }
        },
    };
    Ok(Json(read_ladder(&state, surface, thread_id).await))
}

pub(super) async fn read_ladder(
    state: &AppState,
    surface: LadderSurface,
    thread_id: Option<uuid::Uuid>,
) -> LadderResponse {
    let ladder = intelligence_ladder::load_with_registry(
        &state.pool,
        &state.engine.agent_registry,
        &state.engine.model_routes(),
        surface,
    )
    .await;
    let current = match thread_id {
        Some(tid) => match state.engine.cc_thread_settings(tid).await {
            (Some(model), Some(effort)) => Some(CurrentIntelligenceRung {
                position: ladder.position_of(&IntelligenceRung::new(&model, &effort)),
                model,
                effort,
            }),
            _ => None,
        },
        None => None,
    };
    let other_backend_ladders = if thread_id.is_some() {
        intelligence_ladder::other_backend_ladders_with_registry(
            &state.pool,
            &state.engine.model_routes(),
            &state.engine.agent_registry,
            &ladder,
        )
        .await
    } else {
        Vec::new()
    };
    LadderResponse {
        ladder,
        current,
        other_backend_ladders,
    }
}

pub(crate) use lucidos_engine::api_shared::is_agent_caller;

pub(crate) enum LadderEditGate {
    Act {
        actor: MessageOrigin,
        spent: Option<SpentOnce>,
    },
    NeedsPermission(uuid::Uuid),
}

pub(crate) struct SpentOnce {
    thread: uuid::Uuid,
    permission: uuid::Uuid,
}

impl SpentOnce {
    pub(crate) async fn restore(self, state: &AppState) -> Result<(), ApiError> {
        restore_spent(&state.engine.event_bus, self.thread, self.permission).await
    }
}

pub(crate) async fn ladder_edit_gate(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<LadderEditGate, ApiError> {
    let actor = require_user_actor(headers, &state.pool, None).await?;
    // INVARIANT: an owning-agent act already spent the owner's grant in its
    // source workspace, and only a verified act from the creator scopes it.
    if crate::api_shared::owning_agent().is_some() {
        return Ok(LadderEditGate::Act { actor, spent: None });
    }
    match owner_attestation(headers) {
        OwnerAttestation::Owner => Ok(LadderEditGate::Act { actor, spent: None }),
        OwnerAttestation::Agent => {
            let caller = calling_agent_thread(headers)?;
            let user = thread_user(caller);
            let bus = &state.engine.event_bus;
            Ok(
                match spend_live_once(bus, &user, Action::EditIntelligenceLadder, LADDER_BREADTH)
                    .await
                {
                    Some(once) => LadderEditGate::Act {
                        actor,
                        spent: once.map(|permission| SpentOnce {
                            thread: caller,
                            permission,
                        }),
                    },
                    None => LadderEditGate::NeedsPermission(caller),
                },
            )
        }
        OwnerAttestation::Unattested => Err(unattested()),
    }
}

async fn gated_edit<T, F, Fut>(
    state: &AppState,
    headers: &HeaderMap,
    reason: &str,
    edit: F,
) -> Result<Response, ApiError>
where
    T: Serialize,
    F: FnOnce(MessageOrigin) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    match ladder_edit_gate(state, headers).await? {
        LadderEditGate::Act { actor, spent } => {
            // Local and routed edits share one engine. Serialize their read, validation and save.
            static EDIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
            let result = {
                let _guard = EDIT.lock().await;
                edit(actor).await
            };
            match result {
                Ok(done) => Ok(Json(done).into_response()),
                Err(refusal) => {
                    if let Some(spent) = spent {
                        spent.restore(state).await?;
                    }
                    Err(ApiError::bad_request(refusal))
                }
            }
        }
        LadderEditGate::NeedsPermission(caller) => ask_to_edit_ladder(state, caller, reason).await,
    }
}

pub(crate) async fn ask_to_edit_ladder(
    state: &AppState,
    caller: uuid::Uuid,
    reason: &str,
) -> Result<Response, ApiError> {
    let request_id = prepare(&state.engine.event_bus, caller, ladder_ask(None, reason)?).await?;
    Ok(permission_required(&request_id))
}

/// What the source engine does with an agent's ladder edit routed to
/// another workspace, before it forwards anything.
pub(crate) enum RoutedLadderEdit {
    /// A grant for that workspace paid. An Allow once names its permission.
    Forward(Option<uuid::Uuid>),
    /// No grant: the owner's card is prepared, and this reply names it.
    Asked(Response),
}

/// Spend the caller's grant to edit `workspace`'s ladders, or ask for one.
/// A grant for this workspace's own ladders, or another's, never pays.
pub(crate) async fn routed_ladder_edit_grant(
    state: &AppState,
    caller: uuid::Uuid,
    workspace: &str,
    reason: &str,
) -> Result<RoutedLadderEdit, ApiError> {
    let bus = &state.engine.event_bus;
    let breadth = ladder_breadth(Some(workspace))?;
    let action = Action::EditIntelligenceLadder;
    if let Some(once) = spend_live_once(bus, &thread_user(caller), action, &breadth).await {
        return Ok(RoutedLadderEdit::Forward(once));
    }
    let request_id = prepare(bus, caller, ladder_ask(Some(workspace), reason)?).await?;
    Ok(RoutedLadderEdit::Asked(permission_required(&request_id)))
}

/// Give the Allow once back when the target refused the edit. A server
/// error leaves the outcome uncertain, so it keeps the grant spent.
pub(crate) async fn settle_routed_ladder_edit(
    state: &AppState,
    caller: uuid::Uuid,
    once: Option<uuid::Uuid>,
    status: axum::http::StatusCode,
    body: &[u8],
) -> Result<(), ApiError> {
    let Some(permission) = once else {
        return Ok(());
    };
    let declined = status.is_success()
        && serde_json::from_slice::<serde_json::Value>(body)
            .is_ok_and(|reply| reply["success"] == serde_json::Value::Bool(false));
    if status.is_client_error() || declined {
        restore_spent(&state.engine.event_bus, caller, permission).await?;
    }
    Ok(())
}

/// Give the Allow once back when the edit never left this engine. Any other
/// failure may have reached the target, so it keeps the grant spent.
pub(crate) async fn restore_unsent_routed_ladder_edit(
    state: &AppState,
    caller: uuid::Uuid,
    once: Option<uuid::Uuid>,
    error: &ApiError,
) -> Result<(), ApiError> {
    match once {
        Some(permission) if error.reason == Some(OPERATION_NOT_SENT) => {
            restore_spent(&state.engine.event_bus, caller, permission).await
        }
        _ => Ok(()),
    }
}

#[derive(Debug, Serialize)]
struct IntelligenceRungsNowOn {
    #[serde(rename = "rungs")]
    intelligence_rungs: Vec<IntelligenceRung>,
}

impl From<Vec<IntelligenceRung>> for IntelligenceRungsNowOn {
    fn from(intelligence_rungs: Vec<IntelligenceRung>) -> Self {
        Self { intelligence_rungs }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct SurfaceEditRequest {
    surface: LadderSurface,
    #[serde(default)]
    reason: String,
}

async fn copy_from_chat_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SurfaceEditRequest>,
) -> Result<Response, ApiError> {
    let surface = validate_surface(state.engine.agent_registry(), request.surface)?;
    gated_edit(&state, &headers, &request.reason, |actor| async {
        chat_ladder::copy_chat_ladder_to(
            &state.pool,
            &state.engine.event_bus,
            state.engine.agent_registry(),
            &state.engine.model_routes(),
            surface,
            Some(actor),
        )
        .await
        .map(IntelligenceRungsNowOn::from)
    })
    .await
}

async fn reset_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SurfaceEditRequest>,
) -> Result<Response, ApiError> {
    let surface = validate_surface(state.engine.agent_registry(), request.surface)?;
    gated_edit(&state, &headers, &request.reason, |actor| async {
        chat_ladder::reset_ladder(
            &state.pool,
            &state.engine.event_bus,
            state.engine.agent_registry(),
            surface,
            actor,
        )
        .await
        .map(|()| ApiResult::ok().0)
    })
    .await
}

async fn sort_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SurfaceEditRequest>,
) -> Result<Response, ApiError> {
    let surface = validate_surface(state.engine.agent_registry(), request.surface)?;
    gated_edit(&state, &headers, &request.reason, |actor| async {
        chat_ladder::sort_ladder(
            &state.pool,
            &state.engine.event_bus,
            state.engine.agent_registry(),
            &state.engine.model_routes(),
            surface,
            Some(actor),
        )
        .await
        .map(IntelligenceRungsNowOn::from)
    })
    .await
}

#[derive(Debug, Deserialize)]
struct IntelligenceRungEditRequest {
    surface: LadderSurface,
    #[serde(flatten)]
    intelligence_rung: IntelligenceRung,
    #[serde(default)]
    reason: String,
}

async fn set_default_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<IntelligenceRungEditRequest>,
) -> Result<Response, ApiError> {
    let surface = validate_surface(state.engine.agent_registry(), request.surface)?;
    gated_edit(&state, &headers, &request.reason, |actor| async {
        chat_ladder::set_default_intelligence_rung(
            &state.pool,
            &state.engine.event_bus,
            state.engine.agent_registry(),
            &state.engine.model_routes(),
            surface,
            &request.intelligence_rung,
            actor,
        )
        .await
        .map(|()| ApiResult::ok().0)
    })
    .await
}

async fn toggle_route<const ON: bool>(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<IntelligenceRungEditRequest>,
) -> Result<Response, ApiError> {
    let surface = validate_surface(state.engine.agent_registry(), request.surface)?;
    gated_edit(&state, &headers, &request.reason, |actor| async {
        chat_ladder::set_intelligence_rungs(
            &state.pool,
            &state.engine.event_bus,
            state.engine.agent_registry(),
            &state.engine.model_routes(),
            surface,
            if ON {
                chat_ladder::IntelligenceRungChange::On(request.intelligence_rung)
            } else {
                chat_ladder::IntelligenceRungChange::Off(request.intelligence_rung)
            },
            Some(actor),
        )
        .await
        .map(IntelligenceRungsNowOn::from)
    })
    .await
}

#[derive(Debug, Deserialize)]
struct SetIntelligenceRungsRequest {
    surface: LadderSurface,
    #[serde(rename = "rungs")]
    intelligence_rungs: Vec<IntelligenceRung>,
    #[serde(default)]
    reason: String,
}

async fn set_intelligence_rungs_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SetIntelligenceRungsRequest>,
) -> Result<Response, ApiError> {
    let surface = validate_surface(state.engine.agent_registry(), request.surface)?;
    gated_edit(&state, &headers, &request.reason, |actor| async {
        chat_ladder::set_intelligence_rungs(
            &state.pool,
            &state.engine.event_bus,
            state.engine.agent_registry(),
            &state.engine.model_routes(),
            surface,
            chat_ladder::IntelligenceRungChange::Set(request.intelligence_rungs),
            Some(actor),
        )
        .await
        .map(IntelligenceRungsNowOn::from)
    })
    .await
}

#[derive(Debug, Deserialize)]
struct RemoveModelRequest {
    surface: LadderSurface,
    model: String,
    #[serde(default)]
    reason: String,
}

async fn remove_model_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<RemoveModelRequest>,
) -> Result<Response, ApiError> {
    let surface = validate_surface(state.engine.agent_registry(), request.surface)?;
    gated_edit(&state, &headers, &request.reason, |actor| async {
        chat_ladder::remove_model_from_ladder(
            &state.pool,
            &state.engine.event_bus,
            state.engine.agent_registry(),
            &state.engine.model_routes(),
            surface,
            &request.model,
            Some(actor),
        )
        .await
        .map(IntelligenceRungsNowOn::from)
    })
    .await
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/intelligence-ladder", get(intelligence_ladder_route))
        .route(
            "/intelligence-ladder/copy-from-chat",
            post(copy_from_chat_route),
        )
        .route("/intelligence-ladder/reset", post(reset_route))
        .route("/intelligence-ladder/turn-on", post(toggle_route::<true>))
        .route("/intelligence-ladder/turn-off", post(toggle_route::<false>))
        .route("/intelligence-ladder/sort", post(sort_route))
        .route("/intelligence-ladder/default", post(set_default_route))
        .route(
            "/intelligence-ladder/rungs",
            post(set_intelligence_rungs_route),
        )
        .route(
            "/intelligence-ladder/remove-model",
            post(remove_model_route),
        )
        .route(
            "/coding-agent/intelligence-ladder",
            get(intelligence_ladder_route),
        )
}

#[cfg(test)]
#[path = "intelligence_ladder_tests.rs"]
mod tests;
