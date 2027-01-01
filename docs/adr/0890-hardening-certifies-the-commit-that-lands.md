# 0890: Hardening certifies the exact commit a change proposes or lands

**Status**: Accepted

**Date**: 2026-12-12

**Amended by**: [0944](0944-exact-review-coverage.md). The engine also checks review coverage of that commit before accepting a marker from a caller.

## Context

A branch gained commits after its first hardening run. While the second run waited for reviews, the engine proposed the change and Apply landed the newer work. The old harden marker and the proposal's `hardened` flag both passed a gate that did not name the commit being checked.

## Decision

A harden certificate covers one commit at the recorded tier. Proposal checks the commit it records. Apply and Apply Now check the commit they send to the landing lane. The plan-only exception uses the files in that same snapshot.

## Rationale

Reading a fresh marker and resolving the branch later still leaves a race. Resolving the SHA first gives the gate and the queue one value to agree on. `HardenCertificate::covers` expresses the same rule for a single change, an integrated sub-thread and a lane batch.

## Consequences

- New work without a matching certificate takes the existing `hardening_missing` hold or the hardening-started Apply path. Bulk readiness checks the live branch, not the historical proposal flag.
- The certificate stays available after proposal. Landing consumes the marker. A verified disjoint lane catch-up can carry it, and auto-commit re-stamps it only for plan-only or engine-injected diffs.
- Restoring local `ChangeQueued` records on startup re-checks exact-SHA hardening before publishing. Uncertified restored snapshots unqueue with `landing_failed`. Remote queues from an un-upgraded peer cannot be verified locally because `hardened_branches` is workspace-local.
- [ADR 0249](0249-a-sub-thread-does-not-park-its-parents-change.md) still holds. Running sub-threads do not park their parent's change. The reviewed commit, not the status of the reviewers, controls eligibility.
- No migration or event field is needed. `ChangeProposed.commit_sha` names the proposed commit and `hardened` records its status at proposal time. Older proposals may omit the SHA.

## Alternatives considered

- **Require a fresh marker, then look up HEAD again.** A commit between those reads would still land unchecked.
- **Clear the marker whenever the branch advances.** The old SHA is useful to incremental hardening, and clearing it would not tie the Apply check to the queued snapshot.
- **Block on running sub-threads.** That would also block work already certified at its current commit. It would miss a stale certificate when no review is running.
