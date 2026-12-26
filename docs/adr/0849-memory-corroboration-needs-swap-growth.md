# 0849: Require observed swap growth to corroborate memory pressure

- **Status**: Accepted
- **Date**: 2026-12-02

## Context

The build gate refused a Mac with normal kernel pressure, less than 8 GB
available, and swap left over from earlier activity. [ADR 0839](0839-e2e-swap-growth.md)
stopped treating old swap as standalone distress, but still let it corroborate
low available memory or critical pressure.

## Decision

Only observed growth over a readable run-start baseline can corroborate an e2e
available-memory or critical-pressure stop. The build and pre-flight gates have
no baseline, so neither uses swap to corroborate.

This supersedes only the swap corroboration clauses of [ADR 0177](0177-e2e-available-floor-needs-corroboration.md),
[ADR 0182](0182-instantaneous-critical-pressure-is-not-distress.md) and
[ADR 0839](0839-e2e-swap-growth.md).

## Rationale

Swapped pages can remain after pressure clears. Growth supplies evidence of
activity during the run, but a nonzero reading by itself does not. Below the
available line, build admission is still corroborated by the kernel: the macOS
pressure level or Linux PSI.

## Consequences

An uncorroborated critical reading goes through the existing confirmation
window. Critical pressure with collapsed headroom still stops immediately.
The available-memory calculation, thresholds, runaway backstop and standalone
swap distress stop are unchanged. In particular, high swap measured alongside
warn or worse still stops e2e even without a baseline.

## Alternatives considered

Raising the swap threshold still lets old activity decide whether work starts.
Counting inactive pages as available would guess at reclaimability instead of
using the kernel's pressure signal.
