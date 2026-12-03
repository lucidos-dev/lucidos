use std::borrow::Cow;

use crate::runtime::agent_driver::AgentPromptRules;

pub const QUESTION_TOOL: &str = "`ask_user_question` tool";

pub fn rules() -> AgentPromptRules {
    AgentPromptRules {
        question_tool: Some(QUESTION_TOOL),
        extra: Cow::Borrowed(PI_TOOLS_RULE),
        needs_slash_commands_rule: true,
    }
}

pub const PI_TOOLS_RULE: &str = "\n\n\
    PI TOOLS: Your tools are `read`, `bash`, `edit`, `write` and `ask_user_question`. Lucidos \
    checks every tool call before it runs, and a refused call returns the reason as its \
    result. Never repeat a refused call unchanged: change the call, or ask the user. You have \
    no sub-agents and no web search tool. Where a rule here names a Claude Code tool, use \
    yours: `Read` is `read`, `Bash` is `bash`, `Edit` is `edit` and `Write` is `write`.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_prompt_rules_swap_question_tool_and_supply_pi_tools() {
        let r = rules();
        assert_eq!(r.question_tool, Some(QUESTION_TOOL));
        assert!(r.needs_slash_commands_rule);
        assert!(r.extra.contains("PI TOOLS"));
        assert!(!r.extra.contains("MCP server"));
        assert!(!r.extra.contains("PERMISSION CONFIG"));
        assert!(!r.extra.contains("LUCIDOS CLI"));
    }
}
