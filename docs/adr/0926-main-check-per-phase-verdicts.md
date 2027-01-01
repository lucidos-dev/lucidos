# 0926: Separate failed main-check phases from shards with no verdict

- **Status**: Accepted
- **Date**: 2026-12-23
- **Amends**: [0562](0562-shard-setup-failure-is-no-verdict.md)

## Context

A mixed main check went red correctly, but its summary called every nonzero
phase a failure. A failed browser project could also hide a shard that never
reported a verdict. The repair thread could not tell which parts needed a fix.

## Decision

Classify each phase and shard as `pass`, `fail` or `no-verdict` from its
settled exit code. Report failed phases in `failed_phases` and record each
shard without a verdict in `no_verdict`, with its phase, shard ID and reason.

## Rationale

Exit codes distinguish a failed test run from missing evidence. A real
failure still makes the check red, even when another shard has no verdict.
The repair thread needs both facts, but only the failure calls for a fix.

## Consequences

A failed phase without a named test gets a phase-level finding. A check
with only missing verdicts is still abandoned without a repair thread.
A historical report without shard rows can name a no-verdict phase but
cannot name its shard or reason. Retry and repair attribution stay the same.

## Alternatives considered

- **Classify outcomes by matching `ERROR:` text in the formatter.** Log copy
  can change without changing the verdict. Logs can explain an outcome but
  do not decide it.
- **Report only the aggregate exit.** It preserves the red but loses which
  shards never returned evidence, including those inside a failed project.
