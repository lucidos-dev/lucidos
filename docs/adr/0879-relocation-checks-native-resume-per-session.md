# 0879: Workspace moves limit native resume failures to the affected Claude Code session

- **Status**: Accepted
- **Date**: 2026-12-08
- **Amends**: [ADR 0875](0875-legacy-workspace-moves-start-fresh-sessions.md) and [ADR 0876](0876-hidden-processes-block-a-move-only-as-claude-code.md)

## Context

An unrelated app helper kept its cwd under a legacy workspace. The gateway refused to move the workspace and reported a Claude Code resume problem. A live transcript writer or a failure to publish one copy could also stop the move.

## Decision

Separate the checks that protect the workspace rename from those that prove a native session can resume. Remove the workspace-wide cwd scan. If any check or copy fails for a binding, record that session as fresh and continue with the next binding.

Keep the per-binding cwd and transcript checks. On Linux, keep the ADR 0876 rules for a hidden process. Log the reason and, when known, the pid and sanitized executable name. Do not log process arguments, session IDs or transcript contents.

Raise the workspace relocation record limit to 16 MiB. Derive the journal limit from it and check the exact record size before the rename. Once the rename succeeds, replay uses the saved session decisions rather than checking the transcripts again.

## Rationale

A same-mount rename preserves open descriptors and working directories. An unrelated process is not evidence that a transcript copy is unsafe. A live writer is evidence against copying its transcript, not against the rename.

The engine already knows how to start a fresh session without losing Lucidos history. Thousands of expired transcripts should use that path without exceeding a limit sized for only hundreds.

## Consequences

- Affected sessions start fresh. Verified copies still resume and the original transcripts stay put.
- The rename still requires verified ownership, stopped workspace engines, a shared mount and unambiguous recovery. The gateway still requires the binding query before a new move.
- Trash restore still falls back to the legacy path if it cannot preserve every binding.
- The engine reads the same `fresh-v1` record format. Oversized evidence still prevents the rename and reports why.

## Alternatives considered

- **Ignore only the known helper.** Other shells, editors and helpers can leave the same cwd evidence. None of them makes a workspace rename unsafe.
- **Keep refusing for live Claude Code sessions.** That stops the whole workspace for a problem the engine can handle for one session.
- **Copy live or unverified transcripts.** The copy might be incomplete or carry the wrong session. Keep the existing proof instead.
