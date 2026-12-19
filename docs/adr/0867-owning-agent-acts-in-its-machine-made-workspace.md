# 0867: An agent in the creating workspace acts as owner of a machine-made workspace through a closed, gateway-stamped act, SQL included

- **Status**: Accepted
- **Date**: 2026-12-05
- **Amends**: [0676](0676-agent-made-workspaces-are-the-agents.md) (what an agent may do inside a machine-made workspace, not only to it)

## Context

An agent that creates a workspace with `lucidos workspaces create` could stop,
start and rename it, but could not act inside it. Archiving a dead thread,
discarding a change, writing a file or restoring a snapshot there all failed,
so the owner cleaned up by hand.

Every cross-workspace write sent the source engine's origin token to the
target. The target checks that token against its own per-boot key, so it
answered `origin_token_stale` with nothing restarted. The owner's direction
was: "If agent owns workspace they shud do whatever they want. Direct db too."

## Decision

Take a machine-made workspace B whose registry `created_by.workspace_id` is
workspace A, on the same gateway. Every attested agent thread in A acts as B's
*owning agent*. It reaches B only through a new routed operation kind, `Act`,
carrying a closed `ActRequest` enum.

- **Admission.** The gateway admits an act only when its registry says B is
  machine-made and created by the caller's workspace. A remote pairing never
  carries one. A refusal carries the reason `not_owning_agent`.
- **Identity.** The target verifies the gateway stamp over the operation
  digest. It runs the act's handler with `MessageOrigin::OwningAgent` in a
  task-local, so no header or body can claim it.
- **Audit.** Each mutating act records `OwningAgentActed` before it runs. A
  committed `db exec` also records `OwningAgentSqlExecuted`.
- **Scope.** The thread acts are archive, cancel, continue, follow-up, and
  answering or dismissing a card. The rest are every change verb, data,
  preferences, permissions, standing allow grants, snapshots and SQL.
- **SQL.** `db query` and `db exec` run as B's own agent role, with exactly the
  rights B's agents hold through `$LUCIDOS_DATABASE_URL`. A query is read-only,
  with a 15 second timeout and a 1000-row cap. An exec is one statement in a
  read-write transaction.

What stays the owner's, even here:

- Approving a permission card, which can release a raw credential.
- A standing deny rule, and every human-only preference key.
- Stored secret values, devices, pairing and device sessions.
- Every other workspace, the creator workspace included, and the gateway.

## Rationale

The gateway already holds the only authoritative record of who created a
workspace. Asking it at admission time needs no new trust root, and the
existing routed-operation chain already proves the caller. So no engine ever
checks another engine's token, which removes `origin_token_stale` at its cause.

A closed enum keeps the caller from choosing a method or a path. Each action
resolves to one existing handler, so the per-action gates stay the authority.
`OwningAgent` passes the owner checks those gates make, while
`owner_attestation` still reads it as an agent. So a gate that requires a human
on a device still refuses it.

SQL runs with B's agent-role rights because that is the boundary B's own agents
already have. In a machine-made workspace ADR 0686 lets that role write most
tables, `events` included, on purpose. A narrower role for the owning agent
alone would make the creator weaker than the workspace's own agents, for no
protection the owner asked for.

## Consequences

- An agent clears up its own rig with the ordinary verb plus `--workspace`,
  and the owner sees each act attributed to the creating thread.
- A user-made or unknown workspace, one with no `created_by`, and every remote
  pairing keep today's rules. `snapshot restore` falls back to the owner's card
  route there.
- A direct SQL write announces nothing else, so open pages show it after a
  reload. An engine that caches the rows needs a stop and start.
- An act reaches only a running engine. A stopped workspace is started first
  with `lucidos workspaces start`.
- One act carries at most 16 MiB of file content, base64-encoded in the digest.

## Alternatives considered

- **Forward the source origin token.** The target cannot verify a token another
  engine minted, and teaching it to would export one engine's key to another.
- **Hand the agent role URL across workspaces.** That exports a credential, and
  nothing would record what the caller did with it.
- **A free method and path inside the act.** It turns the act into a proxy for
  every route, including the owner-only ones this ADR keeps protected.
- **Ownership by the creating thread's subtree only.** The approval card
  offered it as a narrower fork, and the owner chose the whole creator
  workspace.
- **A stricter SQL role than the workspace's own agents.** It needed a second
  role per workspace and protected nothing the owner asked to protect.
