use crate::runtime::agent_driver::AgentPromptRules;

pub const RULES: AgentPromptRules = AgentPromptRules {
    question_tool: "`ask_user_question` tool",
    extra: PI_TOOLS_RULE,
};

pub const PI_TOOLS_RULE: &str = "\n\n\
    PI TOOLS: Your tools are `read`, `bash`, `edit`, `write` and `ask_user_question`. Lucidos \
    checks every tool call before it runs, and a refused call returns the reason as its \
    result. Never repeat a refused call unchanged: change the call, or ask the user. You have \
    no sub-agents and no web search tool. Where a rule here names a Claude Code tool, use \
    yours: `Read` is `read`, `Bash` is `bash`, `Edit` is `edit` and `Write` is `write`.";
