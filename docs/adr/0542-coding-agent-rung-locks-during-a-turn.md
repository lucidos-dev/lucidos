# 0542: Coding-agent threads save rung picks for the next turn and keep the running rung visible

- **Status**: Accepted
- **Date**: 2026-10-21
- **Amended**: 2026-12-03

## Context

A coding-agent thread's rung (model and reasoning effort) could change while
a turn ran. Each backend took it differently:

- Claude Code applied a model pick to the running turn (`set_model`).
- Claude Code takes effort only at spawn, so an effort pick interrupted the
  turn and resumed it at the new effort. That took a stop reason, a cancel
  cause, a resume message, and a ledger of inputs the restart discarded.
- Codex applied both at its next turn.

Between turns, a pick on a started thread lived only in a browser signal until
the next follow-up carried it. A reload, a focus change or another device lost
it. The "Answered by" popover read the previous exchange's rung until the new
session reported its own, because a coding-agent `MessageReceived` carried no
model.

## Decision

A coding-agent rung pick is saved immediately through
`POST /api/v1/coding-agent/control`, including while a turn runs. It applies to
the next turn. The running turn keeps its model, effort, and subprocess.

This amends the original mid-turn refusal policy to match ADR 0544. Users can
pick during work without waiting for the turn to end.

- **Picks are durable.** `CodingAgentSettingsChanged` with `request_event_id: None`
  and the user's actor records the pick. A later pick replaces earlier picks.
- **Applied settings stay distinct.** Turn startup and `Init` stamps carry
  `request_event_id: Some(origin_id)`. Cache keep-alive, side questions, switch
  estimates, and "Answered by" read the applied pair, never a pending pick.
- **The start gate orders startup and picks.** `TurnStartGate` serializes turn
  startup resolution and initial applied stamping against `record_rung_pick`.
- **Queued follow-ups respect pending picks.** When a pending pick differs from
  the live session, `InputGate` leaves unforwarded queued follow-ups for the
  next session and exits the subprocess at idle.
- **The pill stays truthful.** `GET /api/v1/coding-agent/commands` returns the
  running pair plus `pending_model` and `pending_reasoning_effort` while a turn
  is open. The pill keeps the running rung with `*`, and the popover shows
  `Running` and `* Next turn`. Once idle, the saved pair becomes the face.
- **Live mid-turn switching stays gone.** `ControlRequest` carries no live
  `set_model` or effort restart. A coding-agent `MessageReceived` carries the
  model and effort its turn runs on.

## Rationale

A mid-turn change is rare, and every mid-turn path was a different contract
with its own failure modes. A turn interrupted for an effort pick is the worst
of them: it spends a cache rebuild and a resume to change a setting the user
could have changed a minute later for free. Locking the rung for the turn
removes all three paths and makes both backends behave the same.

Recording the pick on the server makes it a preference like any other: it
survives a reload and shows on every device (CLAUDE.md § Engine
Statelessness).

## Consequences

- Live `set_model`, the effort restart and Codex's next-turn model path are
  gone. `ControlRequest` carries only `Interrupt`.
- Persisted events from before still name `CancelCause::EffortRestart` and the
  `effort_restart` continuation reason. Both still deserialise and render.
- The warm-cache dialog (hand off, keep, or switch) still runs before a pick.
  While a turn runs, the handoff option is hidden.
- A user who wants a new rung mid-turn picks it for the next turn, or stops the
  turn to start on it immediately.

## Alternatives considered

- **Lock the rung for the thread's life**, and switch only by a handoff.
  Rejected: on a cold cache an in-place switch is free and keeps the whole
  conversation, while a successor keeps only a narrative.
- **Fix only the popover**, keeping every mid-turn path. Rejected: it leaves
  three contracts and the lost browser pick in place.
- **Keep the pending pick in the browser** until the next send. Rejected: it
  is lost on a reload and invisible to other devices.
