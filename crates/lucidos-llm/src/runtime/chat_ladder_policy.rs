use std::collections::{HashMap, HashSet};

use super::intelligence_ladder_policy::{is_estimated, SurfaceOffer};
use crate::llm::intelligence_rungs::{
    intelligence_rung_model_base, IntelligenceRung, LadderSurface,
};
use crate::llm::model_registry::{self, ModelRegistry, ProviderKind, RouteEntry};
use crate::llm::reasoning::supported_efforts;

#[derive(Clone)]
pub struct ModelRoutes {
    pub registry: ModelRegistry,
    pub configured: Vec<ProviderKind>,
    pub provider: Option<std::sync::Arc<dyn crate::llm::LlmProvider>>,
}

pub struct ChatOffer {
    pub routes: ModelRoutes,
    pub labels: HashMap<String, String>,
    pub unavailable_routes: std::collections::HashSet<(ProviderKind, String)>,
}

pub(super) fn automatic_route(
    registry: &ModelRegistry,
    model: &str,
    is_configured: impl Fn(ProviderKind) -> bool,
) -> Option<RouteEntry> {
    let row = model_registry::routing_for(registry, model)?;
    if !row.current() {
        return None;
    }
    model_registry::resolve_registered_route(&row, None, is_configured).ok()
}

impl ChatOffer {
    fn catalogue_models(&self) -> Vec<String> {
        let mut ids: Vec<_> = self
            .routes
            .registry
            .read()
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default();
        ids.sort_by_key(|id| (self.label(id), id.clone()));
        ids
    }

    pub fn available_route(&self, model: &str) -> Option<RouteEntry> {
        automatic_route(&self.routes.registry, model, |kind| {
            self.routes.configured.contains(&kind)
        })
        .filter(|route| {
            !self
                .unavailable_routes
                .contains(&(route.provider, model.to_string()))
        })
    }
}

impl SurfaceOffer for ChatOffer {
    fn available(&self, model: &str, effort: &str) -> bool {
        self.available_route(model).is_some_and(|route| {
            supported_efforts(route.provider, &route.wire_id).contains(&effort)
        })
    }

    fn offers(&self, model: &str, effort: &str) -> bool {
        model_registry::routing_for(&self.routes.registry, model).is_some_and(|row| {
            row.current()
                && row.routes.iter().any(|route| {
                    crate::llm::reasoning::supported_efforts(route.provider, &route.wire_id)
                        .contains(&effort)
                })
        })
    }

    fn label(&self, model: &str) -> String {
        self.labels
            .get(model)
            .cloned()
            .unwrap_or_else(|| model.to_string())
    }

    fn is_free(&self, model: &str) -> bool {
        let configured = &self.routes.configured;
        model_registry::resolve_route(&self.routes.registry, model, None, |kind| {
            configured.contains(&kind)
        })
        .is_ok_and(|route| route.provider.is_free())
    }

    fn catalogue_intelligence_rungs(&self) -> Vec<IntelligenceRung> {
        let mut pairs = Vec::new();
        let mut seen = HashSet::new();
        for id in self.catalogue_models() {
            let model = chat_intelligence_model(&self.routes.registry, &id);
            if !seen.insert(model.clone()) {
                continue;
            }
            if let Some(route) = self.available_route(&model) {
                pairs.extend(
                    supported_efforts(route.provider, &route.wire_id)
                        .iter()
                        .map(|effort| IntelligenceRung::new(&model, effort)),
                );
            }
        }
        pairs
    }

    fn joining_intelligence_rungs(&self) -> Vec<IntelligenceRung> {
        let mut seen = HashSet::new();
        self.catalogue_models()
            .iter()
            .filter_map(|id| chat_joining_intelligence_rung(&self.routes.registry, id))
            .filter(|pair| self.offers(&pair.model, &pair.effort))
            .filter(|pair| seen.insert(intelligence_rung_model_base(&pair.model)))
            .collect()
    }
}

pub fn chat_joining_intelligence_rung(
    registry: &ModelRegistry,
    model: &str,
) -> Option<IntelligenceRung> {
    let routing = model_registry::routing_for(registry, model)?;
    let effort = match routing.default_effort {
        Some(effort) => effort,
        None => {
            let route = routing.routes.first()?;
            crate::llm::reasoning::clamp_effort("medium", route.provider, &route.wire_id)?
        }
    };
    Some(IntelligenceRung::new(
        &chat_intelligence_model(registry, model),
        effort,
    ))
}

