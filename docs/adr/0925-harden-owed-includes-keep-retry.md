# 0925: Keep a targeted harden retry when explicit suite requests are already owed

- **Status**: Accepted
- **Date**: 2026-12-22
- **Amends**: [0689](0689-harden-test-only-retry-pass.md)

## Context

Changing the saved include list forced a full round, even when the failed
round already owed the requested suite. For example, explicitly including `ts`
after it failed alone discarded its targeted retry and baseline. With no
intervening commits, a passing `ts` retry could have finished hardening.

## Decision

Keep the targeted retry only when every added request is already owed. A suite
is owed if the retry record lists it and retry planning keeps every recorded
obligation for that suite. A whole-suite obligation survives if the plan keeps
the suite. A named obligation survives only if the plan keeps that name.

If any added request is not owed, discard the retry plan and its filters. Run
the full set with all retained requests, including the added ones.

## Rationale

The verdict records obligations only for selected suites. Retry rounds run a
subset of those obligations, so record membership proves the baseline selected
the suite. Keeping every recorded obligation means the request adds no work
the retry would otherwise omit. Keeping the same filters preserves the scope
of a named retry.

## Consequences

Added requests persist for later full rounds even when they keep this retry.
A named failure that drops out of retry planning still forces a full round
if its suite is newly requested. A sibling name surviving is not enough.

During a retry, startup classifies added requests as owed or new. It publishes
the decision with the admitted run. A refused start preserves previous run
evidence and the durable obligations.

A full round records its baseline only after final suite selection. If an
independent suite fails first, the runner records provisional obligations but
no baseline. A passing retry then still requires a full round under ADR 0689.
Domain certification still requires a full round.

## Alternatives considered

- Use the current automatic selection as proof: it can contain a suite the
  baseline never selected and the retry will not run.
- Use record membership alone: retry planning can drop a removed or renamed
  spec, even when another spec in the same suite survives.
- Save the baseline's full selection: this could avoid full rounds for added
  suites that already passed, but needs new durable state.
