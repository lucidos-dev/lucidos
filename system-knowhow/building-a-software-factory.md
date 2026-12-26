---
name: Building a Software Factory
description: Load when the user wants a delivery process for their repository: "set up our dev workflow", "track stages", "show where each change is". Stage events, triggers, hooks, stage maps.
---

<!-- domain-event: FactoryMainCheckObserved: The Software Factory compared a hosted main check with the engine verdict during shadow operation. -->
<!-- domain-event: TestsStarted: Example domain event a repository's test script posts when a test run starts. -->
<!-- domain-event: TestsPassed: Example domain event a repository's test script posts when a test run passes. -->
<!-- domain-event: TestsFailed: Example domain event a repository's test script posts when a test run fails. -->

# Building a Software Factory

A *software factory* moves a repository's changes through named stages. Its
rules hold work back until they are met. Lucidos supplies the parts. The
factory itself is workspace content: events, triggers, hooks and an app, all
yours.

Build it in this order. Each step works on its own, so stop where the user's
need ends.

## 1. Name the stages, and post their facts

A stage starts and ends at an event. Lucidos already records the facts every
repository shares:

| Fact | Event |
|---|---|
| A plan or design starts | `PlanStarted` |
| A plan is approved | `PlanApproved` |
| A change is proposed | `ChangeProposed` |
| Work is held back from a proposal | `ProposalWithheld` |
| An Apply is asked for | `ChangeApplyRequested` |
| A change waits in the landing lane | `ChangeQueued` |
| An Apply fails | `ChangeApplyFailed` |
| A change lands on main | `ChangeApplied` |

A step only your repository takes posts its own *domain events*. Name a pair
for each stage, in the past tense: `TestsStarted`, then `TestsPassed` or
`TestsFailed`. The repository's script posts them:

```bash
lucidos events emit TestsStarted --summary "Tests started" \
  --payload '{"thread_id": "'"$LUCIDOS_THREAD_ID"'", "head_sha": "'"$(git rev-parse HEAD)"'"}'
```

Put `thread_id` in each payload, so every fact ties to the thread whose change
it measures. Never post a fact Lucidos records itself.

## 2. Mark checkpoints in the flows

A coding agent follows the flows the repository writes, such as "plan, build,
test, review". A *handoff checkpoint* names a point in a flow. The agent runs
`lucidos successor offer --at <name>`, and Lucidos records
`HandoffCheckpointReached` with that name. See
`system-knowhow/coding-agent-flows`.

## 3. React to stages with triggers

A trigger fires `on` any event, a stage fact or a checkpoint included. Use one
for work that follows a stage: run the tests when a change is proposed, or
open a pull request after `ChangeApplied`. A trigger cannot stop anything,
because the event is already recorded. See `system-knowhow/triggers`.

## 4. Stop progress with a hook

An *event hook* holds work back until a rule holds. It is asked before a
thread starts, before a trigger fire, before a proposal and before an Apply.
For example, a hook on `ChangeApplyRequested` can refuse an Apply until
`TestsPassed` names the change's last commit. Its script reads that with
`lucidos events query --type TestsPassed`. See `system-knowhow/event-hooks`.

Write the hook's refusal reason for the agent or person who meets it: say
what to run or fix.

For a rule on a thread's first message, declare an argument with a label
and a choices script that reads the factory projection. The composer offers
a searchable picker. Spawning agents pass the selected value in `hook_args`
or with `lucidos spawn-thread --hook-arg`. The hook can verify the value
against the projection and return a domain event that links the new thread.

## 5. Read the stages back through a stage map

A *stage map* turns a change's events into the stages it visited, how long
each took, and where it waits now. It has two parts:

- **The stages, in order.** Lucidos's own facts give a base: designing,
  planning, ready to build, implementing, ready to land, landing, landed and
  live.
- **The rules.** Each rule names an event, an optional test on its payload,
  and the stage the change enters. `PlanApproved` enters implementing,
  `ChangeProposed` ready to land, `ChangeApplyRequested` landing and
  `ChangeApplied` landed.

