use sqlx::PgPool;

use super::agent_registry::AgentRegistry;
use super::CodingAgent;
use crate::core::preference_catalog as prefs;
use crate::llm::model_registry::{self, ModelRegistry};
use lucidos_core::runtime::AgentId;

pub use crate::llm::intelligence_rungs::{
    rung_estimates, EstimatedPair, IntelligenceRung, LadderSurface, RungEstimates, SurfacePair,
    SurfacePairs,
};

use super::chat_ladder_policy::{automatic_chat_model, chat_route_effort};
pub use super::chat_ladder_policy::{chat_joining_intelligence_rung, ChatOffer, ModelRoutes};
pub use super::intelligence_ladder_policy::{
    assemble, climbs, copied_from_chat, effective_ladder, fallback_effort, fill_pick, is_offered,
    sorted_by_intelligence, Band, CodingAgentOffer, DefaultImplementer, IntelligenceLadder,
    LongPromptShare, OnIntelligenceRung, ServedIntelligenceRung, SurfaceOffer,
};
pub(crate) use super::intelligence_ladder_policy::{
    drops_context_variant, is_estimated, model_default_effort, model_run_by, runs_same_model,
    shipped_on,
};
#[cfg(test)]
use super::intelligence_ladder_policy::{
    estimate_for, steps_of, COST_STEPS_PER_DOUBLING, TIME_STEPS_PER_DOUBLING,
};
use super::intelligence_ladder_policy::{other_coding_agents, LONG_PROMPT_TOKENS};
#[cfg(test)]
use crate::llm::{intelligence_rungs::CONTEXT_VARIANT, model_prices, model_registry::ProviderKind};
#[cfg(test)]
use std::collections::HashMap;

impl ChatOffer {
    pub async fn load(pool: &PgPool, routes: ModelRoutes) -> Self {
        let labels = crate::core::ModelStore::list(pool)
            .await
            .inspect_err(|e| log_legacy!("[IntelligenceLadder] reading model labels failed: {e}"))
            .unwrap_or_default()
            .into_iter()
            .map(|m| (m.id, m.label))
            .collect();
        let mut unavailable_routes = std::collections::HashSet::new();
        let mut checked_routes = std::collections::HashSet::new();
        let entries: Vec<_> = routes
            .registry
            .read()
            .expect("model registry lock")
            .iter()
            .flat_map(|(model, row)| {
                row.routes
                    .iter()
                    .cloned()
                    .map(|route| (model.clone(), route))
                    .collect::<Vec<_>>()
            })
            .collect();
        if let Some(provider) = &routes.provider {
            let checks = entries
                .into_iter()
                .filter(|(model, route)| {
                    routes.configured.contains(&route.provider)
                        && checked_routes.insert((route.provider, model.clone()))
                })
                .map(|(model, route)| async move {
                    let available = provider
                        .route_available(route.provider, &model, &route.wire_id)
                        .await;
                    (model, route, available)
                });
            for (model, route, available) in futures::future::join_all(checks).await {
                match available {
                    Ok(true) => {}
                    Ok(false) => {
                        unavailable_routes.insert((route.provider, model));
                    }
                    Err(e) => {
                        log_legacy!(
                            "[IntelligenceLadder] availability unknown for {}: {e}",
                            route.wire_id
                        );
                        // INVARIANT: An unreadable listing is unknown. Keep configured-route
                        // eligibility; only an authoritative refusal removes it.
                    }
                }
            }
        }
        Self {
            routes,
            labels,
            unavailable_routes,
        }
    }
}

pub async fn default_implementer(pool: &PgPool, agent: CodingAgent) -> Option<DefaultImplementer> {
    let stored = match agent {
        CodingAgent::Pi => DefaultImplementer {
            model: prefs::MODEL_PI.read(pool).await,
            effort: Some(prefs::REASONING_PI.read(pool).await),
        },
        CodingAgent::ClaudeCode => DefaultImplementer {
            model: prefs::MODEL_CLAUDE_CODE.read(pool).await,
            effort: Some(prefs::REASONING_CLAUDE_CODE.read(pool).await),
        },
        CodingAgent::Codex => DefaultImplementer {
            model: prefs::MODEL_CODEX.read(pool).await,
            effort: Some(prefs::REASONING_CODEX.read(pool).await),
        },
    };
    offered_default(agent, stored)
}

