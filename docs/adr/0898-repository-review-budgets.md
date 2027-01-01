# 0898: Repositories budget plan and hardening reviews

- **Status**: Accepted
- **Date**: 2026-12-13
- **Amends**: ADR 0846, ADR 0854, ADR 0857

## Context

Independent review used to start after implementation. In a sample of 228
reviewed threads, most late findings came from earlier fixes, not the original
design. Most delta rounds also ran multiple families despite the single-family
default intended by [ADR 0846](0846-harden-review-convergence-cap.md).

## Decision

The engine supplies named review cycles, exact panel requests and a recorded
verdict with required finding severity. An omitted cycle label retains the
unnamed cycle. An explicit panel size applies up to the number of servable
families. Without an override, delta rounds use one reviewer. The engine keeps
its tier and default ceiling for callers that omit overrides.

The repository sets the review budget and decides when to stop. Lucidos uses
one score for plans and diffs in `scripts/review-budget.sh`. Logic type matters
more than spread or size. `scripts/review-rounds.sh` matches verdict events to
frozen spawn rosters. It continues for verified blocking correctness findings,
not edge findings or suite retries. If fixes in two earlier rounds lead to
another blocker in the same region, rewrite the region and use the first panel.

The shared implementation-plan flow reviews the proposed plan before the
approval card. Lucidos adds its budget and round policy outside that shared
block. A missing review cannot block approval. At the cap, the card shows
unresolved blockers instead of claiming the review passed. Hardening uses a
separate escalation when its cap is reached with blockers open.

## Rationale

Plan reviewers check the proposed design while it is still cheap to revise.
Delta reviewers check the changes that can introduce regressions. A high cap
interrupts only the tail, rather than pausing every time another real fix is
needed. The budget replay hit the cap for 6 of the 228 historical threads.

The split follows [ADR 0505](0505-named-handoff-checkpoints.md) and
[ADR 0746](0746-event-hooks-can-stop-progress.md). The engine records what
happened. The repository can change what it does with those facts without
teaching the engine about a plan or a harden run.

## Consequences

[ADR 0854](0854-adaptive-hardening-and-build-throughput.md) still sets the
engine's tier and model floor. Its dense-findings delta rule no longer raises
the implicit panel size. [ADR 0857](0857-harden-review-round-cap-six.md) still
sets the default engine ceiling, not Lucidos's per-run cap. Suite retries keep
their own budget.

The approval and hardening reports distinguish rejected findings from fixes
and missing verdicts. The decision scripts publish `ReviewBudgetComputed` and
`ReviewRoundDecided` for measuring how the policy behaves.

## Alternatives considered

- **Score in the engine.** Rejected because the score and stop rule belong to
  one repository. Other flows can use the same facts with different policy.
- **Cap all runs at the same round.** Rejected because a risky change can need
  more review than a local adjustment, even at the same line count.
- **Escalate when a file comes up again.** Rejected because repeated fixes in a
  file alone do not prove churn. Rework needs evidence from the same region.
