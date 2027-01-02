# 0971: The migration marker guards opens and removals

- **Status**: Accepted
- **Date**: 2026-12-30
- **Amends**: [0481: Engine database credentials stay out of subprocesses](0481-engine-db-credentials-stay-out-of-subprocesses.md)

## Context

On a source install, every workspace database lives in one Postgres container,
and its data belongs to one Docker daemon. After a switch to another daemon, the
gateway found no database and created an empty one. Or it found an older database
of the same name and opened that. The real data looked lost.

ADR 0481 already records the answer. The engine writes the *migration marker*
with the cluster's `system_identifier`, but only the engine read it, and a marker
from another cluster never blocked.

## Decision

- On its Docker backend, the gateway reads the marker before it opens, creates,
  imports, moves or removes a workspace.
- A marker that names this workspace's database in another cluster stops it. So
  does a marker for this cluster when the database is missing.
- An interrupted removal may finish when the database is missing from its own
  cluster, because the removal may have dropped it.
- Every database step of a removal (look up, copy, mark, drop) checks the cluster
  on the same connection or in the same `docker exec`. The active Docker can
  change between two commands.
- A missing marker, a bare database name or another database name changes
  nothing.
- A failed cluster query is retryable. It is never a mismatch.
- The gateway writes the marker after an import, a restore from backup and a
  restore from Trash, before it registers the workspace.
- The engine never replaces a full entry with a bare name.
- The dev launcher follows the same marker, because it creates and imports
  databases before the gateway starts.

## Rationale

- **The existing file, not a new identity.** Installs since v0.49.0 already have
  the marker. A new identity starts unrecorded, so it cannot help an owner who
  switches before the first start after the update.
- **The cluster names itself.** Postgres gives the id. Nothing is guessed from
  ports, paths or Docker names.
- **The marker stays the way out.** Deleting it accepts what this Docker has, as
  in ADR 0481.

## Consequences

- An owner who moves databases by hand gets one stop per workspace, and must
  delete the marker.
- A copied Docker volume keeps its cluster id. Lucidos cannot tell the copy from
  the original.
- A workspace without a full marker opens as before.
- Packaged installs, `LUCIDOS_NO_GATEWAY=1` and databases given by URL are not
  checked.

## Alternatives considered

- **A new random identity in the workspace and the database.** Rejected: it
  starts unrecorded, and two writes must agree.
- **A button for the way out.** Rejected: deleting the marker is rare and
  deliberate, as ADR 0481 decided.
- **Moving data between Dockers.** Rejected: backup and restore already do it.
