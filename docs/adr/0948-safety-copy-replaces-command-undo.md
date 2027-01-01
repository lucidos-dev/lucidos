# 0948: The command guard keeps one safety copy and tells the agent where it is; the Undo card, its diff and its routes are gone

- **Status**: Accepted. Amends [ADR 0002](0002-lucidos-agent-command-safety.md),
  Phase 4 and its 2026-08-06 addendum
- **Date**: 2026-12-27

## Context

An in-workspace delete runs without asking. ADR 0002 paid for that with a card.
The guard took a snapshot before the command and one after it. Undo worked from
their difference.

A background tool returns when its command starts. So the second snapshot came
too early, and a later delete left no card and dropped both snapshots.

Closing the bracket at the real end of a background task needs a stored record,
a boot recovery and a process check after a crash. It also gives a weaker Undo
after a restart. In the one workspace we could read, the card had appeared three
times in three weeks and nobody had used it.

## Decision

The guard takes **one** snapshot, before the command. The tool result carries a
note with the snapshot's ref and the command that restores a path. The user asks
the agent, and the agent restores.

- A failed snapshot never stops the command. The note then says that no copy
  exists.
- The note says that git-ignored files are not in the copy.
- The restore command uses `git --literal-pathspecs restore --overlay`. Without
  `--overlay`, restoring a folder deletes tracked files that were added to it
  later. Without `--literal-pathspecs`, a name with glob characters also
  overwrites the siblings it matches.
- The snapshot's commit message names the thread and the tool, never the command
  text, so no secret reaches git.
- `CommandCheckpointed` and `CommandCheckpointReverted` are gone, with both
  routes. Old rows stay in the log and the transcript skips them.

## Rationale

Nothing runs after the command, so nothing depends on when it ends, on a restart
or on a crash. The bug goes away with the code that had it.

The copy also covers more than the card did. It survives a command that changed
only ignored files, and any thread can find it by date and thread id.

## Consequences

- There is no one-tap Undo, no diff view, and no automatic removal of files that
  a command created.
- No engine check protects a file edited since the command. The note tells the
  agent to compare first and to ask before it replaces a file.
- A restore is an ordinary command. With the judge off it runs without a card.
  With the judge on, the judge classifies it like any other in-workspace write.
- The guard's lanes give the same verdicts as before.

## Alternatives considered

- **Close the bracket when the background task ends.** Correct, but it needs the
  record, the recovery and the process check above for a card that nobody used.
- **Keep the card for foreground commands only.** The same delete would then
  behave in two ways, and the user could not tell which one applied.
- **Take no copy at all.** Then the guard must ask before every in-workspace
  delete, which ADR 0002 rejected as prompt fatigue.
- **A `git show <ref>:<path> > <path>` note.** It restores one file at a time,
  loses the executable bit, and empties the target when the path is not in the
  copy.