A factory adds a stage by placing it after an existing one and naming the
events that start and end it. `TestsStarted` could enter a testing stage after
implementing. `TestsFailed` returns the change to implementing, and
`TestsPassed` moves it on to ready to land.

Keep one versioned map for the trigger, app and replay.
Lucidos's own factory keeps its map in its repository, in
`scripts/scoreboard/lucidos-stage-map.mjs`, as an extension of the base map.

## 6. Maintain a shared projection

The immutable event log is the source of truth. Have a deterministic script
trigger maintain a rebuildable view of the stages even with every app closed.
Apply the same rules in sequence order for incremental updates and replay.
Keep side effects like dispatching tests in separate triggers.

Use cron to batch bursts and recover missed fires. Each fire queues a
thread and starts a process. Add event triggers for lower latency only
if they can keep up at peak load.
See [Aggregating events: cron, per event, or a projection](triggers/when-a-trigger-is-the-right-answer.md#aggregating-events-cron-per-event-or-a-projection).

1. Serialize writers from read through publication. Start at the saved cutoff
   `N`, or zero for replay. Run
   `lucidos events query --after-restore --after-sequence N --limit 500`
   with `--types` listing the map's event types. This covers history after
   the last restore. Keep the page size within the server limit of 1000.
2. Keep the first page's committed `through_sequence` as cutoff `H`.
   After each full page, pass its last sequence as `N` and add
   `--through-sequence H`. Keep filters fixed. Stop on a short page,
   including an empty one. Never advance past a failed or incomplete read.
3. Compare `generation`, `restore_id` and `restore_boundary_sequence` across
   the saved view and every page. On mismatch discard the work and replay.
   Only after success, atomically replace one JSON file with the stage state,
   rule version, history identifiers and consumed cutoff `H`.

Publish only data safe to retain, without raw payloads. A workspace trigger
can rename a sibling temporary file over `triggers/<slug>/state/stages.json`
under `data/`. Reserve `lucidos events projection-checkpoint` for private
trigger state. Only the originating local trigger can open it.

On a rule change, replay from zero under the new rules in a separate copy.
Catch up through a fresh cutoff before switching files atomically.
Recheck the target version under the writer lock so an older run cannot overwrite it.

## 7. Show the stages live

Register `lucidos.sse.on(type, refresh)` for each relevant event first.
Use `lucidos.sse.onOpen(refresh)` for first open and every reconnect.
Read the shared view promptly with `lucidos.data.read(path)`.

Validate its rule version and history against the active map and first page.
If they differ, wait for the rebuilt view. Show a valid snapshot as of
its cutoff while catching up in memory. On failure, show the last verified
cutoff or an unavailable status. Never label a stale or partial view current.

Use `lucidos.request('/events/query?after_restore=true&after_sequence=' + N)`
for the tail. Append the same comma-separated `event_types` and `limit`.
Add `through_sequence` on later pages and follow the trigger's checks.
`lucidos.events.query` orders by creation time and ID, newest first.
Its ID cursors cannot prove sequence coverage.

Treat notifications as hints. Run one refresh at a time from the latest
validated cutoff. Coalesce duplicate notifications and repeat if any arrived
during the read. Discard superseded results before rendering.
Recheck periodically for missed notifications and rule changes.
See `system-knowhow/building-an-app`.

**Check one change.** Close the app during testing. Record `TestsPassed`
and verify the trigger advances the shared view to ready to land.
Reopen, then change the rule so a pass enters review. After the switch,
compare the live view with a clean replay through the same cutoff.
Both must show review and agree on the full stage history without dispatching tests.

## Questions to settle with the user before creating

- Which repository, and which stages does a change pass through today?
- Which of those does a script already run, and where would it post its facts?
- What must be true before work moves on? Each answer is a hook candidate.
- What should happen by itself after a stage? Each answer is a trigger.
- Who reads the stages: the user in an app, or a report?
