# 0950: The engine opens an agent's path once, folder by folder, and refuses a link that was swapped in after the check

- **Status**: Accepted
- **Date**: 2026-12-27

## Context

An agent's code runs in the agent sandbox (ADR 0645). The engine does not. The
engine's file tools checked a path against the sandbox policy, then opened the
same path by name. A process the agent left running could swap a folder for a
link between those two moments. The engine then read or wrote what the sandbox
hides from the agent.

Commits had the same hole without a race. libgit2 opens a file by its full path,
so a file behind a linked folder had its contents stored in the workspace's git
history.

## Decision

A path that an agent can influence becomes a *pinned path*: its links are
followed once, when it is checked. Every use then opens the resolved path one
folder at a time from `/`, and refuses any link on the way.

Commits stage through the same helper. The engine asks git which paths changed,
then reads each file itself and hands git the bytes.

## Rationale

- **Checking twice does not close a race.** The path must be the same object at
  the check and at the use. Opening folder by folder gives that on both systems
  we ship.
- **One helper, no per-tool copy.** Two review rounds found file uses that the
  drafts had missed. A test now scans the source and fails on a file use that is
  neither pinned nor listed with its reason.
- **Links people rely on still work.** A link inside one `data/` tree, and a
  `data/` folder on another disk, resolve at the check as before.
- **Git still decides what changed.** Only the read moved out of libgit2. A test
  compares our entries with those of `add_all` and `update_all`, for every kind
  of change and for disks without case, modes or links.

## Consequences

- A swapped link is an error that names the file. The next commit stores the
  link as a link.
- `Index::add` skips two steps that `add_path` does. `commit_staging.rs` repeats
  them: the mode rules, and one folder spelling on a disk that ignores case.
- A nested git repository is opened by path. Only its commit id is stored.
- The API settings upgrade at engine start pins `data/config/` once. A `config`
  folder that links out of `data/` is not upgraded, and the log says so.
- The worktree marker, the app manifest read and the git exclude writer use it too.
  An `info/exclude` that links out of its git folder gets no entries. A coding
  agent then starts only if that file already lists the engine's paths. Without
  that, a commit would carry them while the diff view hides them.
- `git clone` writes by path itself, so a narrow gap stays there.
- A leftover process can still make one commit fail. It gains nothing by it.

## Alternatives considered

- **`openat2` with `RESOLVE_NO_SYMLINKS`.** Linux only, and it needs a kernel
  version test.
- **Run the engine's file tools inside the sandbox.** Every read and write would
  need its own process, and the engine writes its own state in the same call.
- **Kill every process an agent leaves behind.** A script may start a server on
  purpose, and `bash` can leave one too.
- **Refuse every link under `data/`.** It breaks layouts that people use.