fn chat_intelligence_model(registry: &ModelRegistry, model: &str) -> String {
    let base = intelligence_rung_model_base(model);
    match model_registry::routing_for(registry, &base) {
        Some(_) => base,
        None => model.to_string(),
    }
}

pub(crate) fn upgraded_chat_ladder(
    offer: &impl SurfaceOffer,
    enabled: &[String],
) -> Option<Vec<IntelligenceRung>> {
    let enabled: HashSet<String> = enabled
        .iter()
        .map(|id| intelligence_rung_model_base(id))
        .collect();
    let shipped = LadderSurface::Chat.shipped_pairs();
    let shipped_on: HashSet<String> = shipped
        .iter()
        .filter(|p| p.on && offer.offers(&p.model, &p.effort))
        .map(|p| intelligence_rung_model_base(&p.model))
        .collect();
    let joining_enabled: Vec<IntelligenceRung> = offer
        .joining_intelligence_rungs()
        .into_iter()
        .filter(|p| enabled.contains(&intelligence_rung_model_base(&p.model)))
        .collect();
    let joining: Vec<IntelligenceRung> = joining_enabled
        .iter()
        .filter(|p| is_estimated(&[], p))
        .cloned()
        .collect();
    let listed: HashSet<String> = joining_enabled
        .iter()
        .map(|p| intelligence_rung_model_base(&p.model))
        .filter(|base| {
            shipped_on.contains(base)
                || joining
                    .iter()
                    .any(|p| intelligence_rung_model_base(&p.model) == *base)
        })
        .collect();
    if listed.is_empty() || listed == shipped_on {
        return None;
    }
    let mut pairs: Vec<IntelligenceRung> = shipped
        .iter()
        .map(|p| (IntelligenceRung::new(&p.model, &p.effort), p.on))
        .filter(|(pair, on)| {
            listed.contains(&intelligence_rung_model_base(&pair.model))
                && offer.offers(&pair.model, &pair.effort)
                && (*on || joining.contains(pair))
        })
        .map(|(pair, _)| pair)
        .collect();
    for pair in joining {
        if !pairs.contains(&pair) {
            pairs.push(pair);
        }
    }
    Some(pairs)
}

pub(super) fn automatic_chat_model(offer: &ChatOffer, shipped_default: &str) -> String {
    let general_defaults: &[_] = &[
        shipped_default,
        "claude-opus-5-5",
        "gpt-6.2-sol",
        "claude-sonnet-5-6",
        "claude-sonnet-5-5",
        "gpt-6-luna",
    ];
    let vertex_defaults: &[_] = &["gemini-4-neon", "gemini-4-carbon"];
    let defaults = if offer.routes.configured == [ProviderKind::Vertex] {
        [vertex_defaults, general_defaults]
    } else {
        [general_defaults, vertex_defaults]
    };
    let mut candidates: Vec<String> = defaults
        .into_iter()
        .flatten()
        .copied()
        .chain(["gemini-4-hydrogen"])
        .map(str::to_string)
        .collect();
    let mut others: Vec<_> = offer
        .routes
        .registry
        .read()
        .expect("model registry lock")
        .keys()
        .cloned()
        .collect();
    others.sort();
    candidates.extend(others);
    candidates
        .into_iter()
        .find(|model| {
            crate::llm::EFFORT_LADDER
                .iter()
                .any(|effort| offer.available(model, effort))
        })
        .unwrap_or_else(|| shipped_default.to_string())
}

pub(super) fn chat_route_effort(
    offer: &ChatOffer,
    model: &str,
    effort: Option<String>,
    provider: Option<ProviderKind>,
) -> Option<String> {
    let route = match provider {
        Some(provider) => model_registry::route_on(&offer.routes.registry, model, provider),
        None => offer.available_route(model),
    };
    effort.and_then(|effort| match route {
        Some(route) => crate::llm::reasoning::clamp_effort(&effort, route.provider, &route.wire_id)
            .map(str::to_string),
        None => Some(effort),
    })
}
