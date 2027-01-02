# 0957: Trash keeps worktrees whose Git repository is gone


- **Status**: Accepted
- **Date**: 2026-12-28

## Context

A thread on an external repository leaves a worktree in the workspace. The user
may later move or delete that repository, or clone it again at the same path.
The delete then failed, because Git could not name the repository. A repository
lost while the workspace was in Trash stopped the restore halfway.

## Decision

The delete goes ahead. The worktree stays in Trash as plain files, and the Trash
row names the missing repository. Restore moves the files, with any saved Git
record, to `.lucidos/recovered-worktrees/<name>`.

"Missing" means the system reports that the path does not exist. Every other
failure to look still refuses the delete.

## Rationale

The files are the only thing left to protect, and moving them to Trash protects
them. Refusing gave the user no way forward, since the repository cannot come
back on request.

Restore cannot leave the worktree in `.lucidos/worktrees`. The engine removes a
worktree there an hour after its Git record goes missing. The saved record holds
a pack of its commits, which may be the last copy.

## Consequences

- An unplugged drive looks the same as a deleted repository. That is safe: the
  delete keeps the files and changes nothing in the repository.
- Delete removes only the worktree records it saved. It no longer prunes the
  whole repository, so records on an unplugged drive survive.
- A recovered worktree is not a working checkout. The user copies files out of
  it, or unpacks `lucidos-git-record/index-objects.pack` into a repository.
- Moving a legacy workspace to new storage still refuses a missing repository.

## Alternatives considered

- **Keep refusing.** The workspace can then never be deleted.
- **Drop the worktree.** It may hold uncommitted work.
- **Restore it in place.** The engine would remove it within hours.
- **Treat any Git failure as missing.** A timeout or a permission error proves
  nothing about the repository.
