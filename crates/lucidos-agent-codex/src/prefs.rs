use lucidos_core::core::preference_catalog::{
    Optional, Pref, PrefAccess, PrefDefault, PrefScope, PrefSideEffect, PrefSpec, PrefValue, Text,
    CODING_AGENT_EFFORTS,
};

fn validate_codex_model(value: &str) -> Result<(), String> {
    crate::models::validate_codex_model_id(value)
}

pub const CODING_AGENT_CODEX_PATH: Pref<Optional> = Pref::optional(PrefSpec {
    key: "coding_agent_codex_path",
    label: "Codex binary path",
    access: PrefAccess::Agent,
    scope: PrefScope::Global,
    value: PrefValue::Text,
    default: PrefDefault::Unset("auto-detected"),
    description: "Absolute path to the `codex` CLI used for Codex threads. Leave unset to auto-detect (~/.local/bin, Homebrew, PATH). A set path that doesn't exist fails the spawn with an error naming this setting — it never silently falls back.",
    side_effect: PrefSideEffect::None,
});

pub const MODEL_CODEX: Pref<Text> = Pref::text(PrefSpec {
    key: "model_codex",
    label: "Codex default model",
    access: PrefAccess::Human {
        hint: "the default implementer is the owner's choice: only the owner sets it, with the star in Settings → Coding agents",
    },
    scope: PrefScope::Global,
    value: PrefValue::AgentModel {
        validate: validate_codex_model,
        allowed_hint: "a model id Codex offers",
    },
    default: PrefDefault::Value("gpt-6.2-sol"),
    description: "The model a Codex thread runs on when nobody picked one, beside reasoning_codex. Lucidos pins it at spawn, so Codex's own config file never decides a Lucidos thread's model. A thread's own earlier pick still wins on its later sessions.",
    side_effect: PrefSideEffect::None,
});

pub const REASONING_CODEX: Pref<Text> = Pref::text(PrefSpec {
    key: "reasoning_codex",
    label: "Codex default effort",
    access: PrefAccess::Human {
        hint: "the default implementer is the owner's choice: only the owner sets it, with the star in Settings → Coding agents",
    },
    scope: PrefScope::Global,
    value: PrefValue::Enum(CODING_AGENT_EFFORTS),
    default: PrefDefault::Value("medium"),
    description: "The reasoning effort a Codex thread runs at when nobody picked a model or an effort, beside model_codex. A pick that names only a model runs at that model's default effort instead.",
    side_effect: PrefSideEffect::None,
});

pub const INTELLIGENCE_LADDER_CODEX: Pref<Optional> = Pref::optional(PrefSpec {
    key: "intelligence_ladder_codex",
    label: "Codex intelligence ladder",
    access: PrefAccess::Human {
        hint: "the intelligence ladder binds agents, so only the owner sets it, in Settings → Coding agents",
    },
    scope: PrefScope::Global,
    value: PrefValue::IntelligenceLadder(crate::models::codex_efforts),
    default: PrefDefault::Unset("the shipped ladder's rungs that are on"),
    description: "The rungs an agent may pick for a Codex thread, least to most intelligent, as 'model=effort' pairs separated by commas, for example 'gpt-6-luna=high, gpt-6.1-sol=medium'. Set means exactly this list, minus pairs Codex no longer offers, and a later model never joins it by itself.",
    side_effect: PrefSideEffect::None,
});

pub const ALL_SPECS: &[&PrefSpec] = &[
    &CODING_AGENT_CODEX_PATH.spec,
    &MODEL_CODEX.spec,
    &REASONING_CODEX.spec,
    &INTELLIGENCE_LADDER_CODEX.spec,
];
