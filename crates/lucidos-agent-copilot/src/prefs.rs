use lucidos_core::core::preference_catalog::{
    Optional, Pref, PrefAccess, PrefDefault, PrefScope, PrefSideEffect, PrefSpec, PrefValue, Text,
};

fn validate_copilot_model(value: &str) -> Result<(), String> {
    crate::models::validate_copilot_model_id(value)
}

pub const CODING_AGENT_COPILOT_PATH: Pref<Optional> = Pref::optional(PrefSpec {
    key: "coding_agent_copilot_path",
    label: "Copilot binary path",
    access: PrefAccess::Agent,
    scope: PrefScope::Global,
    value: PrefValue::Text,
    default: PrefDefault::Unset("managed copilot"),
    description: "Absolute path to your own `copilot` executable. Leave unset to use the managed copy from Settings or the executable on PATH. A set path that is invalid fails the spawn naming this setting and never falls back. An override is unmanaged and is never replaced by Lucidos.",
    side_effect: PrefSideEffect::None,
});

pub const MODEL_COPILOT: Pref<Text> = Pref::text(PrefSpec {
    key: "model_copilot",
    label: "Copilot default model",
    access: PrefAccess::Human {
        hint: "the default implementer is the owner's choice: only the owner sets it, with the star in Settings → Coding agents",
    },
    scope: PrefScope::Global,
    value: PrefValue::AgentModel {
        validate: validate_copilot_model,
        allowed_hint: "a model id Copilot offers",
    },
    default: PrefDefault::Value("fusion"),
    description: "The model a Copilot thread runs on when nobody picked one, beside reasoning_copilot. A thread's own earlier pick still wins on its later sessions.",
    side_effect: PrefSideEffect::None,
});

pub const REASONING_COPILOT: Pref<Text> = Pref::text(PrefSpec {
    key: "reasoning_copilot",
    label: "Copilot default effort",
    access: PrefAccess::Human {
        hint: "the default implementer is the owner's choice: only the owner sets it, with the star in Settings → Coding agents",
    },
    scope: PrefScope::Global,
    value: PrefValue::DynamicEnum(crate::models::copilot_effort_vocabulary),
    default: PrefDefault::Value("medium"),
    description: "The reasoning effort or Fusion tier a Copilot thread runs at when nobody picked a model or an effort, beside model_copilot. For Copilot Fusion, medium maps to Standard, high to High, and max to Max.",
    side_effect: PrefSideEffect::None,
});

pub const INTELLIGENCE_LADDER_COPILOT: Pref<Optional> = Pref::optional(PrefSpec {
    key: "intelligence_ladder_copilot",
    label: "Copilot intelligence ladder",
    access: PrefAccess::Human {
        hint: "the intelligence ladder binds agents, so only the owner sets it, in Settings → Coding agents",
    },
    scope: PrefScope::Global,
    value: PrefValue::IntelligenceLadder(crate::models::copilot_effort_vocabulary),
    default: PrefDefault::Unset("the shipped ladder's rungs that are on"),
    description: "The rungs an agent may pick for a Copilot thread, least to most intelligent, as 'model=effort' pairs separated by commas, for example 'fusion=medium, fusion=high'. Set means exactly this list, minus pairs Copilot no longer offers, and a later model never joins it by itself.",
    side_effect: PrefSideEffect::None,
});

pub const ALL_SPECS: &[&PrefSpec] = &[
    &CODING_AGENT_COPILOT_PATH.spec,
    &MODEL_COPILOT.spec,
    &REASONING_COPILOT.spec,
    &INTELLIGENCE_LADDER_COPILOT.spec,
];

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_core::core::preference_catalog::validate;

    #[test]
    fn copilot_model_spec_validates_against_copilot_catalog() {
        assert!(validate(&MODEL_COPILOT.spec, "fusion").is_ok());
        assert!(validate(&MODEL_COPILOT.spec, "claude-opus-5-5").is_ok());
        assert!(validate(&MODEL_COPILOT.spec, "no-such-model").is_err());
    }
}
