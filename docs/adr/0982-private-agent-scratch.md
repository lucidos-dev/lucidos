# 0982: Give coding-agent threads private scratch and prohibit shared temporary writes

- **Status**: Accepted, amended by [ADR 0988](0988-os-blocks-workspace-deletion.md): sandboxed agents compile Rust through a server that Lucidos runs
- **Date**: 2026-12-30

## Context

A coding agent requested permission to put a helper in a shared temporary directory. The old policy treated temporary directories as writable exceptions even for confined builds.

## Decision

Give each coding-agent thread private scratch outside workspaces. Reject writes to `/tmp` and `/var/tmp` without prompting, including aliases. This minimum applies even when the owner opts out of full sandboxing (amends ADRs 0645 and 0663).

## Rationale

Agents run under the same OS account. File modes cannot isolate them. Hide the parent and expose only the current thread's directory. Keep the directory alive while the thread's processes need it.

## Consequences

Coding agents compile without a shared compiler daemon, superseding ADR 0343 for these launches and extending ADR 0567. A daemon inherits the first client's policy. It would expose that client's scratch to later compiles and lose its temporary directory when the first client finishes. Direct compiles retain the agent's lower priority but lose shared cache hits.

Linux requires Landlock truncation protection and a mount namespace. The helper adds read-only mounts for shared temporary trees even without a positive write scope. macOS applies final Seatbelt denials. A machine that cannot provide a fresh boundary refuses the launch. The explicit confinement-test permission in ADR 0690 still applies only to the engine harness.

Under either preference, Codex app-server uses `untrusted` behind the outer sandbox. Lucidos now handles command and file approvals even where an opted-out session used to rely on Codex's worktree boundary. The exec protocol has no approval channel and retains its write allowlist.

Linux Claude Code keeps the default config inside the profile directory for atomic saves. Record adoption by directory identity, so a save or the directory exchange in ADR 0848 does not change it. Before adoption an opted-out session refuses conflicting copies rather than guessing which contains the owner's settings. Explicit profiles and read-only reviews do not migrate.

Engine code that runs inside a session, such as the engine test suite, inherits the scratch as `TMPDIR`. The policy opens that one folder to the process whose `TMPDIR` names it. The folder must be canonical, a direct child of the hidden parent, scratch-named and marked. Siblings and the parent stay hidden.

The opening is full, yet adds nothing the session's own kernel sandbox does not already allow. A real engine's `TMPDIR` is never a leased scratch, so shipped engines never open one. Moving each test fixture out of the scratch was rejected: every new `tempfile::tempdir()` would break again (`docs/plans/2027-01-01-own-scratch-stays-readable.md`).

Three judges still refuse any path under the hidden parent, so their test fixtures use `tempfile::tempdir_in(std::env::current_dir()?)`:

- a folder grant (`TriggerFolderGrant::inspect`, also behind the bash tool's refused folder);
- a guard classification without an enforced sandbox (`SecretPaths::conservative`);
- the gateway's host log capture.

A test socket's folder comes from `lucidos_engine_socket::test_support::short_test_dir`, never a literal `/tmp`, which a session may not write.

## Alternatives considered

Setting temporary variables alone misses literal paths and tools that ignore those variables. Prompting delegates an invariant to each user. A daemon per policy would require a separate cache and lifetime for each thread.
