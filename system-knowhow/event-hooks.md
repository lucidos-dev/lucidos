---
name: Event Hooks
description: Load to write, arm or debug an event hook: "stop X until Y", "block Apply until tests pass", "why was my message refused". Covers asked events, hook files, answers and refusals.
---

<!-- domain-event: TicketLinked: Example domain event an event hook returns beside the message it allowed. -->

# Event Hooks

An *event hook* is a script Lucidos asks before it records an event. The hook
allows the event, or refuses it and so stops that progress. Like a trigger, a
hook is workspace content: you write it under `data/hooks/<slug>/`, and only
the owner arms it. The terms are in the glossary: *event hook*, *hook
definition* and *hook answer*.

A hook stops an act that has not happened yet. To react after an event, use a
trigger instead (`system-knowhow/triggers`).

## The events Lucidos asks about

Lucidos asks hooks about these four events only. A hook on any other type
cannot be armed.

| Event | When Lucidos asks | A refusal stops |
|---|---|---|
| `MessageReceived` | A thread's first message only. The hook reads `"first_message": true` in the payload. A follow-up message is recorded without an ask. | The thread's start. The message is not recorded, and no turn runs. |
| `TriggerStarted` | A trigger fire, before its thread starts. | The fire. It fails, and the scheduler sends its failure notice. |
| `ChangeProposed` | A coding-agent turn end that would propose a change. | The proposal. The work stays unproposed with reason `hook_refused`, and the next turn end asks again. |
| `ChangeApplyRequested` | An Apply of a pending change. | The Apply. It fails with the hook's reason, and nothing merges. |

Two `ChangeProposed` records are never asked, because stopping them would hide
the user's work: leftover work set aside after a thread ends, and a correction
to an existing change.

A turn end whose proposal matches the open change records nothing, so no hook
is asked. That holds for the same description, files and flags over new
commits. The open change carries those commits, so hook `ChangeApplyRequested`
to check what lands.

## The hook folder

```text
data/hooks/require-a-ticket/
  hook.toml
  check.py
```

`hook.toml` holds `name`, `event_type`, an optional `condition`, `script` and
an optional `timeout_secs` (10 by default, at most 60). Unknown keys make the
hook invalid. `lucidos hooks list` shows every problem at once.

```toml
name = "Require a ticket"
event_type = "MessageReceived"
condition = { first_message = true }
script = "check.py"
timeout_secs = 5
```

The `condition` uses the trigger condition syntax, over the payload the
script reads. Lucidos checks it before it starts the script, so a hook on a
busy event costs a script start only when the event matches.

**Arming binds every file in the folder.** A helper the script imports is
content too. After any edit in the folder, an armed hook is *changed*. A
changed enforcing hook refuses its events, and a changed observing hook stops
running without blocking, until the owner arms the new content or disarms it. A
link anywhere in the folder makes the hook invalid.

**A hook keeps no state in its folder.** Each ask copies the folder, checks
the copy against the arming, and runs the copy. The agent sandbox makes that
copy read-only, so a write beside the script fails, and Lucidos deletes the
copy after the ask. To remember something, return a domain event and read it
back later with `lucidos events query`.

## Hooks from plugins

A plugin ships its definitions in `hooks/<slug>/hook.toml`. The install
panel lists the hooks and their event types under **Can stop progress**.
Only the owner can confirm a plugin install that includes hooks.

An update asks again when it adds a hook or changes its event type.
A hook on the same event keeps the owner's arming choice. If the update
receipt asks you to review a hook, open **Settings → Event Hooks** and review
its installed content before arming it. The list shows which plugin owns
the hook. Uninstall the plugin to remove its hooks and end their armings.

## Declared arguments

A hook on `MessageReceived` can offer choices before the first message.
Each argument has a kebab-case name and a label. An optional choices script
lives inside the hook folder.

```toml
[arguments.ticket]
label = "Ticket"
choices_script = "choices.py"
```

The choices script reads one JSON object on stdin. It receives `hook`,
`argument`, `query` and `limit`. An empty `query` asks for the first page.
Return at most `limit` choices as a JSON array. Each row has a unique string
`value` and a display `label`.

```json
[{"value": "TK-42", "label": "Login timeout"}]
```

The script can read the workspace projection through the read-only
`LUCIDOS_DATABASE_URL`. It runs only for an armed hook that still matches
its content hash. It needs a sandbox that confines writes. Create or link
records in the hook's answer to the first message.

| Surface | How to supply an argument |
|---|---|
| Thread | Choose an option on the ordinary question card or reply in the composer. The original starter is visible above the card. |
| CLI | Read values with `lucidos hooks choices --slug <slug> --argument ticket --query login`. Pass `--hook-arg ticket=TK-42` on `lucidos spawn-thread`. Repeat the flag for each argument. |
| Agent tools | Pass `hook_args: {"ticket": "TK-42"}` to `run_thread` or `run_coding_agent`. Use the declarations from the target workspace. |
| Queue recovery | `ThreadQueued`, `OrdinarySubmissionAccepted` and `DraftSubmissionAccepted` keep supplied values under `request.hook_args`. |

