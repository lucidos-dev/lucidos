# 0870: Keep recovery before router publication

- **Status**: Accepted
- **Date**: 2026-12-06

## Context

Boot recovery ran for several minutes on a long-lived workspace. Most of that
wait was repeated PostgreSQL work over immutable history, not session recovery
work that had to happen once per event.

## Decision

Keep recovery before either live router serves, and keep the session spawn gate
after router publication ([ADR 0814](0814-session-spawn-gate.md),
[ADR 0821](0821-loopback-hold-both-halves-and-dev-ports.md)). Filter and trim
history before expensive work, without changing which threads get recovered or
which state replay reconstructs.

## Rationale

An incoming request could otherwise answer a stale card, race switch-resume
settlement, or read an Apply lane before it is recovered. A new tool call could
also look orphaned to a recovery scan. These races are avoided when recovery
runs without live requests. The expensive queries can do less work without
introducing new routing or concurrency rules.

## Consequences

Boot still returns the marked startup 503 until the live router is ready.
`EngineBootCompleted` keeps the per-stage timings in workspace history so a
slowdown can be attributed even after diagnostic logs expire. No new history
index or migration is needed.

## Alternatives considered

- **Serve first and gate individual threads.** Recovery also touches
  workspace-wide state such as Apply, event waits and trigger schedules. A
  thread gate alone cannot protect those reads or writes.
- **Add an events index.** It can speed correlated scans, but creating it in a
  migration would delay one boot and would not remove the repeated work. Change
  the query shapes first and use boot timings to decide whether more is needed.
