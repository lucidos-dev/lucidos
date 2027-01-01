use std::sync::Arc;

use crate::llm::coding_agent_models::{
    current_builtin, CcMenuOption, ContextWindowSource, CuratedMenuPolicy,
};
use crate::llm::model_registry::{self, routing_for, ModelRegistry, ModelRouting, ProviderKind};
use crate::llm::reasoning::{clamp_effort_to_tiers, supported_efforts};

pub const PI_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh"];

/// INVARIANT: Pi's loopback model dispatcher routes every [`ProviderKind`].
pub fn pi_route(_provider: ProviderKind) -> bool {
    true
}

fn pi_effort_provider(id: &str, row: &ModelRouting) -> Option<ProviderKind> {
    let native = if id.starts_with("claude-") {
        ProviderKind::Anthropic
    } else if id.starts_with("gpt-") {
        ProviderKind::OpenAi
    } else if id.starts_with("grok-") {
        ProviderKind::XAi
    } else if id.starts_with("gemini-") {
        ProviderKind::Vertex
    } else if id.ends_with("-free") {
        ProviderKind::OpenCodeFree
    } else {
        ProviderKind::OpenRouter
    };
    row.routes
        .iter()
        .filter(|r| pi_route(r.provider))
        .min_by_key(|r| r.provider != native)
        .map(|r| r.provider)
}

pub(crate) fn matches_model(
    row: &ModelRouting,
    id: &str,
    provider: ProviderKind,
    wire: &str,
) -> bool {
    row.builtin.as_ref().is_none_or(|d| {
        d.routes
            .iter()
            .find(|r| r.provider == provider)
            .map_or(id, |r| &r.wire_id)
            == wire
    })
}

/// Resolve the `(ProviderKind, wire_id)` pair whose effort tiers Pi offers for
/// `id` on this workspace. When `configured` is provided, uses
/// [`model_registry::resolve_registered_route`]. On `Err` (including an
/// unavailable explicit `preferred_provider`), never substitutes another
/// configured route: falls back to the row's preferred or native route metadata.
pub fn pi_resolved_route_for(
    id: &str,
    row: &ModelRouting,
    configured: Option<&[ProviderKind]>,
) -> Option<(ProviderKind, String)> {
    let checked = |provider, wire: String| {
        matches_model(row, id, provider, &wire).then_some((provider, wire))
    };
    if let Some(configured) = configured {
        if let Ok(route) = model_registry::resolve_registered_route(row, None, |provider| {
            configured.contains(&provider)
        }) {
            return checked(route.provider, route.wire_id);
        }
        if let Some(preferred) = row
            .preferred
            .and_then(|p| row.routes.iter().find(|r| r.provider == p))
        {
            return checked(preferred.provider, preferred.wire_id.clone());
        }
    }
    let provider = pi_effort_provider(id, row)?;
    let wire_id = row
        .routes
        .iter()
        .find(|r| r.provider == provider)
        .map(|r| r.wire_id.clone())
        .unwrap_or_else(|| id.to_string());
    checked(provider, wire_id)
}

/// Single source of truth for Pi's supported reasoning efforts for `model` on
/// the workspace's active route: `supported_efforts(route.provider, &route.wire_id)`
/// intersected with [`PI_EFFORTS`].
pub fn pi_route_efforts(
    registry: &ModelRegistry,
    configured: Option<&[ProviderKind]>,
    model: &str,
) -> Vec<&'static str> {
    let Some(row) = routing_for(registry, model) else {
        return Vec::new();
    };
    let Some((provider, wire_id)) = pi_resolved_route_for(model, &row, configured) else {
        return Vec::new();
    };
    supported_efforts(provider, &wire_id)
        .iter()
        .copied()
        .filter(|tier| PI_EFFORTS.contains(tier))
        .collect()
}

/// Clamp `effort` onto the closest tier in [`pi_route_efforts`] for `model`
/// given the workspace's configured providers.
pub fn clamp_pi_effort(
    registry: &ModelRegistry,
    configured: Option<&[ProviderKind]>,
    model: &str,
    effort: &str,
) -> Option<String> {
    let supported = pi_route_efforts(registry, configured, model);
    clamp_effort_to_tiers(effort, &supported).map(str::to_string)
}

const PI_MENU_POLICY: CuratedMenuPolicy = CuratedMenuPolicy {
    leading_option: None,
    route_provider: pi_effort_provider,
    effort_vocabulary: PI_EFFORTS,
    context_window: ContextWindowSource::None,
    companion_row: None,
    trailing_aliases: &[],
    restricted_effort_tiers: &[],
    additional_model_efforts: &[],
};

