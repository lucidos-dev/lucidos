# 0985: The lane retries missing merges once then pauses idempotently, and correlates multiple-lander warnings with ambiguous pushes.

- **Status**: Accepted
- **Date**: 2026-12-31
- **Amends**: [0463](0463-landing-lane.md), [0759](0759-one-lander-per-repository.md), [0954](0954-lane-failure-pauses-the-batch.md)

## Context

Two recurring failures broke multi-member landing batches.
First, when a lane agent finished cleanly without merging every batch member, `verify_integration` failed the whole batch and discarded every resolved merge.
ADR 0954 left that path failing because recovery would otherwise treat the finished turn as ready to land.
Second, `multiple_landers` fired whenever an ambiguous transport error hid an accepted push, and once set it never cleared until restart.

## Decision

1. Return typed `VerifyIntegrationError` variants from `verify_integration`.
   When only missing members remain on a clean worktree, record `LaneMissingMergesRetried` and dispatch one targeted follow-up turn naming the missing snapshots.
2. On a second missing-merges failure, or immediately on a dirty worktree, duplicate merges, or git failure, emit `LaneIntegrationPaused` and pause the batch.
   Create one deterministic UUID v5 notification opening the lane thread, preserve the worktree and remote refs, and deduplicate notifications across restarts.
3. Classify origin pushes into `Landed`, `Rejected` (movement), `Refused` (preflight or hook refusal), and `Failed` / `PushAmbiguous` (transport loss).
   Record attempted push tips only on ambiguous failures, including catch-up tips before reset.
4. Suppress `multiple_landers` when `origin/main` or `MainFollowed` matches a recorded ambiguous tip.
   Replace the sticky boolean with a timestamped state that clears on a clean landing, after 15 quiet minutes, or on setting change.

## Rationale

- **Durable pause events solve ADR 0954's recovery gap.**
  Folding `LaneMissingMergesRetried` and `LaneIntegrationPaused` by `(batch_id, head_sha)` lets recovery stay paused until a new turn advances the head.
- **One automatic retry catches honest omissions without looping.**
  Giving the agent the exact missing change titles and SHAs fixes skipped merges in one turn, while a repeat omission escalates to a human.
- **Only ambiguous push failures warrant correlation.**
  Recording tips for preflight or hook refusals would mask a real competing lander that moved `origin/main` simultaneously.
- **Transient warnings should clear when interference stops.**
  A sticky flag stays noisy long after a transient race or single competing process ends.

## Consequences

- Missing merges no longer destroy resolved worktrees or bounce remote queue members back to source workspaces.
- A paused batch resumes normally when the owner sends a follow-up message or presses Continue and the agent resolves the branch.
- `multiple_landers` no longer false-alarms on lost push responses, and auto-clears once the lane lands cleanly or stays quiet for 15 minutes.
- A genuine competing lander that takes a queue ref or moves `origin/main` to an unrelated commit still triggers the warning.

## Alternatives considered

- **Fail the batch after one retry.**
  Dropping the worktree after two turns still throws away resolved merges and forces every member to re-apply.
- **Keep `multiple_landers` sticky until restart.**
  Operators had to restart a healthy lander just to clear a stale menu warning.
- **Suppress `multiple_landers` on every `WaitingForOrigin` outcome.**
  Preflight and hook refusals never send commits, so suppressing them would hide real competing landers.