/// Read and validate the default implementer (model + effort) for `agent_id`
/// using the preference keys and validators declared by its registered driver.
pub async fn default_implementer_with_registry(
    pool: &PgPool,
    registry: &AgentRegistry,
    agent_id: &AgentId,
) -> Option<DefaultImplementer> {
    let driver = registry.get(agent_id)?;
    let model_spec = prefs::spec(driver.default_model_pref_key())?;
    let effort_spec = prefs::spec(driver.default_effort_pref_key())?;
    let model = crate::core::preferences::read_pref_text(pool, model_spec).await;
    let effort = crate::core::preferences::read_pref_text(pool, effort_spec).await;
    if let Err(e) = driver.validate_model_id(&model) {
        log_legacy!("[IntelligenceLadder] ignoring the default implementer: {e}");
        return None;
    }
    let effort = Some(effort).filter(|effort| {
        driver
            .validate_effort(Some(&model), Some(effort))
            .inspect_err(|e| log_legacy!("[IntelligenceLadder] ignoring the default effort: {e}"))
            .is_ok()
    });
    Some(DefaultImplementer { model, effort })
}

fn offered_default(agent: CodingAgent, stored: DefaultImplementer) -> Option<DefaultImplementer> {
    if let Err(e) = super::validate_coding_agent_model_id(agent, &stored.model) {
        log_legacy!("[IntelligenceLadder] ignoring the default implementer: {e}");
        return None;
    }
    let effort = stored.effort.filter(|effort| {
        super::validate_coding_agent_effort(agent, Some(&stored.model), Some(effort))
            .inspect_err(|e| log_legacy!("[IntelligenceLadder] ignoring the default effort: {e}"))
            .is_ok()
    });
    Some(DefaultImplementer {
        model: stored.model,
        effort,
    })
}

/// INVARIANT: Resolve automatic defaults without rewriting owner preferences or thread pins.
pub async fn default_chat_selection(pool: &PgPool, offer: &ChatOffer) -> DefaultImplementer {
    let registry = &offer.routes.registry;
    let stored = prefs::CHAT_MODEL.stored(pool).await;
    let provider_default = offer.routes.provider.as_ref().map(|p| p.default_model());
    let pinned = stored.or_else(|| {
        provider_default
            .filter(|m| *m != prefs::CHAT_MODEL.default_text())
            .map(str::to_string)
    });
    let automatic = pinned.is_none();
    let model = match pinned {
        Some(model) => model,
        None => automatic_chat_model(offer, prefs::CHAT_MODEL.default_text()),
    };
    let effort = chat_effort_for(pool, registry, &model)
        .await
        .or_else(|| automatic.then(|| "medium".to_string()));
    let effort = chat_route_effort(offer, &model, effort);
    DefaultImplementer { model, effort }
}

async fn chat_effort_for(pool: &PgPool, registry: &ModelRegistry, model: &str) -> Option<String> {
    match crate::core::PreferenceStore::user_chat_effort(pool, model).await {
        Some(effort) => Some(effort),
        None => model_registry::default_effort(registry, model).map(str::to_string),
    }
}

async fn fill_chat_pick(
    pool: &PgPool,
    offer: &ChatOffer,
    model: Option<&str>,
    effort: Option<&str>,
) -> (Option<String>, Option<String>) {
    if model.is_none() {
        let default = default_chat_selection(pool, offer).await;
        return (
            Some(default.model),
            effort.map(str::to_string).or(default.effort),
        );
    }
    let model = model.expect("model provided").to_string();
    let effort = match effort {
        Some(effort) => Some(effort.to_string()),
        None => chat_effort_for(pool, &offer.routes.registry, &model).await,
    };
    (Some(model), effort)
}

const LONG_PROMPT_WINDOW_DAYS: i32 = 30;

