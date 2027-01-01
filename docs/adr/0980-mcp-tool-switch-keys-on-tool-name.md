# 0980: An MCP tool's off switch keys on its own name; legacy wire-name entries match fail closed

- **Status**: Accepted
- **Date**: 2026-12-31

## Context

An owner can switch one MCP tool off. The switch was stored as the tool's wire
name, `mcp__<server>__<name>`. A wire name is not a function of the tool alone:
`wire_tool_names` tags every tool whose name rewrites to a shared base. When a
server later listed `a.b` beside a disabled `a_b`, the disabled tool's wire name
gained a tag. The stored entry matched nothing, and the tool came back on, even
on an auto-approve server. Plan: `docs/plans/2026-12-31-mcp-disabled-tool-keys-on-tool-name.md`.

## Decision

The switch keys on the tool's own MCP name. Entries stored as wire names move to
a read-only legacy column. Each one keeps off every tool it could ever have
named, and the owner's re-enables over it are recorded by name.

## Rationale

- The MCP name is the one identity a sibling cannot change. Dispatch, the
  allowlist and the request keep keying on wire names, and resolve a wire name to
  its tool before they ask the switch.
- No SQL, and no tool list, can tell which tool a wire name meant. A list can
  hold a substitute: if a server listed only `a.b` for a while, `a.b` would take
  `a_b`'s untagged wire name. So a legacy entry is never converted or deleted. It
  matches both forms a tool can carry, tagged and untagged, which depend on the
  tool's name alone. A sibling that comes or goes therefore never reopens it.
- Re-enabling a tool over a legacy entry records only that name in
  `legacy_reenabled_tools`. The entry stays, so a sibling, an absent tool or a
  returning one stays off.
- A toggle to the state a tool already has writes nothing. Every real toggle
  moves one name in one list, so the event states the toggle and Undo reverses
  it exactly. Undo of a row keyed on wire names offers nothing.

## Consequences

- After the upgrade, a legacy entry also switches off a colliding sibling the
  owner never switched off. The owner sees it off in Settings and switches it on
  once. This is the price of failing closed.
- A tool the server renames is a different tool, and its switch does not follow.
- The legacy match is permanent back-compat, not a temporary measure: no
  fleet-wide check can show that every workspace is free of legacy entries.
- The API body takes `tool_name`. A paired gateway can serve a client from
  before this change (ADR 0723), which sends only `wire_name`. The engine
  resolves that to the tool listed under the wire name now, and answers 422
  when none is.
- A wire-name request may only switch a tool off. Any wire name can pass to a
  tool the owner never saw. Switching that tool on would widen what the agent
  may call. An old page shows 422 for a switch-on. The new client sends both, so an older engine still reads
  `wire_name`. A stored entry is therefore always a tool name.

## Alternatives considered

- **Keep wire names and store the untagged form.** Lost: a wire name can be
  truncated, and two tools can share its untagged form, so it still names no
  single tool.
- **Convert legacy entries at boot and on connect, against the tool list.**
  Lost in plan review: a substitute in the list pins the entry to the wrong tool
  and reopens the right one when it returns.
- **Clear a legacy entry when the owner re-enables any tool it matches.** Lost:
  it reopens every other tool the entry held, including absent ones.
- **Rewrite old `McpServerDisabledToolsChanged` rows.** Lost: events are
  immutable history, and `keyed_by` tells the two shapes apart.
