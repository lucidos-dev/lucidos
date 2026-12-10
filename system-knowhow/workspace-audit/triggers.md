---
name: Workspace audit: triggers
description: The triggers audit section. Procedure in intent, stale run.knowhow, subscriptions on retired event names, slugs, orphaned trigger knowhow, notification taps. Unlisted MCP servers a trigger uses. Grants: coding agents started without one and commands outside an approved program scope.
sources: ["docs/taxonomy.md", "crates/lucidos-core/src/ports/scheduler/triggers/definition.rs", "system-knowhow/triggers.md", "system-knowhow/triggers/*.md", "system-knowhow/running-python.md", "system-knowhow/running-python/*.md", "system-knowhow/thread-events.md", "system-knowhow/thread-events/*.md", "system-knowhow/coding-agent-events.md", "system-knowhow/coding-agent-events/*.md", "system-knowhow/plugins.md", "system-knowhow/plugins/*.md", "system-knowhow/js-sdk.md", "system-knowhow/js-sdk/*.md", "system-knowhow/best-practices.md", "system-knowhow/best-practices/*.md", "crates/lucidos-chat/src/engine/chat/process/system_prompt.rs", "crates/lucidos-events/src/engine/thread_events/*", "crates/lucidos-core/src/engine/thread_events/*", "crates/lucidos-core/src/ports/notifications/*", "crates/lucidos-agent-session/src/engine/agent_session/spawn_gate.rs", "crates/lucidos-engine/src/engine/ports/agent_session.rs"]
---

# Workspace audit section: triggers

One *audit section* of `system-knowhow/workspace-audit`. The root says how to
run it alone or in a full pass, how to merge its receipts, and how to write
the report. This file carries its scan, its checks and its fixes.

Command permission events may carry a decision trace.
That optional payload does not change event names or triggerability.
Coding-agent subscriptions still use the same event names and wire channel.
The `coding_agent` value belongs to the persisted thread summary source.
For managed binary subscriptions, use the persisted events in
`system-knowhow/thread-events/thread-lifecycle.md` § Managed coding agent updates report as system events.

An event hook card on a trigger thread means the fire is waiting for the owner. `HookStartParked` records the visible starter. Look for `TriggerStarted` or `EventHookRefused` to see how the wait settled.

A `BatchItemRan` receipt for `workspace_deletion` covers the named group.
Check its outcome before counting any of the group as moved to Trash.

Frontend preview storage prefixes affect browser app state, not trigger execution or permissions.

A workspace move does not change its trigger subscriptions or workspace address.
`SessionStarted` may report a fresh session after an owner-approved move. See
`system-knowhow/thread-events/chat-agentic-loop-2.md` § Resume / continuation.

`lucidos.ui.preferSize` stores browser-local widget size hints and writes no thread event, so triggers cannot subscribe to them. `DashboardArranged` accepts `tall` alongside the other widget tile sizes.

`ChildReportTakeOffered` marks a withdrawn mid-turn take before the CLI acknowledges it. Look for `ChildReportTaken`, `CodingAgentInputRead`, or `QueuedMessageRemoved` to tell that the report settled.

Prompt and watchdog question retirement writes `UserQuestionAnswered` (`Superseded` or `Canceled`) before `CodingAgentPromptSent` or `ContinuationRequested`, without changing trigger event names or subscriptions.

Engine-raised permission cards record answers quietly by default. A card opens a new turn only when `permission_request.wakes_thread` is `true`, and waking never runs a trigger by itself.

A trigger cannot use the `send-diagnostic-bundle` permission. Flag trigger instructions that depend on sending a diagnostic bundle as **broken**.
See `system-knowhow/lucidos-cli/subcommands-2.md` § `lucidos diagnostic-bundle` for the current export hold.

Permission-card signature bindings do not change trigger event names, payloads, or subscriptions.

## Parts

This section is split into parts so each one fits a coding agent's tool output. To run the section, load every part below, in order.

| Part | Covers |
|---|---|
| `system-knowhow/workspace-audit/triggers/scan` | Scan; Checks |
| `system-knowhow/workspace-audit/triggers/checks` | Remediation (Listing an MCP server a trigger uses; Granting a trigger coding agents or a program; Rewriting an old-form `tap`); Diagnostic evidence |