The hook receives the supplied values it declares under `arguments` on
stdin. Treat each value as untrusted input and verify it against the
projection. The hook decides what to do if a value is
missing or stale.

## What the script reads

The script runs as a trigger script does, under the agent sandbox, with no
credential in its environment. It reads one JSON object on stdin:

```json
{
  "hook": "require-a-ticket",
  "event_type": "MessageReceived",
  "payload": {
    "text": "Fix the login timeout, ABC-123",
    "mode": "human",
    "origin": { "kind": "device", "device_id": "<id>" },
    "thread_id": "<uuid>",
    "first_message": true
  }
}
```

`payload` is what the event store would record, plus the `thread_id`. Every
stored secret is masked out of it. `origin`, or `actor` on the change events,
says who caused the event, so the hook decides itself whether engine-started
work counts.

For `ChangeProposed` and `ChangeApplyRequested`, the script also reads
`payload.change_context`. Lucidos adds it after it checks the hook's
condition. The event store keeps the original payload.

| Field | Value |
|---|---|
| `coding_agent_kind` | The thread's repository kind. |
| `landing_files` | The proposed files, or the current committed and uncommitted files at the Apply request. `null` means Git could not give a list. |
| `plan_marker.state` | `present`, `missing`, `changed`, or `unreadable`. |
| `plan_marker.kind` | The marker kind if present, such as `planned` or `plan_only`. |
| `plan_marker.file_bound` | The files named by a bounded security fix, or `null`. |

The Apply file list describes the branch when the hook runs. Treat an
unknown list as unknown, and check again if the candidate changes.

The script may run the `lucidos` CLI. Lucidos records anything it emits as the
hook's own, with actor `event_hook`, and never asks a hook about it.

## What the script answers

It prints one JSON object on stdout, and exits 0:

- `{"answer": "allow"}`, with an optional `events` list. Each entry is
  `{"event_type": "<DomainEvent>", "payload": {...}}`. Lucidos records them
  together with the hooked event, in one transaction, or records none of them.
  Name only your own domain events: an engine event name is a refusal.
  Include a `summary` in each payload, as `lucidos events emit` asks.
  A first-message or trigger-start hook can also return `"knowhow": "app-id/workflow"`.
  Supply a knowhow ID of up to 160 ASCII bytes, using letters, digits, hyphens or underscores in slash-separated segments.
  Each loaded section must fit the 24 KiB knowhow cap. Up to eight distinct IDs are recorded on the admitted starter and resolved using the normal knowhow reader for that thread's chat and coding-agent prompts. Use this to admit a thread and let its agent discuss workflow decisions there.
- `{"answer": "refuse", "reason": "<what to do>"}`. The person or agent that
  caused the event reads the reason, so say how to fix it.
- `{"answer": "needs-input", "argument": "<name>"}` asks for a declared argument.
  A first message or trigger fire waits on a question card in Blocked across engine restarts.
  If another trigger fire targets the same thread while the hook waits, the scheduler sends its failure notice.
  Cancel records a `missing-input` refusal. The starter stays visible in the transcript.
  Proposal and Apply hooks refuse missing input immediately.

An `allow` or `refuse` answer may add a `trace` for observations:
`{"evidence": [{"role": "proposal", "event_id": "<uuid>"}], "failure": "git"}`.
Both keys are optional. A `role` is `proposal`, `approval` or `certificate`,
with at most eight entries. An `event_id` is a lowercase hyphenated UUID.
A `failure` is `database`, `git` or `evidence`.
Any other key or value makes the answer invalid, so a trace never carries free
text.

The engine drops a trace that names a masked secret, and keeps the verdict.
An engine older than the `trace` field reads such an answer as invalid.

A hook can include a `choices` array in the answer.
Each choice has a `value`, a display `label`, and optional `description` and `create` fields.
If `choices` is omitted and a choices script is configured, Lucidos asks it with an empty query.
That initial query includes a secret-masked `context` with `text`, `event_type`, and `thread_id`.
The CLI can send a search query to the choices script.

A pick goes under `arguments` on the next ask.
A choice with `create: true` passes its value under `create_arguments`.
Use the starter to derive a title, or ask for another argument.

Text entered in the bottom composer goes under `reply_arguments`, keyed by the argument name.
Use it to clarify a choice or ask a follow-up question.

An API caller can supply a title with a `new:<hook>:<argument>` key in `hook_args` when the argument declares `create_label`.
Each answer accumulates with answers to other arguments.
Validate the inputs and return creation and link events in the final `allow` answer.
Lucidos records them with the held starter in one transaction.

