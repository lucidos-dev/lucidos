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
    PI TOOLS: If refused, change the call or ask; never retry unchanged. \
    Claude Code Read/Bash/Edit/Write → read/bash/edit/write. No sub-agents or web search.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_prompt_rules_swap_question_tool_and_supply_pi_tools() {
        let r = rules();
        assert_eq!(r.question_tool, Some(QUESTION_TOOL));
        assert!(r.needs_slash_commands_rule);
        assert!(r.extra.len() <= 170, "{} bytes", r.extra.len());
        assert!(r.extra.contains("never retry unchanged"));
        assert!(r.extra.contains("change the call or ask"));
        assert!(r
            .extra
            .contains("Read/Bash/Edit/Write → read/bash/edit/write"));
        assert!(r.extra.contains("No sub-agents or web search"));
        assert!(!r.extra.contains("MCP server"));
        assert!(!r.extra.contains("PERMISSION CONFIG"));
        assert!(!r.extra.contains("--allowedTools"));
        assert!(!r.extra.contains("LUCIDOS CLI"));
    }
}
