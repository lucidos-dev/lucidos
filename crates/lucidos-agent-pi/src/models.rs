//! Pi model catalog, reasoning efforts, and command menu.

use std::sync::{Arc, LazyLock};

use lucidos_engine::llm::coding_agent_models::{
    context_window_from_options, validate_effort_against, validate_model_against,
    validate_model_id_against, CcMenuOption,
};
use lucidos_engine::llm::{supported_efforts, ProviderKind, EFFORT_LADDER};
use lucidos_engine::runtime::agent_commands::model_and_effort_commands;

/// The canonical provider family used to determine a Pi model's reasoning
/// effort vocabulary when computing the static menu options.
pub fn pi_model_effort_provider(model: &str) -> ProviderKind {
    if model.starts_with("claude-") {
        ProviderKind::Anthropic
    } else if model.starts_with("gpt-") {
        ProviderKind::OpenAi
    } else if model.starts_with("grok-") {
        ProviderKind::XAi
    } else if model.starts_with("gemini-") {
        ProviderKind::Vertex
    } else if model.ends_with("-free") {
        ProviderKind::OpenCodeFree
    } else {
        ProviderKind::OpenRouter
    }
}

/// Thinking levels `pi --thinking` accepts (ADR 0831). Models whose native
/// effort ladder includes `none` or `max` are filtered to this set for Pi.
const PI_ACCEPTED_EFFORTS: [&str; 5] = ["minimal", "low", "medium", "high", "xhigh"];

static PI_MODEL_OPTIONS: LazyLock<Arc<[CcMenuOption]>> = LazyLock::new(|| {
    let rows: Vec<CcMenuOption> = serde_json::from_str(include_str!("pi_menu_options.json"))
        .expect("pi_menu_options.json is malformed: see lucidos-agent-pi/src/pi_menu_options.json");
    rows.into_iter()
        .map(|mut row| {
            let provider = pi_model_effort_provider(&row.value);
            row.reasoning_efforts = Some(
                supported_efforts(provider, &row.value)
                    .iter()
                    .filter(|tier| PI_ACCEPTED_EFFORTS.contains(tier))
                    .map(|tier| tier.to_string())
                    .collect(),
            );
            row
        })
        .collect()
});

pub fn pi_model_options() -> &'static Arc<[CcMenuOption]> {
    &PI_MODEL_OPTIONS
}

pub fn pi_effort_vocabulary() -> &'static [&'static str] {
    static EFFORTS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
        EFFORT_LADDER
            .iter()
            .copied()
            .filter(|tier| PI_ACCEPTED_EFFORTS.contains(tier))
            .filter(|tier| {
                pi_model_options().iter().any(|row| {
                    row.reasoning_efforts
                        .as_deref()
                        .is_some_and(|efforts| efforts.iter().any(|e| e == tier))
                })
            })
            .collect()
    });
    &EFFORTS
}

static PI_EFFORT_OPTIONS: LazyLock<Vec<CcMenuOption>> = LazyLock::new(|| {
    pi_effort_vocabulary()
        .iter()
        .map(|tier| {
            let supported_models = pi_model_options()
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

pub fn pi_reasoning_effort_options() -> &'static [CcMenuOption] {
    &PI_EFFORT_OPTIONS
}

pub fn validate_pi_model_id(value: &str) -> Result<(), String> {
    validate_model_id_against("pi", value, pi_model_options())
}

pub fn validate_pi_model(model: Option<&str>) -> Result<Option<String>, String> {
    validate_model_against("pi", model, pi_model_options())
}

pub fn validate_pi_effort(
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(effort) = effort.map(str::trim).filter(|e| !e.is_empty()) else {
        return Ok(None);
    };
    let model = model.map(str::trim).unwrap_or("");
    if model.is_empty() && pi_effort_vocabulary().contains(&effort) {
        return Ok(Some(effort.to_string()));
    }
    if !model.is_empty()
        && lucidos_engine::llm::coding_agent_models::offered_row(pi_model_options(), model)
            .is_none()
    {
        return Err(format!("Pi does not offer model '{model}'"));
    }
    validate_effort_against(
        "pi",
        Some(model),
        Some(effort),
        pi_model_options(),
        pi_reasoning_effort_options(),
    )
}

pub fn context_window_for_pi_model(model: &str) -> Option<usize> {
    context_window_from_options(pi_model_options(), model)
}

/// The Pi picker's control commands.
pub fn pi_command_definitions() -> serde_json::Value {
    model_and_effort_commands(pi_model_options(), pi_reasoning_effort_options())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_model_validation_accepts_shorthand_and_refuses_unknown() {
        assert_eq!(
            validate_pi_model(Some("neon")),
            Ok(Some("gemini-4-neon".to_string()))
        );
        assert!(validate_pi_model_id("neon").is_err());
        assert!(validate_pi_model_id("gemini-4-neon").is_ok());
    }

    #[test]
    fn pi_effort_validation_accepts_model_less_effort_and_checks_unknown_model() {
        assert_eq!(
            validate_pi_effort(None, Some("medium")),
            Ok(Some("medium".to_string()))
        );
        assert_eq!(
            validate_pi_effort(Some(""), Some("high")),
            Ok(Some("high".to_string()))
        );
        assert_eq!(validate_pi_effort(None, None), Ok(None));
        assert!(validate_pi_effort(None, Some("max")).is_err());
        let err = validate_pi_effort(Some("no-such-model"), Some("medium"))
            .expect_err("unknown Pi model must fail");
        assert!(
            err.contains("Pi does not offer model 'no-such-model'"),
            "{err}"
        );
    }
}
