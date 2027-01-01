# 0854: Adaptive hardening budgets, band-targeted tiered reviews, fast non-Rust guards, and build-slot throughput

- **Status**: Accepted
- **Date**: 2026-12-03
- **Amended by**: [0944](0944-exact-review-coverage.md). Decision 4 no longer permits skipping review for a nonempty mechanical delta.

## Context

Live workspace telemetry after [ADR 0846](0846-harden-review-convergence-cap.md) and [ADR 0847](0847-ram-bounded-cargo-builds.md) showed memory-gate blocks fell from 13 to 0 and `sccache` hit ~70% of Rust compiles. Five bottlenecks remained:

1. **False round-budget escalations:** 8 of 9 escalations had zero open review findings because deterministic lint, test, and cheap-gate retries consumed the 2-round review cap.
2. **Unbalanced intelligence and tail latency:** Uniform `default + 1` effort bumping put Pi (`gemini-4-neon=high`) at `coding_band = 30`, four to five bands above Claude (`claude-opus-5-5=high`, 26) and Codex (`gpt-6.2-sol=high`, 25). Pi finished last on 8 of 8 post-0846 reviews (p50 9.5 min, 5.2M in / 47K out). Pi also dropped valid reviews as `NO VERDICT` on unescaped JSON quotes.
3. **Unconditional 3-family Round 1 and rigid Round 2:** Small CSS, doc, or test diffs spawned all three families, while heavy Round 1 rework dropped blindly to one default-band reviewer.
4. **Early-suites premature wakes:** Non-Cargo `start --early` suites finished in 1 to 3 minutes and woke the parent thread while review sub-threads were still running (11 of 11 rounds).
5. **16 to 32 minute Rust build times:** Four bottlenecks stacked up. A stale `~/.lucidos/build-slots/capacity` file (`3`) overrode ADR 0847's 2-slot RAM cap. `GIB_PER_CARGO_JOB = 5` throttled 48 GiB hosts to `-j 2` under 3 holders and `-j 6` solo. `test-engine.sh` dropped and re-queued its slot between build and test run. `engine-touched` compiled Rust unconditionally on pure CSS, TS, e2e, and docs diffs to run `guard_tests`.

## Decision

Amend ADRs 0846 and 0847 with seven coordinated changes:

1. **Decouple budgets:** Keep the 2-round autonomous cap (plus file-churn escalation) strictly for review sub-thread rounds. Track deterministic lint, test, and cheap-gate retries under a separate autonomous `suite_retry` budget (default 3) when review is clean.
2. **Band-targeted review rungs:** Select each family's review `(model, effort)` by target `coding_band` from `rung_estimates()` per tier instead of uniform `+1` effort steps. Standard and Deep panels target band 25 to 27 (`claude-opus-5-5=high` [26], `gpt-6.2-sol=high` [25], `gemini-4-neon=medium` [27]).
3. **3-tier Round 1 panel sizing:** Light diffs (docs/ADRs/knowhow, CSS-only, test-only, or tiny localized edits) use 1 cross-family reviewer (~band 24). Standard diffs use 2 cross-family reviewers (~band 25 to 27, excluding the author's family). Deep diffs (security/sandbox, migrations, core concurrency/recovery, large diffs, or plan/ADR-backed branches) use all 3 families.
4. **Per-round reassessment (Round 2+):** Stay light (1 cross-family reviewer, preferring the family that surfaced the hardest Round 1 findings) on clean, small fix deltas. Escalate intelligence and/or add a second cross-family reviewer when Round 1 had dense correctness/security findings, heavy rework, or `NO VERDICT`. Permit skipping re-review only when review was already clean and subsequent commits are strictly mechanical lint, formatting, or test-typo edits.
5. **Deterministic engine floor with upward-only escalation:** The engine computes the minimum tier and Round 2 level from objective diff and verdict facts. The hardening coding agent may request a higher tier (`--tier`), never a lower one.
6. **Fast non-Rust tree guards:** Move or mirror non-Rust file checks out of Rust `guard_tests` into fast static checks and skip Rust `engine-touched` on pure non-Rust diffs.
7. **Build-slot and reliability fixes:** Stop legacy plain-integer `capacity` files from overriding `HostRam`. Keep `test-engine.sh` on one slot lease across compile and test run, and calibrate `GIB_PER_CARGO_JOB` for `codegen-units = 32` + `sccache`. Run cheap static gates and `--tests`/lint precheck before Round 1, keep `start --early` non-waking during reviews, and add a Pi `submit_review_verdict` tool.

## Rationale

Telemetry proved that blind uniformity wasted both wall-clock time and human attention. Counting deterministic lint/test retries against the review cap parked healthy branches overnight on false escalation cards. Uniform `+1` effort bumping pushed Pi four to five bands above Claude and Codex, making Pi a 9.5-minute bottleneck on every branch.

Matching each family to a shared `coding_band` preserves cross-family bug diversity while cutting tail latency and token burn. Sizing panels to diff risk focuses 3-family review on security, migrations, concurrency, and large/planned changes while letting trivial CSS/doc/test edits finish quickly. Reassessing Round 2+ from actual Round 1 verdicts scales review depth up when bugs cluster and stays light when fixes converge.

On the build side, every minute spent waiting on a second build-slot queue or compiling Rust for a CSS change directly blocks concurrent coding-agent sessions. Holding one lease across `test-engine.sh`, honoring ADR 0847's RAM cap, and tuning job RAM budgets reclaim compile throughput safely. Moving non-Rust tree checks to fast static scripts protects pre-Apply invariants without Rust compiles.

## Consequences

- **Kept:** Cross-family review independence, 2-round autonomous review cap, and file-churn escalation. Also RAM-bounded build safety across 16 to 128+ GiB hosts and full pre-Apply invariant enforcement.
- **Gained:** Fewer false escalations, balanced reviewer latency, reliable Pi verdicts, faster light/standard reviews, much faster pure non-Rust hardening, and higher Rust compile parallelism without double-queueing.
- **Trade-offs:** Diff-based tier rules and non-Rust static guard scripts add surface area that must stay tested and synchronized with Rust `guard_tests`. Upward-only escalation relies on the coding agent to recognize subtle semantic risk that path/size heuristics miss.

## Alternatives considered

- **Drop Pi from code review entirely:** Rejected. Line-by-line review analysis showed Pi caught unique real bugs (timeouts, queueing, `0700` permissions) missed by Claude and Codex. Matching Pi to band 27 (`medium`) and adding structured verdict submission fixes the latency and reliability issues without losing its distinct findings.
- **Use an LLM risk-classifier pre-call before Round 1:** Rejected. Adds latency, non-determinism, and token cost before every review. Deterministic diff heuristics as an engine floor plus upward-only coding-agent escalation give predictable, auditable behavior.
- **Raise the single shared hardening iteration cap from 2 to 5:** Rejected. That would re-open multi-round review thrash that ADR 0846 closed. Decoupling `review_round` from `suite_retry` solves false escalations without weakening review convergence enforcement.
- **Keep `engine-touched` unconditional for non-Rust diffs:** Rejected. Compiling Rust for 16 to 32 minutes to scan `.ts` and `.md` files starves the build-slot pool for real Rust branches.
