# 0831: Pi is a third coding agent: a pinned, Lucidos-managed pi that runs Gemini on Vertex behind a fail-closed Lucidos extension

- **Status**: Accepted
- **Date**: 2026-11-27
- **Builds on**: [0004](0004-codex-as-second-coding-agent.md),
  [0500](0500-coding-agents-pick-from-an-intelligence-ladder.md),
  [0571](0571-one-coding-agent-permission-list.md),
  [0641](0641-coding-agents-trust-by-provenance.md),
  [0645](0645-agent-subprocesses-run-in-an-os-sandbox.md),
  [0795](0795-agent-runtime-trait.md)
- **Amended by**: [0885](0885-unified-managed-coding-agent-updates.md) unifies managed updates for all four coding agents.

## Context

Lucidos drove two coding agents, Claude Code and Codex. Neither runs a Gemini
model, and Lucidos already registers Gemini 4 on Vertex for the Lucidos Agent.

pi is an open-source coding-agent harness (`earendil-works/pi`, MIT). It speaks
to many providers and has a headless mode, `pi --mode rpc`. It differs from the
other two agents in three ways that shape this decision:

- **It has no permission system.** No approval prompt and no sandbox.
- **It has no protocol version.** It ships six to nine releases a month, and
  about every other week one of them breaks something.
- **It loads code from many places**: extensions, packages, skills and project
  files.

Plans: `docs/plans/2026-11-27-pi-as-third-coding-agent-design.md` and
`docs/plans/2026-11-27-pi-as-third-coding-agent.md`.

## Decision

Pi is a third `CodingAgent`, behind the `AgentRuntime` trait, with the wire
value `pi`.

1. **Lucidos runs its own pi, the *managed pi*.** It downloads one pinned
   release archive and checks it against a SHA-256 compiled into Lucidos, the
   *pi pin*. A failed check has no fallback. `scripts/bump-pi.sh` is the only
   writer of the pin.
2. **The first download happens in Settings.** Pi joins the coding-agent picker
   only once it is installed and a Pi model is servable.
3. **Pi runs on a Lucidos-managed profile.** Nothing is read from or written to
   the user's `~/.pi` or `~/.agents`.
4. **Every guard lives in one Lucidos extension, the gate.** Its `tool_call`
   handler asks the engine before each tool call and blocks on any error. It
   runs the plan gate, the open-question guard, the Bash guards and the one
   permission core.
5. **A Pi session gets no prompt before the gate proved itself.** The proof is
   a per-spawn nonce the extension sends back before pi answers a command.
6. **Only Lucidos code runs inside pi.** Discovery of extensions, skills,
   prompt templates, themes and MCP config is off, and project trust is
   refused.
7. **Lucidos decides models and prices.** The first version offers the
   registered Gemini 4 models on Vertex. The route mapping is a table.
8. **Model traffic goes through the engine.** pi calls a loopback route in
   Vertex's API-key shape, with a per-session key. The engine adds the project,
   the region and the token that its own Vertex provider resolves.
9. **The profile is read-only to the agent.** One file is the exception, as
   the spike below explains.
10. **The model route records usage.** It reads the token counts from Vertex's
    answer and hands them to the session that holds the key. Nothing from pi's
    own stream is recorded.
11. **A sandboxed agent reads no profile but its own.** Each profile holds a
    live session key, so the agent sandbox hides the profiles folder. A Pi
    spawn opens its own profile, read-only.
12. **A side question runs on a copy of the session, with every tool off.** The
    copy has a profile and a session folder of its own. Lucidos deletes both
    when the question ends.

## What the spike settled

Phase 0 ran the pi contract suite (`scripts/pi-contract/`) against pi 1.7.0.
Each answer below is a case in that suite unless it says otherwise.

| Risk | Answer |
|---|---|
| Proving the extension is active | The extension sends `setStatus` with the nonce at `session_start`. pi writes it before it reads a command. `get_commands` then lists the extension's command with its file path. An extension that cannot load makes pi exit non-zero. |
| Vertex credentials and region | Not handed to pi. See decision 8. |
| Gemini 4 ids offline | `gemini-4-argon`, `carbon` and `neon` resolve from pi's built-in catalog with `--offline`. pi attempts no network call. |
| Resumed or created | `--session-id` on an unknown id prints a warning on stderr and starts at `messageCount` 0. A resumed session reports its messages and the same session file. |
| Abort during a waiting gate | `abort` returns, `agent_settled` reports `aborted: true`, and the tool never runs. The handler must honour `ctx.signal` itself. |
| Proof a steered message was read | `queue_update` drops the text, then a `message_start` with role `user` carries it, then the model request holds it. |
| Withdrawing one queued message | `clear_queue` returns every queued text. The driver queues the others again. |
| Running under the sandbox | Not run in Phase 0, which had no sandboxed host. Phase 4 adds a confinement test, and macOS is a manual check. |
| Thinking levels | pi offers `low`, `medium` and `high` for Argon and Carbon, and adds `xhigh` for Neon. That equals `supported_efforts`. pi clamps an unsupported level silently, so the driver never sends one. |
| Read-only profile | pi locks its credential file with a folder beside it, so a fully read-only profile cannot run a turn. A link from `auth.json` to a scratch folder moves the lock. |