pub(crate) async fn measure_long_prompt_share(pool: &PgPool) -> Option<f64> {
    sqlx::query_scalar::<_, Option<f64>>(
        "SELECT (count(*) FILTER (WHERE (payload->'usage'->>'input_tokens')::bigint > $1))::float8 \
                / NULLIF(count(*), 0) \
         FROM events \
         WHERE event_type = 'ContextCaptured' \
           AND created > now() - make_interval(days => $2) \
           AND payload->>'producer' = 'claude_code'",
    )
    .bind(LONG_PROMPT_TOKENS)
    .bind(LONG_PROMPT_WINDOW_DAYS)
    .fetch_one(pool)
    .await
    .inspect_err(|e| log_legacy!("[IntelligenceLadder] measuring the long-prompt share failed: {e}"))
    .ok()
    .flatten()
}

const MEASURED_SHARE_TTL: std::time::Duration = std::time::Duration::from_secs(3600);

static MEASURED_SHARE: std::sync::Mutex<Option<(std::time::Instant, Option<f64>)>> =
    std::sync::Mutex::new(None);

async fn measured_long_prompt_share(pool: &PgPool) -> Option<f64> {
    let cached = *MEASURED_SHARE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, share)) = cached.filter(|(at, _)| at.elapsed() < MEASURED_SHARE_TTL) {
        return share;
    }
    let share = measure_long_prompt_share(pool).await;
    *MEASURED_SHARE.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((std::time::Instant::now(), share));
    share
}

pub async fn long_prompt_share(pool: &PgPool) -> LongPromptShare {
    let measured = measured_long_prompt_share(pool).await;
    let set = prefs::LONG_PROMPT_SHARE
        .read(pool)
        .await
        .and_then(|v| v.parse::<f64>().ok())
        .map(|percent| percent / 100.0);
    LongPromptShare {
        effective: set.or(measured).unwrap_or(0.0),
        set,
        measured,
        line_tokens: LONG_PROMPT_TOKENS,
    }
}

async fn default_coding_intelligence_rung(
    pool: &PgPool,
    agent: CodingAgent,
) -> Option<IntelligenceRung> {
    default_implementer(pool, agent)
        .await
        .and_then(|d| d.intelligence_rung())
}

pub async fn load(
    pool: &PgPool,
    routes: &ModelRoutes,
    surface: LadderSurface,
) -> IntelligenceLadder {
    load_resolved(pool, routes, surface, None).await
}

pub async fn load_with_registry(
    pool: &PgPool,
    routes: &ModelRoutes,
    registry: &AgentRegistry,
    surface: LadderSurface,
) -> IntelligenceLadder {
    load_resolved_with_registry(pool, routes, registry, surface, None).await
}

pub async fn load_with_reference(
    pool: &PgPool,
    routes: &ModelRoutes,
    surface: LadderSurface,
    reference: Option<IntelligenceRung>,
) -> IntelligenceLadder {
    load_resolved(pool, routes, surface, Some(reference)).await
}

pub async fn load_with_reference_and_registry(
    pool: &PgPool,
    routes: &ModelRoutes,
    registry: &AgentRegistry,
    surface: LadderSurface,
    reference: Option<IntelligenceRung>,
) -> IntelligenceLadder {
    load_resolved_with_registry(pool, routes, registry, surface, Some(reference)).await
}