While first-message hooks are armed, Lucidos refuses routed starts that still require remote-start permission.
Start the thread from the receiving workspace or use a route that already has permission.

A hook fails closed. A crash, a run past `timeout_secs` and output that is no
answer each refuse the event. With several hooks on one event, Lucidos asks
them in slug order, and the first refusal wins.

No hook script starts before the engine answers requests, so a script may call
the engine. An event asked while the engine starts waits for that, and
`timeout_secs` counts from the script's start.

## What a refusal looks like

Every refusal records `EventHookRefused`. It names the hook's `slug`, the
stopped `event_type`, the `thread_id` and the `actor` who caused the event. It
also carries a `cause`, the `reason`, and a `detail`: the tail of a failed
script's stderr, secrets masked. The causes are `refused`, `crashed`,
`timed-out`, `invalid-answer`, `changed`, `missing-input` and `unavailable`.
Read them with `lucidos events query --type EventHookRefused`.

What the actor sees:

- **A person's first message**: the send shows the refusal reason.
- **An agent's new thread**: the spawn returns the reason. If it is a child
  thread, the parent also receives a child failure report.
- **A trigger fire**: it fails, and the failure notice names the hook.
- **A proposal**: the thread's not-ready strip reads "Not ready: an event hook
  stopped it".
- **An Apply**: it fails, and the API answers `400` with the hook's reason.

## Observing mode (dry-run)

Arm a hook in **observing** mode to test it on live events without blocking
work. Pick **Observe** in Settings → Event Hooks, or run
`lucidos hooks arm --slug <slug> --observe`. Promoting an observing hook to
enforcing, or stepping an enforcing hook down to observing, takes one owner
action and no file edits.

Observing hooks run off the critical path. Once all enforcing hooks allow an
event, Lucidos runs matching observing hooks in the background under a 4-slot
concurrency limit. An observing hook never blocks the event, commits returned
domain events, or parks a `needs-input` card. It also adds no arguments to the
composer or agent tools.

Every non-skipped observing run records `EventHookObserved` with `slug`,
`event_type`, `duration_ms`, `returned_event_count`, `outcome`, optional
`argument`, and a bounded secret-masked `reason`. Condition-mismatched skips
emit nothing. The outcomes are `allowed`, `refused`, `needs-input`,
`timed-out`, `crashed`, `invalid-answer`, `changed` and `unavailable`.

Each observation also names what it observed, so join on IDs, never on time:

| Field | Value |
|---|---|
| `request_event_id` | The written event that was asked about, such as a `ChangeApplyRequested` row. Absent when no row was written: a deferred refusal, a held proposal, a lane landing, or a failed write. |
| `subject` | `change_id`, `attempt`, `snapshot_sha`, `commit_sha` and `batch_id` from the asked payload. Each key is present only when valid. |
| `built_in_refused` | Whether the built-in gate refused, on change and lane events. |
| `trace` | The hook's own `trace`, when its answer gave one. |

A row written before these fields existed has none of them.

Read observations with `lucidos events query --type EventHookObserved`.
Settings → Event Hooks also shows a 7-day summary on each observing row. If a
file in an observing hook's folder changes, Lucidos marks it *changed*, stops
running the unapproved script without blocking, and records `outcome: changed`.

## Arming

The owner arms a hook in Settings → Event Hooks, or with
`lucidos hooks arm --slug <slug>` (add `--observe` for dry-run). An agent can
ask: its arm needs a `--reason` and the owner's Allow once, bound to both the
content hash and the mode. No hook can stop arming, disarming or removing a
hook. The commands are in `system-knowhow/lucidos-cli/subcommands-9.md` §
`lucidos hooks list | choices | arm | disarm | remove`.

Test the script before you arm it. Pipe a sample object into it, and check
that it prints an answer:

```bash
echo '{"hook":"require-a-ticket","event_type":"MessageReceived","payload":{"text":"hi","first_message":true}}' \
  | python3 data/hooks/require-a-ticket/check.py
```

## Worked example: every new thread names a ticket

`check.py`, beside the `hook.toml` above:

```python
import json
import re
import sys

event = json.load(sys.stdin)
payload = event["payload"]
match = re.search(r"\b[A-Z]+-\d+\b", payload.get("text", ""))
if match:
    print(json.dumps({
        "answer": "allow",
        "events": [{
            "event_type": "TicketLinked",
            "payload": {
                "summary": f"Thread linked to {match.group(0)}",
                "ticket": match.group(0),
                "thread_id": payload["thread_id"],
            },
        }],
    }))
else:
    print(json.dumps({
        "answer": "refuse",
        "reason": "Name a ticket, such as ABC-123, in the first message.",
    }))
```

`TicketLinked` is recorded only when the thread starts, so a trigger or an app
can trust it.

