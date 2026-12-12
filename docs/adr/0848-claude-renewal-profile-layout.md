# 0848: Linux Claude Code profile migration preserves the default path and gives OAuth locks a writable parent

- **Status**: Accepted
- **Date**: 2026-12-01

## Context

Claude Code creates a renewal lock inside its profile. On the observed Linux
renewal path it also creates a lock beside the canonical profile directory.
When private paths split the home directory, Landlock permits writes in the
profile and denies creating the sibling lock in the home directory.

## Decision

Offer an explicit Linux host command to move the default profile to
`~/.claude-state/profile` and retain `~/.claude` as a relative symlink.
Use an atomic exchange so the old path always reaches the existing profile.

## Rationale

The existing Landlock policy allows both locks in the dedicated parent.
Retaining the logical profile path preserves account pins and keeps login
state and saved sessions outside disposable worktrees.

## Consequences

The engine host operator runs the command with Claude Code stopped.
The home filesystem must support Linux atomic exchange. The command refuses
layouts it cannot safely move. Claude Code still manages renewal and login.
The Claude Code driver protects `.claude-state/` as well as `.claude/`, so a
command that writes through the profile's new canonical path still needs approval.

## Alternatives considered

- Write to the home directory from the sandbox. That would grant unrelated
  agents wider access to the user's files.
- Automatically move the profile during launch. Other Claude Code processes
  may be using the same profile when a Lucidos thread starts.
- Copy the profile into worktrees. That duplicates credentials and gives
  independent copies of the profile competing renewal state.
