# 0904: Script-trigger retry results stay outside foreground turns

- **Status**: Accepted
- **Date**: 2026-12-17

## Context

After **Grant and run again**, a script retry ran without a thread of its own. The original refusal thread offered no evidence of the result. A subsequent user turn can already be running or parked in that thread when the retry finishes.

## Decision

The scheduler appends one `ScriptTriggerRetryFinished` event to the refusal thread with the retry's queue-entry ID, trigger ID, and typed outcome. The transcript renders it independently of the foreground turn. It is not a turn event or an event-subscription source.

## Rationale

The thread append lock ([ADR 0360](0360-a-threads-events-commit-in-sequence-order.md)) orders transactions, not turns. A synthetic message and response can move the foreground starter and terminal projections ([ADR 0872](0872-recover-turn-state-projection.md)), making a live follow-up idle and hiding it from recovery. A result with no turn ownership avoids the collision at the source.

## Consequences

History retains the original refusal and the retry result. The report adds no user slot, leaves a parked card untouched, and does not wake a parent or consume a pending continuation. Normal scheduler outcomes still serve automation.

## Alternatives considered

- A synthetic message and response reuse turn rendering but also claim turn ownership, even when appended together.
- Waiting for the foreground turn to settle can delay the result indefinitely behind a parked question.
- A user-only message misattributes a scheduler result to the user.
