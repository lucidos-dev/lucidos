# 0956: The bundled Postgres gets a new superuser password at each cold start with no engine running, and keeps it otherwise

- **Status**: Accepted
- **Date**: 2026-12-28
- **Amends**: [0452](0452-postgres-and-devtools-admit-only-the-owning-user.md)

Record: `docs/plans/2026-12-28-superuser-password-out-of-argv.md`.

## Context

The gateway used to pass the bundled cluster's superuser password in `psql`'s
arguments, where a sandboxed agent of the same OS user could read it. Moving the
statement to standard input stops the leak. It does not cancel a password that
was already read, and the password was minted once and never changed.

## Decision

When the gateway starts a stopped cluster, it first mints a new password. It does
so only when no workspace shows any sign of a running engine. In every other case
the cluster keeps its password.

## Rationale

- **A running engine cannot follow a change.** It reads the password at boot and
  keeps it in memory. Its pool replaces every connection within 300 seconds, so a
  change under it cuts it off from the database until it restarts.
- **A stopped cluster is not enough.** Engines outlive a Postgres crash and
  reconnect afterwards. So the check asks the engine locks, not the cluster.
- **Every idle cold start, not once.** The cold start already sets the password in
  single-user mode. Repeating the mint needs no migration marker, and it bounds
  the life of any later leak.
- **The file changes before the role.** A crash between the two leaves a stopped
  cluster, and the next start sets the role from the file again.

## Consequences

- A computer restart, a full quit of the desktop service and a headless reinstall
  all replace the password. A gateway restart alone does not.
- An install that never does one of those keeps its old password.
- A missing or damaged registry, or any lock that cannot be read, also keeps the password.
  The gateway logs why.
- The new password signs out nobody who already added a role of their own.

## Alternatives considered

| Alternative | Why not |
|---|---|
| Change it at once and restart every engine | It interrupts running agents without the user's say. |
| Change it at once and let engines re-read the file | Engines already running hold the old code, and they are the ones at risk. |
| Replace it once, with a marker | It needs state to record the step, and a later leak would last forever. |
| Leave existing passwords alone | A password caught before the fix would keep working. |
