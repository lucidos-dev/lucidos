use std::borrow::Cow;

use crate::runtime::agent_driver::AgentPromptRules;

pub const PERMISSION_CONFIG_RULE: &str = "\n\n\
    PERMISSION CONFIG: Lucidos passes `--allowedTools` to your Claude Code subprocess. This flag \
    OVERRIDES `~/.claude/settings.json` permission rules, so a tool added to `permissions.allow` \
    there has NO effect and the user keeps seeing the prompt. The prompt card remembers a grant \
    three ways: (1) `Always allow Tool(scope)` (narrow) and (2) `Always allow` (broad) record a \
    standing grant. It is PER WORKSPACE: a grant binds here and is asked again in another \
    workspace (ADR 0095). The owner edits standing grants in Settings → Permissions → Coding \
    agent permissions (ADR 0677). A session gets them at spawn and keeps that frozen flag. Bare \
    `Edit`/`Write`/`NotebookEdit` cannot be persisted through the broad button: CC settles them \
    itself, so a bare `Edit` line does nothing, and the UI hides that button. (3) `Allow <scope> \
    for this thread` records a grant this thread holds, for every tool and path, including \
    CC-protected ones. It survives a restart.";

pub fn rules() -> AgentPromptRules {
    AgentPromptRules {
        question_tool: None,
        extra: Cow::Borrowed(PERMISSION_CONFIG_RULE),
        needs_slash_commands_rule: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_code_prompt_rules_supply_permission_config_without_tool_swap() {
        let r = rules();
        assert_eq!(r.question_tool, None);
        assert!(!r.needs_slash_commands_rule);
        for needle in [
            "PERMISSION CONFIG",
            "--allowedTools",
            "~/.claude/settings.json",
            "Always allow",
            "PER WORKSPACE",
            "Coding agent permissions",
            "Bare `Edit`/`Write`/`NotebookEdit`",
            "Allow <scope> for this thread",
            "CC-protected",
        ] {
            assert!(r.extra.contains(needle), "missing {needle:?}");
        }
    }
}
