use std::sync::Arc;

use crate::core::preference_catalog::CODING_AGENT_EFFORTS;
use crate::llm::coding_agent_models::{
    offered_row, validate_effort_against, CcMenuOption, ContextWindowSource, CuratedMenuPolicy,
};
use crate::llm::model_registry::{routing_for, ModelRegistry, ModelRouting, ProviderKind};
use crate::model_discovery;

pub const FUSION_MODEL_ID: &str = "fusion";
pub const FUSION_EFFORTS: &[&str] = &["medium", "high", "max"];

pub fn copilot_fusion_option() -> CcMenuOption {
    let mut row =
        CcMenuOption::named(FUSION_MODEL_ID, "Copilot Fusion").with_efforts(FUSION_EFFORTS);
    row.description = "Multi-step Cascade and Critique orchestration across Copilot models".into();
    row.default_effort = Some(FUSION_EFFORTS[0].into());
    row
}

fn copilot_route_provider(_id: &str, row: &ModelRouting) -> Option<ProviderKind> {
    row.routes
        .iter()
        .any(|r| r.provider == ProviderKind::GitHubCopilot)
        .then_some(ProviderKind::GitHubCopilot)
}

const COPILOT_MENU_POLICY: CuratedMenuPolicy = CuratedMenuPolicy {
    leading_option: Some(copilot_fusion_option),
    route_provider: copilot_route_provider,
    effort_vocabulary: CODING_AGENT_EFFORTS,
    context_window: ContextWindowSource::Provider,
    companion_row: None,
    trailing_aliases: &[],
    restricted_effort_tiers: &[],
    additional_model_efforts: &[],
};

pub(crate) fn copilot_curated_model_options(registry: &ModelRegistry) -> Vec<CcMenuOption> {
    COPILOT_MENU_POLICY.curated_options(registry)
}

pub fn copilot_effort_options(models: &[CcMenuOption]) -> Vec<CcMenuOption> {
    COPILOT_MENU_POLICY.effort_options(models)
}

pub fn copilot_model_options(registry: &ModelRegistry) -> Arc<[CcMenuOption]> {
    options_from_snapshot(registry, model_discovery::snapshot().as_deref())
}

fn options_from_snapshot(
    registry: &ModelRegistry,
    cache: Option<&model_discovery::CopilotModelCache>,
) -> Arc<[CcMenuOption]> {
    let curated = copilot_curated_model_options(registry);
    match cache {
        Some(cache) => model_discovery::offered_list(cache, registry, curated),
        None => curated.into(),
    }
}

pub fn copilot_effort_vocabulary() -> &'static [&'static str] {
    CODING_AGENT_EFFORTS
}

