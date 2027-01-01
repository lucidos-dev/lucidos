---
name: Thread Queue
description: System-wide admission control for ALL thread work: one shared capacity pool gating event triggers, cron fires, run_thread, run_coding_agent and user chat, queueing the rest. Load when a trigger, spawn or chat is waiting, when changing concurrency limits, or when debugging back-pressure.
---

# Thread Queue

System-wide admission control for the shared thread pool. One capacity pool
gates every path that creates running work. Over capacity, work waits in a queue
instead of running unbounded.

User-initiated work (chat responses, user-typed coding-agent threads) is
**prioritized, not exempt** (ADR 0008, superseding ADR 0007). It counts against
`max_concurrent_total`, drains ahead of background, and ignores the per-kind and
per-trigger caps. It queues only when the pool is full, so a person sees
"requesting" only at true pool-max. `reserved_background` is a floor that
background can reclaim ahead of user work, so priority can't starve triggers or
cron.

Ordinary HTTP sends persist acceptance before acknowledging the request.
They retain their original wire intent and resolved execution settings for replay and recovery.
Recovered ordinary inputs use the same user-priority gate, after earlier accepted inputs record.
User-only messages record before agent-capacity admission; only messages routed to the agent take a slot.

In an accepted human coding-agent send routed to the agent, exact `/mcp` and
`/login` dispatch after input ordering and permission checks. They use the
accepted input's identity for take-back and recovery. The engine records
`CodingAgentCommandReceived` and handles the command without a model turn.
An anchored `CodingAgentCommandAnswered` settles the accepted input, as a
recorded `AgentSignInRequested` from before ADR 0820 does. Startup can finish an origin that lacks either outcome.
The command and its answer stay outside agent prompt history.

Provider spend-cap holds gate model sends, separately from Thread Queue admission.
A refused turn still ends with `ResponseFailed` and releases its running occupancy.
Optional spend-cap details on that event do not keep a queue slot occupied.
A `SupersededRunFailed` releases nothing, because the newer run still holds the thread's slot.

The owner-authorized Software Factory trigger starts a main repair (ADR 0464).
The repair does not read this queue's occupancy or change its capacity or priority policy.
Its builds use the background build class, which yields to chosen work (ADR 0683).

## What shares the pool

| Path | Kind | How it's gated |
|---|---|---|
| An event trigger matching a domain/thread event | `event-trigger` | background, via `submit` |
| A trigger's cron schedule firing (incl. missed-grace catch-up) | `cron` | background, via `submit` |
| `run_thread` LLM tool (agent-driven sub-thread) | `sub-thread` | background, via `submit` |
| `run_coding_agent` LLM tool (agent-driven coding-agent thread; `coding_agent` preserves the backend) | `coding-agent` | background, via `submit` |
| Agent/Engine-mode `POST /api/v1/chat/stream` that starts a NEW thread (cross-workspace task POSTs, `lucidos spawn-thread`) | `sub-thread` or `coding-agent`, by `use_coding_agent`; `coding_agent` preserves the backend for coding-agent rows | background, via `submit` |
| User-initiated chat / user-typed coding-agent threads (a person typing, any workspace; follow-ups on existing threads; child→parent callbacks) | `user-chat` | user, via `acquire_user_slot` |
| Waking a thread parked on an *event wait* (a matching event arrived, or the wait timed out) | none | not gated; a user thread counts while it runs |

Queued chat requests retain the submitting turn's app, resolved file or repository-file, URL and conflict-change context. Admission waits and restart recovery pass that context to the same executor as direct submission. Older queue rows without these fields carry no such context. Saved drafts carry only their saved snapshot; submission cannot add per-turn context.

Queued chat dispatch errors release membership only when the exact input and its anchored terminal outcome are durable. Unrecorded or unsettled failures retain membership for recovery. A coding-agent start that the spawn gate parks on the owner's Allow once card completes its entry and sends no recovery notice: the card holds the turn, and Allow resumes the thread outside the queue. For requests with a message identity, startup hands off to thread recovery only after recording that exact input. An existing thread does not prove its follow-up ran. Legacy chat requests without an identity keep the thread-existence fallback.

An admitted sub-thread records its first message at once, so its parent sees it start. The exception is an *event hook* armed on `MessageReceived`. The message then waits for the sub-thread's own turn, which asks the hook first (`system-knowhow/event-hooks`). So the parent's `run_thread` call never waits on a slow hook.

