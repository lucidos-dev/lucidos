# 0837: Archive landed implementation plans to a private plans-archive branch

- **Status**: Accepted
- **Date**: 2026-11-28

## Context

`docs/plans/` accumulated over 2,000 files (over 472k lines) of historical
implementation plans. Those files never ship to the public mirror
(`RELEASE_TREE_EXCLUDE_PATHS`). Keeping every landed plan on `main` makes
`docs/plans/` slow to browse and hides which plans are still open. Roadmap
rank 13 (`docs/plans/2026-11-17-architecture-improvement-roadmap.md`) left the
archive destination as an open question.

## Decision

Move landed plans out of `docs/plans/` on `main` to a dedicated, private orphan
branch named `plans-archive` in this repository. `docs/plans/` on `main` holds
open plans only, plus `docs/plans/README.md` and the live
`docs/plans/rung-estimate-inputs/` directory (ADR 0500).

## Rationale

- **Landing is decided from events and markers, not by hand.**
  `scripts/archive-landed-plans.sh` queries Postgres (`events`, `changes`, and
  `planned_branches`). A plan is landed when `PlanApproved` (`scope = implement`)
  is followed by an un-reverted non-`plan-only` `ChangeApplied`. Pre-event plans
  qualify when an applied change landed the plan alongside non-plan files. Open
  markers, unmerged marker branches, pending changes, `plan-only` landings,
  `- **Status**: Living` or `- **Archive**: keep` markers, and a 24-hour settle
  window keep active and multi-slice plans in `docs/plans/`.
- **History stays intact.** `plans-archive` is updated append-only in a
  throwaway git index (`git write-tree`, `git commit-tree`, compare-and-swap
  `git update-ref`). `--apply` verifies the archive commit and pushes
  `plans-archive` to `origin` before removing files from `main` in a normal
  forward commit. `main` is never rewritten.
- **Privacy boundary holds.** `plans-archive` is pushed to `origin` only and
  never to the public mirror (`lucidos`). `"docs/plans"` remains in
  `RELEASE_TREE_EXCLUDE_PATHS`.
- **Existing readers keep working.** Open plans stay in `docs/plans/`, so
  `lucidos planned`, `cc-plan-gate`, `pi_gate`, `check-plan-sections.sh`, and
  `harden_suites.sh` need no changes. A removal commit touches only
  `docs/plans/`, so `git_ops::is_plan_file` treats it as plan-only (no engine
  restart, no hardening required).
- **Links keep resolving.** `git show plans-archive:docs/plans/<file>` and
  `repo:lucidos:file#plans-archive:docs/plans/<file>` work immediately.
  Transparent fallback for historical `docs/plans/<file>` links in
  `get_repo_file` (`crates/lucidos-agents-api/src/api/repositories.rs`) is
  sequenced after the provider leaf crate split.
- **Recurring cleanup.** A scheduled sweep runs
  `scripts/archive-landed-plans.sh` with the 24-hour settle window instead of
  hooking Apply, keeping Apply fast and avoiding extra remote pushes per merge.

## Consequences

- `docs/plans/` on `main` stays small and reflects active work.
- Every landed plan remains in the same git repository at its original
  `docs/plans/<file>` path on `plans-archive`, and in `main`'s commit history.
- `scripts/check-mirror-pushers.sh` allowlists `scripts/lib/plan_archive.sh`
  for `$ORIGIN_REMOTE` only, enforcing the mirror boundary mechanically.

## Alternatives considered

- **Separate archive repository:** breaks single-clone `git show` lookups and
  splits history across two remotes for no benefit.
- **Release-style tarball:** opaque to `git show`, `git grep`, and
  `repo:<repo>:file#<ref>:<path>` preview links.
- **Apply-time archival hook:** adds a remote push to every Apply and would
  touch engine crates during the crate split.
