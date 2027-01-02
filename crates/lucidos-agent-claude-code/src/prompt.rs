use std::borrow::Cow;

use crate::runtime::agent_driver::AgentPromptRules;

pub const PERMISSION_CONFIG_RULE: &str = "\n\n\
    PERMISSION CONFIG: Don't edit `~/.claude/settings.json` permissions; Lucidos sets `--allowedTools`.";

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
        assert_eq!(r.extra.trim().lines().count(), 1);
        assert!(r.extra.len() <= 110, "{} bytes", r.extra.len());
        assert!(r
            .extra
            .contains("Don't edit `~/.claude/settings.json` permissions"));
        assert!(r.extra.contains("Lucidos sets `--allowedTools`"));
    }
}
