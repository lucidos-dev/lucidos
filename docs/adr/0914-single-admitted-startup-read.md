# 0914: Reuse post-admission workspace reads on the first stream open

- **Status**: Accepted. Supersedes the first-open reread rule in [ADR 0912](0912-bootstrap-snapshot.md).
- **Date**: 2026-12-20

## Context

Cold start requests the shell snapshot and the artifact listing. The first
admitted stream open asked for both again because the client drops frames
before restore admission. Both startup reads already wait on the gate, so
those second requests duplicate work.

## Decision

Record the restore admission epoch when each read starts. A read from the same
epoch covers the stream-open refresh if it succeeds. If the read is still
running when the refresh arrives, retry once only if it fails. A refresh that
finds a failed read starts a fresh one. If artifact listing is still idle,
leave it idle and arm its one retry.

## Rationale

The epoch identifies reads that started after the stream stopped dropping
frames. The connection attempt and the restore generation cannot identify this
boundary. Several attempts can precede one admission, and a reconnect can
admit the same restore generation again.

## Consequences

A healthy cold start sends one snapshot request. At startup, the client requests
the workspace file listing only on Files or to restore a saved file preview.
File Search loads it for the workspace source. Search Everywhere loads it to
check recent files. Error reconnect and stale-stream revival refresh a listing
that the client has already requested.

The snapshot keeps its conditional ETag, route fallback and frame ordering.
Explicit refreshes do not deduplicate by epoch.

The shell asks for the lean Changes slice and can still hydrate a full slice
from an older engine. It needs pending changes, restart state and landing state
before the Changes panel opens. History loads on demand; recovery preserves
newer stream state without waiting for the panel bundle.

## Alternatives considered

- **Rely on 304.** It saves response bytes but still repeats server work.
- **Wait for the stream-open callback to start both reads.** That makes the
  shell wait for the event handler bundle and makes the idle listing eager.
