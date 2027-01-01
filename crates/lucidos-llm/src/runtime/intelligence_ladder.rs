use std::sync::Arc;

use sqlx::PgPool;

use super::AgentLadderCatalog;
use crate::core::preference_catalog as prefs;
use crate::llm::coding_agent_models::CcMenuOption;
use crate::llm::model_registry::{self, ModelRegistry, ProviderKind};
use lucidos_events::core::coding_agent::AgentId;

pub use crate::llm::intelligence_rungs::{
    rung_estimates, EstimatedPair, IntelligenceRung, LadderSurface, RungEstimates, SurfacePair,
    SurfacePairs,
};

use super::chat_ladder_policy::{automatic_chat_model, automatic_route, chat_route_effort};
pub use super::chat_ladder_policy::{chat_joining_intelligence_rung, ChatOffer, ModelRoutes};
pub use super::intelligence_ladder_policy::{
    assemble, climbs, copied_from_chat, drops_context_variant, effective_ladder, fallback_effort,
    fill_pick, is_offered, model_default_effort, model_run_by, runs_same_model,
    sorted_by_intelligence, Band, CodingAgentOffer, DefaultImplementer, IntelligenceLadder,
    LongPromptShare, OnIntelligenceRung, ServedIntelligenceRung, SurfaceOffer,
};
#[cfg(test)]
use super::intelligence_ladder_policy::{
    estimate_for, steps_of, COST_STEPS_PER_DOUBLING, TIME_STEPS_PER_DOUBLING,
};
pub(crate) use super::intelligence_ladder_policy::{is_estimated, shipped_on};
use super::intelligence_ladder_policy::{other_coding_agents, LONG_PROMPT_TOKENS};
#[cfg(test)]
use crate::llm::{intelligence_rungs::CONTEXT_VARIANT, model_prices};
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

/// Read and validate the default implementer (model + effort) for `agent_id`
/// using the preference keys and validators declared by its registered driver.
pub async fn default_implementer_with_registry(
    pool: &PgPool,
    registry: &dyn AgentLadderCatalog,
    agent_id: &AgentId,
) -> Option<DefaultImplementer> {
    let model_pref_key = registry.default_model_pref_key(agent_id)?;
    let effort_pref_key = registry.default_effort_pref_key(agent_id)?;
    let merged = registry.merged_pref_specs();
    let model_spec = prefs::spec_in(merged, model_pref_key)?;
    let effort_spec = prefs::spec_in(merged, effort_pref_key)?;
    let model = crate::core::preferences::read_pref_text(pool, model_spec).await;
    let effort = crate::core::preferences::read_pref_text(pool, effort_spec).await;
    if let Some(offered) = offered_default_with_registry(
        registry,
        agent_id,
        DefaultImplementer {
            model,
            effort: Some(effort),
        },
    ) {
        return Some(offered);
    }
    let crate::core::preference_catalog::PrefDefault::Value(shipped_model) = model_spec.default
    else {
        return None;
    };
    let shipped_effort = match effort_spec.default {
        crate::core::preference_catalog::PrefDefault::Value(effort) => Some(effort.to_string()),
        _ => None,
    };
    offered_default_with_registry(
        registry,
        agent_id,
        DefaultImplementer {
            model: shipped_model.to_string(),
            effort: shipped_effort,
        },
    )
}

