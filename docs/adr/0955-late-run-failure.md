# 0955: A failure stored after a newer run was asked for lands as `SupersededRunFailed`

- **Status**: Accepted
- **Date**: 2026-12-28

## Context

A coding-agent run fails, and its failure is stored a moment later. The user can
press Continue or send a message in between. The old run's `ResponseFailed` then
landed after the newer run's start. The thread read as failed while the newer run
worked, its parent was told it had ended, and its Thread Queue entry was freed.

Two paths wrote that failure, and neither looked for a newer run. A third step,
the dispatcher's settle, aborted any thread that still read `running`.

## Decision

Every writer of a run's own failure calls `EventBus::emit_run_failure`. Under the
append lock it checks whether the run has settled and whether a newer run was asked
for. With a newer run it stores `SupersededRunFailed` instead of `ResponseFailed`.
The dispatcher's settle step makes the same check and then writes nothing.

`SupersededRunFailed` has the fields of `ResponseFailed`. It is metadata and has no
projection effect. The transcript shows its error on the turn that failed.

## Rationale

- **About 20 readers take `ResponseFailed` as "the current turn ended".** A
  separate type is wrong for none of them. A flag would have to reach each one.
- **The lock is what closes the gap.** Continue appends an event and needs no
  claim on the thread, so holding the claim protects nothing.
- **Doubt lands as `ResponseFailed`.** A wrong "failed" is visible, and a hidden
  failure is not.

## Consequences

- A newer run is a `ContinuationRequested`, a `TriggerStarted`, a `MessageReceived`
  or an engine prompt with text, stored after the failed run's start. One that the
  failed run took in does not count, and neither does a removed message.
- A reaction's `MessageReceived` does not count. A live session that takes one in
  leaves no mark, so counting it could leave a dead run `running`.
- A message sent after the failed run's start is still owed. A resume reads past a
  late failure until it reaches the event that started the failed run. It leaves
  out a message the user removed.
- Two quick Continue requests are both dispatched. The dispatcher ignores a session
  event that names another request.
- Removing the last waiting message can leave a thread `running` with no run. The
  same append then adds the terminal: the `ResponseFailed`, or a `ResponseAborted`
  with `StaleSettle` when that failure was already stored.
- A trigger on `ResponseFailed` does not fire for a late failure.
- The error stands on its own row when its turn is not loaded, was already
  answered, or also holds the newer run.
- `ContinuationStarted` on a coding-agent thread now names its
  `ContinuationRequested`, so a failed Continue shows its error on its own turn.

Two gaps remain:

- **A run that panics** writes its failure without an anchor, from
  `monitor_cc_task`.
- **A newer run started by a sub-thread's report or an event wait** is not
  recognised, because those events do not always start a run.

The delayed parent card of an earlier failure no longer clears a follow-up's
owed report. The card records the turns it covers, and a later turn keeps its
report owed (`covers_through_sequence`).

## Alternatives considered

- **Drop the late failure and log it.** The user would never see the error.
- **A flag on `ResponseFailed`.** Each reader must learn it, including SQL that
  matches on the event type. A missed one keeps the bug.
- **Guard only the status projection.** The parent callback, the turn state and the
  Thread Queue would still end the newer run.