If the hook needs input, the queue releases its entry after the visible starter and question card are durable. The parked start occupies no capacity while it waits. The owner's answer resumes it through normal turn admission, including after a restart.

An agent's message to a thread with any open card waits in the executor until the card closes, including the agent's own question (ADR 0803). Only the owner's typed message supersedes that question. A permission card still holds the owner's typed message. The queue reads that card as open by the card slot's own rule, and admits the message when the card closes.

Not gated at all: engine recovery resumes, and mid-flight injections into an
already-running thread (they feed an existing response, not a new one).

**A parked thread occupies ZERO slots.** A thread that called `await_event` has
ended its turn: no tokio task, no response in flight. Its status is
`waiting_for_event`, not `running`, so admission does not count it. This is what makes
the primitive safe. If parked threads held slots, they could fill the pool while
the work that would emit their events queued behind them: a deadlock.

The wake is not gated. It resumes work already admitted once, so it never
waits for a slot, and a parked *trigger* thread's wake bypasses that trigger's
cap: the fire was admitted when it started. A woken user-initiated thread is
`running` again, so admission counts it until it parks or ends (ADR 0443).

**Two mechanics, one pool:**

- **Background spawns** go through `ThreadQueue::submit`. The queue owns their
  execution (via the executor) and persists them in the `thread_queue`
  projection, so a restart re-queues work that never ran.
- **User-initiated work** goes through `ThreadQueue::acquire_user_slot`. The chat
  handler runs it itself. The queue only **gates the start** (back-pressure at
  true pool-max). Nothing is persisted as a row (see § Persistence & restart).
  The panel API merges user occupants in, and a transient `ThreadQueueChanged`
  refreshes the panel when only user state moves.

  **User occupancy is read at each admission** from `thread_summaries.status`,
  the authoritative "is this thread running?" that the thread list reads
  (ADR 0443). It counts:
  - every user-initiated thread that is `running`, once,
  - a `running` thread an agent started, while a user message to it holds a
    gate reservation, and
  - each gate reservation whose thread has not started a turn yet. A
    reservation covers the moment between the gate admitting a message and the
    thread turning `running`.

  So a thread that parks on the user (`waiting_for_user_answer`), idles,
  completes, errors, or is canceled or aborted counts nothing. A thread that
  resumes, is continued, or auto-resumes after a restart counts again. A
  follow-up to a thread that is already `running` never waits for its own slot.

  A trigger run that pauses on the owner's permission request completes its
  queue entry, so it holds no slot while it waits. The owner's Allow resumes
  it in place, outside the queue.

  One bus subscriber drains the queue when a user thread starts or stops, so a
  freed slot is taken at once. It is a hint only: if it falls behind, it drains
  anyway, and admission never depends on it. Releasing an input with a waiting
  successor also wakes the queue once that input is recorded and routed. The
  successor still passes the input-order and capacity checks; it need not wait
  for the preceding turn to finish or for the 60-second safety-net drain.
  A lone input's own recording barrier sends no wake, including after startup
  restores the accepted inputs. It still preserves order.

## Capacity policy

Configurable caps, persisted event-sourced: the latest `CapacityPolicyChanged`
event IS the policy. Defaults in parentheses:

- `max_concurrent_total` (32): the hard ceiling on threads running at once across
  ALL kinds, background **and** user-initiated.
- `reserved_background` (8): slots background can always *reclaim* ahead of
  user-initiated work. When a slot frees and background is below this floor with
  work waiting, background takes it first. Above the floor, user waiters win.
  `0` means pure user priority (background can starve). Clamped to
  `max_concurrent_total`.
- `max_concurrent_event_trigger` (8) / `max_concurrent_cron` (8) /
  `max_concurrent_sub_thread` (16) / `max_concurrent_coding_agent` (24):
  per-kind caps. They cover background kinds only; user-initiated work has no
  kind bucket.
- `max_concurrent_per_trigger` (1): concurrent runs of one trigger. 1 keeps a
  trigger's fires strictly in arrival order (FIFO per trigger). Governs event
  triggers; cron coalesces (see below).
- `max_queued_per_trigger` (25): hard ceiling on one event trigger's backlog.
  Cron never reaches it, since it coalesces to one.
