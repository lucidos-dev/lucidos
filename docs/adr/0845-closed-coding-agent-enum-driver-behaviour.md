# 0845: Keep a closed CodingAgent enum for compile-time identity while agent behaviour lives in drivers

- **Status**: Accepted
- **Date**: 2026-12-01

## Context

Steps 1 through 8e of `docs/plans/2026-11-29-engine-coding-agent-interface.md` moved
coding-agent runtimes, menus, catalogs, prompts, and error mapping into three
tier-7 leaf crates behind `CodingAgentDriver` and `AgentRegistry`.

Step 9 originally proposed deleting the closed `CodingAgent` enum from `lucidos-core`
and replacing it everywhere with an opaque `AgentId(String)`. It also proposed a
blanket ban on agent names in engine-tier crates.

## Decision

Keep the closed `CodingAgent` enum in `lucidos-core` as the compile-time identifier
for coding agents. Keep all coding-agent behaviour behind `CodingAgentDriver` and
`AgentRegistry`, delete the `LegacyCodingAgentDriver` migration bridge, and migrate
engine test fixtures to `StubAgentDriver`.

Drop the blanket ban on agent names in engine-tier crates. Instead, enforce a
narrower guardrail in `scripts/check-crate-tiers.sh` that forbids branching on
`CodingAgent` variants for behaviour in engine-tier production code outside
`coding_agent.rs` and `agent_registry.rs`.

## Rationale

Adding a new coding agent is a rare, in-repo change that already requires writing a
leaf crate and wiring it into `lucidos-engine-bin`. Exhaustive matching and
compile-time identifier safety on `CodingAgent` are worth more than runtime open
extensibility for a closed set of built-in drivers.

Keeping `CodingAgent` preserves the generated TypeScript union
(`'claude-code' | 'codex' | 'pi'`) and `ThreadEvent` serde defaults. It also keeps
agent-id typos as compile errors rather than runtime lookup failures.

## Consequences

- `lucidos-core` retains `CodingAgent` as a closed enum with `Default`, serde wire
  representations, and `AgentId` conversion helpers for `AgentRegistry` lookup.
- Engine-tier crates still cannot depend on `lucidos-agent-*` leaf crates.
  `scripts/check-crate-tiers.sh` also rejects `CodingAgent` variant branches in
  engine-tier production code outside `coding_agent.rs` and `agent_registry.rs`.
- `LegacyCodingAgentDriver` and `AgentRegistry::from_backend` are deleted; all
  coding-agent behaviour lives in the tier-7 driver crates and is accessed through
  `CodingAgentDriver` and `AgentRegistry`.
- Adding a fourth coding agent in the future requires adding one variant to
  `CodingAgent` in `lucidos-core` alongside its tier-7 driver crate.

## Alternatives considered

- **Delete `CodingAgent` and use opaque `AgentId(String)` everywhere.** Rejected
  because it trades compile-time safety for unused dynamic extensibility. It also
  weakens the TypeScript wire union and needs manual serde defaults on legacy
  `ThreadEvent` variants.
- **Keep `LegacyCodingAgentDriver` alongside `CodingAgent`.** Rejected because the
  bridge duplicated driver metadata and behaviour inside `lucidos-engine`, defeating
  the crate-isolation boundary.
