use std::borrow::Cow;

use crate::runtime::agent_driver::AgentPromptRules;

pub const QUESTION_TOOL: &str = "`ask_user_question` tool (on the `lucidos` MCP server)";

pub const CODEX_CLI_RULE: &str = "\n\n\
    LUCIDOS CLI: Use `lucidos` to reach the parent workspace over HTTP: `lucidos data write`, \
    events, changes, threads and waits.\n\
    See `lucidos --help` or the `lucidos-cli` skill.";

fn exec_question_rule() -> String {
    let wait_ms = crate::runtime::USER_ANSWER_WAIT_SECS * 1000;
    format!(
        "\n\nASKING FROM EXEC: For `ask_user_question`, put `// @exec: {{\"yield_time_ms\": {wait_ms}}}` \
         on the first line of the cell. Wait for the answer. Never poll."
    )
}

pub fn rules() -> AgentPromptRules {
    AgentPromptRules {
        question_tool: Some(QUESTION_TOOL),
        extra: Cow::Owned(format!("{}{CODEX_CLI_RULE}", exec_question_rule())),
        needs_slash_commands_rule: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_prompt_rules_swap_question_tool_and_teach_cli_and_exec() {
        let r = rules();
        assert_eq!(r.question_tool, Some(QUESTION_TOOL));
        assert!(r.needs_slash_commands_rule);
        assert!(r.extra.contains(CODEX_CLI_RULE));
        assert!(r.extra.contains(&exec_question_rule()));
        assert!(!r.extra.contains("PERMISSION CONFIG"));
        assert!(!r.extra.contains("--allowedTools"));
    }

    #[test]
    fn codex_cli_rule_points_to_workspace_writes_and_on_demand_help() {
        assert_eq!(CODEX_CLI_RULE.trim().lines().count(), 2);
        assert!(
            CODEX_CLI_RULE.len() <= 200,
            "{} bytes",
            CODEX_CLI_RULE.len()
        );
        for needle in [
            "parent workspace",
            "lucidos data write",
            "lucidos --help",
            "`lucidos-cli` skill",
        ] {
            assert!(CODEX_CLI_RULE.contains(needle), "missing {needle:?}");
        }
    }

    #[test]
    fn exec_question_rule_uses_runtime_wait_without_polling() {
        let rule = exec_question_rule();
        let wait_ms = crate::runtime::USER_ANSWER_WAIT_SECS * 1000;
        assert!(rule.len() <= 170, "{} bytes", rule.len());
        assert!(rule.contains("first line"));
        assert!(rule.contains("`ask_user_question`"));
        assert!(rule.contains(&format!("`// @exec: {{\"yield_time_ms\": {wait_ms}}}`")));
        assert!(rule.contains("Never poll"));
    }
}
