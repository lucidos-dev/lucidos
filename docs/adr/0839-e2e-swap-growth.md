# 0839: E2E swap stops on growth or high swap under warning pressure

- **Status**: Accepted
- **Date**: 2026-11-29

The swap corroboration rule is superseded by [ADR 0849](0849-memory-corroboration-needs-swap-growth.md).
The standalone swap stop below still stands.

## Context

macOS can retain swapped-out pages after pressure clears. A host reported normal
kernel pressure and 59% free memory with 2.47 GB of swap in use. The old 1 GB
absolute ceiling stopped browser e2e on that reading.

## Decision

Capture swap at browser-run start. Stop if peak swap grew by more than
`LUCIDOS_E2E_SWAP_MAX_GB`, or if a reading above that limit also reported warn
or worse pressure. Use the same rule and run-start baseline during recovery.

This supersedes the standalone swap stop in [ADR 0176](0176-available-floor-measures-sustained-scarcity.md)
and [ADR 0177](0177-e2e-available-floor-needs-corroboration.md).
Any swap can still corroborate critical pressure or the available-memory floor.
The pre-flight gate retains its existing policy.

## Rationale

Growth measures pages added to swap during the run, and a warning gives a high
absolute reading current context. The sampler keeps the two readings together
for the warning arm. A warning in one sample and high swap in another do not
establish that both held at once.

## Consequences

At normal pressure, unchanged swap can exceed the ceiling. Growth beyond the
ceiling can still prevent recovery until swap use drops. When the baseline
cannot be read, the guard can still stop on high swap under warning pressure.

## Alternatives considered

Raising the absolute ceiling would still make admission depend on earlier
activity. Using growth alone would miss high swap alongside warning pressure
when the run starts with swap already in use.
