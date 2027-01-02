# 0964: Uncommitted edits are committed before Lucidos replaces a file

- **Status**: Accepted
- **Date**: 2026-12-29
- **Plan**: [`docs/plans/2026-12-29-keep-uncommitted-edits.md`](../plans/2026-12-29-keep-uncommitted-edits.md)

## Context

Files under `data/` live in Git, but an edit made in another program stays
uncommitted until something commits it. Artifact writes already committed the
old content first. File tools, `run_python`, apps, plugins and every delete did
not. They replaced the file, and the edit existed nowhere.

## Decision

**One mechanism.** `keep_before_change` in `lucidos-store` commits the old
content, and every engine writer calls it before it replaces or deletes a file.
That commit, the change and the final commit share one hold of the workspace
repo lock.

- **No copy, no change.** If the old content cannot be committed, nothing is
  written or deleted, and the caller gets the error. The user's index is left
  as it was.
- **A file Git ignores is replaced, and the reply says no copy was kept.** The
  same goes for a Git repository nested in a deleted folder, and for shared
  knowhow behind a link.
- **Before a command, the commit is best effort.** Commands, script triggers,
  local MCP tool calls and coding-agent input are separate processes that write
  to disk directly. `keep_before_command` commits what is waiting in `data/`.
  The scan and the wait for the repo lock each stop after 5 seconds, and a
  commit that started runs to its end. It never stops the command, and a failure
  adds a note.
- **A read-only review commits nothing, and a linked `data/` is skipped.**
  libgit2's scan would stage the link over the tracked folder.
- **Shared knowhow keeps the rules of [ADR 0963](0963-engine-git-runs-in-the-agent-sandbox.md),
  with one exception.** libgit2 cannot open a SHA-256 or reftable repository. In
  such a `~/.lucidos` the `git` program makes the commits, inside the *git
  sandbox*, with hooks and signing off and under the Lucidos name.
- **Work in progress in Git is left alone.** With staged entries, a conflict or
  an unfinished merge or rebase, no commit is made before a command.

## Rationale

Git history is where a user already looks for an older version, so the kept edit
needs no new place, screen or cleanup rule. A clean file adds no commit.

An engine writer can refuse, because the caller can retry and nothing is lost.
A command cannot be held to that: most only read, and one must still run while
a merge holds the lock.

## Consequences

- A file edited outside Lucidos gains one more version when Lucidos replaces it.
- An edit saved while a command runs can still be lost. So can one saved between
  the commit and the write. Lucidos cannot see another program's write.
- A command started in the middle of Git work is not covered, and its reply
  says so.
- The scan before a command took about 0.05 seconds on 25,000 files.
- A new engine writer must call `keep_before_change`.

## Alternatives considered

- **A second backup store.** It needs its own cleanup, its own way to restore
  and its own privacy rules, and holds what Git already can.
- **Write anyway when the commit fails, and warn.** The warning arrives after
  the only copy is gone.
- **Commit ignored files.** The user told Git to leave them out, and one may
  hold a secret.
- **Refuse to replace ignored files.** An app that keeps its state in such a
  file would stop working.
- **Refuse a command when the commit fails.** A read-only command would then
  fail because of an unrelated merge.
- **Refuse every change to shared knowhow that libgit2 cannot record.** Those
  users could edit it before, so the refusal would take a working feature away.
- **Rely on the command guard's safety copy** (ADR 0948). It is taken only for
  a command the guard judges destructive, and it expires after 30 days.
