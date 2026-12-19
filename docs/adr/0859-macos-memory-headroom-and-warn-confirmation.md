# 0859: Mac build admission uses kernel headroom and confirms warn pressure

- **Status**: Accepted (amends [ADR 0177](0177-e2e-available-floor-needs-corroboration.md), [ADR 0182](0182-instantaneous-critical-pressure-is-not-distress.md), and [ADR 0351](0351-e2e-harness-owns-memory-recovery.md))
- **Date**: 2026-12-04

## Context

A mostly idle 48 GiB Mac refused a hardening run. The `vm_stat` sum reported 7.19 GiB against an 8 GiB admission floor, and one pressure reading said `warn`. The compressor held 19.66 GiB, while `kern.memorystatus_level` reported 44–50% headroom.

## Decision

1. Use the kernel's `kern.memorystatus_level` percentage of physical RAM as macOS available memory. The shared reader falls back to the `vm_stat` sum if the percentage is unreadable. The strict build prerequisite requires both probes and logs both readings.
2. At macOS admission or recovery, confirm `warn` or worse before using it to corroborate low headroom. Sample three times, three seconds apart, and clear pressure corroboration on the first `normal` or unreadable sample. Re-read headroom on pressured samples so collapse stops immediately. Confirmed `critical` does not wait again. If critical confirmation saw `normal`, do not start a warn window. Swap growth still corroborates recovery independently.
3. Raise the macOS compressor backstop from 50% to 60% of physical RAM. An explicit GiB override still wins.

## Rationale

The page sum undercounts headroom on a warm Mac with a large idle compressed pool. The kernel percentage gives a better admission signal, but pressure can still flicker independently. Confirmation keeps one `warn` from refusing an otherwise healthy host. The new backstop is 28.80 GiB on a 48 GiB host, above the recorded 25.98 GiB peak that completed without distress.

## Consequences

The extra wait is at most nine seconds by default and applies only when warn corroboration could refuse admission. Reports already include headroom, pressure, and compressor use. Strict prerequisite logs now also show the old page sum alongside the percentage for comparison.

The repository build gate no longer promises exact parity with the separate ops workspace pre-flight script. The ops gate still refuses a 25.98 GiB compressor on a 48 GiB host; the repository gate admits it at normal pressure with ample headroom.

Linux accounting and PSI stay unchanged. So do the floor and collapse thresholds, the existing critical confirmation window, swap policy, and the in-run pressure confirmation policy.

## Alternatives considered

**Lower the floor.** That leaves the decision tied to the same compressed-page artifact and weakens the stop when headroom really runs out.

**Wait for pressure to clear inside the prerequisite check.** A long wait would hold a build slot. The short confirmation distinguishes a transient reading from sustained pressure without taking over the caller's retry policy.
