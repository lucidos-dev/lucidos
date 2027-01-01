# 0874: Managed workspaces live outside private gateway data and move only with verified ownership and continuity

- **Status**: Accepted
- **Date**: 2026-12-07
- **Amends**: [ADR 0645](0645-agent-subprocesses-run-in-an-os-sandbox.md) and [ADR 0663](0663-macos-reopened-ancestor-metadata.md) (which workspace paths reopen inside the sandbox)
- **Amended by**: [ADR 0875](0875-legacy-workspace-moves-start-fresh-sessions.md) (replaces §5: unprovable Claude Code sessions start fresh, with no owner review)
- **Related**: [ADR 0189](0189-coexisting-installs-are-told-apart-by-port.md) (install coexistence)

## Context

The gateway used to create workspaces inside private gateway data. To let
agents work there, the sandbox and command guard had to make exceptions. A
normal worktree command could still look like a private read, especially with
an opted-out sandbox or a path containing `..`. Every additional exception
made the boundary harder to explain and test.

## Decision

1. Place managed workspaces under `~/.lucidos/workspaces/<slug>`. Gateways
   share that root, not their registries, databases, ports or ownership.
   Disposable gateways use their own scope's `workspaces/`. Allocate a physical
   directory exclusively and suffix its name on collision. Store the absolute
   path separately from the workspace address. Adoption never moves a folder.
2. Before adoption or spawn, try moving a legacy managed workspace. Require a
   verified physical source, exclusive ownership, a stopped engine and a
   same-filesystem destination. Write a durable intent naming the directory
   identity before an exclusive rename. Replay checks that identity before
   finishing or rolling back. Ambiguous replay blocks the affected workspace,
   not its peers. Coordinate with Trash rather than moving a folder out from
   under a pending deletion or restore.
3. Preserve worktree links and rebase references beneath the old root. Keep
   the workspace address, database, port, repository IDs and immutable events.
   Verify Claude Code resume from stopped-workspace bindings and the original
   transcript in its pinned profile. Copy only verified transcripts, within
   that profile, without overwriting the source or a conflicting copy.
4. Leave a safely usable but blocked workspace at its old path and retry on a
   stopped start. Legacy Trash may recover at its verified original path.
   The sandbox may reopen only the active, verified legacy workspace, never
   the gateway's `workspaces/` directory. macOS may read metadata on the
   exact ancestors needed to resolve that workspace, not list their contents.
   The compatibility rule is permanent; it has no removal threshold.
5. Let the owner confirm a move when only native Claude Code resume blocks it.
   Bind confirmation to the workspace identity and affected session bindings.
   Preserve Lucidos history and the originals; disclose the fresh native
   sessions. No confirmation waives any other move check.
6. Keep data by default on uninstall. Both uninstallers use the gateway's
   purge check: match the install registry and on-disk provisioning proof for
   shared-root directories. Check adopted and peer paths and require stopped
   processes before deleting. Never delete the shared root as a unit. If the
   headless runtime cannot verify ownership, refuse purge, including for
   older installs without a managed-workspaces marker.

## Rationale

Separate roots avoid teaching the security boundary that a tree is both
private and ordinary work. An address is a public contract, while the disk
name is an allocation detail. Using the address as proof of ownership would
confuse coexisting installs with the same workspace slug.

An atomic rename on one filesystem avoids copying a changing tree. The journal
preserves the decision across a crash between the rename and the registry write.
Native continuity takes separate proof because Claude Code looks up transcripts
by working directory as well as session ID. Moving the Git tree alone does not
preserve that lookup.

## Consequences

The packaged app and headless gateway use the shared workspace root on macOS;
headless installations use the same scheme on Linux. Workspaces adopted from
ordinary folders stay where they are. An unavailable check delays relocation
rather than hiding the workspace or granting more private access. The
workspace's `.lucidos/` contains protected ownership and relocation records as
well as runtime files; it is not disposable as a whole.

## Alternatives considered

- **Keep reopening the gateway's whole `workspaces/` folder.** Rejected: the
  policy would keep depending on a private-root exception for ordinary work.
- **Copy workspace trees across filesystems.** Rejected: it would introduce a
  second mutable copy and a different recovery contract.
- **Silently start fresh after a move.** Rejected: a missing native transcript
  changes what the agent can see. Only the owner may accept that change.
- **Recursively purge the old gateway data directory from the shell.** Rejected:
  even a pre-relocation registry can contain an adopted folder under that
  directory. A path prefix is not proof of ownership.
