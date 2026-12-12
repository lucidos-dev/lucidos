//! Copilot model catalog, Fusion tier mapping, reasoning efforts, and command menu.

use std::sync::{Arc, LazyLock};

use lucidos_core::core::preference_catalog::CODING_AGENT_EFFORTS;
use lucidos_engine::llm::coding_agent_models::{
    context_window_from_options, validate_effort_against, validate_model_against,
    validate_model_id_against, CcMenuOption,
};
use lucidos_engine::llm::{supported_efforts, ProviderKind, EFFORT_LADDER};
use lucidos_engine::runtime::agent_commands::model_and_effort_commands;

pub const FUSION_MODEL_ID: &str = "fusion";

static COPILOT_MODEL_OPTIONS: LazyLock<Arc<[CcMenuOption]>> = LazyLock::new(|| {
    let rows: Vec<CcMenuOption> = serde_json::from_str(include_str!("copilot_menu_options.json"))
        .expect(
            "copilot_menu_options.json is malformed: see lucidos-agent-copilot/src/copilot_menu_options.json",
        );
    rows.into_iter()
        .map(|mut row| {
            if row.reasoning_efforts.is_none() {
                row.reasoning_efforts = Some(
                    supported_efforts(ProviderKind::GitHubCopilot, &row.value)
                        .iter()
                        .filter(|tier| CODING_AGENT_EFFORTS.contains(tier))
                        .map(|tier| tier.to_string())
                        .collect(),
                );
            }
            row
        })
        .collect()
});

pub(crate) fn curated_copilot_model_options() -> &'static Arc<[CcMenuOption]> {
    &COPILOT_MODEL_OPTIONS
}

pub fn copilot_model_options() -> Arc<[CcMenuOption]> {
    crate::model_discovery::offered_options().unwrap_or_else(|| Arc::clone(&COPILOT_MODEL_OPTIONS))
}

pub fn copilot_effort_vocabulary() -> &'static [&'static str] {
    static EFFORTS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
        EFFORT_LADDER
            .iter()
            .copied()
            .filter(|tier| CODING_AGENT_EFFORTS.contains(tier))
            .filter(|tier| {
                curated_copilot_model_options().iter().any(|row| {
                    row.reasoning_efforts
                        .as_deref()
                        .is_some_and(|efforts| efforts.iter().any(|e| e == tier))
                })
            })
            .collect()
    });
    &EFFORTS
}

static COPILOT_EFFORT_OPTIONS: LazyLock<Vec<CcMenuOption>> = LazyLock::new(|| {
    copilot_effort_vocabulary()
        .iter()
        .map(|tier| {
            let supported_models = curated_copilot_model_options()
                .iter()
                .filter(|row| {
                    row.reasoning_efforts
                        .as_deref()
                        .is_some_and(|efforts| efforts.iter().any(|e| e == tier))
                })
                .map(|row| row.value.clone())
                .collect();
            CcMenuOption {
                value: tier.to_string(),
                label: tier.to_string(),
                description: String::new(),
                supported_models: Some(supported_models),
                resolved_model: None,
                moving_alias: false,
                context_window: None,
                reasoning_efforts: None,
                default_effort: None,
                offered: true,
            }
        })
        .collect()
});

pub fn copilot_reasoning_effort_options() -> &'static [CcMenuOption] {
    &COPILOT_EFFORT_OPTIONS
}

pub fn validate_copilot_model_id(value: &str) -> Result<(), String> {
    let options = copilot_model_options();
    validate_model_id_against("copilot", value, &options)
}

pub fn validate_copilot_model(model: Option<&str>) -> Result<Option<String>, String> {
    let options = copilot_model_options();
    validate_model_against("copilot", model, &options)
}

/// Normalize Copilot effort values. For Copilot Fusion or model-less calls,
/// `"standard"` maps to `"medium"`. That matches the Fusion tiers (`medium` =
/// Standard, `high` = High, `max` = Max).
pub fn validate_copilot_effort(
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(raw) = effort.map(str::trim).filter(|e| !e.is_empty()) else {
        return Ok(None);
    };
    let model = model.map(str::trim).unwrap_or("");
    let normalized =
        if raw.eq_ignore_ascii_case("standard") && (model.is_empty() || model == FUSION_MODEL_ID) {
            "medium"
        } else {
            raw
        };
    if model == FUSION_MODEL_ID && matches!(normalized, "medium" | "high" | "max") {
        if let Some(reason) = crate::model_discovery::fusion_tier_entitlement_error(normalized) {
            return Err(reason);
        }
    }
    if model.is_empty() && copilot_effort_vocabulary().contains(&normalized) {
        return Ok(Some(normalized.to_string()));
    }
    let options = copilot_model_options();
    if !model.is_empty()
        && lucidos_engine::llm::coding_agent_models::offered_row(&options, model).is_none()
    {
        return Err(format!("Copilot does not offer model '{model}'"));
    }
    validate_effort_against(
        "copilot",
        Some(model),
        Some(normalized),
        &options,
        copilot_reasoning_effort_options(),
    )
}

pub fn context_window_for_copilot_model(model: &str) -> Option<usize> {
    let options = copilot_model_options();
    context_window_from_options(&options, model)
        .or_else(|| context_window_from_options(curated_copilot_model_options(), model))
}

/// The Copilot picker's control commands.
pub fn copilot_command_definitions() -> serde_json::Value {
    let options = copilot_model_options();
    model_and_effort_commands(&options, copilot_reasoning_effort_options())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copilot_model_validation_accepts_fusion_and_single_models() {
        assert_eq!(
            validate_copilot_model(Some("fusion")),
            Ok(Some("fusion".to_string()))
        );
        assert_eq!(
            validate_copilot_model(Some("claude-opus-5-5")),
            Ok(Some("claude-opus-5-5".to_string()))
        );
        assert!(validate_copilot_model_id("fusion").is_ok());
        assert!(validate_copilot_model_id("no-such-model").is_err());
    }

    #[test]
    fn fusion_effort_maps_standard_alias_and_rejects_unsupported_tiers() {
        assert_eq!(
            validate_copilot_effort(Some("fusion"), Some("standard")),
            Ok(Some("medium".to_string()))
        );
        assert_eq!(
            validate_copilot_effort(Some("fusion"), Some("medium")),
            Ok(Some("medium".to_string()))
        );
        assert_eq!(
            validate_copilot_effort(Some("fusion"), Some("high")),
            Ok(Some("high".to_string()))
        );
        assert_eq!(
            validate_copilot_effort(Some("fusion"), Some("max")),
            Ok(Some("max".to_string()))
        );
        assert!(validate_copilot_effort(Some("fusion"), Some("low")).is_err());
        assert!(validate_copilot_effort(Some("fusion"), Some("xhigh")).is_err());
        assert_eq!(
            validate_copilot_effort(None, Some("standard")),
            Ok(Some("medium".to_string()))
        );
        assert_eq!(
            validate_copilot_effort(Some("claude-opus-5-5"), Some("low")),
            Ok(Some("low".to_string()))
        );
        assert!(validate_copilot_effort(Some("claude-opus-5-5"), Some("standard")).is_err());
        let err = validate_copilot_effort(Some("no-such-model"), Some("medium"))
            .expect_err("unknown Copilot model must fail");
        assert!(
            err.contains("Copilot does not offer model 'no-such-model'"),
            "{err}"
        );
    }
}
