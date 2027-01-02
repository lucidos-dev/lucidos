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
An automated trigger cannot approve OAuth history repair. Check that any trigger
handling a refused projection checkpoint replays rather than retrying a repair.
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

`lucidos.ui.preferSize` and automatic video sizing store hints in the browser. Neither writes a thread event, so triggers cannot subscribe to these hints. `DashboardArranged` accepts `tall` alongside the other widget tile sizes.

`ChildReportTakeOffered` marks a withdrawn mid-turn take before the CLI acknowledges it. Look for `ChildReportTaken`, `CodingAgentInputRead`, or `QueuedMessageRemoved` to tell that the report settled.

Prompt and watchdog question retirement writes `UserQuestionAnswered` (`Superseded` or `Canceled`) before `CodingAgentPromptSent` or `ContinuationRequested`, without changing trigger event names or subscriptions.

A device Stop on a parked card writes no `ContinuationRequested` for the waiting reports.
An automatic resume queued over a standing Stop settles as `ResponseCanceled` with cause `user_stop` under the system actor.
A trigger on `ResponseCanceled` should not read that system event as a second owner Stop.

A trigger for a prepared card's decision subscribes to the bound domain event,
not `QuestionCardPrepared`. The prepare event means only that the card was
stored. The verified device pick records the bound event with its answer.

Engine-raised permission cards record answers quietly by default. A card opens a new turn only when `permission_request.wakes_thread` is `true`, and waking never runs a trigger by itself.

A `ReactionAdded` whose `reply_event_id` names a text the app does not draw still shows, under the reply's last message.
Its name and payload are unchanged, so a trigger on it needs no change.

A trigger cannot use the `send-diagnostic-bundle` permission. Flag trigger instructions that depend on sending a diagnostic bundle as **broken**.
See `system-knowhow/lucidos-cli/subcommands-2.md` § `lucidos diagnostic-bundle`.

Permission-card signature bindings do not change trigger event names, payloads, or subscriptions.

`ChangeApplyRequested` (with optional `attempt`, `commit_sha`, `snapshot_sha`, and `files`), `ProposalWithheld` (with optional `hook_refusal`), and `ChangeApplyAnswered` do not change trigger subscriptions.

`ReviewVerdictRecorded` is a system event emitted per validated review verdict; query it by event type rather than thread ID. Optional `cycle` and `round` fields on `SessionStarted` (`review_range`) do not change trigger subscriptions.

Codex `persistent` reasoning applies only to `run_coding_agent` with `gpt-6.3-astra` and does not change trigger event names or subscriptions.

Optional `fork_sha` on `SessionStarted` records a parent-forked integrated sub-thread's base commit and does not change trigger event names or subscriptions.

Check triggers that look up a child from a completion report. Flag unconditional lookups as **broken** when they ignore `never_started`. See [cross-thread events](../thread-events/changes-per-thread-coding-agent-change-p.md#cross-thread--context).

Keep carried main repair subscriptions. See
[`thread-events.md`](../thread-events.md) for compatible Factory verdicts.
For Factory check authority, inspect the effective `standing_instruction`
flag in the trigger listing, not a writable field in trigger configuration.

## Parts

This section is split into parts so each one fits a coding agent's tool output. To run the section, load every part below, in order.

| Part | Covers |
|---|---|
| `system-knowhow/workspace-audit/triggers/scan` | Scan; Checks |
| `system-knowhow/workspace-audit/triggers/checks` | Remediation (Listing an MCP server a trigger uses; Granting a trigger coding agents or a program; Rewriting an old-form `tap`); Diagnostic evidence |
