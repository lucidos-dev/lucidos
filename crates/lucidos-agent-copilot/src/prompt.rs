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
    COPILOT TOOLS: If refused, revise or ask with `ask_user`; never retry unchanged. \
    Claude Code Read/Bash/Edit/Write/Grep/Glob → view/bash/edit/create/grep/glob.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copilot_prompt_rules_swap_question_tool_and_supply_copilot_tools() {
        let r = rules();
        assert_eq!(r.question_tool, Some(QUESTION_TOOL));
        assert!(r.needs_slash_commands_rule);
        assert!(r.extra.len() <= 170, "{} bytes", r.extra.len());
        assert!(r.extra.contains("never retry unchanged"));
        assert!(r.extra.contains("revise or ask with `ask_user`"));
        assert!(r
            .extra
            .contains("Read/Bash/Edit/Write/Grep/Glob → view/bash/edit/create/grep/glob"));
        assert!(!r.extra.contains("MCP server"));
        assert!(!r.extra.contains("PERMISSION CONFIG"));
        assert!(!r.extra.contains("--allowedTools"));
        assert!(!r.extra.contains("LUCIDOS CLI"));
    }
}
