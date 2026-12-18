---
name: Coding Agent Lifecycle Events, Concrete payload shapes (continued)
description: Part of Coding Agent Lifecycle Events. Its index lists the sections it covers.
---

One part of `system-knowhow/coding-agent-events`, which lists every part.

## Concrete payload shapes (continued)

### `UserQuestionAnswered`

```json
{
  "type": "UserQuestionAnswered",
  "data": {
    "tool_use_id": "toolu_…",
    "answer": { "kind": "Selected", "option_id": "opt-0" }
  }
}
```

`answer` is a tagged union (`AnswerKind`):

- `{ "kind": "Selected", "option_id": "..." }`
- `{ "kind": "FreeText", "text": "...", "image_hashes": [...]? }`
- `{ "kind": "MultiSelected", "option_ids": [...], "text": "..."?, "image_hashes": [...]? }`
- `{ "kind": "Canceled" }`: the user dismissed the question or the engine retired it
- `{ "kind": "Superseded" }`: the engine closed the card because a follow-up replaced it or because the card became obsolete

**A device pick can record a domain event.** Each selected option with `emits` records its event in the same transaction as the answer.
The engine uses the options in `UserQuestionAsked` and stamps the verified device actor.
For a multi-select answer, it records each selected option's event once, in card order.
Free text, cancellation, and supersession record no domain event.

**A quiet pick ends the turn.** `quiet: true` on the event means the pick was only *quiet options*, with nothing typed. The engine derives it from the asked options, never from the client. A card whose every option is quiet is refused before it is written. So is a quiet option without a non-empty *quiet reply*.

A batch of several questions carries no quiet option, and a chat card with deliveries held behind it wakes the agent anyway. Otherwise a quiet pick emits no resume marker and no `ContinuationRequested`, and the projection settles the thread to `idle` instead of `running`. A live agent stops. The Claude Code hook returns `continue: false`, and the Lucidos Agent's loop ends without another model call. The tool result tells Codex or Pi to end its turn.

The turn ends on the picked options' *quiet replies*, in option order, one per paragraph. The engine emits them as the final reply, read from the stored `UserQuestionAsked`, never from the answer request. A coding agent whose process has died shows no reply, because that leg opens no turn to carry it.

**A typed answer can carry images.** `image_hashes` names the blobs the user attached, and `text` may then be empty. A coding agent reads one line per image in its answer, naming the blob's absolute path under `data/blobs/`, and opens it itself. The Lucidos Agent receives the images as image blocks after its question tool's result. An answer naming a blob the workspace never received is refused with a 409.

**When a follow-up supersedes a question.** The coding agent is parked *inside* the call that asked, and only an answer makes that call return. So a follow-up that cannot be routed as the answer must resolve the question anyway. That releases the agent, which reaches a turn boundary and reads the follow-up. Left open, the thread deadlocked: the follow-up's own `CodingAgentPromptSent` killed the card's buttons and the typed-answer route.

In the coding-agent lane, any message landing on a question the agent already overtook still supersedes it. So does an engine re-entry when no agent session is live.
A follow-up also supersedes questions that land after routing but before `CodingAgentPromptSent`. The engine records those answers and the prompt in one transaction.

Two agent-driven shapes no longer supersede a question the user can still answer. A child-completion wake or an event-wait delivery waits in the agent's input queue (ADR 0255). An agent-sent message, such as a parent's follow-up, becomes a *held message* (ADR 0256). The tool result tells the agent its question was replaced, and that the replacement arrives as its next input.

The card reads "No longer active". A superseded answer emits no resume marker or `ContinuationRequested`. If a follow-up superseded the card, it drives the next turn itself. The engine also uses `Superseded` to retire obsolete permission cards. See ADR 0082 and ADR 0803.

**Only the engine writes it.** `POST /api/v1/threads/{thread_id}/answer-question` refuses a `Superseded` body with a 400 and leaves the question pending. Use `Canceled` to dismiss a card, or just send the follow-up.

**An engine restart alone does NOT orphan a pending question.** A thread whose newest event is an unanswered `UserQuestionAsked` is a *preserved checkpoint*. Every teardown and recovery path consults one shared predicate (`agent_recovery::thread_has_unanswered_question`) and leaves it alone. That means no boundary `ResponseAborted`, no synthetic `CodingAgentIdled`, no Continue button, and no graceful interrupt to the subprocess. Claude Code's Esc would cancel the pending `AskUserQuestion` and make the agent race past it.

The card stays answerable across the restart, and answering resumes the thread through `ContinuationRequested` then `--resume`. If anything in `ThreadEvent::QUESTION_OVERTAKEN_EVENT_TYPES`, or the question's own `CodingAgentToolResult`, lands after the question, the card is dead. The thread then recovers as an ordinary interrupted turn (abort plus Continue).