pub(crate) fn copilot_effort(
    registry: &ModelRegistry,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Option<String>, String> {
    let cache = model_discovery::snapshot();
    let options = options_from_snapshot(registry, cache.as_deref());
    validate_effort(registry, &options, cache.as_deref(), model, effort)
}

fn validate_effort(
    registry: &ModelRegistry,
    options: &[CcMenuOption],
    cache: Option<&model_discovery::CopilotModelCache>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(raw) = effort.map(str::trim).filter(|e| !e.is_empty()) else {
        return Ok(None);
    };
    let model = model.map(str::trim).unwrap_or("");
    let canonical = if model.is_empty() {
        String::new()
    } else {
        canonical_id(registry, model)
    };
    let normalized = if raw.eq_ignore_ascii_case("standard")
        && (canonical.is_empty() || canonical == FUSION_MODEL_ID)
    {
        FUSION_EFFORTS[0]
    } else {
        raw
    };
    if canonical == FUSION_MODEL_ID && FUSION_EFFORTS.contains(&normalized) {
        if let Some(reason) = cache.and_then(|cache| {
            model_discovery::fusion_tier_entitlement_error_for_cache(cache, normalized)
        }) {
            return Err(reason);
        }
    }
    if !canonical.is_empty() && offered_row(options, &canonical).is_none() {
        let wire = sdk_id(registry, &canonical);
        let discovered = cache.and_then(|cache| {
            cache
                .models
                .iter()
                .find(|d| d.id == canonical || Some(d.id.as_str()) == wire.as_deref())
        });
        if cache.is_none() || discovered.is_some() {
            if let Some(pin) = COPILOT_MENU_POLICY.pinned_option(registry, &canonical) {
                let row = match discovered {
                    Some(discovered) => model_discovery::overlay(pin, discovered),
                    None => pin,
                };
                let rows = [row];
                return validate_effort_against(
                    "copilot",
                    Some(&canonical),
                    Some(normalized),
                    &rows,
                    &copilot_effort_options(&rows),
                );
            }
        }
        return Err(format!("Copilot does not offer model '{model}'"));
    }
    validate_effort_against(
        "copilot",
        Some(&canonical),
        Some(normalized),
        options,
        &copilot_effort_options(options),
    )
}

pub(crate) fn sdk_id(registry: &ModelRegistry, model: &str) -> Option<String> {
    registry
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(model)
        .filter(|row| row.is_builtin)?
        .native()
        .routes
        .iter()
        .find(|r| r.provider == ProviderKind::GitHubCopilot)
        .map(|r| r.wire_id.clone())
}

pub(crate) fn canonical_id(registry: &ModelRegistry, model: &str) -> String {
    let rows = registry.read().unwrap_or_else(|e| e.into_inner());
    if rows.get(model).is_some_and(|row| row.is_builtin) {
        return model.to_string();
    }
    let mut matches = rows
        .iter()
        .filter(|(_, row)| row.is_builtin)
        .filter_map(|(id, row)| {
            row.native()
                .routes
                .iter()
                .any(|r| r.provider == ProviderKind::GitHubCopilot && r.wire_id == model)
                .then_some(id)
        });
    matches
        .next()
        .filter(|_| matches.next().is_none())
        .cloned()
        .unwrap_or_else(|| model.into())
}

/// INVARIANT: The current picker controls new choices, not playback of a recorded pin.
/// A live entitlement snapshot still decides whether the account can run that pin.
pub(crate) fn session_model(
    registry: &ModelRegistry,
    model: Option<&str>,
    effort: Option<&str>,
    resuming: bool,
) -> Result<(String, Option<String>), String> {
    let cache = model_discovery::snapshot();
    session_model_from_snapshot(registry, cache.as_deref(), model, effort, resuming)
}

fn session_model_from_snapshot(
    registry: &ModelRegistry,
    cache: Option<&model_discovery::CopilotModelCache>,
    model: Option<&str>,
    effort: Option<&str>,
    resuming: bool,
) -> Result<(String, Option<String>), String> {
    let model = model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(FUSION_MODEL_ID);
    let canonical = canonical_id(registry, model);
    let wire = sdk_id(registry, &canonical);
    let options = options_from_snapshot(registry, cache);
    let discovered = cache.and_then(|cache| {
        cache
            .models
            .iter()
            .find(|d| d.id == canonical || Some(d.id.as_str()) == wire.as_deref())
    });
    let sdk_model = discovered
        .map(|d| d.id.clone())
        .or(wire)
        .unwrap_or_else(|| model.into());
    if canonical == FUSION_MODEL_ID {
        if effort.is_none_or(|e| e.trim().is_empty()) {
            if let Some(reason) = cache.and_then(|cache| {
                model_discovery::fusion_tier_entitlement_error_for_cache(cache, FUSION_EFFORTS[0])
            }) {
                return Err(reason);
            }
        }
        return Ok((
            sdk_model,
            validate_effort(registry, &options, cache, Some(model), effort)?,
        ));
    }
    if offered_row(&options, &canonical).is_some() {
        return Ok((
            sdk_model,
            validate_effort(registry, &options, cache, Some(&canonical), effort)?,
        ));
    }
    if cache.is_none() || discovered.is_some() {
        let pin = COPILOT_MENU_POLICY.pinned_option(registry, &canonical);
        // INVARIANT: A fresh SDK replay can keep a registry pin or a currently entitled pin.
        let row = pin.or_else(|| {
            (resuming || discovered.is_some()).then(|| CcMenuOption::named(&canonical, &canonical))
        });
        let Some(row) = row else {
            return Err(format!("Copilot does not offer model '{model}'"));
        };
        let row = match discovered {
            Some(discovered) => model_discovery::overlay(row, discovered),
            None => row,
        };
        return Ok((
            sdk_model,
            validate_effort(registry, &[row], cache, Some(&canonical), effort)?,
        ));
    }
    Err(format!("Copilot does not offer model '{model}'"))
}

pub fn context_window_for_copilot_model(registry: &ModelRegistry, model: &str) -> Option<usize> {
    let id = canonical_id(registry, model);
    let wire = sdk_id(registry, &id);
    model_discovery::snapshot()
        .and_then(|cache| {
            cache
                .models
                .iter()
                .find(|d| d.id == id || Some(d.id.as_str()) == wire.as_deref())?
                .context_window
        })
        .or_else(|| {
            COPILOT_MENU_POLICY
                .pinned_option(registry, &id)
                .and_then(|row| row.context_window)
        })
        .or_else(|| {
            // A recorded pin can outlive its Copilot route. Use the smallest
            // surviving declared window for display without making the model selectable.
            routing_for(registry, &id)?
                .native()
                .routes
                .iter()
                .filter_map(|route| route.context_window)
                .min()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::model_registry_db::migrated_test_registry;
    use crate::model_discovery::{CopilotModelCache, DiscoveredCopilotModel};

    #[test]
    fn workspace_override_cannot_redirect_coding() {
        let registry = migrated_test_registry();
        let id = "gpt-6.3-astra";
        registry
            .write()
            .unwrap()
            .get_mut(id)
            .unwrap()
            .routes
            .iter_mut()
            .find(|r| r.provider == ProviderKind::GitHubCopilot)
            .unwrap()
            .wire_id = "other".into();
        assert_eq!(sdk_id(&registry, id).as_deref(), Some(id));
        assert_eq!(canonical_id(&registry, "other"), "other");
    }

    #[test]
    fn an_entitled_retired_model_stays_playable_but_is_not_selectable() {
        let registry = migrated_test_registry();
        let id = "gpt-6.1-sol";
        let mut cache = CopilotModelCache {
            copilot_version: None,
            account_key: None,
            discovered_at: chrono::Utc::now(),
            fusion_tiers: vec!["medium".into()],
            disabled_fusion_tiers: Vec::new(),
            models: vec![DiscoveredCopilotModel {
                id: id.into(),
                name: id.into(),
                context_window: None,
                supports_reasoning_effort: Some(true),
                supported_reasoning_efforts: Some(vec!["high".into()]),
                default_reasoning_effort: Some("high".into()),
            }],
        };
        let resolve = |id, cache: Option<&CopilotModelCache>, resuming| {
            session_model_from_snapshot(&registry, cache, Some(id), Some("high"), resuming)
        };
        let discovery_only = "discovery-only-model";
        cache.models.push(DiscoveredCopilotModel {
            id: discovery_only.into(),
            ..cache.models[0].clone()
        });
        for id in [id, discovery_only] {
            assert!(offered_row(&options_from_snapshot(&registry, Some(&cache)), id).is_none());
            for resuming in [true, false] {
                assert_eq!(
                    resolve(id, Some(&cache), resuming),
                    Ok((id.into(), Some("high".into())))
                );
            }
        }
        cache.models.clear();
        assert!(resolve(id, Some(&cache), true).is_err());
        assert!(resolve(discovery_only, None, false).is_err());
    }

    #[test]
    fn withdrawn_copilot_models_keep_historical_context_windows() {
        use crate::driver::CopilotDriver;
        use crate::runtime::CodingAgentDriver;

        let registry = migrated_test_registry();
        let driver = CopilotDriver::new().with_model_registry(registry.clone());
        let curated = copilot_curated_model_options(&registry);
        for (id, window) in [
            ("gemini-3.8-flash", 1_048_576),
            ("gemini-4-argon", 1_048_576),
            ("grok-4.6", 500_000),
        ] {
            assert!(offered_row(&curated, id).is_none(), "{id}");
            assert!(sdk_id(&registry, id).is_none(), "{id}");
            assert_eq!(driver.context_window(id), Some(window), "{id}");
        }
    }

    #[test]
    fn sdk_wire_ids_validate_and_retired_pins_accept_effort_changes() {
        use crate::driver::CopilotDriver;
        use crate::runtime::CodingAgentDriver;

        let registry = migrated_test_registry();
        let driver = CopilotDriver::new().with_model_registry(registry.clone());
        assert!(driver.validate_model_id("claude-sonnet-5-5").is_ok());
        assert!(
            driver.validate_model_id("claude-sonnet-5.5").is_err(),
            "write boundaries must require canonical Lucidos model IDs"
        );
        assert_eq!(
            driver.validate_model(Some("claude-sonnet-5.5")),
            Ok(Some("claude-sonnet-5-5".into()))
        );
        assert_eq!(
            driver.validate_effort(Some("claude-sonnet-5.5"), Some("high")),
            Ok(Some("high".into()))
        );
        assert_eq!(
            driver.validate_effort(Some("gpt-6.1-sol"), Some("high")),
            Ok(Some("high".into()))
        );
        assert!(driver
            .validate_effort(Some("unknown-model"), Some("high"))
            .is_err());
    }
}
