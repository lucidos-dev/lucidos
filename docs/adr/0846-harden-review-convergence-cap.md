# 0846: Cap autonomous hardening review rounds and taper repeat reviews to single-family delta passes

- **Status**: Accepted
- **Date**: 2026-12-02
- **Amends**: ADR 0476, ADR 0844

## Context

Under ADR 0844, `/harden` spawned review sub-threads across Claude Code, Codex,
and Pi at `default + 1` on every fix over 60 lines. There was no autonomous
round cap and no regression-only fence on follow-up passes.

In practice, repeat three-family high-recall reviews kept discovering new edge
cases every round. One focused fix spun through 28 hardening iterations before
finishing, burning tokens, wall time, and local memory.

The plan is `docs/plans/2026-12-02-harden-convergence-cap.md`.

## Decision

Keep Round 1 multi-family review (`scope: full`) at `default + 1`, and bound
repeat hardening review rounds in two layers:

1. **Single-family delta pass on Round 2+.** Repeat fix rounds pass
   `scope: delta` to `POST /api/v1/review/spawn` (`lucidos review spawn --scope delta`).
   Unless `--families` is explicit, the engine selects one servable family at
   its `default` rung, preferring a cross-family reviewer relative to the parent
   agent. It sends a verify-only `delta_review_prompt` that checks only the fix
   delta for regressions while keeping `REVIEW_FINDINGS_SCHEMA_JSON` and ADR
   0681 proof-of-read.
2. **Default 2-round autonomous cap in both engine and gate.**
   `POST /api/v1/review/spawn` counts review rounds spawned after the parent
   thread's latest `ChangeApplied` or passing `HardenRunCompleted` event. It
   refuses spawns beyond `DEFAULT_MAX_REVIEW_ROUNDS = 2` with `409 Conflict`
   unless `max_rounds` explicitly raises the ceiling.
3. **Gate-level round budget and file-churn detection.** `scripts/harden-gates.sh`
   tracks per-run round state under `.lucidos/harden-rounds/`. `round-start`
   exits `2` with `ESCALATE reason=...` past budget or when consecutive fix
   deltas churn the same non-test source file, without emitting
   `HardeningStarted`. Interactive sessions ask the owner via a question card;
   unattended sessions record a failed escalation verdict and stop.

## Rationale

Round 1 needs full multi-family recall to catch subtle bugs and missing cases.
Round 2 exists to confirm that the fixes did not introduce regressions, not to
re-open settled design questions.

Enforcing the cap in both the engine API and `harden-gates.sh` prevents a
runaway loop even if a prompt instruction is overlooked. Counting rounds per
hardening cycle (since the latest `ChangeApplied` or passing
`HardenRunCompleted`) keeps reused threads unblocked after a change lands.

## Consequences

- Round 1 keeps full three-family `default + 1` rigor and ADR 0681
  proof-of-read.
- Repeat review cost and latency drop sharply because Round 2 runs one family at
  its `default` rung with a regression-only scope.
- Runaway review loops stop at 2 rounds or on consecutive same-file churn and
  surface a clear decision to the owner.
- Callers that omit `scope` and `max_rounds` keep existing Round 1 `full`
  behavior unchanged.

## Alternatives considered

- **Prompt-only cap in `harden.md`.** Rejected because a coding agent can still
  spawn extra rounds when chasing clean verdicts. Engine and gate enforcement
  make the cap structural.
- **Replacing visible CLI review sub-threads with opaque sub-agents.** Rejected
  because ADR 0844's visible sub-threads give cross-family coverage and clear
  auditability, and live measurements showed they use only ~88 to 111 MB RSS.
- **Capping against `next_review_round`.** Rejected because `next_review_round`
  counts all historical review sub-threads on a thread for `#N` titles, which
  would lock out reused threads after `ChangeApplied`.
