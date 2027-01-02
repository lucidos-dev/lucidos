# 0917: Settle and dispatch Factory main checks on separate fires

- **Status**: Accepted
- **Date**: 2026-12-21

## Context

A Factory main check fire exceeded its time limit while settling a completed
run, starting its repair, and dispatching a queued range. A start event also
reserves its target in the fold before GitHub links the run. If dispatch dies
and the reservation expires, the fold can overlook the unchecked tip.

## Decision

A fire that enters with an active check can settle it, reconcile branches, and
start repair. A later fire dispatches the queued range. An abandoned Factory
reservation without a GitHub link returns its range to the queue and
coalesces with any newer landing.

## Rationale

Each dispatch still scans the publishable tree before building the workflow
commit and again at the [mirror push gate](0462-mirror-push-gate.md). Giving
dispatch its own fire keeps those scans off the settlement and repair path.
The existing 15-minute link deadline gives recovery a chance to find a run
after a lost reply. Waiting for a later fire prevents immediate redispatch
when GitHub keeps failing.

## Consequences

Queued work may wait for the next scheduled fire. The existing deadline alerts,
linked abandonment policy, and legacy handoff keep their semantics. The fold
checkpoint version advances so historical unlinked Factory abandonments
return their ranges during replay.

## Alternatives considered

Raising the trigger deadline would leave both operations competing for the
same budget. Immediately dispatching after abandonment would put publication
back on the settlement path and retry during an ongoing GitHub outage.
