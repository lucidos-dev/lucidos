# 0857: Raise the autonomous hardening review cap to 6 rounds and drop the 2-delta file-churn gate

- **Status**: Accepted
- **Date**: 2026-12-03
- **Amends**: ADR 0846, ADR 0854

## Context

Telemetry after [ADR 0846](0846-harden-review-convergence-cap.md) and
[ADR 0854](0854-adaptive-hardening-and-build-throughput.md) showed 36 of 44
threads finished in 1 to 2 review rounds. Another 7 needed 3 to 5 rounds and
converged cleanly (for example 6 to 3 to 0, or 5 to 3 to 2 to 0). The final
thread was the pre-0846 30-round runaway.

Under the 2-round cap, any real finding caught in Round 2 forced a manual
approval card just to verify the fix in Round 3. The 2-delta `file-churn` gate
in `scripts/harden-gates.sh` also escalated when two consecutive fix deltas
touched the same non-test file. That tripped on focused single-file fixes at
Round 3 even after raising the round cap.

## Decision

Raise the default autonomous hardening review cap from 2 to 6 rounds. Update
both `crates/lucidos-agents-api/src/api/review.rs`
(`DEFAULT_MAX_REVIEW_ROUNDS = 6`) and `scripts/harden-gates.sh`
(`DEFAULT_ROUND_BUDGET = 6`). Remove the 2-delta `file-churn` escalation gate
from `scripts/harden-gates.sh`.

## Rationale

ADR 0854 already sized Round 2+ delta reviews to a single light-tier reviewer
on clean deltas. It also decoupled deterministic lint and test retries into a
separate `suite-retry` budget. With delta rounds cheap, the cap only needs to
stop genuine runaway loops, not interrupt normal 3 to 5 round convergence.

Removing the 2-delta `file-churn` gate eliminates false escalations on focused
fixes where every legitimate review round naturally edits the same source file.
The 6-round ceiling remains structural in both the engine API (`409 Conflict`)
and `scripts/harden-gates.sh` (`exit 2`), so runaway loops still stop cleanly.

## Consequences

- **Kept:** Structural review-round enforcement in both `POST /api/v1/review/spawn`
  and `scripts/harden-gates.sh`, explicit `--max-rounds` / `extend-budget`
  overrides, and the separate 3-attempt `suite-retry` budget.
- **Gained:** Normal 3 to 5 round hardening convergences finish autonomously
  without manual approval cards, including focused single-file fixes.
- **Trade-offs:** A stuck review loop runs up to 6 rounds instead of 2 before
  escalating. Clean deltas stay light-tier, while dense prior correctness
  findings or large rework keep deltas at standard or deep tier.

## Alternatives considered

- **Raise the cap to 10 rounds:** Rejected because 6 rounds already covers
  every observed legitimate convergence (3 to 5 rounds) with headroom. It also
  keeps a tighter ceiling on a genuinely stalled loop.
- **Drop the interactive cap and cap unattended runs at 6:** Rejected because an
  interactive session left unattended could still spin indefinitely without a
  structural ceiling.
- **Keep a convergence-based early stop when finding counts fail to drop:**
  Rejected because a Round 1 fix can legitimately expose more edge cases in
  Round 2 before converging to zero in Round 3, causing false escalations.