async fn load_resolved_with_registry(
    pool: &PgPool,
    routes: &ModelRoutes,
    registry: &AgentRegistry,
    surface: LadderSurface,
    reference: Option<Option<IntelligenceRung>>,
) -> IntelligenceLadder {
    let agent_id = surface.coding_agent().map(CodingAgent::agent_id);
    let uses_workspace_routes = agent_id
        .as_ref()
        .is_some_and(|id| registry.uses_workspace_provider_routes(id));
    let workspace_routed_offer = if uses_workspace_routes {
        let agent = surface.coding_agent().expect("coding surface");
        Some(WorkspaceRoutedAgentOffer {
            agent,
            chat: ChatOffer::load(pool, routes.clone()).await,
        })
    } else {
        None
    };
    let chat_offer = if surface.coding_agent().is_none() {
        Some(ChatOffer::load(pool, routes.clone()).await)
    } else {
        None
    };
    let default = match (&chat_offer, &agent_id) {
        (Some(offer), _) => default_chat_selection(pool, offer)
            .await
            .intelligence_rung(),
        (None, Some(id)) => default_implementer_with_registry(pool, registry, id)
            .await
            .and_then(|d| d.intelligence_rung()),
        (None, None) => None,
    };
    let reference = match reference {
        Some(reference) => reference,
        None => match default.as_ref().filter(|pair| is_estimated(surface, pair)) {
            Some(pair) => Some(pair.clone()),
            None => default_implementer_with_registry(pool, registry, registry.legacy_default_id())
                .await
                .and_then(|d| d.intelligence_rung()),
        },
    };
    let override_value = match &agent_id {
        Some(id) => match registry.ladder_pref_key(id) {
            Some(key) => crate::core::preferences::read_pref_optional(pool, key).await,
            None => surface.override_pref().read(pool).await,
        },
        None => surface.override_pref().read(pool).await,
    };
    if let Some(offer) = workspace_routed_offer {
        return assemble(
            surface,
            &offer,
            override_value.as_deref(),
            default,
            reference,
            Some(long_prompt_share(pool).await),
        );
    }
    match chat_offer {
        Some(offer) => assemble(
            surface,
            &offer,
            override_value.as_deref(),
            default,
            reference,
            None,
        ),
        None => assemble(
            surface,
            &CodingAgentOffer(surface.coding_agent().expect("coding surface")),
            override_value.as_deref(),
            default,
            reference,
            Some(long_prompt_share(pool).await),
        ),
    }
}

struct WorkspaceRoutedAgentOffer {
    agent: CodingAgent,
    chat: ChatOffer,
}

impl SurfaceOffer for WorkspaceRoutedAgentOffer {
    fn offers(&self, model: &str, effort: &str) -> bool {
        is_offered(self.agent, model, effort)
    }

    fn available(&self, model: &str, effort: &str) -> bool {
        self.offers(model, effort) && self.chat.available(model, effort)
    }

    fn label(&self, model: &str) -> String {
        CodingAgentOffer(self.agent).label(model)
    }

    fn is_free(&self, _model: &str) -> bool {
        false
    }
}

async fn load_resolved(
    pool: &PgPool,
    routes: &ModelRoutes,
    surface: LadderSurface,
    reference: Option<Option<IntelligenceRung>>,
) -> IntelligenceLadder {
    let pi_offer = if surface == LadderSurface::Pi {
        Some(PiOffer(ChatOffer::load(pool, routes.clone()).await))
    } else {
        None
    };
    let chat_offer = if surface.coding_agent().is_none() {
        Some(ChatOffer::load(pool, routes.clone()).await)
    } else {
        None
    };
    let default = match &chat_offer {
        Some(offer) => default_chat_selection(pool, offer)
            .await
            .intelligence_rung(),
        None => {
            default_coding_intelligence_rung(pool, surface.coding_agent().expect("coding surface"))
                .await
        }
    };
    let reference = match reference {
        Some(reference) => reference,
        None => match default.as_ref().filter(|pair| is_estimated(surface, pair)) {
            Some(pair) => Some(pair.clone()),
            None => default_coding_intelligence_rung(pool, CodingAgent::ClaudeCode).await,
        },
    };
    let override_value = surface.override_pref().read(pool).await;
    if let Some(offer) = pi_offer {
        return assemble(
            surface,
            &offer,
            override_value.as_deref(),
            default,
            reference,
            Some(long_prompt_share(pool).await),
        );
    }
    match chat_offer {
        Some(offer) => assemble(
            surface,
            &offer,
            override_value.as_deref(),
            default,
            reference,
            None,
        ),
        None => assemble(
            surface,
            &CodingAgentOffer(surface.coding_agent().expect("coding surface")),
            override_value.as_deref(),
            default,
            reference,
            Some(long_prompt_share(pool).await),
        ),
    }
}

struct PiOffer(ChatOffer);

impl SurfaceOffer for PiOffer {
    fn offers(&self, model: &str, effort: &str) -> bool {
        is_offered(CodingAgent::Pi, model, effort)
    }

