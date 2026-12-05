# 0844: Replace scripts/harden-other-model-review.sh with engine-enforced read-only review sub-threads across Claude Code, Codex, and Pi

- **Status**: Accepted
- **Date**: 2026-12-01
- **Amends**: ADR 0558, ADR 0681

## Context

Under ADRs 0558 and 0681, `/harden` ran two separate review paths. Phase 1 ran a
main-family review in a subagent or inline. Alongside it,
`scripts/harden-other-model-review.sh` shelled out directly to `codex exec` or
`claude -p`.

Managed Pi holds no direct provider credentials and routes through the engine
behind a fail-closed extension (ADR 0831). A shell script cannot invoke Pi as a
reviewer, so `other_model_review.sh` declared that Pi reviewed nobody. Meanwhile,
`gemini-4-neon` at high effort gave Lucidos a strong, low-cost third family
beside Claude and GPT.

The plan is `docs/plans/2026-12-01-review-sub-threads.md`.

## Decision

Replace `scripts/harden-other-model-review.sh` and Phase 1's single-family
subagent with first-class, engine-enforced read-only **review sub-threads**
spawned via `POST /api/v1/review/spawn` (`lucidos review spawn`).

1. **Unified fan-out across installed families.** On full diffs and follow-up
   fixes over 60 lines, `/harden` spawns one review sub-thread per installed and
   servable family (Claude Code, Codex, Pi) with `wake-when-all-done`. Docs-only
   diffs, small diffs, `MERGE_ONLY` merges, and fixes of 60 lines or fewer stay
   inline on the parent.
2. **Ladder-driven model selection.** Each family runs one rung above its
   default rung on the intelligence ladder (`AgentRegistry` +
   `review_roster.rs`). Uninstalled or unservable families skip cleanly as
   `unavailable`.
3. **Detached snapshot isolation.** Each review sub-thread checks out a detached
   git worktree under `.lucidos/review-snapshots/<thread-id>` at frozen `HEAD`,
   with no branch and no `node_modules` hardlink. Snapshots are removed on
   finish and swept on boot recovery.
4. **Cross-harness read-only enforcement.** The engine hard-refuses writes,
   edits, mutating commands, and `ask_user_question` across Claude Code, Codex,
   and Pi. Zero permission or question cards ever open.
5. **ADR 0681 proof of read in the engine.** Turn-end skips plan/harden gates
   and change proposals, and verifies `status == "reviewed"` plus exact
   `changed_files` against `git diff --no-renames --name-only <base>...<head>`.
   At least 1 valid verdict is required; 0 valid verdicts falls back to an
   inline review.
6. **Repo-agnostic primitive.** Review sub-threads work for both Lucidos and
   external registered git repositories, while refusing app folders.

## Rationale

- **All three families participate.** Engine-managed sub-threads give Pi its
  normal engine-routed provider proxy without exposing credentials to shell
  scripts.
- **One path replaces two.** Eliminating the shell adapters removes duplicated
  CLI probing, sandboxing workarounds, and `.lucidos/other-model-review.done`
  coordination in `harden-suites.sh`.
- **Visible and accountable.** Users can inspect live reviewers nested under the
  parent (`Review (Claude)`, `Review (Codex)`, `Review (Pi)`), and spend rolls
  up in `thread-cost`. Review sub-threads never enter Review or Blocked and
  cascade-archive with their parent.
- **No hardcoded model IDs.** Deriving each reviewer's rung from the ladder
  keeps model updates in one registry.

## Consequences

- `scripts/harden-other-model-review.sh`, `scripts/lib/other_model_review.sh`,
  and `scripts/lib/harden_other_model_review_test.sh` are retired.
- `scripts/harden-suites.sh` drops `.lucidos/other-model-review.done` and
  `--review-abandoned`.
- `/harden` launches early suites via `lucidos background-task run` so they
  survive the turn boundary while waiting on `wake-when-all-done`.
- `HardenRunCompleted` adds a per-family `reviewers` array while keeping
  aggregate `findings` counts.
- Hardening itself remains on the thread's own coding agent with ADR 0557's
  `--default-floor` bump.

## Alternatives considered

- **Add a Pi shell adapter to `other_model_review.sh`.** Rejected because managed
  Pi routes through the engine proxy (ADR 0831) and duplicating auth or
  sandboxing in shell scripts weakens isolation.
- **Run multiple models from the same family.** Rejected per ADR 0476
  (same-family saturation).
- **Keep `/harden` Phase 1's `Agent` subagent alongside review sub-threads.**
  Rejected because the fan-out already covers the parent's own family with a
  fresh context and proof of read.
