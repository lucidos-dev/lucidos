# 0888: A routed intelligence-ladder edit is an owning-agent act paid by an edit-intelligence-ladder grant naming the target workspace

- **Status**: Accepted
- **Date**: 2026-12-11
- **Amends**: [0867](0867-owning-agent-acts-in-its-machine-made-workspace.md) (adds the ladder edit to an owning agent's act scope)

## Context

`lucidos intelligence-ladder set-rungs`, `remove-model`, `sort` and
`set-default` accepted `--to <workspace>` but ignored it. The edit landed on
the caller's own workspace, so an agent that set up a machine-made workspace
changed the wrong ladder and reported success.

ADR 0867 already puts preferences in an owning agent's scope, and a ladder is
a set of preferences. ADR 0750 says an agent edits a ladder only by spending
the owner's `edit-intelligence-ladder` permission.

## Decision

A ladder edit with `--to <workspace>` travels as a closed
`ActRequest::IntelligenceLadderEdit` act, under ADR 0867's admission rules.

- **Source.** The source engine spends an `edit-intelligence-ladder` grant at
  breadth `intelligence-ladder:<slug>` before it forwards the act. The card
  names the target workspace. A local grant never pays for a routed edit, and
  one workspace's grant never pays for another's.
- **Refusal.** A 4xx, or a 2xx with `success: false`, gives an Allow once grant
  back. A 5xx keeps it spent, since the edit may have landed.
  An edit that never left the source engine also gives it back: no signing key,
  no gateway, an invalid operation, or a gateway that could not be reached.
  A reply without the protocol marker keeps it spent.
- **Target.** The ladder gate admits the owning agent as it admits the owner.
  The ladder's own validation still runs.
- **Reach.** An edit refuses `--via` and `workspace@remote`. A routed read
  still takes both.

## Rationale

Refusing `--to` would leave the agent only `db exec`, which writes the same
rows and skips the ladder's validation. Routing keeps one validated path.

Spending the grant at the source keeps ADR 0750 whole: the owner approves the
edit where the asking thread lives. Naming the workspace in the breadth stops a
grant from paying for a ladder the owner never saw named.

## Consequences

- An owning agent edits a machine-made workspace's ladder with one card.
- The target trusts the gateway stamp, not a second grant, so the owner is
  asked once.
- Edits across a remote pairing stay unsupported, like every ADR 0867 act.

## Alternatives considered

- **Refuse `--to` for an edit.** Honest, but pushes agents to raw SQL.
- **Spend a grant on the target.** The target has no card for a thread it
  cannot see, and the owner would approve a request from a stranger thread.
- **Reuse the local grant breadth.** One Allow for this thread would then pay
  for every workspace the agent owns.
