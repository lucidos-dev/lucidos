# 0928: Apply commits workspace data before merging and preserves unrelated writes

- **Status**: Accepted
- **Date**: 2026-12-23

## Context

Scripts write tracked files under `data/` without taking the repo lock. Apply could refuse those files while a script was running. A later write could pass the check but disappear when Git reset the checkout after advancing `main`.

## Decision

Apply, apply-now and Undo commit workspace `data/` under both main locks before proceeding. Fast-forwards from an attached `main` check for overlaps before moving the ref and use a two-way tree update afterwards.

## Rationale

The engine already commits workspace data after scripts finish. The gate can do that work early, including deletions. It prepares the index outside the locks as in [ADR 0822](0822-auto-commit-prepares-outside-workspace-repo-lock.md). Under both locks it checks the entire status before committing, then checks again. Three attempts bound the wait for a busy writer.

## Consequences

Only unstaged workspace changes qualify for the data commit. Staged entries, including staged plans alongside script output, block it because the writer rebuilds the index. The existing rule for plans alone still applies. The writer locks HEAD before checking its target and holds it through the commit.

An overlap detected before publication leaves `main` unchanged. An unrelated edit survives a successful two-way update in any checkout.

Scripts can still race the final update after the dry run. If the update fails after publication or HEAD switches branches, the existing force checkout can overwrite those writes. A detached HEAD also retains the existing recovery path.

## Alternatives considered

- Locking for a script's lifetime would block every workspace write and merge, sometimes for minutes.
- Serializing the API tests would hide the same race in deployed workspaces.
- Rolling back the ref after a failed sync assumes Git left the index and working tree unchanged. A timeout cannot establish that.
