# 0998: Source builds auto-trust hardened landing-lane batches whose members were approved; amends 0969

- **Status**: Accepted
- **Date**: 2027-01-01
- **Amends**: [0969: Source installs build and run from a store that agents cannot write](0969-source-builds-run-from-a-protected-store.md)

## Context

ADR 0969 required `SourceStore::judge` to reproduce every landing from `from` and its approved member snapshots.
Landing-lane batches run an integration agent that resolves conflicts, fixes tests, and renumbers ADRs after the owner clicked Apply.
Every integrated batch differed from a raw re-merge of member snapshots and prompted the owner to click **Trust and build**.

## Decision

- `MainMove` carries a `LandingKind` (`Direct` by default, or `LaneIntegration`).
- Direct landings (`landing.rs`) keep exact merge-tree reproduction in the protected store.
- Hardened landing-lane batches (`land_integration`) announce `LaneIntegration`. `SourceStore::judge` trusts the move when `from` is an ancestor of `to` and `work` is non-empty. Every item in `work` must be a proven `ApprovedWork::Snapshot` and an ancestor of `to`.
- Hand commits on `main` and batches with any unproven remote member still wait for owner confirmation.

## Rationale

The owner already approved every member via Apply, and `land_integration` enforces `HardenTier::Full`, `check_landing_writes`, and `LaneLandingRequested` hooks before announcing the move.
Prompting again on every conflict resolution or integration fix turned **Trust and build** into routine friction that trained the owner to click through it.

## Consequences

- **Residual exposure**: the checkout `.git` and lane branch remain agent-writable. `SourceStore::judge` cannot distinguish a lane agent's fix from another agent's commit written there before hardening.
- **What stays enforced**: unannounced hand commits on `main`, tampered direct landings, and remote members that origin did not vouch for still pause for **Trust and build**.
- **Mixed-version compatibility**: `trusted.json` stays at format version 1 and omits `kind` for `Direct` moves. If an older engine rewrites a pending `LaneIntegration` move without `kind`, it fails closed to `Direct` and asks the owner once.

## Alternatives considered

- **Keep asking on every lane fix.** Preserves byte-for-byte reproduction of member snapshots, but prompts on nearly every non-trivial batch.
- **Disable source-store trust prompts per checkout.** Removes friction for hand commits too, but drops ADR 0969's protection against unannounced tampering on `main`.
- **Allowlist only mechanical files such as ADR indexes.** Still prompts on every real conflict or test fix made by the landing lane.
