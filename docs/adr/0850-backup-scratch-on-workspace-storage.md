# 0850: Cloud backup scratch uses protected private storage

- **Status**: Accepted
- **Date**: 2026-12-02

## Context

Cloud backups hold a database dump, pending change bundles, a compressed archive
and a sealed archive during one run. An OS temporary filesystem can exhaust its
quota even when workspace storage has ample capacity.

## Decision

Create each cloud backup's RAII temporary directory under the private `tmp/`
entry, normally `~/.lucidos/private/tmp/`, with owner-only permissions on Unix.
Use the existing private-entry resolver, including relocated private storage.
Keep all intermediates in that directory and include its parent path in creation errors.

## Rationale

Private storage avoids OS temporary-directory settings and reuses the existing
sandbox boundary against agent reads and writes. Scratch holds plaintext and
an exported secret-store key. Unix permissions alone cannot protect it from
agent processes running as the same user.

Cloud backups exclude the resolved private subtree from the archive and size
estimate, including when it sits under the workspace or a relocated `data/`
tree. A workspace or whole data tree inside private storage is refused to avoid
reporting a successful backup with missing workspace files.

## Consequences

All cloud providers and both sealing formats share the allocation. Capture and
database export keep writing to the paths their callers supply. Restore staging
and archive formats remain unchanged.

Private storage needs room for the dump, bundles and both archives. RAII removes
scratch on normal completion and errors. Forced process termination can leave
scratch behind, protected by the same private subtree boundary.
Private storage can have different capacity from workspace storage.
Unsandboxed processes running as the same user remain outside this boundary.

## Alternatives considered

- **OS temporary directory:** can reside on a small memory filesystem or have a
  quota independent of workspace capacity.
- **`.lucidos/tmp/`:** follows an existing scratch convention, but exposes backup
  plaintext through engine file tools and grants agent subprocesses write access.
- **Workspace `.lucidos/backup-scratch/`:** excludes archives and blocks file
  tools, but sandboxed agents can still read plaintext.
- **A path under `data/`:** risks including scratch in the archive and follows a
  relocated data tree rather than workspace runtime storage.
