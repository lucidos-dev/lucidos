# 0988: The OS keeps workspaces from being deleted, and the command reader goes away

- **Status**: Accepted
- **Date**: 2027-01-01
- **Supersedes**: ADRs 0804, 0929, 0962, 0966 and 0976
- **Amends**: 0645 and 0963 on sandbox rules. 0728 on who owns this harm. 0853 where it cites 0804. 0343, 0567 and 0982 on the compile server

## Context

The *workspace floor* read command text to find a delete of a workspace.
It had grown to about 12,300 lines, plus 5,900 lines of tests.
Each review still found shell forms it missed, because a shell can spell a path in endless ways.

A lab ran 12 ways to delete or empty a workspace inside the sandbox.
With the old rules, 6 of them emptied another workspace. With that workspace read-only, all 12 failed.

## Decision

1. **Every other registered workspace is read-only for agents.** No setting or grant opens one.
2. **The agent's own workspace has a *history copy*** in `.lucidos/history/`, which agents cannot write.
   Lucidos checks for a wipe around each command, repairs it and notifies the owner.
   While Git's history survives, a repair never moves `main` backwards. It undoes a committed wipe with a new commit on top.
   A rebuilt history takes `main` from the copy.
3. **A coding session writes its own worktree and no other.** Chat, triggers and MCP servers write none.
4. **The reader is gone**, with its question to the judge.
5. **A small text check stays** (`command_guard/deletion_mention.rs`). It asks when one simple command holds both of these:
   - a delete word from a closed list
   - a registered workspace, the home folder or `/`

   `dropdb` and `DROP DATABASE` count beside the database of a registered workspace.
   A lane that cannot ask refuses. No grant covers the card.
6. **The small check never grows.** New shell forms are not chased, and a missed form is not a bug in it.
7. **Lucidos runs the compile server of sandboxed agents**, in a sandbox of its own.

A proven `rm -rf` of the root or home folder, a disk format and a fork bomb are still refused without a card.

## Rationale

The kernel sees the delete itself, however the command spells it. It also covers every child process.

An agent must be able to write its own workspace, so no rule can stop a wipe there. A copy it cannot reach can undo one.
Hard links keep that copy small.

The check remains for an owner who turned the sandbox off, and for database drops through Docker.
It reads no quoting, variable, folder change or script. Each of those steps is how the old reader began to grow.

A repair that left `main` on a committed wipe would let the next save record it. The copy would then hold no files, and a second wipe would go unseen.
A commit on top keeps the wipe in history as evidence, and work built on `main` stays valid.

The compile server answers the three faults that ADR 0982 names:

| Fault of a shared server | Answer |
|---|---|
| It has the rules of its first client | An engine starts it, in a sandbox made for it |
| It shows that client's scratch | The parent folder of all scratch is hidden from it |
| It loses its temp folder when that client ends | It has a temp folder of its own |

## Consequences

- The check asks without need when a command only reads such a path beside a delete word.
  Examples are `rsync -a --delete ~/ /backup/` and `echo 'never run rm -rf /'`. A trigger or background task is refused there.
- A lone `/` before another word does not count, since Python joins paths with it, as in `(root / "x").unlink()`.
- The check does not see `cd ~ && rm -rf *` or a folder held in a variable. The normal approval rules decide.
- With the sandbox off, only the check protects a workspace, and the history copy can be deleted too.
- A workspace that no gateway registered is covered only when it is the agent's own.
- An agent process keeps the rules it started with. A workspace registered later is not covered until then.
- Before Linux 6.2 a command can still empty a file in another workspace. It cannot delete one.
- On Linux an agent can change permission bits in another workspace. Landlock has no rule for that.
- A container that the owner allowed runs outside the sandbox (ADR 0975), so it can change any workspace.
- Two deliberate acts look like a wipe and are undone. One deletes all of several uploads in one command.
  The other rewrites git history and prunes the old commits in one command.
- The compile server may write what any agent may, outside workspaces. On purpose, a compile can also reach another thread's worktree.
- Rust builds in private scratch, all C code, sessions with narrowed writes and agents without the sandbox compile without the cache.
- Stored cards with `unproven-workspace-destruction` still open. New ones carry `unproven-destruction`.

## Alternatives considered

- **Keep extending the reader.** Each fix added code, and the next review found more forms it missed.
- **Delete the text check too.** Then a user with the sandbox off has no stop at all.
- **Make the agent's own workspace undeletable.** In the lab, `git commit` and replacing a file then failed.
- **Move `main` back to the saved commit after a committed wipe.** That rewrites a ref and drops the wipe from `main`.
- **A full second copy.** The git history of a workspace can be many gigabytes.
- **Let sandboxed agents compile without the cache**, as ADR 0982 decided. The owner chose the server over slower builds.
- **Keep other threads' worktrees open for the shared server.** One delete could then take the uncommitted work of every thread.
