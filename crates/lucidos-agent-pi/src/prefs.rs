use lucidos_core::core::preference_catalog::{
    Optional, Pref, PrefAccess, PrefDefault, PrefScope, PrefSideEffect, PrefSpec, PrefValue, Text,
};

fn validate_pi_model(value: &str) -> Result<(), String> {
    crate::models::validate_pi_model_id(value)
}

pub const CODING_AGENT_PI_PATH: Pref<Optional> = Pref::optional(PrefSpec {
    key: "coding_agent_pi_path",
    label: "Pi binary path",
    access: PrefAccess::Agent,
    scope: PrefScope::Global,
    value: PrefValue::Text,
    default: PrefDefault::Unset("managed pi"),
    description: "Absolute path to your own `pi` executable. Leave unset to use the managed copy from Settings or the executable on PATH. A set path that is invalid fails the spawn naming this setting and never falls back. An override is unmanaged and is never replaced by Lucidos.",
    side_effect: PrefSideEffect::None,
});

pub const MODEL_PI: Pref<Text> = Pref::text(PrefSpec {
    key: "model_pi",
    label: "Pi default model",
    access: PrefAccess::Human {
        hint: "the default implementer is the owner's choice: only the owner sets it, with the star in Settings → Coding agents",
    },
    scope: PrefScope::Global,
    value: PrefValue::AgentModel {
        validate: validate_pi_model,
        allowed_hint: "a model id Pi offers",
    },
    default: PrefDefault::Value("gemini-4-neon"),
    description: "The model a Pi thread runs on when nobody picked one, beside reasoning_pi. Lucidos pins the Vertex model at spawn. A thread's own earlier pick still wins on its later sessions.",
    side_effect: PrefSideEffect::None,
});

pub const REASONING_PI: Pref<Text> = Pref::text(PrefSpec {
    key: "reasoning_pi",
    label: "Pi default effort",
    access: PrefAccess::Human {
        hint: "the default implementer is the owner's choice: only the owner sets it, with the star in Settings → Coding agents",
    },
    scope: PrefScope::Global,
    value: PrefValue::DynamicEnum(crate::models::pi_effort_vocabulary),
    default: PrefDefault::Value("medium"),
    description: "The reasoning effort a Pi thread runs at when nobody picked a model or an effort, beside model_pi. A pick that names only a model runs at that model's default effort instead.",
    side_effect: PrefSideEffect::None,
});

pub const INTELLIGENCE_LADDER_PI: Pref<Optional> = Pref::optional(PrefSpec {
    key: "intelligence_ladder_pi",
    label: "Pi intelligence ladder",
    access: PrefAccess::Human {
        hint: "the intelligence ladder binds agents, so only the owner sets it, in Settings → Coding agents",
    },
    scope: PrefScope::Global,
    value: PrefValue::IntelligenceLadder(crate::models::pi_effort_vocabulary),
    default: PrefDefault::Unset("the shipped ladder's rungs that are on"),
    description: "The rungs an agent may pick for a Pi thread, least to most intelligent, as 'model=effort' pairs separated by commas, for example 'gemini-4-neon=low, gemini-4-neon=medium'. Set means exactly this list, minus pairs Pi no longer offers, and a later model never joins it by itself.",
    side_effect: PrefSideEffect::None,
});

pub const ALL_SPECS: &[&PrefSpec] = &[
    &CODING_AGENT_PI_PATH.spec,
    &MODEL_PI.spec,
    &REASONING_PI.spec,
    &INTELLIGENCE_LADDER_PI.spec,
];

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_core::core::preference_catalog::validate;

    #[test]
    fn pi_model_spec_validates_against_pi_catalog() {
        assert!(validate(&MODEL_PI.spec, "neon").is_err());
        assert!(validate(&MODEL_PI.spec, "gemini-4-neon").is_ok());
    }
}
