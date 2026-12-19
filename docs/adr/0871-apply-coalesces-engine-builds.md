# 0871: Coalesce Apply bursts before launching the first engine build

- **Status**: Accepted
- **Date**: 2026-12-07

## Context

Three Applies landed in 12 seconds and triggered two compiles. The first
build had already pinned its snapshot when the other changes landed. The
engine joined both Applies and built again after it verified the first binary.

## Decision

An Apply or self-heal build waits until it observes 20 seconds of stable HEAD.
It polls every two seconds and caps the wait at two minutes. The engine
reports `Building` during the wait.

Explicit Rebuild and Retry start immediately. Follow-up builds also start
immediately. This amends [ADR 0412](0412-apply-joins-the-running-engine-build.md)
and keeps its rule that Apply joins the build in flight.

## Rationale

The gaps between consecutive Lands in one observed week were:

| Gap | Count |
| --- | ---: |
| 10 seconds or less | 44 |
| 11 to 20 seconds | 9 |
| 21 to 30 seconds | 4 |
| 31 to 60 seconds | 7 |
| 1 to 5 minutes | 12 |
| Over 5 minutes | 144 |

The window covers 53 of the 57 gaps of 30 seconds or less. A burst can save
an entire compile. An isolated Apply adds a 20-second wait on an idle checkout.

## Consequences

The cap lets builds proceed during sustained Lands. If HEAD moves after the
script pins its snapshot, the existing delivery check can schedule a follow-up.

`EngineBuildCompleted.duration_ms` includes the quiet window. The event also
records how many scripts launched and how long the final run took through
verification.

## Alternatives considered

- **Start immediately.** This saves 20 seconds on an isolated Apply, but
  changes in a burst can cost a second compile.
- **Kill and retarget on each Land.** Aborting a compile discards work already
  in progress and reintroduces the failure mode addressed by ADR 0412.
