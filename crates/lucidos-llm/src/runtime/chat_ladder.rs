use sqlx::PgPool;

use super::chat_ladder_policy::{chat_route_effort, upgraded_chat_ladder};
#[cfg(test)]
use super::intelligence_ladder::SurfaceOffer;
use super::intelligence_ladder::{
    self as ladder, ChatOffer, IntelligenceRung, LadderSurface, ModelRoutes,
};
use super::AgentLadderCatalog;
use crate::core::preference_catalog as prefs;
use crate::core::PreferenceStore;
use lucidos_events::engine::event_bus::EventEmitter;
use lucidos_events::engine::thread_events::MessageOrigin;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatLadderChange {
    Unchanged,
    TurnedOn(IntelligenceRung),
    TurnedOff(Vec<IntelligenceRung>),
}

impl ChatLadderChange {
    pub fn describe(&self, model: &str) -> String {
        match self {
            Self::Unchanged => format!("'{model}' already was as asked on the Lucidos Agent's ladder."),
            Self::TurnedOn(pair) => format!(
                "'{model}' is on the Lucidos Agent's ladder at {pair}, so the model picker lists it."
            ),
            Self::TurnedOff(pairs) => format!(
                "'{model}' is off the Lucidos Agent's ladder, so the model picker no longer lists it. \
                 Rungs turned off: {}.",
                override_value(pairs)
            ),
        }
    }
}

fn override_value(pairs: &[IntelligenceRung]) -> String {
    pairs
        .iter()
        .map(IntelligenceRung::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

pub async fn set_model_on_chat_ladder(
    pool: &PgPool,
    event_bus: &dyn EventEmitter,
    routes: &ModelRoutes,
    model: &str,
    on: bool,
    actor: Option<MessageOrigin>,
) -> Result<ChatLadderChange, String> {
    let offer = ChatOffer::load(pool, routes.clone()).await;
    let served = ladder::load_chat_with_offer(pool, &offer, None).await;
    let default = if on {
        None
    } else {
        default_model(pool, routes, &served).await
    };
    // INVARIANT: Before the unchanged answer: a default off the ladder stays undeletable.
    served.refuse_the_default(model, default.as_deref())?;
    if served.lists_model(model) == on {
        return Ok(ChatLadderChange::Unchanged);
    }
    let (pairs, change) = if on {
        let joining = ladder::chat_joining_intelligence_rung(&routes.registry, model)
            .ok_or_else(|| format!("No model '{model}' in the registry."))?;
        let joined = chat_route_effort(&offer, &joining.model, Some(joining.effort), None)
            .map(|effort| IntelligenceRung::new(&joining.model, &effort));
        let Some((pairs, joined)) =
            joined.and_then(|pair| served.on_with(&pair).map(|pairs| (pairs, pair)))
        else {
            return Err(format!("'{model}' is retired or takes no tier, so it cannot join the Lucidos Agent's ladder."));
        };
        (pairs, ChatLadderChange::TurnedOn(joined))
    } else {
        let pairs = served.intelligence_rungs_without(model, default.as_deref())?;
        let off = served
            .pairs()
            .into_iter()
            .filter(|p| !pairs.contains(p))
            .collect();
        (pairs, ChatLadderChange::TurnedOff(off))
    };
    PreferenceStore::set(
        pool,
        event_bus,
        prefs::INTELLIGENCE_LADDER_CHAT.key(),
        &override_value(&pairs),
        actor,
    )
    .await
    .map_err(|e| format!("Could not save the Lucidos Agent's ladder: {e}"))?;
    Ok(change)
}

pub async fn delete_user_model(
    pool: &PgPool,
    event_bus: &dyn EventEmitter,
    routes: &ModelRoutes,
    model: &str,
    actor: Option<MessageOrigin>,
) -> Result<bool, String> {
    set_model_on_chat_ladder(pool, event_bus, routes, model, false, actor.clone()).await?;
    crate::llm::model_registry::delete_and_reload(pool, &routes.registry, event_bus, model, actor)
        .await
        .map_err(|e| format!("Failed to delete model '{model}': {e}"))
}

fn ladder_pref_key(
    registry: &dyn AgentLadderCatalog,
    surface: &LadderSurface,
) -> Result<&'static str, String> {
    match surface.coding_agent_id() {
        None => Ok(prefs::INTELLIGENCE_LADDER_CHAT.key()),
        Some(agent_id) => registry
            .ladder_pref_key(agent_id)
            .filter(|k| !k.is_empty())
            .ok_or_else(|| {
                format!(
                    "No coding agent driver registered for {}.",
                    registry.surface_display_name(surface)
                )
            }),
    }
}

fn surface_efforts(
    registry: &dyn AgentLadderCatalog,
    surface: &LadderSurface,
) -> &'static [&'static str] {
    match surface.coding_agent_id() {
        None => crate::llm::intelligence_rungs::CHAT_EFFORTS,
        Some(agent_id) => registry.effort_vocabulary(agent_id),
    }
}

