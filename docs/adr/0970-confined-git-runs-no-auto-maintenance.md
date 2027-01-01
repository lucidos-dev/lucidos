# 0970: Confined git runs no automatic maintenance; the engine packs repositories itself and never prunes worktrees through git

- **Status**: Accepted
- **Date**: 2026-12-29
- **Amends**: [0963: Engine git and worktree setup programs run inside the agent sandbox](0963-engine-git-runs-in-the-agent-sandbox.md)

## Context

Git 2.54 and newer start a detached `git maintenance run --auto` after
commands such as `git commit`, `git merge` and `git fetch`. Its worktree-prune
task drops every `.git/worktrees/<name>` registration whose folder it cannot
see. Older git does the same through `git gc --auto`.

ADR 0963 runs engine git in the agent sandbox, and every agent, tool, script
and hook already ran there. The maintenance child inherits that sandbox. On
macOS the sandbox hides another workspace's worktree folders, so the child
reads a live worktree as gone and drops its registration. With
`.git/worktrees` linked to `.`, one `git commit` emptied the whole `.git`
folder. The engine's own pruner judges registrations in process for exactly
this reason, and git undid that care.

## Decision

Every process that `Sandbox` starts gets `maintenance.auto=false` and
`gc.auto=0` through `GIT_CONFIG_COUNT`, and engine git also gets them as `-c`.
Because nothing runs git's own maintenance any more, the engine runs a
*repository maintenance pass* each hour. It runs only the `loose-objects`,
`incremental-repack` and `pack-refs` tasks, one `--task` per call, and never
prunes a worktree or deletes an object.

## Rationale

- A confined process starts only through `Sandbox::command` or the login-shell
  launch. One helper at those two points covers agents, tools, scripts, hooks,
  the owner's start-up files and engine git. The helper appends after inherited `GIT_CONFIG_*`
  pairs rather than replacing them.
- Git before 2.31 ignores `GIT_CONFIG_COUNT` but reads `-c`, so engine git
  passes both.
- Without packing, engine-driven repositories would slow down as loose objects
  pile up. The three tasks pack and consolidate only. None walks reachability,
  none drops an object that is not already in a newer pack, and none prunes a
  registration.
- A bare `git maintenance run` runs git's configured task list, which on 2.54
  includes worktree-prune. So the argv builder takes exactly one task.
- `git maintenance run` holds `objects/maintenance.lock`, which serializes the
  pass with the user's scheduled maintenance and with another engine. The
  engine never deletes that lock, because it cannot tell who holds it.
- The user's own `maintenance.auto` and `maintenance.<task>.enabled` win,
  read as git booleans from every scope except the command line. A setting
  the pass cannot read skips the repository.
- A task that runs past its 10-minute ceiling gets `SIGTERM` for its whole
  process group, and `SIGKILL` after 30 seconds. The pipes keep draining
  meanwhile, or git's next write would die of `SIGPIPE` before it removed its
  lock. Dropping the call, as an engine shutdown does, sends `SIGTERM` only.
- A task that fails is logged, and the other tasks still run. No stderr text
  and no version string is parsed: git itself says which tasks it knows.

## Consequences

- Git you run yourself keeps git's defaults: your terminal, your IDE and the
  Lucidos terminal run outside the sandbox and see the real disk.
- **Unreachable objects are not collected.** The pass never runs `gc` or
  `prune`, so they stay on disk until the user runs `git gc`.
- **Agent git before 2.31 is not covered.** It ignores `GIT_CONFIG_COUNT`, and
  no documented variable reaches it. There only `gc --auto` at its loose-object
  threshold can prune, and it spares a registration younger than 3 months.
- **Git before 2.30 packs nothing.** It lacks the packing tasks. The pass logs
  the refusal, and loose objects grow until the user runs `git gc`. No worktree
  prune beats packing on such a git.
- The pass never writes repository config and keeps no state between passes.

## Alternatives considered

- **Write `maintenance.auto false` into each repository's config.** It changes
  the user's own git, and an agent can revert it.
- **`gc.worktreePruneExpire=never`.** Git still prunes a registration whose
  `gitdir` file is missing.
- **Run `gc` in the pass, sandboxed.** The sandboxed `gc` prunes worktrees on
  the same hidden view that caused the bug.
- **Run `gc` in the pass, unsandboxed.** It deletes unreachable objects, which
  an agent's unreferenced work may still need. It would also be the one git
  call outside ADR 0963's confinement.
- **A periodic `prune_worktrees`.** It drops a worktree on an unmounted drive
  with no age check. Registration cleanup stays on demand, under the worktree
  admin mutex.
- **`GIT_CONFIG_PARAMETERS` for old agent git.** Git documents it as internal,
  and the review env removes it on purpose.
- **Wait for the pass at engine shutdown.** The engine joins no background
  worker, and a 30-second grace period would delay every switch.