    fn available(&self, model: &str, effort: &str) -> bool {
        self.offers(model, effort) && self.0.available(model, effort)
    }

    fn label(&self, model: &str) -> String {
        CodingAgentOffer(CodingAgent::Pi).label(model)
    }

    fn is_free(&self, _model: &str) -> bool {
        false
    }
}

pub async fn other_backend_ladders_with_registry(
    pool: &PgPool,
    routes: &ModelRoutes,
    registry: &AgentRegistry,
    current: &IntelligenceLadder,
) -> Vec<IntelligenceLadder> {
    let Some(agent) = current.coding_agent else {
        return Vec::new();
    };
    let installed = registry.installed_coding_agents(pool, routes).await;
    let mut ladders = Vec::new();
    for other in other_coding_agents(agent, |a| installed.contains(&a)) {
        if let Ok(surface) = LadderSurface::try_from(other) {
            ladders.push(
                load_with_reference_and_registry(
                    pool,
                    routes,
                    registry,
                    surface,
                    current.reference.clone(),
                )
                .await,
            );
        }
    }
    ladders
}

pub fn is_refused_with_registry(registry: &AgentRegistry, agent: CodingAgent, model: &str) -> bool {
    registry.is_model_refused(&agent.agent_id(), model)
}

pub const OFF_LADDER_REASON: &str = "off-intelligence-ladder";

pub async fn check_agent_pick_with_registry(
    pool: &PgPool,
    routes: &ModelRoutes,
    registry: &AgentRegistry,
    surface: LadderSurface,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<(), String> {
    if model.is_none() && effort.is_none() {
        return Ok(());
    }
    let filled = match surface.coding_agent() {
        Some(agent) => {
            let default =
                default_implementer_with_registry(pool, registry, &agent.agent_id()).await;
            fill_pick(
                agent,
                model.map(str::to_string),
                effort.map(str::to_string),
                default.as_ref(),
                |m| model_default_effort(agent, &routes.registry, m),
            )
        }
        None => {
            fill_chat_pick(
                pool,
                &ChatOffer::load(pool, routes.clone()).await,
                model,
                effort,
            )
            .await
        }
    };
    let ladder = load_with_registry(pool, routes, registry, surface).await;
    match filled {
        (Some(model), Some(effort)) => ladder
            .check_runnable_pick(&IntelligenceRung::new(&model, &effort), |agent, m| {
                is_refused_with_registry(registry, agent, m)
            }),
        _ => Err(format!(
            "A pick on the {} intelligence ladder names both a model and an effort. {}",
            surface.display_name(),
            ladder.intelligence_rung_list()
        )),
    }
}

pub async fn check_agent_pick(
    pool: &PgPool,
    routes: &ModelRoutes,
    surface: LadderSurface,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<(), String> {
    if model.is_none() && effort.is_none() {
        return Ok(());
    }
    let filled = match surface.coding_agent() {
        Some(agent) => {
            let default = default_implementer(pool, agent).await;
            fill_pick(
                agent,
                model.map(str::to_string),
                effort.map(str::to_string),
                default.as_ref(),
                |m| model_default_effort(agent, &routes.registry, m),
            )
        }
        None => {
            fill_chat_pick(
                pool,
                &ChatOffer::load(pool, routes.clone()).await,
                model,
                effort,
            )
            .await
        }
    };
    let ladder = load(pool, routes, surface).await;
    let is_refused = |agent: CodingAgent, model: &str| {
        matches!(agent, CodingAgent::ClaudeCode)
            && crate::llm::coding_agent_models::is_cc_model_refused(model)
    };
    match filled {
        (Some(model), Some(effort)) => {
            ladder.check_runnable_pick(&IntelligenceRung::new(&model, &effort), is_refused)
        }
        _ => Err(format!(
            "A pick on the {} intelligence ladder names both a model and an effort. {}",
            surface.display_name(),
            ladder.intelligence_rung_list()
        )),
    }
}

#[cfg(test)]
#[path = "intelligence_ladder_tests.rs"]
pub(crate) mod tests;
