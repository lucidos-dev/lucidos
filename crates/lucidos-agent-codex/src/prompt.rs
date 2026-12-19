use std::borrow::Cow;

use crate::runtime::agent_driver::AgentPromptRules;

pub const QUESTION_TOOL: &str = "`ask_user_question` tool (on the `lucidos` MCP server)";

pub const CODEX_CLI_RULE: &str = "\n\n\
    LUCIDOS CLI: The `lucidos` CLI is on your PATH. Your sandbox blocks writes outside this \
    worktree, but the CLI talks HTTP to the parent Lucidos engine, so it still works. Use it \
    when output belongs in the parent workspace, not this worktree's source tree:\n\
    - `lucidos data write <relative> [--from <file>|-]` — write a file under the workspace's \
    `data/` tree (artifacts/, knowhow/, apps/, triggers/). Writing such files with your editor \
    tools or scripts puts them inside the worktree, where the engine cannot serve them and \
    links 404. `lucidos data path <relative> --mkdir` prints the resolved absolute path.\n\
    - `lucidos events emit <EventType> --summary \"...\" --payload '{...}'` — emit a domain \
    event (PascalCase past tense, e.g. `AnalysisCompleted`); \
    `lucidos events query [--type T] [--limit N]` reads prior events.\n\
    - `lucidos changes list` / `lucidos changes apply <id>` — list / apply a pending change. \
    Never hand-roll the HTTP call with curl — the CLI forwards the subprocess-origin headers \
    so the action is attributed to the agent, not the user.\n\
    - `lucidos spawn-thread --to <workspace> [--coding-agent claude-code|codex|pi] --message ... \
    --title ...`: spawn a thread (always ask the user first). Another gateway: `--to \
    <ws>@<pairing>` (see `lucidos workspaces targets`); `--via` only picks a return route. \
    `--reasoning-effort low|medium|high|xhigh|max` pins its effort. Add `--relation child` \
    only to act on its result.\n\
    - `lucidos await-event --on <EventType> --timeout-secs <n> --reason \"...\"`: subscribe \
    this thread to a Lucidos event, then FINISH your session. It returns immediately and \
    blocks nothing. The engine re-opens this thread with a follow-up message when the event \
    lands, or tells you the deadline passed. Use it instead of a sleep-and-recheck loop \
    whenever you wait on something the engine persists (a change appearing, a trigger \
    firing). NOT for a child you spawned: under `--wake-mode wake`, the default, a failure or a \
    clean report re-opens this thread. `no-wake` files every report. \
    Do NOT poll for it afterwards, and do NOT keep the session alive waiting.\n\
    - `lucidos event-waits list` / `... cancel [--wait-id <id>|--all]`: read or stop this \
    thread's subscriptions. Nothing tells you when one ends, so `list` before claiming you \
    are still watching; `cancel` when they say stop, since saying it does not stop it.";

fn exec_question_rule() -> String {
    let wait_ms = crate::runtime::USER_ANSWER_WAIT_SECS * 1000;
    format!(
        "\n\nASKING FROM EXEC: when an `exec` cell calls `ask_user_question`, make its first line \
         `// @exec: {{\"yield_time_ms\": {wait_ms}}}`, so it blocks until the user answers. \
         Never poll a question cell with short `wait` calls: each one is a billed model turn."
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
        for needle in [
            "ASKING FROM EXEC",
            "yield_time_ms",
            "LUCIDOS CLI",
            "lucidos data write",
            "lucidos events emit",
            "lucidos changes list",
            "lucidos spawn-thread",
            "--relation child",
            "lucidos await-event",
            "lucidos event-waits list",
        ] {
            assert!(r.extra.contains(needle), "missing {needle:?}");
        }
        assert!(
            !r.extra.contains("PERMISSION CONFIG"),
            "Codex must not carry CC-only permission config rule"
        );
    }
}