pub fn pi_model_options(registry: &ModelRegistry) -> Arc<[CcMenuOption]> {
    PI_MENU_POLICY
        .curated_options_with(
            registry,
            |row| row,
            |id, row| pi_resolved_route_for(id, row, None),
        )
        .into()
}

pub fn pi_model_options_for(
    registry: &ModelRegistry,
    configured: &[ProviderKind],
) -> Arc<[CcMenuOption]> {
    PI_MENU_POLICY
        .curated_options_with(
            registry,
            |row| row,
            |id, row| pi_resolved_route_for(id, row, Some(configured)),
        )
        .into()
}

pub fn pi_pinned_model_option(registry: &ModelRegistry, id: &str) -> Option<CcMenuOption> {
    PI_MENU_POLICY.pinned_option_with(
        registry,
        id,
        |row| row,
        |id, row| pi_resolved_route_for(id, row, None),
    )
}

pub fn pi_pinned_model_option_for(
    registry: &ModelRegistry,
    configured: &[ProviderKind],
    id: &str,
) -> Option<CcMenuOption> {
    PI_MENU_POLICY.pinned_option_with(
        registry,
        id,
        |row| row,
        |id, row| pi_resolved_route_for(id, row, Some(configured)),
    )
}

pub fn pi_effort_options() -> Vec<CcMenuOption> {
    PI_MENU_POLICY.effort_options(&[])
}

pub fn pi_effort_vocabulary() -> &'static [&'static str] {
    PI_EFFORTS
}