## Questions to settle with the user before creating

- Which act should stop: a new thread, a trigger fire, a proposal or an Apply?
- Which ones does it cover? That becomes the `condition`: every new thread, or
  only coding-agent ones, or only one trigger's fires.
- What must be true to let it pass, and where does the script read that?
- What should the refusal tell the person or agent to do?
- Should an allowed event record a domain event beside it?
- The owner arms it. Tell them where, and that an edit needs a new arm.

## Common mistakes

- **A hook on any other event.** Lucidos asks only about the four events
  above. To act after any other event, write a trigger.
- **A refusal reason that names no fix.** The actor cannot see the hook. Say
  what to change.
- **State in the hook folder.** The script runs from a read-only copy that
  Lucidos deletes after the ask.
- **Editing an armed hook and expecting the edit to run.** It runs nothing:
  the hook refuses its events until the owner arms it again.
- **A slow script.** Every matching event waits for it. Keep it under a few
  seconds, and narrow the `condition`.

### Shadow checks for changes

Two observation paths run alongside the built-in gates:

- The legacy plan probes (ChangeProposalChecked and ChangeApplyChecked)
  compare plan decisions only. They include `thread_id` and `change_context`.
  The engine logs the verdicts and armed hash under `[ChangeHookShadow]`.
  An unavailable verdict does not count as a match.
- The `ChangeProposed` and `ChangeApplyRequested` observing hooks receive the
  exact `commit_sha` and `snapshot_sha`, respectively. The observing request
  carries `built_in_refused` when the built-in verdict is available. Compare it
  with the hook verdict even when the built-in gate holds the candidate.
  Read the observation outcomes with `lucidos events query --type EventHookObserved`.

Neither path can block a change, nudge an agent, or append events returned by
its hook. Paths that cannot pass through secret masking unchanged cause an
unavailable verdict. An observing result does not replace the built-in gate.

### Software Factory evidence during shadow verification

<!-- domain-event: SoftwareFactoryPlanProposed: repository plan or acknowledgment -->
<!-- domain-event: SoftwareFactoryPlanApproved: device-selected plan option -->
<!-- domain-event: HardeningPassed: repository suite runner certificate -->
<!-- domain-event: HardeningCarried: landing hook certificate -->

The Lucidos repository writes domain evidence alongside legacy markers.
Use canonical `repo_root` and exact `branch_name` in every evidence payload.
Do not supply `actor`; the engine stamps it.

`SoftwareFactoryPlanProposed` records `kind: "proposed"`, `plan_kind`,
`plan_path` and `plan_version`. The version is a SHA-256 of the committed plan
with its Proposed or Approved status normalized to Approved. List tappable
fork versions in `variants` before showing the card. This is an example of
one option, with the proposal ID returned by the event writer:

```json
{
  "label": "Commit plan for later",
  "emits": {
    "event_type": "SoftwareFactoryPlanApproved",
    "ref_event_id": "5181a730-5b86-4230-a907-8c6043e9ca93",
    "digest": "1111111111111111111111111111111111111111111111111111111111111111",
    "payload": {
      "summary": "Selected plan-only approval",
      "repo_root": "/example/repo",
      "branch_name": "agent/plan",
      "proposal_id": "5181a730-5b86-4230-a907-8c6043e9ca93",
      "plan_path": "docs/plans/example.md",
      "plan_version": "1111111111111111111111111111111111111111111111111111111111111111",
      "scope": "plan-only"
    }
  }
}
```

Use `implement` for approval here, an implementation fork, or a fresh-session
implementation pick. Use `plan-only` for design approval or saving for later.
Only a device answering the configured option records approval evidence.
Typed and inherited approvals can still satisfy legacy policy but are not
option-bound evidence. A typed approval can therefore disagree in shadow data.

For simple changes or bounded security fixes, the agent reports
`SoftwareFactoryPlanProposed` with `kind: "acknowledged_simple"` or
`"bounded_security_fix"`, exact `commit_sha` and a `reason`. A bounded fix
also supplies `file_bound` from the legacy marker. Neither is an approval.

The verified suite runner adds `HardeningPassed` at the reviewed commit:

```json
{
  "summary": "Passed fast hardening",
  "repo_root": "/example/repo",
  "branch_name": "agent/plan",
  "commit_sha": "2222222222222222222222222222222222222222",
  "tier": "fast",
  "reviewed_head": "2222222222222222222222222222222222222222",
  "suites": { "lint-static": "pass", "vitest": "pass" }
}
```

Fast hardening covers integrated children, not standalone Apply or landing.
The review lookup accepts a local lane member's full certificate only at
its queued snapshot. It never uses remote members' local lookalikes. It
reads the legacy marker only when no trusted domain certificate exists.
`HardeningCarried` is reserved for the landing hook. An observing hook can
report what it would decide but cannot record a carry.
