# 0949: An environment variable loads by who saved it: an agent's stays in agent commands, and one under the user's name is held

- **Status**: Accepted
- **Date**: 2026-12-27

## Context

An agent can save environment variables. Its own commands run in the sandbox.
The engine process and the user's terminal do not, and both loaded every saved
variable. So a saved `PYTHONHOME`, `RUSTC`, `PROMPT_COMMAND` or proxy pair moved
an agent's reach outside the sandbox.

## Decision

Where a value loads depends on who saved it.

| Saved by | A name an agent may set | A name that is the user's |
|---|---|---|
| The user | everywhere | everywhere |
| An agent | agent commands only | nowhere: it is *held* |
| Unknown | agent commands only | everywhere |

A short list of names reaches the engine whoever saves them:
`AGENT_LUCIDOS_NAMES` and `AGENT_ENGINE_NAMES`. The author is the actor of the
newest `EnvironmentVariableSet` event. Only a proven owner may set or delete a
name that is the user's.

An MCP server runs in the sandbox, so it counts as an agent command. One that
holds a credential is the exception: it gets only what the engine gets. A key in
a plain value or an argument counts too, when its name is a secret's or the log
mask would hide it. A key neither recognises, such as one inside JSON, does not
count. The tool asks for keys as credentials.

## Rationale

- **The boundary is the process, not the name.** Any name can steer some program.
  A list of dangerous names is stale on the day a tool adds one.
- **Agents keep honest uses.** `NPM_CONFIG_REGISTRY` still works in every agent
  command.
- **The event already names the author**, so no column can disagree with it. A
  row and its event commit together, or neither does.
- **The sandbox does not guard a server's credential.** A saved proxy could send
  the server's traffic, and the credential in it, to another host.

## Consequences

- A proxy or a sign-in folder an agent saved stops reaching the engine. A
  notification says so. Saving the value in Settings restores it.
- An MCP server with a credential starts without the agent-saved values. A
  notification names them, once per server and set of names.
- Saving in Settings makes the user the author. No separate approval step exists.
- An app page's request carries the owner's device stamp, so its save records an
  unattested caller instead of the owner.
- Before this change the `env_vars` tool recorded no author. A matching tool call
  in the minute before such an event proves an agent. Deleting the thread removes
  that proof, and the author is then unknown.
- An unknown author keeps a name that is the user's. Holding it could break a
  working `git push`, and the value may well be theirs.

## Alternatives considered

- **A longer list of refused names.** It misses the next tool's variable, and it
  blocks uses that are safe inside the sandbox.
- **An author column.** It repeats what the event records, and old rows would
  still need the same lookup.
- **Refusing every agent save.** Agents set build flags and model names daily.
- **Giving every MCP server the agent-saved values.** An agent could then steer a
  server that holds a key the agent itself cannot read.
- **Deleting held rows.** The user may want the value, and only they can tell.
