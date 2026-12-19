# 0876: A hidden Linux process blocks a workspace move only when its cmdline names Claude Code

- **Status**: Accepted
- **Date**: 2026-12-08
- **Amended by**: [ADR 0879](0879-relocation-checks-native-resume-per-session.md). The same Linux matcher now governs only whether the binding under review starts fresh.

## Context

Before a legacy workspace moves, the gateway proves no native Claude Code
session still writes the transcript it copies. On Linux it walks `/proc`
(`require_processes_idle_in` in `crates/lucidos-gateway-storage/src/workspace_native_resume.rs`).

The kernel hides `cwd` and `fd` of a live same-uid process that has another
gid or is non-dumpable. Commit 7fc8a68ac3 made every such process block, on
purpose: skipping them had failed open. But a Linux desktop always runs some.
Examples are a shell under `sg` or `newgrp`, a sandboxed browser and
`gpg-agent`. The move then stayed blocked for as long as they lived, with a
message that named nothing.

## Decision

A hidden live process blocks the move only when its world-readable cmdline
names Claude Code. An unreadable or empty cmdline still blocks. Every process
blocker names the pid and the executable name, never the arguments.

## Rationale

The move is a same-mount rename. A process keeps its cwd and descriptors
across a rename, so only a Claude Code writer can break what the move
promises: a complete transcript copy. No authority can say "this is Claude
Code" from outside a hidden process. The cmdline is the one world-readable
hint, and it is enough for the threat: an accidental concurrent writer. A
same-uid adversary can edit the files directly, so it is out of scope.

The matcher looks at the program and at the first non-option argument, so it
sees both the native binary and `node <package>/cli.js`.

## Consequences

- A hidden process that is not Claude Code no longer wedges the move.
- A hidden Claude Code session under a name the matcher does not know passes.
  That is a renamed binary or a custom wrapper. We accept this fail-open.
- A readable process must still prove it is idle, exactly as before.
- The message names the blocker, for example `(pid 4242, claude)`. The user
  can quit it and retry. Arguments stay out, because they can carry prompts,
  paths or tokens.

## Alternatives considered

- **Block every hidden live process** (7fc8a68ac3). Safe, but it blocks a
  normal desktop for good.
- **Skip every hidden process.** This fails open for a hidden Claude Code
  session, which is the one case the check exists for.
- **Match any argument.** Browsers and multiplexers often carry `claude` in a
  profile path or session name. That brings the wedge back.
- **Show the full cmdline.** It helps the user most but leaks arguments into
  logs and the move card.