**Watchdog recovery cancels the dead session's unanswered questions.** The engine writes `Canceled` for queued and posted agent cards before `ContinuationRequested`. The cancellation grants nothing and does not start another turn on its own. Engine-raised cards remain open.

**Answering a question the subprocess is no longer waiting for.** An answer normally travels *in band*: the engine wakes the blocked PreToolUse hook (Claude Code) or MCP call (Codex), and the answer returns as that tool's result. If the subprocess was torn down while the card was on screen, there is no blocked call to wake. The answer then emits `ContinuationRequested { reason: "answered_after_idle" }`, and the resume message carries the answer itself. `agent_recovery::continue_input_for_reason` builds it over `agent_question::answered_question_recap`: the question text, the answer, and whether the user picked an option or typed a reply.

The resumed agent's hook never re-fires. On teardown, Claude Code closes the pending `AskUserQuestion` in its OWN transcript with a rejecting `tool_result` (`toolDenialKind: "user-rejected"`, `interruptedByShutdown: true`). Its text begins *"The user doesn't want to proceed with this tool use"* and tells the agent to STOP.

That text lives in the CC binary and CC's private JSONL, outside the engine's reach. So the resume message tells the agent the closed call is a teardown artifact: **the user declined nothing, and approved nothing.** Without it, the resumed model read "card closed" plus a bare "continue" as consent, and approved a plan the user had not approved.

**Cancelling one is the mirror case, and it ends the turn.** The cancel stamps the card `Canceled`, and that `UserQuestionAnswered` moves the projection to `running`. With no agent left to interrupt, the Stop handler's settle fallback writes the terminal itself: `ResponseCanceled { user_stop }`. A live agent's interrupt emits the same, so a Cancel reads the same either way. `ResponseAborted { stale_settle }` stays for a `running` row nothing in the request explains. Apply / Discard / Archive keep it too, each carrying its own terminator.

**Pairing guarantee.** A `UserQuestionAnswered` is emitted exactly once per `UserQuestionAsked`, enforced by a unique DB index on `(thread_id, tool_use_id)`. The pair can still be unbalanced:

- The agent process dies before the user answers, the engine restarts, and the coding-agent side never revisits the question. The `Asked` row stays without a matching `Answered`. There is **no engine-side timeout that auto-emits `Answered`** for the AskUserQuestion path. The permission path has an orphan-recovery sweep, but it emits `CodingAgentPermissionResolved { allowed: false, reason: "Coding agent terminated before answering: request expired" }`, a different event family.
- The user closes the card with the cancel control. That fires `UserQuestionAnswered { answer: { kind: "Canceled" } }`, which still counts as a pair.
- A follow-up replaces the question, or the engine retires the card. The resulting `UserQuestionAnswered { answer: { kind: "Superseded" } }` also completes the pair.

So treat a long-pending `Asked` with no matching `Answered` as "the user is still being prompted", not as a guaranteed future event.


### Coding-agent sign-in

- `CodingAgentCommandReceived` carries `text`, `agent` and optional
  `user_image_hashes`, `app_folder` and `repo_id`. The event ID is the
  accepted input ID. It can establish the thread on a first send.
- `CodingAgentCommandAnswered` carries `agent`, `message` and optional
  `servers`. Its `meta.request_event_id` names the command. Neither row is
  included in the agent's prompt.
- `CodingAgentMcpStatusesReported` carries `agent` and a complete `servers`
  list of `{name, status, needs_sign_in}` entries. A valid empty list replaces
  the prior list. A missing or malformed report leaves it in place.
- A sign-in is a `TerminalCommandSuggested` (ADR 0820). Its `command` is
  the thread CLI's own login, by absolute path: `<cli> mcp login <server>
  --no-browser`, or `env BROWSER=false <cli> auth login` for a Claude
  account. A Claude gateway profile gets the bare `<cli>`, with a label to
  run `/login` there. If `/mcp` or `/login` posted it,
  `meta.request_event_id` names the command.
- For Claude Code, a status report alone never posts an MCP sign-in
  (ADR 0823). The engine posts one, once per session per server, when the
  agent calls a tool named `mcp__<server>__<tool>` on a server the latest
  report marks `needs_sign_in`. Its label reads "A tool call needs the
  <server> MCP server. Sign in to it".
- Codex hides a signed-out server's tools, so for Codex the report itself
  posts one, once per session per server. That one and a `/mcp` one read
  "Sign in to the <server> MCP server".
- `AgentSignInNeeded` and `AgentSignInRequested` are retired. Recorded
  ones still load: `AgentSignInNeeded` carries `agent`, `target` and
  optional `gateway`, and `AgentSignInRequested` carries `request_id` and a
  JSON string `payload`. The target is `{kind: "mcp-server", name}` or
  `{kind: "model-login"}`.
