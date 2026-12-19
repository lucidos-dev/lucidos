# 0884: Bound agent caches and expire stale Cargo outputs, local release state and test results

- **Status**: Accepted
- **Date**: 2026-12-09
- **Amends**: [0343](0343-agent-compiles-use-their-own-sccache-daemon.md),
  [0408](0408-engine-builds-prune-stale-debug-objects.md),
  [0635](0635-prune-stale-cargo-incremental-dirs.md) and
  [0668](0668-engine-build-compiles-a-pinned-snapshot.md).

## Context

Both agent cache modes can be active on the same machine. Giving each mode the
original 50 GiB budget doubled the intended total. Old Cargo outputs collected
in both build dirs, and the release and test writers kept obsolete results.

## Decision

Keep the 50 GiB agent budget by capping each daemon at 25 GiB. A daily engine
sweep reclaims an agent cache after 14 days without a write, and only when its
loopback port refuses the connection.

The build wrapper's daily prune visits Cargo's active build dir, the checkout's
default `target/`, and any launch-tree build dir. Under each profile's Cargo
lock, it prunes stale incremental dirs and superseded debug objects. Using
`.fingerprint` metadata, it also prunes `deps/` groups idle for 14 days with
missing fingerprints or 3rd+ generations of a unit config.

Mutating release phases sweep local state for base versions older than the
newest local final tag. The sweep also runs after publish. It keeps dirty,
unreadable, or detached-commit worktrees, unfinished post-tag attach state, and
pending or unreadable notarization inputs. A local branch is removed only if
its own tag pins its tip and no worktree checks it out.

The GitHub e2e and main-check writers keep 14 days of results by modification
time. Each sweep matches the writer's own entries and excludes its current one.

## Rationale

- Both daemon modes need isolation. Port refusal and a full mtime walk protect
  active caches. Reads do not reliably advance atime.
- The launch tree keeps its own build dir. Visiting the sibling build dir
  prevents that topology from stranding stale dependency configurations.
- Release tags give a local cutoff without a network call. A pending or
  unknown notarization verdict is a reason to keep the inputs.
- Writers already know which outputs they own. They can trim those outputs
  without a separate scheduled job or a change to the main-check protocol.

## Consequences

- The smaller size takes effect as each agent daemon next starts. The default
  sccache daemon serving Apply is unchanged.
- Cargo may rebuild a pruned configuration if it is used again. Unavailable
  locks leave the affected profile alone. Removing trash does not hold that lock.
- Release pruning changes no remote refs or drafts. It keeps local state when
  no final tag can be resolved, and skips a sweep while another phase holds the lock.
- Copy local test logs elsewhere if they are needed beyond retention.

## Alternatives considered

- **One daemon for both modes:** a daemon runs compilers under its own sandbox
  policy, so sharing would break the isolation between modes.
- **Delete the sibling build dir:** it may still serve direct builds. Keep
  current configurations rather than clearing the cache wholesale.
- **Sweep everything with one disk-pressure worker:** it would not own the
  Cargo locks, release lifecycle or writer-specific output names.
- **Clean up the remote with the local release:** removing remote refs and
  drafts is not needed to reclaim local disk.

Plan: `docs/plans/2026-12-09-bound-build-and-release-disk.md`.
