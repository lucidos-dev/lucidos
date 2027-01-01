---
name: Coding Agent Lifecycle Events
description: Events, trigger subscriptions and spawns for Claude Code, Codex, Pi and Copilot. Load to watch coding-agent completion, errors, questions or permissions. Also covers coding-agent folder selection and waiting for idle.
---

<!-- domain-event: CodingAgentFailureObserved: The worked failure-monitoring script emits this domain event. -->

# Coding Agent Lifecycle Events

`CodingAgent*` names events from Claude Code, Codex, Pi and Copilot sessions. All four backends translate their output into the same `ThreadEvent` enum. A `coding_agent: CodingAgent` field tells them apart. It defaults to `ClaudeCode` on legacy DB rows, and `#[serde(alias = "agent")]` decodes rows persisted before the rename.

The session's *worktree* wraps a git repo that depends on `coding_agent_kind`:

- `lucidos` (default): a full checkout of the Lucidos source repo. It exists only when the engine was launched from a Lucidos source checkout. A packaged install ships the binary alone, so the compose destination picker hides the "Lucidos source" target and `run_coding_agent` with `folder` omitted is refused. An `.app` bundle remains packaged even when built inside a checkout; it cannot discover platform source above the bundle or through its compile-time build path.
- `app`: a sparse checkout of the workspace git, narrowed to `data/apps/<id>/` (see *app worktree*). Apply ff-merges to the workspace git's local `main`, with no engine restart and no `/harden`. `AppUiRefreshRequested` emits when iframe-bundled files change.
- `external`: a full checkout of the user-registered external git repository. No Apply / Discard surface.

`coding_agent_kind` ships on every `SessionStarted` event and persists in `thread_summaries.coding_agent_kind`, so the apply path dispatches without re-reading the event log.

### Choosing `folder` when you spawn one

`run_coding_agent`'s `folder` argument selects the kind above, so pick it before
you call. Ambiguous? Ask which folder first.

The `coding_agent` argument picks Claude Code, Codex, Pi or Copilot. Omit it to run the installed agent, Claude Code first. Naming an agent that is not installed is refused, and the refusal names the one that is. A spawn into another workspace (`workspace`) skips this check: this engine cannot see that host's agents, so an omitted `coding_agent` means Claude Code there.

**Codex persistent reasoning** requires a Codex CLI and account that support it. Enable `GPT-6.3 Astra · Persistent` on the Codex intelligence ladder first. Then pass `coding_agent: "codex"`, `model: "gpt-6.3-astra"`, and `reasoning_effort: "persistent"` to `run_coding_agent`. No other backend or model accepts this effort.

**Set up Pi or Copilot on the destination workspace.** Install either under **Settings → Coding Agents → Binaries**, or set a path to your own executable.
For Pi, configure a provider that serves the chosen model.
For Copilot, sign in to GitHub Copilot.
Managed installs for Pi support macOS and Linux on arm64 and x64.
See the *Verified version* glossary entry for how managed updates work.

Pi has no permission system of its own. Lucidos checks each Pi tool call before pi runs it.
Pi skips a repo's Claude Code hooks, and has no sub-agents and no cache keep-alive.
Pi reads the repo's skills, and answers side questions as the other coding agents do.

| `folder` | Kind | Notes |
|---|---|---|
| omitted | `lucidos` | Edits the Lucidos platform's own source. Available ONLY on an install whose engine was launched from a Lucidos source checkout; the chat system prompt's "WHAT A CODING AGENT CAN EDIT ON THIS INSTALL" section states which install this is. Full `/harden`; Apply may need an engine restart. |
| `data/apps/<id>` (workspace-relative), or an absolute app-folder path | `app` | Whole app folders only. For a one-line edit prefer the chat path (file tools plus the `lucidos` CLI) over a whole session. |
| a registered repository name or UUID from `manage_repositories` | `external` | Register the repo first; an unregistered git folder is refused. |

Refused, each with an error rather than a silent fallback: an unregistered git
folder, a non-git directory, any `data/` path outside `data/apps/<id>/`, a
subpath inside an app, a bare file path, the whole of `data/`,
`<workspace>/.lucidos/`, and system paths.

**Spawning returns immediately, and the spawn ack is not a result.** Read the
child's final response text for pass or fail before you act on it or report it.

**Do not restate review, merge or hardening behavior in the brief.** The
`folder` kind sets them, as the table shows. A restated one reads as a
prohibition: a stray "do not harden" has made a session skip a required step.
Mention one only to ask for something other than its default.

**Cross-workspace.** Use `run_coding_agent` with `relation: "top"` and
`workspace` set to the target workspace's basename on this install, or
`<workspace-slug>@<pairing>` on a paired gateway. Find the pairing in topology
knowhow or the outgoing list of `lucidos workspaces targets`. The target engine
resolves `folder` and checks for its own source checkout. A packaged install
can use this route to edit Lucidos on a source install.

Pass the user's backend and model as `coding_agent` and `model`. A unique picker label or
token can resolve to its model ID.

The gateway vouches for the caller and its spawn check. When no gateway can
vouch for a same-install target, the direct call waits for the owner's
**Allow once**. A child callback cannot cross workspaces.

Use the CLI when the task also needs an attached image. Pass the user's picks
with `--coding-agent` and `--coding-agent-model` when specified:

```bash
lucidos spawn-thread --to <workspace>@<pairing> --relation top \
  --coding-agent <backend> --coding-agent-model <model> --message '<task>'
```

