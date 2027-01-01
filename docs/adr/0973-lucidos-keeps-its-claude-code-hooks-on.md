# 0973: Lucidos keeps its Claude Code hooks on

- **Status**: Accepted
- **Date**: 2026-12-30

## Context

Lucidos checks what Claude Code runs through `PreToolUse` hooks in the settings
file it passes with `--settings`. The command guard, the question guard and the
refusal of every tool in a side question all work this way.

`disableAllHooks` in the owner's own settings, or in a repository's, switched
those hooks off too. We saw it on Claude Code 2.1.358, from a user file and from
a project file. A repository could then turn the command guard off by itself.

## Decision

Both settings files Lucidos writes carry `"disableAllHooks": false`.

## Rationale

- Claude Code ranks the `--settings` file above the user, project and local
  files, so the explicit value wins. The same release confirmed it.
- The hooks are a safety check. A switch meant for the owner's own hooks must
  not remove them without a word.

## Consequences

- An owner who turned all hooks off gets their own hooks back inside Lucidos
  threads. Outside Lucidos nothing changes.
- `allowManagedHooksOnly` in a company's managed policy still removes Lucidos's
  hooks. Managed settings rank above `--settings`, so Lucidos cannot override it.

## Alternatives considered

- **Leave the setting alone and log a warning at session start.** It respects
  the switch, but the session runs without the command guard, and few owners
  read the log.
- **Refuse to start the session.** It blocks work over a setting that Lucidos
  can safely override.
