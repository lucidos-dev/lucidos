# 0897: Track ChangeApplyRequested outcomes, detach the Apply route, and recover an interrupted Apply at most once on boot

- **Status**: Accepted
- **Date**: 2026-12-12

## Context

An owner tapped Apply on a hardened change. `ChangeApplyRequested` was written, then the engine restarted before `ChangeQueued` landed. Because nothing recovered an open `ChangeApplyRequested`, the change stayed pending with no retry and no failure card.

The Apply HTTP handler also awaited the engine call inline. A client disconnect on a phone or remote gateway could cancel an Apply mid-flight without leaving an outcome.

## Decision

Track every new `ChangeApplyRequested` with an `attempt` counter and `commit_sha`, and answer it with `ChangeApplyAnswered` on every return. Run the Apply route inside a spawned task so client disconnects cannot cancel it. On boot, recover open tracked requests once with `attempt: 2` when the branch is unchanged and unowned, or emit `ChangeApplyFailed`.

## Rationale

Events are the source of truth. Recording `attempt` separates tracked requests from pre-upgrade rows and caps retries at one (ADR 0579). Recording `commit_sha` ensures recovery never lands a commit the owner did not request.

Detaching the route task preserves the HTTP response shape while keeping the Apply alive after a dropped connection. Running recovery after Apply All and lane recovery, and before standing applies and switch resumes, preserves single ownership per change. Settling archived requests inside `restore_boot` ensures a restored snapshot never auto-lands old requests.

## Consequences

- Every tracked standalone Apply ends with a closing event or recovers at the next boot. Closing events are correlated `ChangeApplyAnswered`, `ChangeQueued`, `ChangeApplied`, `ChangeApplyFailed`, `ChangeDiscarded`, `ChangeSetAside`, `ChangeWithdrawn`, and `MergeResolutionStarted`.
- Apply All members record their owning `batch_id` on `ChangeApplyRequested`, including post-hardening retries. Standalone Apply recovery excludes batch-owned requests because Apply All owns batch recovery and cancellation.
- A second interruption on `attempt: 2` emits a single `ChangeApplyFailed` card and never loops. Armed `ChangeApplyRequested` hooks fail closed on boot recovery with `ChangeApplyFailed`, so recovery never bypasses hooks or publishes a refused request.
- Branch drift, dirty worktrees, unreadable git state, non-lane merge conflicts, queued switch resumes, open question cards, and restored snapshots fail closed with `ChangeApplyFailed`. Armed Apply hooks also fail closed, leaving the change pending.
- Requests written by older engines default to `attempt: 0` and are never resumed on upgrade.
- Changes owned by the landing lane, an Apply All batch, or a conflict resolver are skipped silently.

## Alternatives considered

- **Add a separate durable table for in-flight Applies.** That duplicates event state and risks drift between the table and the event log.
- **Retry without checking `commit_sha` or worktree dirtiness.** Follow-up commits or uncommitted edits after a restart could land without owner review.
- **Resume pre-upgrade `ChangeApplyRequested` events.** Older engines never emitted `ChangeApplyAnswered`, so completed historical requests could not be distinguished from interrupted ones.
- **Retry on every boot until Applied.** An Apply that crashes the engine would crash-loop on startup.