/// INVARIANT: A retired model may run only under a key bound to that model by the engine.
pub(crate) fn allowed_row(
    registry: &ModelRegistry,
    id: &str,
    pin: Option<&str>,
) -> Option<ModelRouting> {
    routing_for(registry, id).filter(|row| {
        row.is_builtin
            && row.routes.iter().any(|r| pi_route(r.provider))
            && (current_builtin(row) || pin == Some(id))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::PiDriver;
    use crate::llm::model_registry::RouteEntry;
    use crate::llm::model_registry_db::migrated_test_registry;
    use crate::runtime::CodingAgentDriver;
    use std::collections::HashMap;
    use std::sync::RwLock;

    #[test]
    fn workspace_override_cannot_redirect_coding() {
        let registry = migrated_test_registry();
        let id = "gpt-6.3-astra";
        let configured = [ProviderKind::OpenAi];
        registry
            .write()
            .unwrap()
            .get_mut(id)
            .unwrap()
            .routes
            .iter_mut()
            .find(|r| r.provider == ProviderKind::OpenAi)
            .unwrap()
            .wire_id = "other".into();
        assert!(!pi_model_options_for(&registry, &configured)
            .iter()
            .any(|o| o.value == id));
        assert!(pi_route_efforts(&registry, Some(&configured), id).is_empty());
    }

    #[test]
    fn pi_accepts_legacy_disabled_and_any_provider_route() {
        let mut map = HashMap::new();
        for (id, provider) in [
            ("copilot-only", ProviderKind::GitHubCopilot),
            ("gateway-only", ProviderKind::ClaudeGateway),
            ("local-only", ProviderKind::Local),
        ] {
            map.insert(
                id.to_string(),
                ModelRouting {
                    label: id.to_string(),
                    routes: vec![RouteEntry::new(provider, id)],
                    enabled: false,
                    is_builtin: true,
                    ..ModelRouting::default()
                },
            );
        }
        let registry: ModelRegistry = Arc::new(RwLock::new(map));
        let options = pi_model_options(&registry);
        for id in ["copilot-only", "gateway-only", "local-only"] {
            assert!(
                options.iter().any(|row| row.value == id),
                "expected {id} on Pi menu"
            );
            assert!(allowed_row(&registry, id, None).is_some());
        }
    }

    #[test]
    fn validate_effort_allows_retired_pins_and_refuses_unknown_models() {
        let driver = PiDriver::new().with_model_registry(migrated_test_registry());
        assert_eq!(
            driver.validate_effort(Some("gpt-6.1-sol"), Some("high")),
            Ok(Some("high".into()))
        );
        assert!(driver
            .validate_effort(Some("gpt-6.1-sol"), Some("max"))
            .is_err());
        assert!(driver
            .validate_effort(Some("unknown-model"), Some("high"))
            .is_err());
    }

    #[test]
    fn route_efforts_match_supported_efforts_across_all_ten_single_provider_shapes() {
        let registry = migrated_test_registry();
        for provider in ProviderKind::ALL {
            let configured = [provider];
            let options = pi_model_options_for(&registry, &configured);
            assert!(
                !options.is_empty(),
                "expected options for single-provider workspace {provider:?}"
            );
            for opt in options.iter() {
                let row = routing_for(&registry, &opt.value).unwrap();
                let (resolved_provider, wire_id) =
                    pi_resolved_route_for(&opt.value, &row, Some(&configured)).unwrap();
                let expected: Vec<String> = supported_efforts(resolved_provider, &wire_id)
                    .iter()
                    .copied()
                    .filter(|t| PI_EFFORTS.contains(t))
                    .map(str::to_string)
                    .collect();
                assert_eq!(
                    opt.reasoning_efforts.as_deref().unwrap_or(&[]),
                    expected.as_slice(),
                    "mismatch for {} on single-provider {provider:?} (resolved {resolved_provider:?}/{wire_id})",
                    opt.value
                );
            }
        }
        let native = pi_model_options_for(&registry, &[ProviderKind::Anthropic]);
        for id in ["claude-opus-5-6", "claude-sonnet-5-6"] {
            let opt = native.iter().find(|o| o.value == id).unwrap();
            assert_eq!(
                opt.reasoning_efforts.as_ref().unwrap(),
                &["low", "medium", "high", "xhigh"]
            );
        }
        let openrouter = pi_model_options_for(&registry, &[ProviderKind::OpenRouter]);
        for id in [
            "gpt-6.2-sol",
            "gpt-6.3-astra",
            "claude-opus-5-6",
            "claude-sonnet-5-6",
        ] {
            let opt = openrouter
                .iter()
                .find(|o| o.value == id)
                .unwrap_or_else(|| panic!("missing {id}"));
            assert_eq!(
                opt.reasoning_efforts.as_deref(),
                Some(&["low".into(), "medium".into(), "high".into()][..]),
                "{id} on OpenRouter-only must not offer xhigh"
            );
        }
    }

    #[test]
    fn multi_provider_preferred_and_unavailable_preferred_preserve_route_contract() {
        let mut map = HashMap::new();
        map.insert(
            "gpt-6.2-sol".to_string(),
            ModelRouting {
                label: "GPT-6.2 Sol".to_string(),
                routes: vec![
                    RouteEntry::new(ProviderKind::OpenAi, "gpt-6.2-sol"),
                    RouteEntry::new(ProviderKind::OpenRouter, "openai/gpt-6.2-sol"),
                ],
                preferred: Some(ProviderKind::OpenRouter),
                enabled: true,
                is_builtin: true,
                ..ModelRouting::default()
            },
        );
        let registry: ModelRegistry = Arc::new(RwLock::new(map));
        let both =
            pi_model_options_for(&registry, &[ProviderKind::OpenAi, ProviderKind::OpenRouter]);
        let opt = both.iter().find(|o| o.value == "gpt-6.2-sol").unwrap();
        assert_eq!(
            opt.reasoning_efforts.as_deref(),
            Some(&["low".into(), "medium".into(), "high".into()][..]),
            "preferred OpenRouter caps efforts to high even when OpenAi is also configured"
        );

        // Unavailable explicit preferred_provider (OpenAi) must NOT substitute OpenRouter.
        registry
            .write()
            .unwrap()
            .get_mut("gpt-6.2-sol")
            .unwrap()
            .preferred = Some(ProviderKind::OpenAi);
        let only_openrouter = pi_model_options_for(&registry, &[ProviderKind::OpenRouter]);
        let opt = only_openrouter
            .iter()
            .find(|o| o.value == "gpt-6.2-sol")
            .unwrap();
        assert_eq!(
            opt.reasoning_efforts.as_deref(),
            Some(
                &[
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                    "xhigh".into()
                ][..]
            ),
            "unavailable explicit preferred_provider falls back to preferred metadata, never substituting OpenRouter"
        );
    }

    #[test]
    fn clamp_pi_effort_clamps_to_active_route_tiers() {
        let registry = migrated_test_registry();
        assert_eq!(
            clamp_pi_effort(
                &registry,
                Some(&[ProviderKind::OpenRouter]),
                "gpt-6.2-sol",
                "xhigh"
            ),
            Some("high".into())
        );
        assert_eq!(
            clamp_pi_effort(
                &registry,
                Some(&[ProviderKind::Vertex]),
                "gemini-4-neon",
                "xhigh"
            ),
            Some("xhigh".into())
        );
        assert_eq!(
            clamp_pi_effort(
                &registry,
                Some(&[ProviderKind::OpenRouter]),
                "gpt-6.3-astra",
                "max"
            ),
            Some("high".into())
        );
        assert_eq!(
            clamp_pi_effort(
                &registry,
                Some(&[ProviderKind::OpenRouter]),
                "gpt-6.3-astra",
                "bogus"
            ),
            None
        );
    }
}