Four more facts came out of it:

- **`settings.json` takes the same lock.** The profile therefore holds none.
  Flags, RPC commands and the gate extension pin what it would have set.
- **pi warms prompt caches while idle**, which is a paid call nobody asked
  for. The gate extension answers `cache_warming_decision` with `stop`.
- **Context files load from every ancestor folder**, with no stop at the
  repository root. That matches how Claude Code reads `CLAUDE.md`.
- **pi refuses `--fork` with `--no-session`.** A side-question copy therefore
  forks the session file by path, into a session folder of its own. With
  `--no-tools` the model is offered no tool.

## What the gate enforces

The extension asks `lucidos pi-gate` on stdin for each tool call and each
question. Four rules go beyond decision 4, and each is a contract case.

- **The gate judges one path, and pi uses that same path.** pi rewrites some
  path forms after the handler ran: a leading `~`, `@` or `file:`, and
  whitespace other than a plain space. The gate refuses those forms. For every
  other path it returns the absolute path it judged, and the extension writes
  that into the call. pi does not validate the input again.
- **A question blocks its sibling calls.** pi runs every `tool_call` handler of
  one message before any tool executes. So the extension marks the siblings of
  a question at `message_end` and blocks them itself.
- **`user_bash` is refused.** The RPC `bash` command runs a shell with no
  `tool_call` event. The extension answers it with a refusal, so no path
  reaches a shell around the gate.
- **The plan gate fails closed.** A plan check that cannot reach the engine
  blocks the edit, as decision 4 requires of every error. The Claude Code hook
  allows the edit in that case, and this change leaves it so.

Only `bash`, `edit`, `write`, `read` and the question tool are allowed. Any
other tool name is refused until it has a row in `core/pi_tools.rs`.

## Rationale

- **A pin, because nothing upstream promises stability.** A release that
  renames an event would otherwise reach every user the day it ships. With the
  pin, it reaches nobody until the contract suite passed on it.
- **The suite is the protocol version pi lacks.** It names each fact the
  driver relies on, so a bump that breaks one says which.
- **One extension, because an extension is code in pi's own process.** The
  gate cannot see what another extension does. So the only safe count of
  foreign extensions is zero.
- **A nonce, because a missing gate looks like a working one.** Without the
  extension pi runs every tool call unasked. The driver therefore needs proof
  from inside pi, tied to this spawn.
- **The engine route, for three reasons.** It makes "the same Vertex
  resolution as the Lucidos Agent" true by construction. It covers the hosts
  and credential types Lucidos resolves and pi's Google SDK may not. It also
  lets the suite check the real provider path offline.
- **A read-only profile, because `models.json` names where prompts go.** An
  agent that could rewrite it could redirect its own model traffic.
- **Usage at the route, because an agent can read its own session key.** The
  key sits in the profile pi reads, so an agent can call the route without pi.
  The route sees every such call, and pi's stream sees none of them.
- **Hidden profiles, because a key names its thread.** An agent that read
  another thread's key could spend under that thread's name.

## Consequences

- A pi release reaches users only through a Lucidos release that moved the
  pin.
- Pi works wherever the Lucidos Agent's Vertex provider works, and nowhere
  else yet. Another provider is a row in the route table plus a route in the
  engine.
- pi's own cost and token figures are ignored. Lucidos prices the counts its
  route read from Vertex.
- A model call that outlives its pi process is still recorded, by the route,
  under the thread its key named.
- With the sandbox off, an agent can read every profile, as it can every other
  file of the user's.
- A repo's Claude Code hooks do not run under Pi. The gate reaches the same
  guards through the engine.
- The credential file is the one profile file an agent can write. It holds no
  credential, and the engine resets it before each spawn.
- An override binary (`coding_agent_pi_path`) is unverified by the pin. The
  proof handshake still applies to it.
- Every workspace of one user shares the managed pi, and an install started in
  one sends the others no event. So Settings and the composer read the status
  again every three seconds while it says an install runs
  (`usePiInstallStatus`). That is the one poll Pi adds.
- A Pi error before the process starts is a start failure, never a failed
  resume. The next try still resumes the session.

## Alternatives considered

- **Use the user's own pi and `~/.pi`.** It would load the user's extensions
  into a process the gate cannot see into, and tie behaviour to whatever
  version they have.
- **Embed pi's SDK in the engine.** It needs a Node runtime inside the engine
  and gives up process isolation.
- **One pi process per turn (`--print`).** It cannot steer and loses the
  session between turns.
- **Trust pi's `--tools` allowlist as the guard.** It limits which tools
  exist. It cannot ask a question per call.
- **Hand pi the ADC file, project and region.** It depends on pi's Google SDK
  resolving hosts and credential types as Lucidos does. Nothing checks that
  offline.
- **A writable profile that the engine rewrites before each spawn.** Simpler,
  but an agent could change `models.json` in the middle of a session.
- **A `settings.json` in the profile.** pi locks it in place, which a
  read-only profile refuses.
- **Follow pi's latest release.** A breaking release would land on every user
  unannounced.
- **Record usage from pi's own stream.** A call made with the key, but without
  pi, would leave no record.
- **Run the side-question copy with `--no-session`.** pi refuses to fork under
  it.
