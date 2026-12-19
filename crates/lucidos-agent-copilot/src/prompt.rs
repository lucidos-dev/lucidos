use std::borrow::Cow;

use crate::runtime::agent_driver::AgentPromptRules;

pub const QUESTION_TOOL: &str = "`ask_user` tool";

pub fn rules() -> AgentPromptRules {
    AgentPromptRules {
        question_tool: Some(QUESTION_TOOL),
        extra: Cow::Borrowed(COPILOT_TOOLS_RULE),
        needs_slash_commands_rule: true,
    }
}

pub const COPILOT_TOOLS_RULE: &str = "\n\n\
    COPILOT TOOLS: Lucidos checks every tool call before it runs, and a refused call returns \
    the reason as its result. Never repeat a refused call unchanged: change the call, or ask \
    the user with `ask_user`. Where a rule here names a Claude Code tool, use your Copilot \
    equivalent (`bash`, `view`, `edit`, `create`, `grep`, `glob`, `ask_user`).";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copilot_prompt_rules_swap_question_tool_and_supply_copilot_tools() {
        let r = rules();
        assert_eq!(r.question_tool, Some(QUESTION_TOOL));
        assert!(r.needs_slash_commands_rule);
        assert!(r.extra.contains("COPILOT TOOLS"));
        assert!(!r.extra.contains("MCP server"));
        assert!(!r.extra.contains("PERMISSION CONFIG"));
        assert!(!r.extra.contains("LUCIDOS CLI"));
    }
}
