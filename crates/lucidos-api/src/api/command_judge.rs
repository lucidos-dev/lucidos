use super::*;
use crate::core::prefs;
use crate::engine::aux_purpose::{judge_suggestion, Reach};
use crate::engine::question_park_sql::{oldest_waiting_judge_gate, WaitingJudgeGate};
use crate::engine::thread_events::permission::JudgeSuggestion;
use crate::llm::ProviderKind;

#[derive(Deserialize)]
pub(super) struct CommandJudgeChange {
    model: String,
    #[serde(default)]
    reasoning_effort: Option<String>,
    /// The provider a card showed beside the model. A tap switches only while
    /// that provider still routes the model.
    #[serde(default)]
    provider: Option<ProviderKind>,
}

#[derive(Serialize)]
struct StaleOffer {
    error: String,
    offer: Option<JudgeSuggestion>,
}

/// INVARIANT: Change the command judge in one transaction. A card's tap names the
/// provider it showed; when the route moved since, nothing changes and the
/// answer carries the current offer.
pub(super) async fn set_command_judge(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(change): Json<CommandJudgeChange>,
) -> Result<Response, ApiError> {
    let key = prefs::MODEL_COMMAND_JUDGE.key();
    super::settings::require_owner_for_human_only_preference(
        &headers,
        key,
        state.engine.agent_registry(),
    )?;
    let actor = super::settings::preference_write_actor(
        &headers,
        &state.pool,
        &state.engine.event_bus,
        key,
        None,
    )
    .await?;
    let model = change.model.trim();
    if model.is_empty() {
        return Err(ApiError::bad_request("model is required"));
    }
    if let Some(shown) = change.provider {
        let registry = state.engine.model_registry();
        let reach = Reach::configured_on(state.engine.current_provider().as_ref());
        let routed = Reach::route(&reach, registry, model).map(|route| route.provider);
        if routed != Some(shown) {
            let current = prefs::MODEL_COMMAND_JUDGE.stored(&state.pool).await;
            let offer = judge_suggestion(registry, &reach, current.as_deref());
            let body = StaleOffer {
                error: format!("{model} is no longer routed through {}", shown.label()),
                offer,
            };
            return Ok((StatusCode::CONFLICT, Json(body)).into_response());
        }
    }
    let reasoning = change.reasoning_effort.as_deref().map(str::trim);
    crate::core::PreferenceStore::set_command_judge(
        &state.pool,
        &state.engine.event_bus,
        model,
        reasoning.filter(|effort| !effort.is_empty()),
        actor,
    )
    .await
    .map_err(|error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("The command judge did not change: {error}"),
        )
    })?;
    Ok(ApiResult::ok().into_response())
}

/// The card a judge-failing notification's tap opens: the oldest one still
/// waiting with a judge-failure notice, or `null` when none waits.
pub(super) async fn waiting_judge_gate(
    State(state): State<AppState>,
) -> Result<Json<Option<WaitingJudgeGate>>, ApiError> {
    oldest_waiting_judge_gate(&state.pool)
        .await
        .map(Json)
        .map_err(|error| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Could not look up a card waiting on the command judge: {error}"),
            )
        })
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/command-judge", put(set_command_judge))
        .route("/command-judge/waiting-gate", get(waiting_judge_gate))
}

#[cfg(test)]
#[path = "command_judge_tests.rs"]
mod tests;