pub async fn set_default_intelligence_rung(
    pool: &PgPool,
    event_bus: &dyn EventEmitter,
    registry: &dyn AgentLadderCatalog,
    routes: &ModelRoutes,
    surface: LadderSurface,
    pick: &IntelligenceRung,
    actor: MessageOrigin,
) -> Result<(), String> {
    let served = ladder::load_with_registry(pool, registry, routes, surface.clone()).await;
    let at = served.position_of(pick).ok_or_else(|| {
        format!(
            "{pick} is not offered on the {} intelligence ladder.",
            registry.surface_display_name(&surface)
        )
    })?;
    let rung = &served.intelligence_rungs[at];
    let save = |key: &'static str, value: String| {
        let actor = actor.clone();
        async move { PreferenceStore::set(pool, event_bus, key, &value, Some(actor)).await }
    };

    let (model_key, effort_key, effort_value) = match surface.coding_agent_id() {
        None => {
            let stored = prefs::CHAT_REASONING_EFFORTS
                .read(pool)
                .await
                .unwrap_or_default();
            let mut efforts = prefs::parse_model_efforts(&stored)?;
            efforts.retain(|(model, _)| *model != rung.model);
            let mut efforts: Vec<_> = efforts
                .into_iter()
                .map(|(model, effort)| format!("{model}={effort}"))
                .collect();
            efforts.push(format!("{}={}", rung.model, rung.effort));
            (
                prefs::CHAT_MODEL.key(),
                prefs::CHAT_REASONING_EFFORTS.key(),
                efforts.join(", "),
            )
        }
        Some(agent_id) => {
            let (Some(model_key), Some(effort_key)) = (
                registry.default_model_pref_key(agent_id),
                registry.default_effort_pref_key(agent_id),
            ) else {
                return Err(format!(
                    "No coding agent driver registered for {}.",
                    registry.surface_display_name(&surface)
                ));
            };
            (model_key, effort_key, rung.effort.clone())
        }
    };

    if !rung.on {
        let key = ladder_pref_key(registry, &surface)?;
        if let Some(stored) = crate::core::preferences::read_pref_optional(pool, key).await {
            if let Ok(override_pairs) =
                prefs::parse_intelligence_ladder(&stored, surface_efforts(registry, &surface))
            {
                let mut pairs: Vec<_> = override_pairs
                    .into_iter()
                    .map(|(model, effort)| IntelligenceRung::new(model, effort))
                    .collect();
                // INVARIANT: Work from the stored list so unavailable rungs and the old
                // default's read-time placement do not change what is saved.
                served.update_saved_switch(&mut pairs, pick, true)?;
                save(key, override_value(&pairs))
                    .await
                    .map_err(|e| e.to_string())?;
            }
        } else if surface.coding_agent_id().is_some() && !served.model_has_estimates(&rung.model) {
            // INVARIANT: Neither the old nor the new default contributes implicit efforts to the override.
            let pairs = served
                .frontier_with(pick)
                .ok_or_else(|| format!("{pick} is no longer offered."))?;
            save(key, override_value(&pairs))
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    save(effort_key, effort_value)
        .await
        .map_err(|e| e.to_string())?;
    save(model_key, rung.model.clone())
        .await
        .map_err(|e| e.to_string())
}

pub async fn copy_chat_ladder_to(
    pool: &PgPool,
    event_bus: &dyn EventEmitter,
    registry: &dyn AgentLadderCatalog,
    routes: &ModelRoutes,
    target: LadderSurface,
    actor: Option<MessageOrigin>,
) -> Result<Vec<IntelligenceRung>, String> {
    let agent_id = target
        .coding_agent_id()
        .ok_or("The Lucidos Agent's ladder cannot be copied onto itself.")?
        .clone();
    let offered =
        |model: &str, effort: &str| ladder::is_offered(registry, &agent_id, model, effort);
    let options = registry.model_options(&agent_id);
    let chat = ladder::load_with_registry(pool, registry, routes, LadderSurface::Chat).await;
    let pairs = ladder::copied_from_chat(&target, &options, &chat.pairs(), offered);
    if pairs.is_empty() {
        let display_name = registry
            .display_name(&agent_id)
            .unwrap_or_else(|| agent_id.as_str());
        return Err(format!(
            "{display_name} runs none of the rungs on the Lucidos Agent's ladder, so nothing was copied.",
        ));
    }
    let shipped = ladder::shipped_on(&target, offered);
    save_override(pool, event_bus, registry, &target, &shipped, &pairs, actor).await?;
    Ok(pairs)
}

async fn save_override(
    pool: &PgPool,
    event_bus: &dyn EventEmitter,
    registry: &dyn AgentLadderCatalog,
    surface: &LadderSurface,
    shipped: &[IntelligenceRung],
    pairs: &[IntelligenceRung],
    actor: Option<MessageOrigin>,
) -> Result<(), String> {
    let key = ladder_pref_key(registry, surface)?;
    let saved = if pairs == shipped {
        PreferenceStore::delete(pool, event_bus, key, actor)
            .await
            .map(|_| ())
    } else {
        PreferenceStore::set(pool, event_bus, key, &override_value(pairs), actor).await
    };
    saved.map_err(|e| {
        format!(
            "Could not save the {} intelligence ladder: {e}",
            registry.surface_display_name(surface)
        )
    })
}

async fn default_model(
    pool: &PgPool,
    routes: &ModelRoutes,
    served: &ladder::IntelligenceLadder,
) -> Option<String> {
    match (&served.default_intelligence_rung, &served.surface) {
        (Some(default), _) => Some(default.model.clone()),
        (None, LadderSurface::Chat) => {
            let offer = ChatOffer::load(pool, routes.clone()).await;
            Some(ladder::default_chat_selection(pool, &offer).await.model)
        }
        (None, _) => None,
    }
}

pub async fn reset_ladder(
    pool: &PgPool,
    event_bus: &dyn EventEmitter,
    registry: &dyn AgentLadderCatalog,
    surface: LadderSurface,
    actor: MessageOrigin,
) -> Result<(), String> {
    let key = ladder_pref_key(registry, &surface)?;
    PreferenceStore::delete(pool, event_bus, key, Some(actor))
        .await
        .map(|_| ())
        .map_err(|e| format!("Could not reset the ladder: {e}"))
}

pub enum IntelligenceRungChange {
    Set(Vec<IntelligenceRung>),
    On(IntelligenceRung),
    Off(IntelligenceRung),
}

pub async fn set_intelligence_rungs(
    pool: &PgPool,
    event_bus: &dyn EventEmitter,
    registry: &dyn AgentLadderCatalog,
    routes: &ModelRoutes,
    surface: LadderSurface,
    change: IntelligenceRungChange,
    actor: Option<MessageOrigin>,
) -> Result<Vec<IntelligenceRung>, String> {
    let served = ladder::load_with_registry(pool, registry, routes, surface.clone()).await;
    let default = default_model(pool, routes, &served).await;
    let mut saved = None;
    if served.customised && !matches!(change, IntelligenceRungChange::Set(_)) {
        let key = ladder_pref_key(registry, &surface)?;
        let raw = crate::core::preferences::try_read_pref_optional(pool, key)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("The ladder changed. Read it again.")?;
        let entries = prefs::parse_intelligence_ladder(&raw, surface_efforts(registry, &surface))?;
        saved = Some(
            entries
                .into_iter()
                .map(|(model, effort)| IntelligenceRung::new(model, effort))
                .collect::<Vec<_>>(),
        );
    }
    let pairs = match change {
        IntelligenceRungChange::Set(pairs) => {
            served.intelligence_rungs_set_to(&pairs, default.as_deref())?
        }
        IntelligenceRungChange::On(pair) => {
            if served.on_position_of(&pair).is_some() {
                return Err(format!("{pair} is already on."));
            }
            let asked = served
                .on_with(&pair)
                .ok_or_else(|| format!("{pair} is not offered on this ladder."))?;
            if let Some(list) = &mut saved {
                served.update_saved_switch(list, &pair, true)?;
            }
            served.validate_switch(&asked, default.as_deref())?
        }
        IntelligenceRungChange::Off(pair) => {
            let at = served
                .on_position_of(&pair)
                .ok_or_else(|| format!("{pair} is already off or unavailable."))?;
            let mut asked = served.pairs();
            asked.remove(at);
            if let Some(list) = &mut saved {
                served.update_saved_switch(list, &pair, false)?;
            }
            served.validate_switch(&asked, default.as_deref())?
        }
    };
    save_override(
        pool,
        event_bus,
        registry,
        &surface,
        &served.shipped_intelligence_rungs,
        saved
            .as_deref()
            .filter(|list| !list.is_empty())
            .unwrap_or(&pairs),
        actor,
    )
    .await?;
    Ok(pairs)
}

pub async fn remove_model_from_ladder(
    pool: &PgPool,
    event_bus: &dyn EventEmitter,
    registry: &dyn AgentLadderCatalog,
    routes: &ModelRoutes,
    surface: LadderSurface,
    model: &str,
    actor: Option<MessageOrigin>,
) -> Result<Vec<IntelligenceRung>, String> {
    let served = ladder::load_with_registry(pool, registry, routes, surface.clone()).await;
    let pairs = served
        .intelligence_rungs_without(model, default_model(pool, routes, &served).await.as_deref())?;
    save_override(
        pool,
        event_bus,
        registry,
        &surface,
        &served.shipped_intelligence_rungs,
        &pairs,
        actor,
    )
    .await?;
    Ok(pairs)
}

pub async fn sort_ladder(
    pool: &PgPool,
    event_bus: &dyn EventEmitter,
    registry: &dyn AgentLadderCatalog,
    routes: &ModelRoutes,
    surface: LadderSurface,
    actor: Option<MessageOrigin>,
) -> Result<Vec<IntelligenceRung>, String> {
    let served = ladder::load_with_registry(pool, registry, routes, surface.clone()).await;
    let pairs = ladder::sorted_by_intelligence(&surface, &served.model_options, &served.pairs());
    if pairs.is_empty() {
        return Err(format!(
            "No rung is on the {} intelligence ladder, so nothing was sorted.",
            registry.surface_display_name(&surface)
        ));
    }
    save_override(
        pool,
        event_bus,
        registry,
        &surface,
        &served.shipped_intelligence_rungs,
        &pairs,
        actor,
    )
    .await?;
    Ok(pairs)
}

pub async fn upgrade_from_enabled(
    pool: &PgPool,
    event_bus: &dyn EventEmitter,
    routes: &ModelRoutes,
) {
    let enabled: Vec<String> = match sqlx::query_scalar(
        "SELECT model_id FROM chat_ladder_upgrade_models ORDER BY model_id",
    )
    .fetch_all(pool)
    .await
    {
        Ok(enabled) => enabled,
        Err(e) => {
            log_legacy!("[IntelligenceLadder] Reading the enabled models to upgrade failed: {e}");
            return;
        }
    };
    if enabled.is_empty() {
        return;
    }
    if prefs::INTELLIGENCE_LADDER_CHAT.read(pool).await.is_none() {
        let offer = ChatOffer::load(pool, routes.clone()).await;
        if let Some(pairs) = upgraded_chat_ladder(&offer, &enabled) {
            if let Err(e) = PreferenceStore::set(
                pool,
                event_bus,
                prefs::INTELLIGENCE_LADDER_CHAT.key(),
                &override_value(&pairs),
                None,
            )
            .await
            {
                log_legacy!("[IntelligenceLadder] Saving the upgraded chat ladder failed: {e}");
                return;
            }
            log_legacy!(
                "[IntelligenceLadder] The chat ladder now lists the {} models that were enabled",
                enabled.len()
            );
        }
    }
    if let Err(e) = sqlx::query("DELETE FROM chat_ladder_upgrade_models")
        .execute(pool)
        .await
    {
        log_legacy!("[IntelligenceLadder] Clearing the chat ladder upgrade failed: {e}");
    }
}

#[cfg(test)]
#[path = "chat_ladder_tests.rs"]
mod tests;
