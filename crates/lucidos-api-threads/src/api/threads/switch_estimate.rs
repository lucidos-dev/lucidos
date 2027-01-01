use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::api::error::ApiError;
use crate::api::AppState;
use crate::engine::switch_estimate::{
    last_turn_settings, switch_estimate, SwitchEstimate, SwitchSubject, SwitchTarget,
};
use crate::runtime::AgentRegistry;

#[derive(Debug, Deserialize)]
pub(in crate::api) struct SwitchEstimateQuery {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
}

pub(in crate::api) async fn get_switch_estimate(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
    Query(query): Query<SwitchEstimateQuery>,
) -> Result<Json<SwitchEstimate>, ApiError> {
    let thread_id = Uuid::parse_str(&thread_id)
        .map_err(|e| ApiError::bad_request(format!("Invalid thread id: {e}")))?;
    let (is_coding_agent, coding_agent): (bool, Option<String>) = sqlx::query_as(
        "SELECT is_coding_agent, coding_agent FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(ApiError::db)?
    .ok_or_else(|| ApiError::not_found(format!("Thread {thread_id} does not exist")))?;
    let subject = switch_subject(
        state.engine.agent_registry(),
        is_coding_agent,
        coding_agent.as_deref(),
    )?;
    let target = SwitchTarget {
        model: query.model.filter(|m| !m.is_empty()),
        effort: query.effort.filter(|e| !e.is_empty()),
    };
    let current = match subject {
        SwitchSubject::CodingAgent(_) => state
            .engine
            .cc_thread_runs_on(thread_id)
            .await
            .map_err(ApiError::db)?,
        SwitchSubject::LucidosAgent => last_turn_settings(&state.pool, thread_id)
            .await
            .map_err(ApiError::db)?,
    };
    switch_estimate(
        &state.pool,
        state.engine.agent_registry(),
        thread_id,
        subject,
        current,
        &target,
    )
    .await
    .map(Json)
    .map_err(ApiError::db)
}

fn switch_subject(
    registry: &AgentRegistry,
    is_coding_agent: bool,
    recorded: Option<&str>,
) -> Result<SwitchSubject, ApiError> {
    if is_coding_agent {
        registry
            .parse_stored_agent(recorded)
            .map(SwitchSubject::CodingAgent)
            .map_err(ApiError::bad_request)
    } else {
        Ok(SwitchSubject::LucidosAgent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_next_has_no_switch_estimate() {
        let registry = AgentRegistry::test_builtin();
        assert!(matches!(
            switch_subject(&registry, true, None).unwrap(),
            SwitchSubject::CodingAgent(agent)
                if agent.as_str() == registry.legacy_default_id().as_str()
        ));
        assert!(switch_subject(&registry, true, Some("pi-next")).is_err());
    }
}
