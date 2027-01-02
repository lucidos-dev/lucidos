# 0951: The handoff estimate counts through waits on sub-threads, and a handoff pays when the work left would hit the context ceiling anyway

- **Status**: Accepted
- **Date**: 2026-12-28
- **Amends**: [0505](0505-named-handoff-checkpoints.md)
- **Amended by**: [0978: The handoff estimate prices a write at the session's own cache lifetime](0978-handoff-estimate-real-cache-lifetime.md)
- **Amended by**: [0991: The handoff estimate weighs the room left below the context ceiling](0991-handoff-estimate-room-below-the-ceiling.md)

## Context

A plan card at 265k tokens recommended staying in the session. The build then
crossed the 300k context ceiling 80 seconds after approval. The event log showed
two causes.

- **The sample ended too early.** ADR 0505 counts calls from a checkpoint to the
  first *clean turn end*. A turn that ended to wait for a sub-thread counted as
  clean, because no event wait exists for a child. Most plan-approval samples
  stopped at the plan review. The build itself was never counted.
- **The estimate ignored the ceiling ahead.** It read only whether the session
  was past the ceiling already.

Over one workspace's history, the median went from about 4 calls per unit to
about 40 once waits on sub-threads were counted through.

Plan: `docs/plans/2026-12-28-handoff-estimate-counts-the-build.md`.

## Decision

- **A turn end that awaits a sub-thread is not clean.** The child was spawned
  before the idle, is not `no-wake`, and has no resolution on the parent yet at
  the idle. It either resolves on the parent later or is still awaited now.
- **A wait starts at the spawn, queued or not.** A child held in the
  *Thread Queue* gets its summary row only at admission, which can be after the
  idle. A dropped one never gets a row. The `ThreadQueued` event dates the
  spawn.
- **The resolution event proves parentage.** A detachment clears the child's
  parent link, so the link is read only for a child awaited now.
- **A handoff pays when it adds none.** The estimate counts the ceiling handoffs
  ahead if the session stays, and if it starts fresh now. One handoff now plus
  the fresh count must be at most the stay count.
- **Growth per call is this session's own.** It is read from the main-session
  captures since the last compaction. Under 10 of them there is no forecast.
- **`pays` includes the forecast**, and the estimate names it as
  `reaches_ceiling`.
- **The *Successor card* gets no forecast.** It shows at a clean idle, where no
  remaining work is known.

## Rationale

A session that will cross the ceiling hands off anyway, in the middle of the
work. Handing off at a checkpoint costs the same one handoff and comes at a
better boundary. Comparing counts keeps a small context with long work in its
session, because a fresh start there would only add a handoff.

`pays` carries the answer so that a CLI older than the engine still gives the
right advice.

## Consequences

- Threads that wait on sub-threads record longer samples, so the estimate says
  yes more often on long work. Other threads keep their numbers.
- A finished child that is revived is not tracked. No event records when a
  revived child became owed, so its first idle can still end a sample early.
- The dollar figures do not model a later ceiling handoff. The CLI leaves them
  out when the ceiling is the reason.

## Alternatives considered

- **Hand off whenever the work left would cross the ceiling.** A fresh session
  can cross it too. On long work this adds a handoff and saves none.
- **Price the later ceiling handoff in dollars.** It needs a cost for an
  interrupted turn, which no event records.
- **Find children by their parent link alone.** A child detached after the idle
  loses the link, and its wait would then read as a clean turn end.