- `overflow` (`drop-oldest`): what happens at that ceiling.
  `drop-oldest` drops the trigger's oldest waiting fire and notifies.
  `pause-trigger` pauses the trigger and notifies; its queued fires wait for a
  manual resume.
- `max_event_trigger_depth` (5): how many trigger fires one event *chain* may
  make (A fires B, B's event fires C, …). Past it the event is still stored and
  reaches SSE, but fires no further triggers. The user gets a notification
  naming the trigger that did not fire. This is the recursion backstop under the
  authoring rule in `system-knowhow/triggers.md`. Raise it when a chain is
  legitimately longer. Must be ≥ 1 (0 would stop every event trigger firing).

  A spawn does NOT consume a hop. A fire's sub-thread, coding agent or script
  runs at the fire's own depth, and carries it into everything they emit.
- `max_concurrent_children_per_thread` (10): how many *live children* one
  thread may have at the same time. A live child is running, waiting for an
  answer, paused for a resume, holding an event wait, or queued here. A
  `run_thread` past it is refused, and a finished child frees its slot. A child
  follow-up is never refused. Must be ≥ 1.

  The panel labels it *Max concurrent workers per parent thread*. It is not a
  pool cap: admission never reads it, only the `run_thread` recursion guard
  does. Raising it leaves `max_concurrent_total` and the per-kind caps in force,
  so extra children may queue. See `system-knowhow/orchestrating-sub-threads.md` § Limits you will
  actually hit.

**Cron coalescing (cron kind only).** A cron fire carries no distinct payload
(`Cron { trigger_id }` and nothing else). So a cron trigger holds **at most one
entry** (active + queued ≤ 1). A cron submission while one of its fires is
active *or* queued is **coalesced**: dropped as redundant, with no persisted
queue event. Its scheduler `await` resolves at once, so the cron loop or
missed-grace catch-up moves on to the next occurrence rather than hanging.

Coalescing is intrinsic to the cron kind, not a knob, so
`max_queued_per_trigger` and `overflow` never apply to cron. Event triggers
carry a per-fire `event_payload`, keep strict FIFO under the caps above, and
never coalesce. Coalescing stops a restart storm (each boot re-queuing the
in-flight fire and re-firing the missed occurrence) from stacking identical cron
fires.

An **off-schedule run** (`triggers(action="run")`, the trigger row's *Run once*
button) is a third submitter of the cron kind, so it coalesces by the same rule.
The scheduler wants the redundant fire dropped, but a person who asked for a run
needs the truth. So `SubmitOutcome` carries a `coalesced` flag, and the run
action answers that the trigger is already running or queued and nothing new
started. The two scheduler submit sites ignore the flag.

Concurrency caps of **0 mean "hold"**: admission pauses and the queue
accumulates. For example, `max_concurrent_total: 0` freezes all work, including
new user responses. `max_queued_per_trigger`, `max_event_trigger_depth` and
`max_concurrent_children_per_thread` must each be ≥ 1.

## Ordering

A reaction to the latest visible agent reply can queue a turn without a new typed message. The queue uses the reaction ID as the entry ID. At delivery, an open card turns the wake into passive context. The reaction never answers the card. Removing a reaction does not queue a turn.

A freed slot is filled in three passes: **(1)** background reclaims up to
`reserved_background` first, **(2)** user-initiated waiters take priority (FIFO),
**(3)** background fills whatever capacity remains. Within background, FIFO is:

- **strict per trigger**: a trigger's fires run in arrival order, so a new fire
  queues behind the trigger's backlog even when capacity is free.
- **best-effort across triggers**: an entry blocked by its own trigger's cap
  doesn't hold up other triggers' entries.

A new background `submit` also yields a free slot to a waiting user, unless
background is still below its reserved floor. Cron fires never queue behind each
other: they coalesce to one entry per trigger (see *Cron coalescing* above).

## Persistence & restart

Queued chat and coding-agent messages keep their image hashes. Before execution,
the engine reads every attachment and verifies its content address and image type.
If any attachment is missing, unreadable or corrupted, the turn fails explicitly;
it does not send the remaining text or images. Continuation recovery also refuses
missing or invalid attachments instead of resuming with only the text.

After snapshot restore, archived entries cannot authorize another run.
Recovery checks the first `ThreadQueued` event against the restore boundary.
Boot recovery keys `ThreadQueued` provenance lookups on `aggregate = 'thread_queue'`
and `aggregate_id = entry_id`, so large histories do not scan `events`.
Missing provenance also refuses recovery. Later requeue events cannot renew archived authority.
Cancellation persists through `ThreadQueueDropped`; fresh entries remain eligible on subsequent boots. Dropping a queued sub-thread before it starts records its canceled report on the parent in the same transaction. It files or wakes according to its wake mode and batch. Its title is not a link because the thread never existed. Cleanup of snapshot-restored history does not send a fresh report.

Deleting a thread also drops the waiting trigger runs that its events started, with
`ThreadQueueDropped`. Their queue records hold a copy of the deleted event. A run
that already started carries on in its own thread.

Queue orchestration lives in `crates/lucidos-event-wait/src/engine/thread_queue/`.
The persisted lane and admission types live with core thread events.

**Background** entries live in the `thread_queue` projection (event-sourced from
`ThreadQueued` / `ThreadQueueAdmitted` / `ThreadQueueDropped` /
`ThreadQueueCompleted`). Rows also persist:

- **The coding-agent backend** (one of `claude-code`, `codex`, `pi` or `copilot`),
  so queue drain and restart requeue never silently fall back to Claude Code.
- **First-message event hook arguments** (`hook_args`) travel with the request,
  including ordinary and saved-draft submissions. Admission and recovery use
  the selected values for the first-message ask. Requests saved before the
  field existed read as an empty map.
- **Attribution (`origin`)** for both spawn kinds (`sub-thread`,
  `coding-agent`). A spawn that waited or was re-fired still names who started
  it in the message route popover: its *spawning thread*, or the engine and its
  reason for an engine-seeded thread such as a plugin *setup thread*. It is
  separate from `parent_thread_id` because a *top-thread* has an origin and no
  callback linkage. Entries queued before the field existed carry none.
- **Retry context (`retry_of`)** on trigger requests: the original thread and
  the retry's admission deadline. Reload preserves both. For boot retries, the deadline is the
  earlier of 24 hours after fire start or the next cron slot. Admission at or
  after it drops the entry and notifies the user. **Run now** also checks it.
  A program grant card queues a retry of the original request with a deadline
  24 hours after approval. Event-trigger retries keep the original event and depth.
- **The event-trigger chain depth**, for every spawn kind. A fire's spawned work
  runs at the fire's depth, whether admitted at once, drained after a wait, or
  re-fired after a restart. Rows written before the field carry 0, which is what
  they meant.
- **The child's *wake mode*** for every spawn kind with a parent, already
  resolved. A spawn that waited still applies the mode it declared. Entries
  queued before the field carry none, so the child falls back to the wake
  decision.

**Shutdown holds trigger fires.** Once the engine begins shutting down, no
`cron` or `event-trigger` entry is admitted, at submit, at drain or by **Run
now**. The API its run would call back into is closing. The entry stays
`queued` for the next engine. Spawn kinds still admit.

On engine restart, one batched query reads the queue history of every entry, so
a long queue does not slow boot:

- `queued` entries are reloaded as-is.
- `admitted` entries are work the old process had already started, and **one
  rule covers all four kinds** (ADR 0133). An entry whose bound thread still
  exists is **handed off** to thread-level recovery, never re-run by the queue.
  A user-initiated switch resumes coding-agent and chat threads; a crash leaves
  them failed for Continue. Boot separately reports an interrupted trigger run
  and may queue one fresh fire in a new thread (see `triggers.md`). A parked
  question is excluded.

  An entry that bound no thread **re-queues and re-fires**. For trigger entries,
  including scripts, this happens only once, using persisted `ThreadQueued.requeued`.
  A second cut drops the entry and notifies the user. Recovery retains an entry
  if its drop or notification cannot persist, so the next boot can finish it.
- **Cron recovery is idempotent.** Duplicate cron rows for one trigger (left by
  a restart storm) collapse to one entry on reload. The oldest is re-queued; the
  rest emit `ThreadQueueDropped` (reason "coalesced on recovery") to clear their
  projection rows. So repeated reboots never re-stack a cron backlog. A row that
  hands off does not take that slot: it already ran, so a sibling row that never
  ran still gets its turn.

**User-initiated** work is NOT persisted and NOT re-fired. A dead response is
gone on restart (the person re-sends if they want). Only gate reservations live
in memory. A user thread a restart left `running` still counts, because
admission reads `thread_summaries` (ADR 0443).

The queue also keeps an in-memory binding from a thread to its chain depth. It
keeps a coding-agent session's events on the chain, since they come from tasks
no task-local reaches. It is a cache, not state:

- Each binding is owned by its queue entry, so one entry completing never takes
  a sibling's.
- A restart keeps the depth on the row's request, and a re-queued entry binds
  again when admitted.
- The binding drops when the entry completes, so a later user *Continue* on the
  same thread starts a fresh chain at 0.
- Work **handed off** at boot gets no binding and resumes at 0. Nothing would
  ever clear one, and the resume is gated on cause, so a crashed loop cannot
  restart itself into a fresh budget.

A script fire uses its admitting queue entry to retry after a folder grant.

A spawn a script trigger fire asks for (`lucidos spawn-thread` from the
script) records that trigger as `spawning_trigger_id` on its queued request.
Cost attribution reads it from the `ThreadQueued` payload. It is no trigger
marker: the spawn's frames stay unmarked, so they still wake the trigger.

Draining starts after the scheduler has replayed trigger configs, so paused or
deleted triggers are honored from the first admission decision.

## The panel

**Thread Queue** is a row under **Settings → System**, beside Backup, Memory,
Disk Usage and Environment Variables. It shows the Running set (with the total
cap, counting background **and** user-initiated work), the Queued backlog, and
the capacity policy editor. Each **background** queued entry has **Run now**
(force-admit, ignoring every cap) and **Drop** (discard without running).
Running entries can't be dropped: cancel the thread itself. User-initiated
entries (`kind: "user-chat"`) have no Run now or Drop, since they are already
prioritized. Cancel those from the chat. A device Stop takes back unconsumed human inputs and restores their text and images to durable compose before canceling live work. A lost response does not undo that restoration. Automation cancellation leaves those inputs alone.

## Notifications

- A trigger's oldest waiting fire has waited 5 minutes or more →
  "`<trigger>` is significantly delayed". The message states that wait and
  how many fires are waiting (10-minute cooldown per trigger). Queue depth
  alone never alerts, since a burst of quick fires drains in seconds. A paused
  trigger never alerts, since its fires wait for resume. The check runs with
  the minute-long drain loop, so an alert can lag by up to a minute.
- The pool hits `max_concurrent_total` (background + user) → one "Lucidos is at
  capacity" notification (10-minute cooldown), not one per queued entry.
- A per-trigger queue overflow → notification naming what was dropped (or
  that the trigger was paused).
- An event chain reaches `max_event_trigger_depth` and a real trigger would
  have fired → "`<trigger>` did not fire". It names the event, the depth and
  the ceiling (10-minute cooldown per trigger). It taps to the notification
  itself, not the panel: the fix is usually to restructure the chain or raise
  the ceiling. A deep event that matches no trigger stays silent.

Every other Thread Queue notification taps through to the **Thread Queue** panel
(`Tap::Navigate { target: thread-queue }`), so the user lands on that backlog.

## HTTP API

The HTTP handlers live in `lucidos-api-threads`. They read and update the queue
owned by the engine.

- `GET /api/v1/thread-queue` → `{ entries, policy }`. `entries` are background
  rows (FIFO) plus the user-initiated occupants (`kind: "user-chat"`): running
  user threads, gate reservations and waiters;
  `status` is `queued` or `admitted`. This endpoint and the `thread_queue`
  LLM tool's `list` action read the same merged view (`ThreadQueue::snapshot`), so the panel and
  the tool always agree on who occupies the pool.
- `POST /api/v1/thread-queue/run-now` `{ entry_id }`: force-admit a background
  entry (user-initiated entries have no queue row).
- `POST /api/v1/thread-queue/drop` `{ entry_id }`: drop a queued background
  entry.
- `PUT /api/v1/thread-queue/policy`: replace the capacity policy. Defaults fill
  a partial body; it returns the stored policy.

Mutations are actor-stamped: the panel actions carry the acting device on the
emitted events; engine drain decisions carry no actor.

## Diagnostic evidence

Queue diagnostic lines remain private in maintainer bundles.
Use the queue state to establish admission and capacity; a missing diagnostic line proves neither.

Follow [Agent Sandbox](agent-sandbox.md) for bounded diagnostic access and the raw-host-log restriction.