fn offered_default_with_registry(
    registry: &dyn AgentLadderCatalog,
    agent_id: &AgentId,
    stored: DefaultImplementer,
) -> Option<DefaultImplementer> {
    if !registry.has_agent(agent_id) {
        return None;
    }
    if let Err(e) = registry.validate_model_id(agent_id, &stored.model) {
        log_legacy!("[IntelligenceLadder] ignoring the default implementer: {e}");
        return None;
    }
    let effort = stored
        .effort
        .and_then(|effort| registry.clamp_default_effort(agent_id, &stored.model, &effort))
        .filter(|effort| {
            registry
                .validate_effort(agent_id, Some(&stored.model), Some(effort))
                .inspect_err(|e| {
                    log_legacy!("[IntelligenceLadder] ignoring the default effort: {e}")
                })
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
    let effort = chat_route_effort(offer, &model, effort, None);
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
    provider: Option<ProviderKind>,
) -> (Option<String>, Option<String>) {
    if model.is_none() {
        let default = default_chat_selection(pool, offer).await;
        let effort = match effort {
            Some(effort) => Some(effort.to_string()),
            None if provider.is_some() => chat_route_effort(
                offer,
                &default.model,
                chat_effort_for(pool, &offer.routes.registry, &default.model)
                    .await
                    .or(default.effort),
                provider,
            ),
            None => default.effort,
        };
        return (Some(default.model), effort);
    }
    let model = model.expect("model provided").to_string();
    let effort = match effort {
        Some(effort) => Some(effort.to_string()),
        None => chat_route_effort(
            offer,
            &model,
            chat_effort_for(pool, &offer.routes.registry, &model).await,
            provider,
        ),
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

pub async fn load(
    pool: &PgPool,
    routes: &ModelRoutes,
    surface: LadderSurface,
) -> IntelligenceLadder {
    load_resolved(pool, routes, surface, None).await
}

pub async fn load_with_registry(
    pool: &PgPool,
    registry: &dyn AgentLadderCatalog,
    routes: &ModelRoutes,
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
    registry: &dyn AgentLadderCatalog,
    surface: LadderSurface,
    reference: Option<IntelligenceRung>,
) -> IntelligenceLadder {
    load_resolved_with_registry(pool, routes, registry, surface, Some(reference)).await
}

async fn load_resolved_with_registry(
    pool: &PgPool,
    routes: &ModelRoutes,
    registry: &dyn AgentLadderCatalog,
    surface: LadderSurface,
    reference: Option<Option<IntelligenceRung>>,
) -> IntelligenceLadder {
    let agent_id = surface.coding_agent_id().cloned();
    let uses_workspace_routes = agent_id
        .as_ref()
        .is_some_and(|id| registry.uses_workspace_provider_routes(id));
    let workspace_routed_offer = if uses_workspace_routes {
        let id = agent_id.clone().expect("coding surface");
        Some(WorkspaceRoutedAgentOffer {
            agent: CodingAgentOffer {
                registry,
                agent_id: id,
            },
            chat: ChatOffer::load(pool, routes.clone()).await,
        })
    } else {
        None
    };
    let chat_offer = if agent_id.is_none() {
        Some(ChatOffer::load(pool, routes.clone()).await)
    } else {
        None
    };
    let default = match (&chat_offer, &agent_id) {
        (Some(offer), _) => Some(default_chat_selection(pool, offer).await),
        (None, Some(id)) => default_implementer_with_registry(pool, registry, id).await,
        (None, None) => None,
    };
    let options = agent_id
        .as_ref()
        .map(|id| registry.model_options(id))
        .unwrap_or_else(|| Arc::from([]));
    let reference = match reference {
        Some(reference) => reference,
        None => match default
            .as_ref()
            .and_then(DefaultImplementer::intelligence_rung)
            .filter(|pair| is_estimated(&options, pair))
        {
            Some(pair) => Some(pair),
            None => default_implementer_with_registry(pool, registry, registry.legacy_default_id())
                .await
                .and_then(|d| d.intelligence_rung()),
        },
    };
    let override_value = match &agent_id {
        Some(id) => match registry.ladder_pref_key(id).filter(|k| !k.is_empty()) {
            Some(key) => crate::core::preferences::read_pref_optional(pool, key).await,
            None => None,
        },
        None => match surface {
            LadderSurface::Chat => prefs::INTELLIGENCE_LADDER_CHAT.read(pool).await,
            _ => None,
        },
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
        Some(offer) => assemble_chat(
            &offer,
            override_value.as_deref(),
            default.expect("a chat offer always has a default"),
            reference,
        ),
        None => {
            let offer = CodingAgentOffer {
                registry,
                agent_id: agent_id.expect("coding surface"),
            };
            assemble(
                surface,
                &offer,
                override_value.as_deref(),
                default,
                reference,
                Some(long_prompt_share(pool).await),
            )
        }
    }
}

struct WorkspaceRoutedAgentOffer<'a> {
    agent: CodingAgentOffer<'a>,
    chat: ChatOffer,
}

impl SurfaceOffer for WorkspaceRoutedAgentOffer<'_> {
    fn offers(&self, model: &str, effort: &str) -> bool {
        self.agent.offers(model, effort)
    }

    fn available(&self, model: &str, effort: &str) -> bool {
        self.agent.offers(model, effort) && self.chat.available(model, effort)
    }

    fn label(&self, model: &str) -> String {
        self.agent.label(model)
    }

    fn is_free(&self, _model: &str) -> bool {
        false
    }

    fn catalogue_intelligence_rungs(&self) -> Vec<IntelligenceRung> {
        self.agent
            .catalogue_intelligence_rungs()
            .into_iter()
            .filter(|pair| self.chat.available(&pair.model, &pair.effort))
            .collect()
    }

    fn effort_vocabulary(&self) -> &'static [&'static str] {
        self.agent.effort_vocabulary()
    }

    fn model_options(&self) -> Arc<[CcMenuOption]> {
        self.agent.model_options()
    }

    fn surface_display_name(&self) -> String {
        self.agent.surface_display_name()
    }
}

async fn load_resolved(
    pool: &PgPool,
    routes: &ModelRoutes,
    surface: LadderSurface,
    reference: Option<Option<IntelligenceRung>>,
) -> IntelligenceLadder {
    assert_eq!(
        surface,
        LadderSurface::Chat,
        "coding-agent ladders require load_with_registry"
    );
    let offer = ChatOffer::load(pool, routes.clone()).await;
    load_chat_with_offer(pool, &offer, reference).await
}

pub async fn load_chat_with_offer(
    pool: &PgPool,
    offer: &ChatOffer,
    reference: Option<Option<IntelligenceRung>>,
) -> IntelligenceLadder {
    let default = default_chat_selection(pool, offer).await;
    let reference = match reference {
        Some(reference) => reference,
        None => default
            .intelligence_rung()
            .filter(|pair| is_estimated(&[], pair)),
    };
    let override_value = prefs::INTELLIGENCE_LADDER_CHAT.read(pool).await;
    assemble_chat(offer, override_value.as_deref(), default, reference)
}

fn assemble_chat(
    offer: &ChatOffer,
    override_value: Option<&str>,
    default: DefaultImplementer,
    reference: Option<IntelligenceRung>,
) -> IntelligenceLadder {
    let automatic_trigger_model = trigger_defaults()
        .into_iter()
        .find(|model| offer.available_route(model).is_some())
        .map(str::to_owned)
        .unwrap_or_else(|| default.model.clone());
    let mut ladder = assemble(
        LadderSurface::Chat,
        offer,
        override_value,
        Some(default),
        reference,
        None,
    );
    ladder.automatic_trigger_model = Some(automatic_trigger_model);
    ladder
}

pub async fn other_backend_ladders_with_registry(
    pool: &PgPool,
    routes: &ModelRoutes,
    registry: &dyn AgentLadderCatalog,
    current: &IntelligenceLadder,
) -> Vec<IntelligenceLadder> {
    let Some(agent_id) = &current.coding_agent else {
        return Vec::new();
    };
    let installed = registry.installed_coding_agent_ids(pool, routes).await;
    let mut ladders = Vec::new();
    for other in other_coding_agents(registry, agent_id, |id| installed.contains(id)) {
        ladders.push(
            load_with_reference_and_registry(
                pool,
                routes,
                registry,
                LadderSurface::from(other),
                current.reference.clone(),
            )
            .await,
        );
    }
    ladders
}

pub fn is_refused_with_registry(
    registry: &dyn AgentLadderCatalog,
    agent_id: &AgentId,
    model: &str,
) -> bool {
    registry.is_model_refused(agent_id, model)
}

pub const OFF_LADDER_REASON: &str = "off-intelligence-ladder";

pub async fn check_agent_pick_with_registry(
    pool: &PgPool,
    routes: &ModelRoutes,
    registry: &dyn AgentLadderCatalog,
    surface: LadderSurface,
    model: Option<&str>,
    effort: Option<&str>,
    provider: Option<&str>,
) -> Result<(), String> {
    let Some(agent_id) = surface.coding_agent_id() else {
        return check_agent_pick(pool, routes, surface, model, effort, provider).await;
    };
    if model.is_none() && effort.is_none() {
        return Ok(());
    }
    let default = default_implementer_with_registry(pool, registry, agent_id).await;
    let filled = fill_pick(
        registry,
        agent_id,
        model.map(str::to_string),
        effort.map(str::to_string),
        default.as_ref(),
        |m| model_default_effort(registry, agent_id, &routes.registry, m),
    );
    let ladder = load_with_registry(pool, registry, routes, surface.clone()).await;
    match filled {
        (Some(model), Some(effort)) => ladder
            .check_runnable_pick(&IntelligenceRung::new(&model, &effort), |agent_id, m| {
                is_refused_with_registry(registry, agent_id, m)
            }),
        _ => Err(format!(
            "A pick on the {} intelligence ladder names both a model and an effort. {}",
            ladder.display_name,
            ladder.intelligence_rung_list()
        )),
    }
}

fn trigger_defaults() -> [&'static str; 2] {
    [prefs::TRIGGER_MODEL.default_text(), "claude-sonnet-5-5"]
}

pub async fn trigger_model_override(
    pool: &PgPool,
    registry: &ModelRegistry,
    is_configured: impl Fn(ProviderKind) -> bool,
    provider: Option<&dyn crate::llm::LlmProvider>,
    pinned: Option<&str>,
) -> Option<String> {
    if let Some(pinned) = pinned {
        return Some(pinned.to_string());
    }
    if let Some(stored) = prefs::TRIGGER_MODEL.stored_or_inherited(pool).await {
        return Some(stored);
    }
    for model in trigger_defaults() {
        let Some(route) = automatic_route(registry, model, &is_configured) else {
            continue;
        };
        if let Some(provider) = provider {
            match provider
                .route_available(route.provider, model, &route.wire_id)
                .await
            {
                Ok(false) => continue,
                Ok(true) => {}
                Err(e) => log_legacy!("[IntelligenceLadder] availability unknown for {model}: {e}"),
            }
        }
        return Some(model.to_owned());
    }
    None
}

pub fn trigger_update_needs_ladder_check(update: &serde_json::Value, continuing: bool) -> bool {
    ["model", "reasoning_effort", "provider"]
        .iter()
        .any(|key| update.get(key).is_some())
        || (continuing && update.get("continue_key").is_some())
}

pub async fn check_trigger_agent_pick(
    pool: &PgPool,
    routes: &ModelRoutes,
    model: Option<&str>,
    effort: Option<&str>,
    provider: Option<&str>,
    continuing: bool,
) -> Result<(), String> {
    if model.is_none() && effort.is_none() && provider.is_none() {
        return Ok(());
    }
    let model = trigger_model_override(
        pool,
        &routes.registry,
        |kind| routes.configured.contains(&kind),
        routes.provider.as_deref(),
        model,
    )
    .await;
    let provider = provider.filter(|provider| {
        ProviderKind::from_name(provider).is_some_and(|kind| {
            model.as_deref().is_some_and(|model| {
                model_registry::route_on(&routes.registry, model, kind).is_some()
            })
        })
    });
    if continuing {
        let model = model
            .as_deref()
            .ok_or("Pin a model for this continuing trigger's ladder pick.")?;
        let effort = effort.ok_or("A continuing trigger can inherit the thread's effort. Explicitly pin a reasoning effort on the ladder.")?;
        if provider.is_none() {
            // INVARIANT: The continuation key may match any thread, including one pinned to a different route.
            let incompatible =
                model_registry::routing_for(&routes.registry, model).and_then(|row| {
                    row.routes.into_iter().find(|route| {
                        routes.configured.contains(&route.provider)
                            && !crate::llm::reasoning::supported_efforts(
                                route.provider,
                                &route.wire_id,
                            )
                            .contains(&effort)
                    })
                });
            if let Some(route) = incompatible {
                return Err(format!("A continuing trigger can inherit '{}', which does not take {effort} for '{model}'. Pin a provider that takes it.", route.provider.as_str()));
            }
        }
    }
    check_agent_pick(
        pool,
        routes,
        LadderSurface::Chat,
        model.as_deref(),
        effort,
        provider,
    )
    .await
}

pub async fn check_agent_pick(
    pool: &PgPool,
    routes: &ModelRoutes,
    surface: LadderSurface,
    model: Option<&str>,
    effort: Option<&str>,
    provider: Option<&str>,
) -> Result<(), String> {
    assert_eq!(
        surface,
        LadderSurface::Chat,
        "coding-agent ladders require check_agent_pick_with_registry"
    );
    if model.is_none() && effort.is_none() && provider.is_none() {
        return Ok(());
    }
    let provider = provider
        .map(|provider| {
            ProviderKind::from_name(provider)
                .ok_or_else(|| model_registry::unknown_provider_message(provider))
        })
        .transpose()?;
    let explicit = effort.is_some();
    let offer = ChatOffer::load(pool, routes.clone()).await;
    let filled = fill_chat_pick(pool, &offer, model, effort, provider).await;
    let ladder = load_chat_with_offer(pool, &offer, None).await;
    match filled {
        (Some(model), Some(effort)) => {
            if let Some(provider) = provider {
                if model_registry::route_on(&routes.registry, &model, provider).is_none() {
                    return Err(format!(
                        "'{model}' has no route on '{}'.",
                        provider.as_str()
                    ));
                }
            }
            ladder.check_runnable_pick(&IntelligenceRung::new(&model, &effort), |_, _| false)?;
            if explicit
                && chat_route_effort(&offer, &model, Some(effort.clone()), provider).as_deref()
                    != Some(&effort)
            {
                return Err(format!(
                    "The selected route for '{model}' does not take {effort}. {}",
                    ladder.intelligence_rung_list()
                ));
            }
            Ok(())
        }
        _ => Err(format!(
            "A pick on the {} intelligence ladder names both a model and an effort. {}",
            ladder.display_name,
            ladder.intelligence_rung_list()
        )),
    }
}

#[cfg(test)]
#[path = "intelligence_ladder_tests.rs"]
pub(crate) mod tests;
