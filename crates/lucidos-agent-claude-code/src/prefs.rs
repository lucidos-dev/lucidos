use lucidos_core::core::preference_catalog::{
    Optional, Pref, PrefAccess, PrefDefault, PrefScope, PrefSideEffect, PrefSpec, PrefValue, Text,
    CODING_AGENT_EFFORTS,
};

fn validate_claude_code_model(value: &str) -> Result<(), String> {
    crate::models::validate_cc_model_id(value)
}

pub const CODING_AGENT_CLAUDE_PATH: Pref<Optional> = Pref::optional(PrefSpec {
    key: "coding_agent_claude_path",
    label: "Claude Code binary path",
    access: PrefAccess::Agent,
    scope: PrefScope::Global,
    value: PrefValue::Text,
    default: PrefDefault::Unset("auto-detected"),
    description: "Absolute path to the `claude` CLI used for Claude Code threads. Leave unset to auto-detect (~/.local/bin, ~/.claude/local, Homebrew, PATH). A set path that doesn't exist fails the spawn with an error naming this setting — it never silently falls back.",
    side_effect: PrefSideEffect::None,
});

pub const CODING_AGENT_CLAUDE_PERMISSION_MODE: Pref<Text> = Pref::text(PrefSpec {
    key: "coding_agent_claude_permission_mode",
    label: "Claude Code permission mode",
    access: PrefAccess::Agent,
    scope: PrefScope::Global,
    value: PrefValue::Enum(&["accept-edits", "auto"]),
    default: PrefDefault::Value("accept-edits"),
    description: "Which of Claude Code's own permission modes coding-agent threads run in. 'accept-edits' is the default and cards anything outside the session's working directories. 'auto' lets Claude Code's safety classifier approve routine actions instead, which reaches shapes no allowlist can (a `cd` combined with a redirect, a write, or git). Four costs: it ignores a bare `Bash` entry in Coding agent permissions, it denies rather than cards when the classifier is unreachable, a denial streak falls back to prompting, and each gated call pays a classifier round-trip. Applies to new sessions.",
    side_effect: PrefSideEffect::None,
});

/// The auto-compact trial's switch. A temporary measure:
/// `docs/temporary-measures.md` § "Auto-compact trial".
pub const CODING_AGENT_AUTO_COMPACT_TRIAL: Pref<Text> = Pref::text(PrefSpec {
    key: "coding_agent_auto_compact_trial",
    label: "Auto-compact trial",
    access: PrefAccess::Agent,
    scope: PrefScope::Global,
    value: PrefValue::Enum(lucidos_core::engine::thread_events::auto_compact::TRIAL_MODES),
    default: PrefDefault::Value("off"),
    description: "The auto-compact trial for Claude Code threads. 'off' (the default) leaves Claude Code's own compaction alone. 'ab' gives a 400k-token auto-compact window to half of all top-level threads, each with its sub-threads and successors, picked by a stable hash. A thread keeps the arm it first ran in. 'on' gives every family that window. A workspace CLAUDE_CODE_AUTO_COMPACT_WINDOW env var always wins. Applies to new sessions.",
    side_effect: PrefSideEffect::None,
});

pub const MODEL_CLAUDE_CODE: Pref<Text> = Pref::text(PrefSpec {
    key: "model_claude_code",
    label: "Claude Code default model",
    access: PrefAccess::Human {
        hint: "the default implementer is the owner's choice: only the owner sets it, with the star in Settings → Coding agents",
    },
    scope: PrefScope::Global,
    value: PrefValue::AgentModel {
        validate: validate_claude_code_model,
        allowed_hint: "a model id Claude Code offers",
    },
    default: PrefDefault::Value("claude-opus-5-5"),
    description: "The model a Claude Code thread runs on when nobody picked one, beside reasoning_claude_code. Lucidos pins it at spawn, so Claude Code's own settings file never decides a Lucidos thread's model. A thread's own earlier pick still wins on its later sessions.",
    side_effect: PrefSideEffect::None,
});

pub const REASONING_CLAUDE_CODE: Pref<Text> = Pref::text(PrefSpec {
    key: "reasoning_claude_code",
    label: "Claude Code default effort",
    access: PrefAccess::Human {
        hint: "the default implementer is the owner's choice: only the owner sets it, with the star in Settings → Coding agents",
    },
    scope: PrefScope::Global,
    value: PrefValue::Enum(CODING_AGENT_EFFORTS),
    default: PrefDefault::Value("medium"),
    description: "The reasoning effort a Claude Code thread runs at when nobody picked a model or an effort, beside model_claude_code. A pick that names only a model runs at that model's default effort instead.",
    side_effect: PrefSideEffect::None,
});

pub const INTELLIGENCE_LADDER_CLAUDE_CODE: Pref<Optional> = Pref::optional(PrefSpec {
    key: "intelligence_ladder_claude_code",
    label: "Claude Code intelligence ladder",
    access: PrefAccess::Human {
        hint: "the intelligence ladder binds agents, so only the owner sets it, in Settings → Coding agents",
    },
    scope: PrefScope::Global,
    value: PrefValue::IntelligenceLadder(crate::models::cc_efforts),
    default: PrefDefault::Unset("the shipped ladder's rungs that are on"),
    description: "The rungs an agent may pick for a Claude Code thread, least to most intelligent, as 'model=effort' pairs separated by commas, for example 'claude-sonnet-5-5=high, claude-opus-5-5=medium'. Set means exactly this list, minus pairs Claude Code no longer offers, and a later model never joins it by itself. Settings → Coding agents edits it. A workspace may build it from its own measurements. lucidos intelligence-ladder shows the effective ladder.",
    side_effect: PrefSideEffect::None,
});

pub const ALL_SPECS: &[&PrefSpec] = &[
    &CODING_AGENT_CLAUDE_PATH.spec,
    &CODING_AGENT_CLAUDE_PERMISSION_MODE.spec,
    &CODING_AGENT_AUTO_COMPACT_TRIAL.spec,
    &MODEL_CLAUDE_CODE.spec,
    &REASONING_CLAUDE_CODE.spec,
    &INTELLIGENCE_LADDER_CLAUDE_CODE.spec,
];

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_core::core::preference_catalog::validate;

    #[test]
    fn claude_code_ladder_spec_rejects_malformed_values() {
        for bad in ["", "claude-sonnet-5-5", "claude-sonnet-5-5=ultra"] {
            assert!(
                validate(&INTELLIGENCE_LADDER_CLAUDE_CODE.spec, bad).is_err(),
                "expected '{bad}' to fail ladder validation"
            );
        }
        assert!(validate(
            &INTELLIGENCE_LADDER_CLAUDE_CODE.spec,
            "claude-sonnet-5-5=high, claude-opus-5-5=medium"
        )
        .is_ok());
    }
}