`--via` selects a return route. An absolute path skips pairing. See
`system-knowhow/lucidos-cli.md` for the full flag list, including `--image <path>`.

Rebuilds, restarts and live-build checks after Apply: see the chat system
prompt's ENGINE RESTARTS and APPLYING & VERIFYING CHANGES sections.

**Backend selection.** The first send picks the backend. The compose destination picker's coding-agent chip sets `coding_agent` on the chat request. The workspace remembers its default in `coding_agent_default`.

The engine writes the resolved backend to the thread summary with the starting message. `SessionStarted.coding_agent` also names the backend. Follow-ups and recovery resume on the stored backend. A follow-up requesting a different backend gets `409 Conflict`.

Only a *successor session* may switch it, through `lucidos successor start --coding-agent`, and `thread_summaries.coding_agent` then follows the newest `SessionStarted`.

Differences a workspace can observe:

- Codex emits coarse tool events (`command_execution`, `file_change`, `mcp_tool_call`, `web_search`, `todo_list`) instead of CC's named tools (`Bash`, `Read`, `Edit`, …). Pi emits `command_execution` for a shell command, and `Read`, `Edit` and `Write` for files. Trigger conditions on `CodingAgentToolCalled.name` must match per backend.
- `UserQuestionAsked` / `UserQuestionAnswered` fire for every backend. CC routes through its `AskUserQuestion` PreToolUse hook. Codex calls `ask_user_question` on the `lucidos` MCP server. Pi calls the tool Lucidos adds to Pi, and Copilot uses its user-input callback. The answer returns inside the same turn, as the tool result. Wire triggers to `UserQuestionAsked`, not to a tool name.
- `CodingAgentPermissionRequest` / `CodingAgentPermissionResolved` always fire for CC. They fire for Codex under the default `app-server` protocol. Inside the agent sandbox Codex runs with `approvalPolicy: untrusted`. Every command then raises the same PermissionCard as a CC `Bash` call, which `coding_agent_auto_answer` can settle, and so does every out-of-worktree file change. With the sandbox off, Codex keeps its own sandbox and `on-request`, so only sandbox-escaping commands ask, as `command_execution` / `file_change`. Under the `LUCIDOS_CODEX_PROTOCOL=exec` escape hatch, Codex runs with the OS sandbox (`--sandbox workspace-write`) as the only guard and emits **no** permission events.
- Pi and Copilot route tool permission requests through Lucidos before execution.
- `/harden`, Apply / Discard, worktrees, branches and every event in this file are backend-agnostic: same lifecycle, same payload shapes.

Two recurring confusions: there is no `CodingAgentPermission*Event` separate from `UserQuestionAsked`, and there is no `CodingAgentErrored` event at all.

An engine-raised permission card also uses `UserQuestionAsked` and `UserQuestionAnswered`. It does not have a blocked question tool. The answer starts a new turn only if `permission_request.wakes_thread` is `true`.

An event hook also uses `UserQuestionAsked` and `UserQuestionAnswered`. Its card carries `hook_input` and can appear before the first message. An owner can pick a choice, write a `FreeText` reply, or cancel. An answer can open another card before the original message runs.

For the **full ThreadEvent enum**, with persistence and triggerability for every variant, see `system-knowhow/thread-events.md`. This file is the coding-agent deep-dive.

For trigger config syntax (cron vs the `on` subscription list, per-entry `condition` filters, `run.intent` discipline), see `system-knowhow/triggers.md`. For event-store column shape and the chat-side terminator events (`ResponseGenerated` / `ResponseFailed` / …), see `.claude/rules/db.md`.

## Parts

This doc is split into parts so each one fits a coding agent's tool output. Load the part that covers what you need.

| Part | Covers |
|---|---|
| `system-knowhow/coding-agent-events/triggerability-blocklist-semantics` | Triggerability: blocklist semantics |
| `system-knowhow/coding-agent-events/the-full-enumerated-list` | The full enumerated list (Persisted, low-volume: terminal-state or one-per-turn; Persisted, high-volume: pair with `condition:` (or, for streaming, blocked entirely); Transient: never persisted, broadcast over SSE only; `UserQuestion*`: the question / permission channel); Model swaps |
| `system-knowhow/coding-agent-events/billing-evidence` | Billing evidence; Concrete payload shapes (`CodingAgentIdled`; Side questions are recorded, and hidden from every agent; `UserQuestionAsked`) |
| `system-knowhow/coding-agent-events/concrete-payload-shapes` | Concrete payload shapes (continued) (`UserQuestionAnswered`; Coding-agent sign-in) |
| `system-knowhow/coding-agent-events/concrete-payload-shapes-2` | Concrete payload shapes (continued) (`CodingAgentPermissionRequest` / `CodingAgentPermissionResolved`) |
| `system-knowhow/coding-agent-events/question-vs-permission-why-both-event-fa` | Question vs. permission: why both event families exist; The error gap; Notes on `CodingAgentPromptSent` |
| `system-knowhow/coding-agent-events/resume-time-notes-prepended-to-the-next` | Resume-time notes prepended to the next prompt (The turn-gap note); Recipe-shaped guidance (Notify when a coding agent is waiting on the user; Notify when a coding-agent session finishes / produced changes; Wait for one named coding-agent session to finish; Notify when a coding agent errors); A human Stop holds automatic wakes |
