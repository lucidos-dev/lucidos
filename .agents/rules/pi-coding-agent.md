---
paths:
  - "scripts/pi-contract/**"
  - "crates/lucidos-app/e2e/fake-pi/**"
  - "crates/lucidos-app/e2e/pi-*.ts"
  - "crates/lucidos-e2e/tests/api_support/pi_install_test.rs"
  - "crates/lucidos-agent-runtime/src/engine/managed_binary/**"
  - "crates/lucidos-agent-pi/**"
  - "crates/lucidos-core/src/core/pi_tools.rs"
  - "crates/lucidos-cli/src/pi_gate.rs"
---

# Pi coding agent

Decision records: [ADR 0831](../../docs/adr/0831-pi-as-third-coding-agent.md) and [ADR 0885](../../docs/adr/0885-unified-managed-coding-agent-updates.md).

## The pi contract suite

`scripts/pi-contract/` records what Lucidos assumes about the upstream pi release.
It drives a real pi over `--mode rpc` against a scripted model endpoint on loopback.
It makes no paid call and no network call.

```bash
./scripts/pi-contract/run.sh --pi /path/to/pi/pi
```

- **Add a case before you rely on a new fact about pi.** pi has no protocol version, so the suite is the only notice of an upstream change.
- **A pi archive is untrusted data.** Unpack it in its own folder and pass its path in. Never run the suite from inside it.
- **Each case isolates pi**: its own profile, session and home folders, and a proxy variable that records any outbound call.
- **It is not in `/harden`**, since it needs a real release binary. The verdict producer runs it against candidate releases.

## The gate

pi has no permission system. The gate is the only thing between a model and a tool call.

- **The extension is `crates/lucidos-agent-pi/src/pi_gate_extension.ts`.** The engine embeds it and writes it per spawn. The contract suite loads that same file.
- **It runs `lucidos pi-gate` for every tool call and every question** (`crates/lucidos-cli/src/pi_gate.rs`). Only an explicit allow lets a call run.
- **Every exit of `decide_tool_call` but an allow is a deny.** A new branch that returns early must deny.
- **A new pi tool needs a `PiTool` row** in `crates/lucidos-core/src/core/pi_tools.rs`. An unlisted name is refused. Give it a canonical name with the casing the permission core matches.
- **The CLI compiles `pi_tools.rs` through `#[path]`.** Keep it free of other `lucidos-core` imports, and of items the CLI leaves unused.
- **The gate returns the path it judged, and the extension writes it into the call.** Refuse a path form pi would rewrite. Never mirror pi's rewriting instead.
- **The extension takes no comment** and imports only `node:child_process` and `typebox`. pi provides nothing else.

## The runtime

One `pi --mode rpc` process runs per session.

- **`pi_parse.rs` decides, `pi.rs` does.** The tracker has no I/O and returns steps. Put a new protocol fact in the tracker, with a tracker test.
- **No prompt goes out before the proof.** The tracker fails the session when pi answers its first command without the gate's nonce.
- **pi's arguments start with `LOCKDOWN_ARGS`.** A test pins them to `scripts/pi-contract/pi-rpc.mjs`. Change both, and prove the new switch with a contract case.
- **The profile is written again on every spawn** (`pi_profile.rs`). It lives in the managed pi folder, which the agent sandbox keeps read-only.
- **A sandboxed agent reads no profile but its own.** Each profile holds a live session key, so `guard_managed_agents` hides the profiles folder. A Pi spawn opens its own through `Sandbox::opening_read_only`.
- **The engine never follows a link under `.lucidos/pi-sessions`.** The agent can write there, and the engine writes outside the sandbox.
- **No Google variable reaches pi.** A credential or endpoint of its own would let pi skip the model route.
- **Skills reach pi only through `--skill`**, which names the worktree's skills folder. Discovery stays off.
- **Pi supplies its tool and question guidance in `prompt.rs`.** The API renders the shared question rule with Pi's local tool name.

## Model routes

Pi calls four engine loopback routes. `pi_model_route/mod.rs` registers the Vertex, Anthropic, OpenAI Responses and OpenAI Chat Completions routes.

- **The session key is the caller's only credential.** It lives in memory and ends with its pi process.
- **The Vertex route path holds no `v<digits>` part of its own.** pi would read one as its API version and drop its own.
- **The route accepts current Pi models and the key's recorded model pin.** It refuses other withdrawn or unknown models, and any method outside its list.
- **The route reads each call's usage from the provider's answer** and sends turn usage to the key's holder. It never uses pi's own usage stream.
- **The tracker reads no usage figure.** It emits `Step::RecordCalls`, and the driver's `CallRecorder` turns the route's reports into `AgentEvent::Usage`.
- **The route records a turn call that outlives its session** under `ContextPurpose::Proxy` on the thread its key named.

## Side questions

A side question runs one pi process on a copy of the session (`pi_side_question.rs`).

- **pi forks the session file by path, into a session folder of the copy's own.** pi refuses `--fork` with `--no-session`.
- **The copy has no tool.** It runs with `--no-tools`, and its gate command names no program, so the gate refuses every call.
- **The copy's profile and session folders are deleted when the question ends**, through a drop guard.
- **The copy resolves its binary on disk.**
- **The route records each call as it finishes** under `ContextPurpose::SideQuestion`. The copy waits for admitted captures to persist before settling and records no aggregate.
