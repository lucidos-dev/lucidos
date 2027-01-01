---
name: Workspace audit: MCP servers
description: The MCP servers audit section. Registered servers whose launch line the user never approved, or whose start command the command guard's static check does not call safe.
sources: ["system-knowhow/running-python.md", "system-knowhow/running-python/*.md", "crates/lucidos-tools/src/engine/tools/mcp.rs", "crates/lucidos-content/src/core/mcp_servers.rs", "crates/lucidos-guard/src/engine/command_permission.rs", "crates/lucidos-mcp/src/mcp/mod.rs"]
---

# Workspace audit section: mcp-servers

One *audit section* of `system-knowhow/workspace-audit`. The root says how to
run it alone or in a full pass, how to merge its receipts, and how to write
the report. This file carries its scan, its checks and its fixes.

An *MCP server* reruns its command line on every start. A server registered
before the command guard read that line was never checked. This section
finds those servers. `system-knowhow/running-python/pick-the-right-tool.md` § The command guard
owns the rule.

Command permission decisions carry a trace of their deciding layer and evidence.
The trace does not change this audit: inspect the registered launch line.
A judge failure on a launch permission card is not a verdict on that line.
Nor is a refusal reading `safety check failed (<step>)`: the guard's own check crashed, so retry the launch.
Use the static result and approval status from `mcp(action="list")` for this audit.
For a trigger, check the launch command against its effective program grants. Category records confer no authority. Folder grants cover sandboxed trigger writes. MCP tool access and launch approval have separate checks.
A launch permission card waits while its thread shows another card, so a missing card is not a missing check.
The guard does not infer Bash tool launch evidence from a rendered MCP launch line.
Do not treat a masked transcript as evidence that an MCP launch line contains no credentials.

## Scan

Not a grep, a tool call. Call `mcp(action="list")` once, every pass. Add an
`mcp-servers` row to the receipts, with the number of servers it listed.

Each server carries one `Launch` line:

```
  Launch (<approved|not approved>, static check: <verdict>): <masked command line>
```

The line masks every env value. An argument that looks like a secret reads
`[REDACTED]`, such as the value after `--api-key`. The static check still read
the whole command. Quote the line as printed, and never try to recover a value.

Masking goes by name and shape, so it misses some keys:

- a bare key with no telling flag or token shape,
- a key inside a longer shell string,
- a value shorter than 8 characters.

If a visible argument looks like a key, do not quote it. Suggest moving it to a
stored credential in the server's env.

A server whose line reads `Launch: unknown` could not be checked.

## Checks

- **Changed credential mappings.** Check mapped environment variables against `system-knowhow/running-python/pick-the-right-tool.md` § The command guard.
  A launch approval covers its credential mapping; flag claims that a script raw credential grant replaces it as **stale**.

- **Standing denies mistaken for MCP tool rules.** They apply to command
  tools. Flag recipes using them to revoke an MCP tool grant as **broken**.

Secret-read classification follows the executing sandbox policy; see
`system-knowhow/agent-sandbox.md`. For a legacy workspace, check the exact
reopened path, not its containing gateway directory. A launch approval cannot
grant access to hidden private storage.

Artifact attribution in `system-knowhow/running-python.md` describes writes after execution.
It grants no MCP launch permission and changes none of the launch checks below.

For each finding, capture: **location** (the server id), **what's wrong**,
**which reference owns the rule** (link, don't quote), **suggested fix**.

- **Static check `catastrophic, the guard refuses it`.** The command would
  destroy the machine or a protected workspace if it ran. Severity: **broken**. Fix: remove the server.
- **Static check `may perform …`.** The command looks like an irreversible
  side effect, such as a mutating request or a cloud change. Severity:
  **smell**. Fix: ask the user to read the line and confirm they meant it.
  If the command guard says it cannot rule out workspace deletion, cite
  `system-knowhow/running-python/pick-the-right-tool.md` § The command guard (dangerous commands are gated).
- **`not approved`.** Nobody approved this exact line. With the guard on, the
  default, the server does not start until someone approves it. With the guard
  off, the catastrophic floor still applies. The secret-read gate applies only
  where the sandbox cannot enforce. Severity:
  **smell** with the guard on, **nit** with it off. Fix: ask the user to read
  the line, then approve it by clicking Start under **Settings → MCP Servers**.
- **Static check `needs a judgment at start`** on an approved line is not a
  finding. The user already said yes to it.
- **`Launch: unknown`.** Report "could not check `<id>`'s launch line", never
  skip it. Severity: **smell** (the audit's coverage is incomplete).
  Check the tool outcome when MCP setup or lookup fails. A failed check is not evidence that a server is absent.

A server can raise two findings, for example `not approved` and `may
perform …`. Report both under the one server.

## Remediation

Fixes run only on request, as the root's § Remediation says. None needs a
coding agent, and none joins "Do all suggested fixes": each one is the user's
judgment about a command.

| Finding | Fix |
|---|---|
| a catastrophic launch line | `mcp(action="remove", id="<id>")`, behind its own card naming the server and its line |
| a line that may perform a side effect | show the line, and ask the user whether to keep it |
| an unapproved line | show the line. The user approves it by clicking Start under **Settings → MCP Servers** |

- **Never approve a line for the user.** The approval records the user's yes.
  Only their click on Start or Enable, or a yes on the permission card, may
  record it.
- **Never edit a server's command to clear a finding.** Set it up again with
  `mcp(action="setup", ...)` only when the user asks. The guard then judges
  the new line.

## Diagnostic evidence

When this audit needs runtime evidence, follow [Agent Sandbox](../agent-sandbox.md) for bounded diagnostic access.
A maintainer bundle omits legacy log text; its absence does not establish an audit finding.
