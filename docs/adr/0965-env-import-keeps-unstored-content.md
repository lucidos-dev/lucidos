# 0965: The old `data/.env` import keeps what it did not store

- **Status**: Accepted
- **Date**: 2026-12-29

## Context

At startup, Lucidos imports an old `data/.env` into the `environment_variables`
table. It used to delete the file afterwards, whatever it had stored. Comments, lines
it could not read, names it does not allow and values that differed from the saved
ones were lost. Nobody told the user.

## Decision

**The import deletes the file only when the database holds all of it.** Otherwise
the file is moved, whole and unchanged, to `data/.env.not-imported-<UTC time>`.
Lucidos never deletes the moved file.

1. **One notice per file.** It names the variables that were not stored and counts
   comments and unreadable lines. It never quotes a value or an unreadable line.
2. **A saved value always wins**, because an agent can write the file.
3. **The file stays at `data/.env` when it must be read again.** That is after a failed
   read or write, or while a name only the user may set is missing. Each case gets
   one notice, and so does a file that could not be moved. A failed write gets its
   notice at once, because the import cannot tell a short fault from a lasting one.
4. **The two marker comments that `install.sh` writes are not user content.**

## Rationale

A file left at `data/.env` is imported at every start. A variable the user deleted in
Settings would then come back each time. A moved file is read only to write its notice.

The notice is sent by a scan for moved files, not by the move. A stop between
the two therefore loses nothing.

## Consequences

- `data/.env.*` is a managed `.gitignore` entry. The import checks it before the move.
- The moved file can hold secrets. It is readable by its owner only, and it is
  part of workspace backups, as `data/.env` was.
- A text that breaks the naming rule may be part of a secret, so logs no longer print it.
- A link is moved as a link. The file behind it never changes.

## Alternatives considered

- **Keep the file at `data/.env` with one notice.** Rejected: deleted variables come
  back at every start.
- **Move the file into `.lucidos/`.** Rejected: workspace backups leave that folder out.
- **Keep only the lines that were not stored.** Rejected: a comment loses its meaning
  without the line it describes, and a rewrite can fail halfway.
