# 0963: Engine git and worktree setup programs run inside the agent sandbox

- **Status**: Accepted, amended by [0970](0970-confined-git-runs-no-auto-maintenance.md) and [0979](0979-linux-sandbox-rules-are-built-for-each-start.md). [ADR 0988](0988-os-blocks-workspace-deletion.md) adds read-only workspaces and worktrees
- **Date**: 2026-12-28
- **Amends**: [0645: Agent subprocesses run in an OS sandbox](0645-agent-subprocesses-run-in-an-os-sandbox.md)

## Context

ADR 0645 puts an agent's own processes in the agent sandbox. The engine stays
outside it. Three kinds of engine step still ran an agent's programs, or wrote
where an agent pointed:

- **Git.** A repository's config, hooks, filters and drivers name programs, and
  an agent can write them all. A planted `core.fsmonitor` ran during a plain
  `git status` and wrote a protected file.
- **Worktree setup.** `codegen.sh` and `npm ci` run files from the worktree.
- **Writes by path.** The git hooks, the CLI skill, the CLI link and
  `node_modules` were written in a folder the agent owns. A linked folder there
  sent the write or the delete elsewhere.

## Decision

- Every git command the engine starts runs in the *git sandbox*: an agent's
  policy, plus at most one folder that the call names.
- Setup programs run in the agent sandbox, with a timeout.
- Landlock lets no process add or remove an entry in a *guarded folder*, such as
  the workspace folder. There, git prepares the files in a temporary folder and
  the engine puts them in place.
- A clone from a local folder is a `git clone` in the git sandbox. A clone from a
  remote stays in process, through libgit2.
- A repository that keeps files in a private folder is refused, with one text. That
  covers registering, opening in the app, reviewing, cloning and restoring it.
- The engine writes in a worktree only through a *pinned path* (ADR 0950).

## Rationale

- **Confine git, do not switch programs off.** The engine relies on a
  repository's own hooks, merge drivers, LFS filters and credential helpers. A
  list of settings to disable also goes stale with the next git release.
- **A refusal is an error, never a "no".** Callers read it as unknown, so no
  worktree or branch is deleted because the sandbox refused.
- **Two checks for a private folder.** The refusal reads each entry of `.git` that
  names another folder, so it can say why. An agent can change the repository
  after that, and the sandbox still stops the clone.
- **A process that installed no git sandbox gets no git.** Forgetting it then
  fails loudly. A test also lists each direct git start with its reason.

## Consequences

- On Linux, git starts from a short-lived thread that is confined itself, and the
  child inherits that. A `pre_exec` hook would make every start copy the engine's
  memory map, which took 80 ms in an engine that held 3 GB.
- A repository hook that the engine triggers has the limits of an agent's own
  commit. On Linux it cannot add a file at the top of `$HOME`.
- Where the machine or the database refuses the sandbox, engine git refuses too,
  until the owner turns **Sandbox agents** off. The error text carries the
  reason, and no separate notice is sent.
- Without a sandbox, setup programs are skipped with a log line. `node_modules`
  is still linked, because that step runs no program of the worktree.
- `codegen.sh` stops after 120 seconds and `npm ci` after 600.
- Git keeps the git host tokens that `gh` and `glab` document, because LFS and
  partial clones download during `checkout`. Setup programs get none.
- The engine prunes worktree registrations in process. A sandboxed
  `git worktree prune` cannot see another workspace's hidden worktree on macOS,
  so it could drop a live registration. This comes from reading the profile.
- Git's automatic maintenance inherits the sandbox, so its worktree prune has
  the same blind spot. [ADR 0970](0970-confined-git-runs-no-auto-maintenance.md)
  turns it off for every confined process and packs repositories in the engine.
- Shared knowhow commits go through libgit2, which runs no hook or filter. They
  use the owner's git identity, or "Lucidos", and are never signed.
  [ADR 0964](0964-keep-uncommitted-edits.md) adds one exception, for a repository
  that libgit2 cannot open.
- `node_modules` is staged in `.lucidos/node-modules-staging/`, which agents
  cannot write, and then renamed. A worktree on another disk gets none.
- **The gateway has no git sandbox.** It runs a few object and index commands
  through `offline_git`, which turns the fsmonitor off and allows no transport.
  Its Trash backup skips objects that a partial clone never downloaded.
- A change that writes a protected path is refused before `main` moves, and before
  anything is pushed. The other changes of the same landing pass still land.
  The disk decides which names are one entry, because macOS ignores case.
- A revert that touches a guarded folder runs in a temporary worktree first.
- **On Linux each call pays for the entries beside the workspace.** Landlock needs
  one rule for each entry in every folder above a protected path. A folder with
  100,000 entries adds about a quarter of a second to each call. The usual
  hundred or so cost milliseconds.
  [ADR 0979](0979-linux-sandbox-rules-are-built-for-each-start.md) says why the
  rules are built again for each call.
- A link that the owner made on purpose is refused too, such as an open worktree of
  a private repository. The check cannot tell who made it.
- With **Sandbox agents** off, only the refusal stands between a clone and a
  private folder. An agent's own commands can read that folder then anyway.
- **Still open:** a source install runs build scripts from its own main
  checkout, and an agent can write that checkout.

## Alternatives considered

- **Disable the settings that start programs.** It breaks the hook veto, this
  repository's merge drivers and LFS, and `include.path` can name more.
- **Refuse a change in a guarded folder.** The owner chose to make it work. A
  workspace keeps files such as `.gitignore` at its root.
- **Open the workspace folder to git for one call.** A planted filter could then
  write the protected files below it.
- **Run `cp` for `node_modules` in the sandbox.** It loses hard links on Linux
  5.15, and could still follow a link into another checkout.
- **Cache the policy between git calls.** Building it takes 1 to 5 ms, so it was
  never the main cost. A cached grant could also outlive a file's rename into a
  protected path.
- **Give the gateway a git sandbox.** Its commands start no program once the
  fsmonitor and fetching are off, so the policy would protect nothing more.
