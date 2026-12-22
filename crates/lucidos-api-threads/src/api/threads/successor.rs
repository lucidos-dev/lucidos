use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::chat::chat_submit;
use crate::api::error::ApiError;
use crate::api::AppState;
use crate::api::ChatRequest;
use crate::core::store::thread_link;
use crate::core::subprocess_origin::SubprocessOrigin;
use crate::engine::context_ceiling::{
    pending_ceiling_handoff, withdraw_ceiling_handoff, CeilingHandoff, ContextCeiling, Withdrawal,
};
use crate::engine::event_bus::BusEvent;
use crate::engine::handoff_estimate::{
    cache_warmth, card_verdict, record_checkpoint, CacheWarmth, CardVerdict, CheckpointRun,
    FloorRungs, HandoffVerdict,
};
use crate::engine::handoff_state::{
    handoff_brief, last_applied_summary, missing_narrative_sections, narrative_opening,
    pending_successor_request, record_handoff, resolve_implementer, BriefCause, HandoffBlock,
    HandoffRecord, ImplementerRequest, NewHandoff, ThreadContext, HANDOFF_REQUEST,
};
use crate::engine::pending_handoff::Implementer;
use crate::engine::thread_events::HandoffRequest;
use crate::engine::thread_events::{
    EventMeta, HandoffOpening, MessageOrigin, SessionStart, ThreadEvent,
};
use crate::runtime::intelligence_ladder::{self, IntelligenceRung};

fn parse_thread_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|e| ApiError::bad_request(format!("Invalid thread id: {e}")))
}

#[derive(Debug, Serialize)]
pub(in crate::api) struct ThreadContextResponse {
    #[serde(flatten)]
    context: ThreadContext,
    implementer: Option<Implementer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    card: Option<CardVerdict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    handoff: Option<HandoffVerdict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ceiling_handoff: Option<CeilingHandoff>,
}

#[derive(Debug, Default, Deserialize)]
pub(in crate::api) struct CheckpointFields {
    #[serde(default)]
    checkpoint: Option<String>,
    #[serde(default)]
    progress: Option<String>,
}

impl CheckpointFields {
    fn run(&self) -> Result<Option<CheckpointRun>, ApiError> {
        match (self.checkpoint.as_deref(), self.progress.as_deref()) {
            (None, None) => Ok(None),
            (None, Some(_)) => Err(ApiError::bad_request("A `progress` needs a `checkpoint`.")),
            (Some(name), progress) => CheckpointRun::parse(name, progress)
                .map(Some)
                .map_err(ApiError::bad_request),
        }
    }
}

async fn context_row(
    state: &AppState,
    thread_id: Uuid,
) -> Result<(bool, Option<String>), ApiError> {
    sqlx::query_as(
        "SELECT is_coding_agent, coding_agent FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(ApiError::db)?
    .ok_or_else(|| ApiError::not_found(format!("Thread {thread_id} does not exist")))
}

pub(in crate::api) async fn thread_context(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
) -> Result<Json<ThreadContextResponse>, ApiError> {
    let thread_id = parse_thread_id(&thread_id)?;
    let (is_coding_agent, coding_agent) = context_row(&state, thread_id).await?;
    let read_context = async {
        crate::engine::handoff_state::thread_context(&state.pool, thread_id)
            .await
            .map_err(ApiError::db)
    };
    let (context, implementer, card, ceiling_handoff) = if is_coding_agent {
        let read_card = async {
            let (context, implementer) = tokio::try_join!(
                read_context,
                thread_implementer(&state.engine, thread_id, coding_agent.as_deref()),
            )?;
            let card = card_verdict(
                &state.pool,
                thread_id,
                &context,
                implementer.reasoning_effort.as_deref(),
            )
            .await
            .map_err(ApiError::db)?;
            Ok((context, Some(implementer), card))
        };
        let read_ceiling_handoff = async {
            pending_ceiling_handoff(&state.pool, thread_id)
                .await
                .map_err(ApiError::db)
        };
        let ((context, implementer, card), ceiling_handoff) =
            tokio::try_join!(read_card, read_ceiling_handoff)?;
        (context, implementer, card, ceiling_handoff)
    } else {
        (read_context.await?, None, None, None)
    };
    Ok(Json(ThreadContextResponse {
        context,
        implementer,
        card,
        handoff: None,
        ceiling_handoff,
    }))
}

#[derive(Debug, Serialize)]
pub(in crate::api) struct WithdrawResponse {
    ceiling: ContextCeiling,
}

/// INVARIANT: *Return to the old session* on a pending ceiling handoff: a person only.
/// It raises the thread's ceiling past the session's size, then withdraws the
/// handoff, so the next input resumes the old session.
pub(in crate::api) async fn withdraw_successor(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<WithdrawResponse>, ApiError> {
    let thread_id = parse_thread_id(&thread_id)?;
    let actor = crate::api::actor::require_user_actor(&headers, &state.pool, None).await?;
    context_row(&state, thread_id).await?;
    let outcome = withdraw_ceiling_handoff(
        &state.engine.event_bus,
        &state.engine.agent_sessions,
        super::context_ceiling::ceiling_setter(&headers),
        thread_id,
        EventMeta::with_actor(Some(actor)),
    )
    .await
    .map_err(|e| ApiError::internal(format!("Could not withdraw the handoff: {e}")))?;
    match outcome {
        Withdrawal::Withdrawn(tokens) => Ok(Json(WithdrawResponse {
            ceiling: ContextCeiling::Tokens(tokens),
        })),
        Withdrawal::NeedsAPerson => Err(refusal(
            StatusCode::FORBIDDEN,
            "withdraw-needs-a-person",
            "Only a person returns a thread to its old session. Ask the user.",
        )),
        Withdrawal::NoCeilingHandoff => Err(refusal(
            StatusCode::CONFLICT,
            "no-ceiling-handoff",
            "The thread has no ceiling handoff waiting to start.",
        )),
        Withdrawal::CannotRaise => Err(refusal(
            StatusCode::CONFLICT,
            "ceiling-cannot-rise",
            "The session is larger than its context window lets a ceiling rise to. It hands off.",
        )),
        Withdrawal::Starting => Err(refusal(
            StatusCode::CONFLICT,
            "handoff-starting",
            "The successor session is already starting.",
        )),
    }
}

pub(in crate::api) async fn decline_successor_offer(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let thread_id = parse_thread_id(&thread_id)?;
    let actor = crate::api::actor::require_user_actor(&headers, &state.pool, None).await?;
    let (is_coding_agent, _) = context_row(&state, thread_id).await?;
    if !is_coding_agent {
        return Err(refusal(
            StatusCode::BAD_REQUEST,
            "not-coding-agent",
            "Only a coding-agent thread has a Successor card.",
        ));
    }
    hand_off_candidate(&state, thread_id, true).await?;
    let input_tokens = crate::engine::handoff_state::thread_context(&state.pool, thread_id)
        .await
        .map_err(ApiError::db)?
        .input_tokens
        .ok_or_else(|| {
            refusal(
                StatusCode::CONFLICT,
                "no-context-reading",
                "The thread has made no model call yet, so it holds no card to decline.",
            )
        })?;
    state
        .engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::SuccessorOfferDeclined { input_tokens },
            meta: EventMeta::with_actor(Some(actor)),
        })
        .await
        .map_err(|e| ApiError::internal(format!("Could not record the decline: {e}")))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub(in crate::api) struct CheckpointRequest {
    name: String,
    #[serde(default)]
    progress: Option<String>,
    #[serde(default)]
    offered: bool,
    #[serde(default)]
    default_floor: bool,
}

async fn floor_rungs(state: &AppState, thread_id: Uuid) -> Result<FloorRungs, ApiError> {
    let surface = crate::runtime::intelligence_ladder::LadderSurface::from(
        state
            .engine
            .thread_coding_agent(thread_id)
            .await
            .map_err(ApiError::db)?
            .agent_id(),
    );
    let ladder = intelligence_ladder::load_with_registry(
        &state.pool,
        state.engine.agent_registry(),
        &state.engine.model_routes(),
        surface,
    )
    .await;
    let thread = match state
        .engine
        .cc_thread_runs_on(thread_id)
        .await
        .map_err(ApiError::db)?
    {
        (Some(model), Some(effort)) => Some(IntelligenceRung::new(&model, &effort)),
        _ => None,
    };
    let registry = state.engine.agent_registry();
    let refused = |agent_id: &crate::runtime::AgentId, model: &str| {
        registry.is_model_refused(agent_id, model)
    };
    let mut rungs = FloorRungs::on_ladder(&ladder, thread.as_ref(), refused);
    rungs.other_backends = intelligence_ladder::other_backend_ladders_with_registry(
        &state.pool,
        &state.engine.model_routes(),
        registry,
        &ladder,
    )
    .await
    .iter()
    .filter_map(|other| {
        crate::engine::handoff_estimate::OtherBackendRungs::on_ladder(other, refused)
    })
    .collect();
    Ok(rungs)
}

pub(in crate::api) async fn record_handoff_checkpoint(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<CheckpointRequest>,
) -> Result<Json<ThreadContextResponse>, ApiError> {
    let thread_id = parse_thread_id(&thread_id)?;
    let actor = crate::api::actor::require_user_actor(&headers, &state.pool, None).await?;
    let run = CheckpointRun::parse(&request.name, request.progress.as_deref())
        .map_err(ApiError::bad_request)?;
    let (is_coding_agent, coding_agent) = context_row(&state, thread_id).await?;
    if !is_coding_agent {
        return Err(refusal(
            StatusCode::BAD_REQUEST,
            "not-coding-agent",
            "Only a coding-agent thread runs handoff checkpoints.",
        ));
    }
    if let SubprocessOrigin::Subprocess {
        source_thread_id, ..
    } = crate::core::subprocess_origin::subprocess_origin(&headers)
    {
        if source_thread_id != Some(thread_id) {
            return Err(refusal(
                StatusCode::FORBIDDEN,
                "not-your-thread",
                "A thread records only its own checkpoints. Run `lucidos successor offer` in that thread.",
            ));
        }
    }
    let floor = match request.default_floor {
        true => Some(floor_rungs(&state, thread_id).await?),
        false => None,
    };
    let verdict = record_checkpoint(
        &state.engine.event_bus,
        &state.pool,
        thread_id,
        &run,
        request.offered,
        floor,
        Some(actor),
    )
    .await
    .map_err(|e| ApiError::internal(format!("Could not record the checkpoint: {e}")))?;
    let context = crate::engine::handoff_state::thread_context(&state.pool, thread_id)
        .await
        .map_err(ApiError::db)?;
    Ok(Json(ThreadContextResponse {
        context,
        implementer: Some(
            thread_implementer(&state.engine, thread_id, coding_agent.as_deref()).await?,
        ),
        card: None,
        handoff: Some(verdict),
        ceiling_handoff: None,
    }))
}

async fn thread_implementer(
    engine: &crate::engine::LucidosEngine,
    thread_id: Uuid,
    coding_agent: Option<&str>,
) -> Result<Implementer, ApiError> {
    let coding_agent = engine
        .agent_registry()
        .parse_stored_agent(coding_agent)
        .map_err(ApiError::bad_request)?;
    let (model, reasoning_effort) = engine
        .cc_thread_runs_on(thread_id)
        .await
        .map_err(ApiError::db)?;
    Ok(Implementer {
        coding_agent,
        model,
        reasoning_effort,
    })
}

#[derive(Debug, Deserialize)]
pub(in crate::api) struct SuccessorRequest {
    #[serde(default)]
    narrative: String,
    #[serde(flatten)]
    implementer: ImplementerRequest,
    #[serde(flatten)]
    checkpoint: CheckpointFields,
}

#[derive(Debug, Deserialize)]
pub(in crate::api) struct ContinueRequest {
    #[serde(default)]
    message: Option<String>,
    #[serde(flatten)]
    implementer: ImplementerRequest,
}

#[derive(Debug, Serialize)]
pub(in crate::api) struct SuccessorResponse {
    implementer: Implementer,
    starts: SessionStart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(in crate::api) enum HandoffPath {
    Narrative,
    Brief,
}

impl HandoffPath {
    fn of(warmth: CacheWarmth, blocking_policy: Option<&'static str>) -> Self {
        match (warmth, blocking_policy) {
            (CacheWarmth::Warm, None) => Self::Narrative,
            _ => Self::Brief,
        }
    }
}

#[derive(Debug, Serialize)]
pub(in crate::api) struct ContinueResponse {
    path: HandoffPath,
    #[serde(flatten)]
    successor: Option<SuccessorResponse>,
}

#[derive(sqlx::FromRow)]
struct HandingOffThread {
    is_coding_agent: bool,
    coding_agent: Option<String>,
    status: String,
    title: Option<String>,
}

fn refusal(status: StatusCode, reason: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::new(status, message).with_reason(reason)
}

enum Opening {
    Narrative {
        narrative: String,
        request: Option<HandoffRequest>,
    },
    Brief {
        cause: BriefCause,
        request: Option<HandoffRequest>,
    },
}

struct HandoffStart {
    thread_id: Uuid,
    opening: Opening,
    implementer: ImplementerRequest,
    picked_by_agent: bool,
    checkpoint: Option<CheckpointRun>,
}

/// INVARIANT: The thread, once it may hand off: the refusals every handoff shares.
/// `require_idle` is the composer's: a stale tap must not hand off a thread
/// whose turn has started since. A failed turn has ended too, and a provider
/// block leaves its thread `failed`. The agent's own handoff runs inside its
/// turn by design.
async fn hand_off_candidate(
    state: &AppState,
    thread_id: Uuid,
    require_idle: bool,
) -> Result<(HandingOffThread, String), ApiError> {
    let pool = &state.pool;
    let thread: HandingOffThread = sqlx::query_as(
        "SELECT is_coding_agent, coding_agent, status, \
                COALESCE(title, LEFT(first_message, 80)) AS title \
         FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await
    .map_err(ApiError::db)?
    .ok_or_else(|| ApiError::not_found(format!("Thread {thread_id} does not exist")))?;
    let title = thread
        .title
        .clone()
        .unwrap_or_else(|| "the thread".to_string());
    if !thread.is_coding_agent {
        return Err(refusal(
            StatusCode::BAD_REQUEST,
            "not-coding-agent",
            format!("\"{title}\" is not a coding-agent thread, so it has no successor session."),
        ));
    }
    if require_idle && !matches!(thread.status.as_str(), "idle" | "failed") {
        return Err(refusal(
            StatusCode::CONFLICT,
            "thread-busy",
            format!("\"{title}\" is working. Continue once it is idle."),
        ));
    }
    let block = crate::engine::handoff_state::handoff_block(pool, thread_id)
        .await
        .map_err(ApiError::db)?;
    if let Some(block) = block {
        return Err(block_refusal(state, block, &title));
    }
    if crate::engine::pending_handoff::pending_handoff(pool, thread_id)
        .await
        .map_err(ApiError::db)?
        .is_some()
    {
        return Err(already_handing_off(&title));
    }
    Ok((thread, title))
}

fn block_refusal(state: &AppState, block: HandoffBlock, title: &str) -> ApiError {
    let (reason, message) = match block {
        HandoffBlock::LegacySuccessor(successor) => (
            "already-handed-off",
            format!(
                "\"{title}\" already continued in [its legacy successor thread]({}).",
                thread_link(&state.engine.workspace_name(), successor)
            ),
        ),
        HandoffBlock::Archived => (
            "archived",
            format!("\"{title}\" is archived. Restore it with Move to Current before handing off."),
        ),
        HandoffBlock::LaneEnded => (
            "lane-ended",
            format!("\"{title}\" resolved a landing batch that has ended. Apply any pending source changes again to start a new landing batch."),
        ),
        HandoffBlock::Applying => (
            "applying",
            format!("\"{title}\" is applying its change. Hand off once the apply ends."),
        ),
        HandoffBlock::AwaitingLanding => (
            "awaiting-landing",
            format!(
                "\"{title}\" has a change waiting in the landing lane. Hand off once it lands."
            ),
        ),
    };
    refusal(StatusCode::CONFLICT, reason, message)
}

fn already_handing_off(title: &str) -> ApiError {
    refusal(
        StatusCode::CONFLICT,
        "handoff-pending",
        format!("\"{title}\" already handed off. Its successor session starts once the current turn ends."),
    )
}

fn caller_is_the_agent(headers: &HeaderMap, thread_id: Uuid) -> Result<bool, ApiError> {
    match crate::core::subprocess_origin::subprocess_origin(headers) {
        SubprocessOrigin::Subprocess {
            source_thread_id, ..
        } if source_thread_id != Some(thread_id) => Err(refusal(
            StatusCode::FORBIDDEN,
            "not-your-thread",
            "A thread can hand off only itself. Run `lucidos successor start` in the thread that continues.",
        )),
        SubprocessOrigin::Subprocess { .. } => Ok(true),
        SubprocessOrigin::NotSubprocess => Ok(false),
    }
}

pub(in crate::api) async fn spawn_successor(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<SuccessorRequest>,
) -> Result<Json<SuccessorResponse>, ApiError> {
    let thread_id = parse_thread_id(&thread_id)?;
    let checkpoint = request.checkpoint.run()?;
    let missing = missing_narrative_sections(&request.narrative);
    if !missing.is_empty() {
        return Err(refusal(
            StatusCode::BAD_REQUEST,
            "narrative-incomplete",
            format!(
                "The handoff narrative lacks these sections: {}. Add a heading for each, then try again.",
                missing.join(", ")
            ),
        ));
    }
    let pending = pending_successor_request(&state.pool, thread_id)
        .await
        .map_err(ApiError::db)?
        .unwrap_or_default();
    let picked_by_agent = request.implementer.is_explicit();
    let implementer = if picked_by_agent {
        request.implementer
    } else {
        pending.implementer
    };
    hand_off(
        &state,
        &headers,
        HandoffStart {
            thread_id,
            opening: Opening::Narrative {
                narrative: request.narrative,
                request: pending.request,
            },
            implementer,
            picked_by_agent,
            checkpoint,
        },
    )
    .await
    .map(Json)
}

pub(in crate::api) async fn continue_in_successor(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<ContinueRequest>,
) -> Result<Json<ContinueResponse>, ApiError> {
    let thread_id = parse_thread_id(&thread_id)?;
    let actor = crate::api::actor::require_user_actor(&headers, &state.pool, None).await?;
    if caller_is_the_agent(&headers, thread_id)? {
        return Err(refusal(
            StatusCode::FORBIDDEN,
            "agent-caller",
            "Continue is the user's card. An agent hands off with `lucidos successor start`.",
        ));
    }
    let message = request
        .message
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    let typed = message.clone().map(|message| HandoffRequest {
        message,
        by: actor.clone(),
    });
    let (thread, _) = hand_off_candidate(&state, thread_id, true).await?;
    let implementer = resolve_implementer(
        state.engine.agent_registry(),
        &thread_implementer(&state.engine, thread_id, thread.coding_agent.as_deref()).await?,
        &request.implementer,
    )
    .map_err(|e| refusal(StatusCode::BAD_REQUEST, "implementer-not-offered", e))?;
    state
        .engine
        .coding_agent_runtime(implementer.coding_agent)
        .map_err(|error| {
            refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "runtime-unavailable",
                error,
            )
        })?;
    let blocking_policy =
        crate::engine::ports::agent_session::blocking_policy(&state.pool, thread_id).await;
    let path = HandoffPath::of(
        cache_warmth(&state.pool, thread_id)
            .await
            .map_err(ApiError::db)?,
        blocking_policy,
    );
    let successor = match path {
        HandoffPath::Brief => Some(
            hand_off(
                &state,
                &headers,
                HandoffStart {
                    thread_id,
                    opening: Opening::Brief {
                        cause: blocking_policy.map_or(BriefCause::CacheCold, |policy| {
                            BriefCause::ProviderBlocked { policy }
                        }),
                        request: typed,
                    },
                    implementer: request.implementer,
                    picked_by_agent: false,
                    checkpoint: None,
                },
            )
            .await?,
        ),
        HandoffPath::Narrative => {
            request_narrative(
                &state,
                &headers,
                thread_id,
                actor,
                message,
                request.implementer,
            )
            .await?;
            None
        }
    };
    Ok(Json(ContinueResponse { path, successor }))
}

async fn request_narrative(
    state: &AppState,
    headers: &HeaderMap,
    thread_id: Uuid,
    actor: MessageOrigin,
    message: Option<String>,
    implementer: ImplementerRequest,
) -> Result<(), ApiError> {
    state
        .engine
        .event_bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::SuccessorRequested {
                message,
                coding_agent: implementer.coding_agent,
                coding_agent_model: implementer.coding_agent_model,
                reasoning_effort: implementer.reasoning_effort,
            },
            meta: EventMeta::with_actor(Some(actor.clone())),
        })
        .await
        .map_err(|e| ApiError::internal(format!("Could not record the request: {e}")))?;
    let device_id = match &actor {
        MessageOrigin::Device { device_id } => Some(device_id.clone()),
        _ => None,
    };
    let ask: ChatRequest = serde_json::from_value(serde_json::json!({
        "message": HANDOFF_REQUEST,
        "mode": actor.mode(),
        "use_coding_agent": true,
        "thread_id": thread_id.to_string(),
        "device_id": device_id,
    }))
    .map_err(|e| ApiError::internal(format!("Could not build the handoff request: {e}")))?;
    chat_submit(State(state.clone()), headers.clone(), Json(ask))
        .await
        .map(|_ack| ())
}

async fn hand_off(
    state: &AppState,
    headers: &HeaderMap,
    start: HandoffStart,
) -> Result<SuccessorResponse, ApiError> {
    let HandoffStart {
        thread_id,
        opening,
        implementer: requested,
        picked_by_agent,
        checkpoint,
    } = start;
    let engine = &state.engine;
    let pool = &state.pool;

    let from_agent = caller_is_the_agent(headers, thread_id)?;
    let (thread, title) =
        hand_off_candidate(state, thread_id, matches!(opening, Opening::Brief { .. })).await?;
    let implementer = resolve_implementer(
        state.engine.agent_registry(),
        &thread_implementer(&state.engine, thread_id, thread.coding_agent.as_deref()).await?,
        &requested,
    )
    .map_err(|e| refusal(StatusCode::BAD_REQUEST, "implementer-not-offered", e))?;
    engine
        .coding_agent_runtime(implementer.coding_agent)
        .map_err(|error| {
            refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "runtime-unavailable",
                error,
            )
        })?;
    if from_agent && picked_by_agent {
        crate::api_shared::refuse_off_ladder(
            state,
            crate::runtime::intelligence_ladder::LadderSurface::from(
                implementer.coding_agent.agent_id(),
            ),
            implementer.model.as_deref(),
            implementer.reasoning_effort.as_deref(),
            None,
        )
        .await?;
    }

    let (kind, message, request) = match opening {
        Opening::Narrative { narrative, request } => (
            HandoffOpening::Narrative,
            narrative_opening(checkpoint.as_ref().map(|c| c.name.as_str()), &narrative),
            request,
        ),
        Opening::Brief { cause, request } => (
            HandoffOpening::Brief,
            handoff_brief(
                thread_id,
                cause,
                request.is_some(),
                last_applied_summary(pool, thread_id).await.as_deref(),
            ),
            request,
        ),
    };
    let crossing = crate::engine::context_ceiling::past_ceiling(pool, thread_id)
        .await
        .map_err(ApiError::db)?;
    let cut_short = if crossing.is_some() && from_agent && kind == HandoffOpening::Narrative {
        match crate::engine::context_ceiling::reentry_cut_turn_short(pool, thread_id).await {
            Ok(cut) => cut,
            Err(e) => {
                log_legacy!(
                    "[Successor] Could not read ceiling delivery for {}: {}",
                    thread_id,
                    e
                );
                false
            }
        }
    } else {
        false
    };
    let (cause, starts) = crate::engine::handoff_state::cause_and_start(
        crossing.is_some(),
        checkpoint.is_some(),
        request.is_some(),
        from_agent,
        cut_short,
    );
    let handoff = NewHandoff {
        opening: kind,
        message: engine.still_running(thread_id).await.after(message),
        checkpoint: checkpoint.as_ref().map(|c| c.name.as_str().to_string()),
        progress: checkpoint
            .as_ref()
            .and_then(|c| c.progress)
            .map(|p| p.to_string()),
        implementer: implementer.clone(),
        request,
        cause,
        starts,
        crossing,
    };
    let meta = EventMeta::with_actor(crate::api::actor::user_actor(headers, None));
    let record = record_handoff(&engine.event_bus, thread_id, handoff, meta)
        .await
        .map_err(|e| ApiError::internal(format!("Could not record the handoff: {e}")))?;
    match record {
        HandoffRecord::Recorded => {}
        HandoffRecord::Pending => return Err(already_handing_off(&title)),
        HandoffRecord::CeilingLifted => {
            return Err(refusal(
                StatusCode::CONFLICT,
                "ceiling-lifted",
                "A person raised this thread's context ceiling while it handed off. \
                 Hand off again if you still mean to.",
            ))
        }
    }
    engine
        .chat_port()
        .expect("chat port registered")
        .start_successor_session(engine, thread_id);

    Ok(SuccessorResponse {
        implementer,
        starts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::CodingAgent;
    use crate::test_support::{
        boot_mock_engine, seed_coding_thread, setup_test_db, teardown_test_db, test_state,
    };
    use sqlx::PgPool;

    include!("../../engine/handoff_estimate_capture_test.rs");

    #[tokio::test]
    async fn thread_context_prices_the_capture_not_the_implementer_model() {
        let (pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_mock_engine(&db).await;
        let thread_id = seed_coding_thread(&engine.event_bus, None).await;
        calls(&pool, thread_id, "claude-opus-5-5", 400_000).await;
        engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id,
                event: ThreadEvent::CodingAgentSettingsChanged {
                    model: Some("unpriced-local-model".into()),
                    reasoning_effort: Some("high".into()),
                    coding_agent: CodingAgent::ClaudeCode,
                    cc_session_id: None,
                    claude_config_dir: None,
                    claude_config_dir_explicit: None,
                },
                meta: EventMeta::default(),
            })
            .await
            .unwrap();

        let state = test_state(engine.clone(), workspace.path().into()).await;
        let Json(response) = thread_context(State(state), Path(thread_id.to_string()))
            .await
            .unwrap();
        let implementer = response.implementer.unwrap();
        assert_eq!(implementer.model.as_deref(), Some("unpriced-local-model"));
        assert_eq!(implementer.reasoning_effort.as_deref(), Some("high"));
        assert!(response.card.expect("the captured model has a price").warm);

        drop(engine);
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn pi_next_is_not_a_successor_implementer() {
        let (pool, db) = setup_test_db().await;
        let (engine, _workspace) = boot_mock_engine(&db).await;
        let thread_id = Uuid::new_v4();

        let legacy = thread_implementer(&engine, thread_id, None).await.unwrap();
        assert_eq!(legacy.coding_agent, CodingAgent::ClaudeCode);
        assert!(thread_implementer(&engine, thread_id, Some("pi-next"))
            .await
            .is_err());

        drop(engine);
        pool.close().await;
        teardown_test_db(&db).await;
    }
}
