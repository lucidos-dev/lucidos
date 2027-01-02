# System events: behaviour notes

`SystemEvent` (`crates/lucidos-events/src/engine/event_bus_system_event.rs`) is the catalog of event variants, and its fields define their wire payloads. This page records event behavior, projection effects, emit order and contracts a reader must not break. Use an `INVARIANT:` comment at a call site for any local invariant a type or test does not enforce. [`.claude/rules/db.md`](../.claude/rules/db.md) holds the conventions that apply to every event.

## SSE envelope identity

Every SSE envelope carries the emitted event's `event_id`, for thread and system events alike.
Thread data also retains its existing `event_id` field.
Payload identities keep their own meaning: a notification's `data.event_id` names its tap target.
Clients use the envelope identity to coordinate interactive presentation across windows (ADR 0721).
Repeated delivery preserves that identity; distinct emissions retain distinct identities even when their payloads match.

A `CodingAgentCommandReceived` thread event uses the accepted input ID.
It can claim that input in the same transaction that emits compose and queue
updates. The command's answer is a thread event anchored to the accepted input.

## OAuth values in event content

Publishable content goes to storage and live subscribers with the same active
OAuth access and refresh values masked. Event identities, routing fields, and
protocol envelopes keep their typed meaning. Readers mask active values in old
rows as defense in depth. [ADR 0930](adr/0930-bounded-oauth-history-repair.md)
defines the only maintenance exception to append-only history for this redaction.

## Diagnostic inbox

`DiagnosticBundleReceived` is committed in the same transaction as the private
`diagnostic_bundles` payload, before broadcast or trigger matching. Its aggregate
is `diagnostic_bundle` and its aggregate id is the receipt id. The event records
origin, canonical content digest and stored compressed size, never log text.
Concurrent deliveries with the same authenticated origin and delivery key share
one receipt; conflicting content is refused. The immutable event retains that
identity after the payload's 90-day expiry, so re-fetch cannot resurrect it.
An arrival is ingress, including fetch by a cron trigger: it carries no emitting
trigger id and can wake the receiving workspace's own trigger.

`DiagnosticBundleDeleted` records the receipt id and actor in the same
transaction that removes the payload. It does not remove the original receipt.
A delivery retried after deletion still deduplicates to that receipt and does
not restore the payload.

## Live transaction mutations

A device can pick an ordinary question option that carries a domain event.
EventBus writes the answer and every selected option's event in one transaction.
The events use the domain aggregate and carry the same device actor as the answer.
The answer service takes the payload from the stored card.
EventBus rejects picks on overtaken cards.

Thread plan lifecycle commands use `EventBus::emit_with_mutation` to commit
marker changes with validated event appends. A rejected event cannot write a
marker; a failed marker mutation rolls back its event.
Replay applies projections without running these live callbacks, so historical
approval never restores consumed edit permission. System event dispatch remains
unchanged.

EventBus updates thread turn state and open tool calls in the event append
transaction. Historical replay uses the same projection. Boot recovery reads
event history until the background fill commits its completion marker.

## Thread status and permissions

- **Input release wakes the Thread Queue directly.** Routing and recording barriers share one logical input identity.
  Releasing either barrier wakes the drain only when another input waits; the wake adds no system event or projection.
- **A human Stop holds automatic wakes across sessions.** A device's `ResponseCanceled` with `user_stop` starts the hold.
  Only a device resume ends it; parent messages may run without releasing held waits and child reports.
  See `system-knowhow/glossary/core-terms-9.md` § Stopped thread.

- **Sandbox mode belongs to the session event.** `SessionStarted.sandbox` records the resolved spawn choice without adding a system event or changing permission projections.
  See `system-knowhow/thread-events.md` for the generated wire values; legacy events omit the field.
- **`ReviewVerdictRecorded`** stores one validated verdict per review turn. The `review` aggregate is keyed by the parent thread ID. `payload.data` carries both thread IDs, reviewer family and model, the frozen commit range, cycle label and round. `verdict.findings` includes category and severity. The event commits before the review response can wake its parent. Invalid or unavailable verdicts do not emit it.
- **Billing observations are passive thread metadata.** `CodingAgentBillingObserved` records runtime evidence without changing status, recency or section.
  Usage stays on `ContextCaptured`; an observation must never create another metered call.
- **Direct-port device sessions keep the existing event contract.** Each mint records `PermissionSpent` for an Allow once on its exact workspace, device and lifetime. A valid session supplies the device actor for ordinary input; registration alone supplies no attestation. Targeted widget fit reports require that same device, resolve an in-memory answer, and emit no system event.
- **Permission resolution never resurrects a thread.** `CodingAgentPermissionResolved`, `CommandPermissionResolved` and `McpPermissionResolved` share one projection arm in `event_bus_projection_thread.rs`. It flips status to `running` only from `waiting_for_user_answer`. A stale click on an idle or terminal thread changes nothing.
- **A question answer is the exception.** `UserQuestionAnswered` keeps its own unconditional move to `running`. An answer can resume an idled thread through `--resume`. A permission resolution never does.
- **A finished session leaves no dangling card.** `CodingAgentIdled` clears any pending `CodingAgentPermissionRequest` through `resolve_pending_permissions_as_session_ended`.
- **Request events flip status to `waiting_for_user_answer`.** That covers `CommandPermissionRequested` and `McpPermissionRequested`. Both are persisted, chat-channel only, and resolved through `POST /api/v1/command-permission/consent` and `POST /api/v1/mcp-permission/consent`.
- **Persist scope.** `Resolved` carries `allowed`, an optional `reason` and an optional `persist_scope`. `narrow` stores `Mcp(server:tool)`, `broad` stores `Mcp(server:*)` as standing grants in the workspace MCP lane, and `session` stores a grant held by the thread. When that grant could not be saved, `unsaved_scope` names the scope instead and `persist_scope` is absent.
- **No card for MCP calls in a non-interactive trigger thread**, or when the server's `auto_approve` flag is set.
- **Message events exist on chat and coding-agent threads.** `MessageReceived` is the user typing, whichever agent answers. To filter chat threads only, join `thread_summaries` on `source = 'chat' AND is_coding_agent = false`. Use `source IN ('chat','trigger')` to include triggers.
- **A thread holds one open card** (ADR 0755). Under the append lock, Validate records a `UserQuestionAsked` on a thread with an open card as `UserQuestionQueued`. It refuses an agent permission prompt there with the typed `CardSlotTaken`, and the prompt's site waits and emits again. `engine/card_queue.rs` posts the oldest queued card once the slot frees.
- **Preparing a question does not open a card** ([ADR 0902](adr/0902-prepared-question-cards.md)). `QuestionCardPrepared` is a thread event with no status change. The native ask resolves it on the same thread after the restore boundary. Admission checks the claim under the append lock and carries `prepared_card` from queue to post.
- **Open cards live on `thread_summaries.open_cards`.** EventBus maintains the JSONB array in the event append transaction, and replay applies the same projection. Hot open-card checks read that row by primary key.
- **Prompts and watchdog continuations retire unanswered agent questions in one transaction.** Run-loop follow-ups and both watchdogs call `EventBus::emit_retiring_agent_questions` under the append lock. It prepends `UserQuestionAnswered` (`Superseded` for `CodingAgentPromptSent`, `Canceled` for watchdog `ContinuationRequested`), queued before posted, while leaving engine-raised cards open. Waiters are notified only after commit. Plain `EventBus::emit` retires nothing.
- **A run's failure is placed under the append lock** ([ADR 0955](adr/0955-late-run-failure.md)). `EventBus::emit_run_failure` stores `ResponseFailed`, or `SupersededRunFailed` when a newer run was asked for first. It writes nothing for a run that already settled. When a `QueuedMessageRemoved` takes away the last input that kept such a thread running, the same append adds the owed terminal.
- **A seeded `ThreadStarted` lands once.** A start carrying `recovered_compose` or `agent_draft` creates its thread under the append lock. When the thread already exists, the append drops the start, so a retry writes no event. A start carrying both seeds is refused.
- **Sub-thread card openings use the `sub_thread_card` aggregate** (ADR 0817).
  The aggregate ID is the recipient ancestor. The relay commits with the original card.
  Its payload carries only the route and card kind. An addressed event wait can spend on it.
- **A background wait can update its timing in place.** `EventWaitTimingUpdated` preserves the original subscription, watermark, and wait ID.
- **Integration readiness names a checked commit** ([ADR 0908](adr/0908-integrated-hand-up-checks.md)). `IntegrationCheckStarted` opens an attempt. `IntegrationReadyRecorded` names the attempt and exact SHA, but certifies neither review nor hardening.
- **An automatic yield leaves the integrated report pending.** The fan-in rechecks it when awaited work settles without waking the child. An authenticated `ParentWakeRequested` with `decision: true` can instead report a decision without a SHA. A live event wait still wins.
- **An unchanged integrated report files on the parent.** The fan-in compares the latest child report with the current payload and confirms the reply came from this turn. A match can emit `ChildReportFiled` instead of `ChildThreadCompleted` (ADR 0742). It owes no parent turn. A held parent files every report this way and raises no card.
- **A next-input handoff does not delay a child report.** An unprompted successor inherits the duty to report. A child waiting for its next input reports at idle and does not hold its batch open.
- **Automatic Git hook repair defers the child report.** The engine skips idle while the repair runs. If auto-commit fails and the child owes a report, `CodingAgentAutoCommitFailed` reports failure without including the raw Git diagnostic. After a redirect, neither that failure nor idle reports for the interrupted turn.
- **An integrated hardening hold reports a failed hand-up.** The parent's report includes retry instructions and carries no branch. It wakes the parent in every wake mode and files if the parent is held.
- **An ordinary hardening hold prefixes the parent's report.** A non-integrated child resting on `hardening_missing` keeps its `success` status and normal wake-mode delivery, with a note that its work waits on `/harden`.
- **`ChildThreadDetached` is the only parent-and-child event that writes the child's row.** It cuts the edge (ADR 0278). The other three land on the parent only.
- **Serde aliases.** `ThoughtStreamed` also reads `Thinking`, and the `CodingAgent*` variants also read the old `ClaudeCode*` names. Write new code against the current names.

## Changes

- **Plan shadow checks write diagnostics to the engine log.** They compare
  armed hook answers with built-in proposal and Apply decisions. The shadow
  requests and returned events stay out of the event store.
- **Entity events follow `ChangeApplied`.** Every real merge path calls `emit_entity_events_for_change_apply`: `engine::change_ops::apply_change`, the landing lane, and `apply_now_success`. It derives `App*` and `Artifact*` events by comparing pre-merge git state with post-merge disk state. Frontend caches then refresh when a coding-agent thread lands files.
- **`ChangeApplied` is emitted at most once per `change_id`.** The unique index `events_change_applied_once` enforces it across engines. `emit_change_applied` takes the change's `ApplyClaim`, and every apply claims before it reads the row (ADR 0442).
- **Apply Now's bracket (ADR 0437).** `ApplyNowStarted` and `ApplyNowEnded { outcome }` set and clear `thread_summaries.apply_in_flight`. The apply task emits the end on every exit. Engine startup emits it as `interrupted` for a flag a stop left set. Both are classed `Metadata`.
- **Set aside (ADR 0328).** `ChangeSetAside` and `ChangeBroughtBack` move `changes.status` between `pending` and `set_aside` and leave `resolved_at` NULL. `ChangeProposed { set_aside: true }` inserts straight into `set_aside` and leaves an archived thread archived. The projection rebuild replays all three.
- **Landing lane queue (ADR 0463).** `ChangeQueued` and `ChangeUnqueued` never move `changes.status`. A pending change whose latest of the two is `ChangeQueued` is in the lane (`landing_lane::queued_changes`). The `reason` is `discarded`, `set_aside`, `removed`, `batch_failed` or `landing_failed`. `ChangeApplied.landing_merge_sha` names the change's own landing merge, which Revert undoes.
- **Withheld and withdrawn work (ADR 0400).** `ProposalWithheld` records that a turn end left branch work and proposed none. It writes `coding_agent_unproposed_reason`, leaves a `proposed` row alone and touches no `changes` row. `ChangeWithdrawn` sets `changes.status = 'withdrawn'` and stamps `resolved_at`. `sync_thread_proposal` then lands the thread on `unproposed` and moves it to the inbox. Both are classed `Metadata`.
- **Clearing `coding_agent_unproposed_reason`.** Turn-start events and parent wakes clear it once a new turn starts. Queued permission messages and `waiting_for_user_answer` wakes preserve it.
- **Background bash.** `BackgroundBashStarted` and `BackgroundBashCompleted` are the durable record behind `bash_output`. It falls back to `BackgroundBashCompleted` after the in-memory registry evicts a finished task.

## Operations events

All use aggregate `ops` and `aggregate_id` `global`.

- **Backup.** `BackupProgress` is transient, one per tick. `BackupCompleted` and `BackupFailed` are persisted and are the durable run history, read newest-first by `core::backup::load_recent_runs` with no projection table. Both carry `started_at` and `finished_at`. The latest outcome also lands in the `backup_last_run` preference.
- **Restore is not an engine concern.** The workspace picker (gateway control plane) provisions a new workspace, then runs the one-shot `lucidos-engine restore-archive` subcommand. It does not restore the archive's `user_dir/` over `~/.lucidos`, which would clobber the gateway registry. Progress is the gateway's single-slot `RestoreStatus` at `GET /~/api/v1/control/restore-status`.
- **Recommended cleanup.** `RecommendedCleanupStarted`, then transient `RecommendedCleanupProgress` per worktree, then one of `RecommendedCleanupCompleted` or `RecommendedCleanupFailed`. They report the "Free up space" pass behind `POST /api/v1/disk-usage/cleanup`, which answers 202 at once. A long pass outlives any request, so these events are its only report.
- **`ProxyConfigRejected`** is emitted once at boot, only when `data/config/apis.json` holds entries the engine will not serve (ADR 0135). It fires before the HTTP port binds, so an ordinary boot reaches no SSE subscriber. The user sees the `NotificationCreated` emitted beside it.
- **`CommandJudgeFailureObserved`** is emitted by `command_judge` on every failed judge call (`judge_command`), aggregate `ops`. It carries the thread, the judge (a model, `System One` or `none`) and the provider when one routes. It also carries the reason, whether the failure is permanent, and the suggestion. It never seeds `NotServedLedger`, so a failure never moves the next selection. The six-hour notification window per judge reads these rows, skipping a `quiet` one: the floor judge's failure, which sends no notification.
- **`CommandJudgeChanged`** is emitted by `PreferenceStore` after a committed change to the command judge, aggregate `ops`. `set_command_judge` (`PUT /api/v1/command-judge`) writes the model, the effort and the System One reset in one transaction. A single write of any of the three keys announces it too. It carries the stored model and effort, and the actor. The scheduler's bus subscriber hands it to the guard. The guard asks the new judge about every parked trigger run and open card the judge failed on.
- **`CommandJudgeRetired`** is written by the `retire_model` SQL function when a retirement moves the stored command judge pick, aggregate `ops`. It carries the successor, and the retired model when the move recorded it. A migration writes it, so it bypasses EventBus. At boot `aux_purpose::notify_judge_retirements` emits one `NotificationCreated` per event, with the event's id as the notification id, so a restart never repeats it.
- **`ModelNotServedObserved`** is emitted by `aux_purpose::not_served_report` at most once per provider, model and purpose within six hours. At boot `aux_purpose::reach::seed_not_served` reads that window through `idx_events_type_created`. Only supported provider IDs seed `NotServedLedger` (ADRs 0403, 0519).
- **`ThreadsDeleted` carries neither `aggregate = 'thread'` nor a `thread_id`**, so no later thread sweep can delete it (ADR 0192). It carries no content (no title, first message or summary), because a row nothing can delete must not re-file what the delete removed. `POST /api/v1/threads/delete` is the only production path that removes an `events` row, and it refuses anything but a signed-in device. The record commits in the same transaction as the removal, so neither exists without the other. It is published only after the worktree and widget clean-up, because the frame is what makes every client re-read.
- **`data.thread_id` on a system event names the thread that owns the record.** A thread delete removes the row with that thread. A field that only mentions a thread takes another name, such as `writer_thread_id`, and must copy none of the thread's text. `every_thread_id_on_a_system_event_is_an_owner_or_a_known_mention` holds the list. Aggregates `thread` and `domain` are outside this rule.

## Local workspace snapshot events

Aggregate `snapshot`, aggregate identity the opaque snapshot handle. The persisted
outcomes are `SnapshotCreated`, `SnapshotCaptureFailed`, `SnapshotChecked` and
`SnapshotDeleted`; `SnapshotProgress` is transient and projection-free. Every
payload carries workspace identity, handle and initiating actor, with fixed
failure/deletion reason enums rather than primitive error text.

Owned capture/check workers retain the session through durable job completion,
terminal announcement and capture retention. Retention emits one deletion with
reason `retention` immediately after each successful removal, stopping on any
failure. Caller cancellation cannot interrupt this sequence. Startup settles
interrupted jobs and announces their failure under both archive locks before
HTTP admission. A never-used snapshot store creates neither directories nor
MAC keys at boot.

## Artifact provenance and provider holds

`ArtifactCreated`, `ArtifactUpdated` and `ArtifactImported` carry an optional `writer` resolved when the write occurs.
Only a `trigger` writer excludes a new artifact leaf from workspace memory and its estimate.
App writes and legacy events without a writer remain eligible. Existing leaves are not rebuilt or reclassified.
An unattended trigger without its trigger id fails provenance resolution rather than becoming an ordinary thread writer.
After an already-merged change, a failed resolution raises a notification and preserves unrelated app and artifact-deletion events.

`ModelSpendCapReached` announces one provider's hold on background model calls.
It carries `provider`, the optional provider-supplied `resets_at`, and the engine's `held_until` retry boundary.
`ModelSpendCapHoldEnded` announces reset, a successful call, or an explicit clear; a user clear also carries its actor.
Both events use the canonical model provider ID, not a display label.
These events persist, but hold state belongs to the current engine run and is not reconstructed after a restart.

The first event creates one notification. Further blocked calls do not create another hold notification.
Interactive calls can still try the provider, and success ends that provider's hold.
A coding-agent billing notice describes its failed turn without starting an engine provider hold.

## Memory events

Aggregate `memory`, `aggregate_id` `global`.

- **`MemoryCorrected` is the checkpoint.** The `memory` tool's `correct` and `correct_by_id` actions emit it before they delete anything. It is the only durable record of a correction. Rebuild phase 3 (`engine::memory::correction::replay_corrections`) replays each one, oldest first.
- **A replay is conservative.** It deletes the closest same-source copy and what extraction folded in. It touches only rows written after `recorded_at`, from sources older than the event. The payload carries `search_query`, `wrong_fact`, `removed`, an optional `correction` and `recorded_at`. A correction through `POST /api/v1/memory/correct-by-id` also carries its caller as `actor`. Flat rows from the retired factory carry only `deleted_summaries`, which the replay matches on text alone.
- **Every started memory rebuild ends in exactly one `MemoryRebuildEnded`.** It is persisted and follows the last `MemoryRebuildProgress` frame, which is transient. The running flag is free before it goes out, so a client may start a new rebuild at once. A panic counts as `failed`. The app clears its progress bar on this event.
- **A tree backfill episode runs from `TreeBackfillStarted` to `TreeBackfillEnded` or `TreeBackfillReset`.** `TreeBackfillProgressed` is transient. `Started`, `Completed`, `CapReached`, `CapRaised`, `ModelUnpriced`, `UnpricedModelAllowed`, `Ended` and `Reset` are persisted. `summary_tree/spend.rs` reads the cap, the spend and the allowed models back from these rows at every seed. Spend is the `summary_compaction` captures since `Started`, at the prices Lucidos ships.
- **Progress counts scopes.** Each in-scope thread plus the workspace is one scope, and `done_milli` adds the built share of each scope under way. The compactor emits `Progressed` at seed, per completed scope, per owed node, and when a scope starts failing or the model wait changes.
- **`TreeBackfillCompleted` follows `mark_ready`.** It fires once the workspace tree and the threads active in the last 7 days are built. Older threads fill in after (`ready: true`).
- **`TreeBackfillReset` follows a switch to Classic that cleared a set flag**, never a no-op clear.
- **`seq` orders frames.** `progress` is the struct `GET /api/v1/memory/tree-backfill` serves, and `seq` orders frames against that snapshot, so the bar never steps back.

## Notifications and presence (all transient)

- **Presence.** `DeviceVisible` and `DeviceHidden` use aggregate `device_presence`. `PresenceCheck` uses aggregate `presence`. None is persisted. `PresenceCheck` is the fan-out check at `NotificationCreated` time and carries the toast content.
  - Every connected page acts on it and POSTs `/api/v1/presence-pong` with its presence outcome. Only an outcome other than `not_shown` withholds the OS push (`system-knowhow/notifications/3-the-presencecheck-protocol.md` §3, ADR 0440).
- **`NativePushRequested`** uses aggregate `notification`, `aggregate_id` the notification id. The `NotificationCreated` fan-out emits it only on the push-allowed branch, when no page reported handling the check. A connected Tauri app shows a native macOS banner through `show_native_notification`, which needs a packaged `.app`. A desktop window brought forward since it answered shows the in-app toast instead.
  - A tap routes through `dispatchDeepLink`, as a web-push tap does. Browser and PWA pages ignore the frame and get the real web push. The decision runs whenever any client is on SSE, even with zero web-push subscriptions.
- **`NativePushDismissRequested`** is the cross-device counterpart of a read. `mark_notification_read`, `mark_all_notifications_read`, and card-resolution read marks emit it when a row flips, matching `NotificationRead` and `NotificationsAllRead`. `aggregate_id` is the notification id, or `all` when `notification_id` is `None`. Only a Tauri desktop app acts on it (`handleNativePushDismiss` gates on `isTauri()`). The open web cannot silently remove a Web Push banner, and Safari revokes a subscription after 3 silent pushes.
- **`NativePushDismissRequested.audience`** names the reader's person's devices on a team gateway, so one person's read leaves everyone else's banners (ADR 0623).
- **`NotificationCreated.audience`** lists the devices a notification is for (ADR 0623). A producer may name them. Otherwise `EventBus::with_notification_audience` fills them in from the root thread of the thread it opens. That runs before the append transaction, so a replay agrees. Absent means everyone.
- **`PairingRequestsChanged`** is transient, aggregate `pairing`, id `all`. The engine emits it after a gateway `POST /api/v1/pairing-requests/changed`: a pairing started waiting for a paired device's Allow, or one was answered. A body naming a `raised` request also writes a notification that opens Settings → Access. Pages re-read the gateway's `/~/api/v1/auth/pairing-requests`.
- **`UsersChanged`** is transient, aggregate `user`, id `all`. The engine emits it after a gateway `POST /api/v1/users/changed` once the new user list differs. Pages reload `GET /api/v1/users/me`, which decides their Review group on a team gateway. They also reload `GET /api/v1/users`, the users they can mention.
  - `sent_at_ms` drives a page-side freshness gate that drops a late SSE-queue flush. See `system-knowhow/notifications/3-the-presencecheck-protocol.md` §4.

## Thread Queue and capacity

The engine owns queue events and their projection. The queue executor starts
admitted work through the agent host.

- **Stop compose restoration** is stored on `QueuedMessageRemoved` with `restore_to_compose: true` and its exact `compose` report. The removal and restoration share a transaction; the postcommit `ThreadComposeChanged` and HTTP response carry that report. Replay applies it only to an older compose epoch. The report includes exact restoration additions keyed by epoch; compose PUTs retain them and consumption clears them. Pending clients rebase those additions once and keep that edit pending across older acknowledgements. Normal trash markers do not restore compose (ADR 0710).
- **`OrdinarySubmissionAccepted`** records a resolved composer request and its compose acknowledgement, keyed by the target thread. Its event identity differs from the execution message identity. Atomic acceptance joins input order and consumes compose on the transaction that persists this event and projects recoverable queue membership. Receipt replay checks the immutable wire intent and authenticated actor before resolving current settings or applying any current fence. The separately retained resolved payload fixes execution settings. Compose consumption announces only after commit, and replay emits nothing.

  Ordinary HTTP sends use this acceptance and recover through the user-priority gate.
- **`DraftSubmissionAccepted`** persists the exact saved snapshot, prepared queue request, retry receipt, submitting agent and owner-authority evidence (ADR 0651). Its aggregate is `thread`, keyed by the destination thread. Its projection consumes the draft at the checked *draft revision* and records receipt and recoverable queue membership in one transaction. A replay returns the receipt without consuming later edits. Agents reach it over `POST /api/v1/threads/:thread_id/submit-draft`, the `threads` tool and the CLI. Each needs a standing instruction or a live once `submit-draft` *permission*, which acceptance spends in its own transaction (ADR 0688).
- **The Thread Queue events are persisted** and drive the `thread_queue` projection. Aggregate `thread_queue`, `aggregate_id` the entry id. Every background spawn emits them, so they double as the audit trail of background work. An immediately admitted entry gets `ThreadQueued` and `ThreadQueueAdmitted` back to back.

  Deleting a thread also deletes its `ThreadQueued` rows, because they hold its prompt. `ThreadsDeleted` commits in the same transaction, so one of the two always refuses a routed spawn of that id. The delete also removes each `ThreadQueued` row whose `request.source_event_id` it removed, since that row copies the event, and then any copy of that copy. Entries still waiting on a removed row are discarded with `ThreadQueueDropped` and never start.
- **`request.hook_args`** is an optional map of argument names to selected values on
  `ThreadQueued`, `OrdinarySubmissionAccepted` and `DraftSubmissionAccepted`.
  Queue recovery carries them into the first-message ask. `MessageReceived`
  keeps its existing fields.
- **`ThreadQueued.requeued = true`** marks the boot sweep re-queuing an admitted entry that bound no thread.
- **A trigger fire emits `ThreadQueueAdmitted` twice.** The second carries the `thread_id` the fire minted (`ThreadQueue::record_entry_thread`). The projection COALESCEs the id onto the row and keeps the first `admitted_at`. That lets the boot sweep tell a fire that started from one that never did (ADR 0133).
- **A coalesced cron fire emits no `ThreadQueued`**, because it never enters the queue. On recovery, duplicate cron rows for one trigger emit `ThreadQueueDropped` with reason "coalesced on recovery".
- **Run now and Drop carry `actor`.** Engine drain decisions pass `None`.
- **A dropped, never-started child settles its batch.** The queue drop and its parent report commit together. The report carries `never_started: true`; its reserved thread ID does not identify a live thread. The final waking report can be replayed after a crash.
- **`ThreadQueueChanged` is transient and fieldless**, with aggregate `thread_queue` and `aggregate_id` `global`. It signals the panel to refetch after in-memory user slot moves, which have no persisted event (ADR 0008).
- **`CapacityPolicyChanged` is the stored capacity policy.** Aggregate `capacity_policy`, `aggregate_id` `global`, persisted. The latest event is the policy, there is no config table, and `ThreadQueue::load_policy` reads it at boot. `#[serde(default)]` keeps old payloads readable after the `reserved_background` field arrived (ADR 0008).

## Triggers, plugins and dashboards

- **Trigger CRUD events carry `actor`.** That covers `TriggerCreated`, `TriggerUpdated`, `TriggerDeleted`, `TriggerEnabled` and `TriggerDisabled`, aggregate `trigger`. `SystemEvent::to_payload` merges it through `merge_actor`, the contract `TriggerGroup*` shares. The handlers resolve it through `require_user_actor`.
- Choosing *Always allow for this trigger* on a coding-agent start card commits `TriggerUpdated` with `coding_agent_grant: true`, the trigger projection, and the device's `UserQuestionAnswered` in one transaction. A thread-only choice commits `PermissionGranted` with the answer and leaves the trigger config untouched.
- **`TriggerExecuted` carries no `actor`.** Its payload is `trigger_id`, `last_run` and `status` (`ok` or `failed`). `replay.rs` rebuilds `TriggerConfig.last_run_status` from it. A legacy event without `status` reads as `None`. Boot stamps an interrupted fire's failed `last_run` with its start time, not recovery time. This marks the cut cron slot as run while leaving later missed slots eligible for catch-up.
- **`TriggerSlotsSkipped` reports cron slots that passed with no run.** Its payload is `trigger_id`, `trigger_name`, `first_slot`, `last_slot` and `count`, aggregate `trigger`, no `actor`. `scheduler/skipped_slots.rs` emits one per trigger per gap, then a `NotificationCreated` whose tap opens the trigger. It is persisted, so a trigger can fire on it. Its `last_slot` bounds the next report, so a gap is never reported twice.
- **`plugin_id` on `TriggerCreated` and `TriggerUpdated` marks a plugin-managed trigger** (ADR 0019). Absent means user-created. Install emits them through `resync_plugin_triggers`, and uninstall emits a `TriggerDeleted` per trigger carrying the id (`delete_plugin_triggers`).
- **Trigger groups.** `TriggerGroupCreated`, `Renamed`, `Reordered` and `Deleted` use aggregate `trigger_group` and carry `actor`. A group is a folder only. A delete is refused while members remain, and then emits nothing.
- **Plugin events** use aggregate `plugin` with `aggregate_id` the plugin id, all persisted. `PluginInstalled` also serves updates and reinstalls. Its `payload.data.id` is top-level, and an older row carries it only inside the raw manifest. It also carries `commit`, the sha of the "Install plugin" commit. A top-level `files_removed` lists paths an update deleted.
- A `PluginInstallRequested` preview lists the shipped event hooks in `hooks`. It sets `hook_confirmation_required` when the install adds, updates or removes plugin hooks. The owner confirms through the install panel.
- For plugins with hooks, `PluginInstalled` carries `payload.data.manifest.hooks`. Each entry records the slug, name, event type and staged content hash. The install record stamps ownership with the plugin id.
- Plugin confirmation records the install or uninstall and its hook arming events in one event transaction. An arming names the reviewed hash and requires the same hash on disk. Dropping a hook on update or uninstall records `EventHookRemoved` for that plugin's hook.
- **`affected_triggers` rides on `PluginInstalled` and `PluginUninstalled`**, omitted when empty. It lists the triggers the plugin does not own that relied on a deleted path. Each entry is `{trigger_id, trigger_name, paths: [{path, reason}]}`, with `reason` one of `named-in-run`, `owning-app` or `trigger-knowhow`. A trigger fire reads these rows to warn about knowhow that is still missing (`triggers::affected::removed_knowhow`).
- **There is no `PluginModified` event.** The "Modified" badge derives on read by diffing disk against `commit` (`plugin_modification_status`). It clears itself when the edit reverts. A legacy row without `commit` never reads as modified.
- **An update merges a local edit** (`plugins::merge`), so the badge stays on. That needs `commit` to name a byte-exact copy of what the plugin shipped. A merged path is staged from upstream's bytes (`core::commit_data_paths_with_overrides`), and a second commit records the merge. Folding the merge into the install commit would make the next update drop the patch as upstream's own content.
- **`PluginLocalChangesMerged` follows `PluginInstalled`** when the install met a locally edited file. It is persisted because nothing on disk records which files merged. Paths in `conflicted`, `replaced` and `removed` have a copy in `saved_paths`, under `data/artifacts/plugin-local-changes/` with a `.patch` sibling. Paths in `restored` do not, since a deletion has no content.
- **Marketplace events use aggregate `plugin_marketplace`**, `aggregate_id` the `marketplace_id`. `PluginMarketplaceRegistered` is an upsert: the id hashes the canonical source, so a re-registration rewrites `name` and `source`. It fires on every registration call, as `McpServerRegistered` does. Only `engine::tools::plugins::marketplaces` emits it, as the single write path of `data/config/plugin-marketplaces.json`.
- **`PluginCatalogScanStarted` and `PluginCatalogScanned` are transient.** They bookend the scan in `scheduler::plugin_updates` and move the Plugins panel's scanning state. A scan runs at startup, every five minutes, on registration and on a stale page open. Persisting them would add a heartbeat row.
- **Event hook arming (ADR 0746).** `EventHookArmed`, `EventHookDisarmed` and `EventHookRemoved` are persisted, aggregate `event_hook`, `aggregate_id` the hook's slug, and carry `actor`. No table holds the arming: `core::event_hooks::armed_hooks` reads the latest of those three event types per slug (`ARMING_EVENT_TYPES`). `EventHookArmed` names the `content_hash` it binds and its `mode` (`enforcing` or `observing`, defaulting to `enforcing`), so an edited hook reads as changed, not armed. The `/api/v1/hooks` routes emit them with `bus.emit`, because the event is the act, and an agent's act spends the owner's once permission first. No hook may name one of the three.
- **`EventHookObserved` records every non-skipped observing run (ADR 0746).** It is persisted, aggregate `event_hook`, `aggregate_id` the hook's slug. `armed_hooks` and `HookGate` cache invalidation ignore it by filtering to `ARMING_EVENT_TYPES`. Its payload is `slug`, `content_hash`, `event_type`, `thread_id?`, `duration_ms`, `returned_event_count`, `outcome` (`allowed`, `refused`, `needs-input`, `timed-out`, `crashed`, `invalid-answer`, `changed`, `unavailable`), `argument?`, and a bounded secret-masked `reason?`. Newer rows add `request_event_id?`, `subject?`, `built_in_refused?` and `trace?`. Condition-mismatched skips emit nothing, and no hook may name or be asked about it.
- **An observation of a written asking event names that row exactly (ADR 0946).** `judge_hooks` parks the observing batch on the `Asked` token. `emit_asked` starts the observers after the append, with the written `event_id` as `request_event_id`. A failed write, an append that writes no row, or a dropped token starts them once without it. Paths that write no asking row observe at once, with only their `subject`: `observe_change_hooks`, `observe_lane_landing_hooks` and `ask_lane_landing_hooks`. The eager child start passes its written `MessageReceived` ID to `observe_first_message`.
- **`EventHookRefused` records every stop (ADR 0746).** It is persisted, aggregate `event_hook_refusal` (`REFUSAL_AGGREGATE`), `aggregate_id` the hook's slug. It is apart from `event_hook`, whose latest row per slug `armed_hooks` reads as the arming. It is not aggregate `thread` either, because many last-word queries read every thread row. Its payload is `slug`, `event_type`, `thread_id?`, `cause`, `reason`, `detail?` and `actor?`, the actor who caused the stopped event. No hook may name it, and no hook is asked about it.

  A first message or trigger fire that needs input waits on `UserQuestionAsked` (ADR 0838). The same append records `HookStartParked` for the transcript. Canceling commits `EventHookRefused` with the failed start. For a change hook, needing input is itself a refusal. A child whose first message is refused reports failure to its parent.
- **`EventBus::ask_hooks` records a refusal with `bus.emit`**, after the ask and outside any transaction. A failed record is logged, and the event still stops. A failure to read the armed hooks refuses with no slug, and records nothing. The shell keeps no state for the event: a person meets the refusal as a toast, the not-ready strip or the scheduler notice.
- **A hook's returned events ride the hooked event's append.** `EventBus::emit_asked` spends the `Asked` token and appends the event with `ThreadAppendEffect::HookReturned`. The returned `DomainEvent`s commit in the same transaction, with actor `event_hook`, or none of them do.
- **Dashboards (ADR 0496).** `DashboardTileAdded`, `DashboardTileRemoved` and `DashboardArranged` are persisted, aggregate `dashboard`, `aggregate_id` `phone` or `desktop`. No projection table exists: `engine/dashboard.rs` folds them on every read, over a seed from the home thread's legacy `WidgetPinned`, `WidgetUnpinned` and `HomeBoardArranged` rows. Nothing writes those rows now.

## Apps, artifacts and knowhow

- **`AppCreated` and `AppUpdated` are broadcast-only.** The durable record of an app change is the git commit, plus `ChangeApplied` for coding-agent applies. `AppOpened` shares aggregate `app` and records use, not a hint.
- **`AppOpened` is persisted** (ADR 0413). `POST /api/v1/app/opened` emits it after `require_user_actor`, for an existing app and never a widget. The client posts from `openApp` on a fresh open only, so a reload restore, a history step and an inline widget do not. The workspace prompt footprint reads the newest per app as its only evidence of use.
- **`KnowhowRead` is persisted** (ADR 0413), aggregate `knowhow`, `aggregate_id` the knowhow id. `GET /api/v1/knowhow/read` emits it on a successful read, at most once per doc per day.
- **`AppDeleted` is persisted** (ADR 0404) with `kind?`. Each delete site reads `kind` from the manifest before it goes. The `app_kinds` projection keeps it, so a removed widget still lists as a widget in the thread filter.
- **Emit sites for app events.** The `AppManager` write paths in `core/apps.rs` serve the `create_app` tool and the HTTP endpoints. `emit_entity_events_for_change_apply` covers coding-agent changes. It covers the workspace's own repository alone. An unreadable git answer reads as "the app was there", so it never announces `AppCreated` and never drops an `AppDeleted`. The chat file tools emit only on an app's `manifest.json` (`app_lifecycle_event`, gated by `manifest_app_id`): `AppCreated` on first sight and `AppDeleted` on removal, never `AppUpdated`.
- **Every engine write that makes a manifest appear emits `AppCreated`** (`announce_app_created`). That adds `PUT /api/v1/data`, `run_python` and plugin installs to the sites above. It goes out once the file is on disk, even if the git commit then fails. A plugin write also emits it for an app the plugin does not own. The event ends a raw token grant an earlier app left behind (ADR 0698).
- **The end-of-turn pass emits one `AppUpdated` per edited app** (`agentic_loop/run.rs`, `modified_app_uis`), beside the `AppUiRefreshRequested` iframe reload. It skips an app deleted mid-turn, so an edit refreshes the list once per turn.
- **`appsList` is a disk-scan projection** that only these hints keep live. Apps written through `run_bash` have no chokepoint and need a reload. The navigate path self-heals through `openAppById`'s disk re-scan.
- **Artifact events.** `emit_entity_events_for_change_apply` also emits `Artifact*` for any `data/artifacts/<path>` an applied change touched, with `source: Some("change_apply")`. `ArtifactCreated`, `ArtifactUpdated` and `ArtifactImported` carry an optional `writer_thread_id`. The data API takes it only from the token-verified caller. The Tree compactor and memory indexer bill calls about the write to that thread, or to the home thread when it is absent or gone.
- **`ReleaseNoticeResolved` is the only durable trace of the answer.** The `release_notice_cursor` preference is silent, a `PrefAccess::Engine` spec, because this event announces for it. `POST /api/v1/release-notices/resolve` emits it only when the cursor moved, so a second device answering the same notice emits nothing. The frontend refetches on it, which closes the modal on other devices.

## Audit events

Persisted, and carrying `actor` unless noted. The payload shapes are defined by the `SystemEvent` fields.

- **The emit lives in the store's write path, not at the call site.** `RepositoryStore::{register,unregister}`, `WebhookStore::{create,update,delete}`, `McpServerStore::set_tool_disabled` and `ModelStore` emit by construction, so every surface announces. `crates/lucidos-core/src/core/announced_surfaces.rs` lists which surface is announced and which is deliberately silent, with the reason.
- **`Credential*` events never carry the secret**, only the service name and type. `CredentialRevealed` and `BackupKeyRevealed` follow the same contract. Each is written when the plaintext or key leaves the engine, behind a one-shot 30-second reveal token and an app-`Referer` refusal (ADR 0117). That makes an unexpected reveal findable afterwards.
- **Environment variables carry their `value`**, the inverse of `Credential*`, because they are non-secret. The newest `EnvironmentVariableSet` names who saved the value, and that decides where it loads (ADR 0949). So the row and its event commit together. The startup `data/.env` import announces each row with no `actor`.
- **`RepositoryAdded` also feeds the `repo_names` projection.** `actor` is the device for the HTTP CRUD, the acting thread for the tool, and absent for the startup registration.
- **`OAuthAccountConnected` fires on a connect and on a re-authorization**, since re-connecting is how scopes are granted. A token refresh is silent. `McpServerUpdated` means an auto-approve change.
- **Claude gateway events** use aggregate `claude_gateway`, `aggregate_id` the gateway origin. None carries a token, and a refresh is silent. `ClaudeGatewaySignedOut.reason` is `signed-out`, `url-changed` or `rejected`, and the status route answers `sign_in_again` from the last sign-in or sign-out. `ClaudeGatewayManagedSettingsChanged` carries the allowlist and the telemetry ask, never an `env` value, since one can hold a collector's credential.
- **ChatGPT plan events** use aggregate `chatgpt_plan`, `aggregate_id` `chatgpt-plan`: a workspace has one sign-in. None carries a token, and a refresh is silent. `ChatGptPlanSignInStarted`, `ChatGptPlanSignInCanceled` and `ChatGptPlanSignInFailed` track an attempt so Settings updates live, and carry no authorize URL or `state`. `ChatGptPlanSignedIn` names the account's `email`. `ChatGptPlanSignedOut.reason` is `signed-out`, `rejected` or `forgotten`, and `ChatGptPlanAccountStore::rejected_last` reads it to say "sign in again". A sign-out keeps the registration (host id and issued client id), except a `forgotten` one: see `ChatGptPlanAccountStore::forget_account`.
- **`ChatGptPlanLimitReached`** fires once when a plan answer says the usage limit is spent. Plan requests then fail fast until its `paused_until`, which is Lucidos's own 10-minute pause, never OpenAI's reset time.
- **Webhook events** use aggregate `webhook`. `signed` says whether a signature is configured, and no payload carries the token or secret. A delivery emits no event of its own. It emits the webhook's pinned `event_type` as an ordinary domain event with actor `MessageOrigin::Webhook`.
- **Webhook ingress events carry no actor** (ADR 0143). They are edge-triggered, so a standing outage emits nothing per cycle. `down_secs` is measured in SQL beside `down_since` (ADR 0053), so a skewed client clock cannot read as outage time. The engine reports and never repairs.
- **`WebhookIngressUnverified`** opens when an enabled webhook has no usable public route. A stated URL with no public address also opens it. The payload carries `webhook_id` and `webhook_name` for the hook selected by the monitor.
- **`WebhookIngressVerified`** closes that workspace-wide declaration after a probe round or when the workspace stops expecting deliveries. It repeats the opening event's hook ID and name. A failed read preserves the declaration.
- **`WebhookDeliveriesSleptThrough` fires once** for a sleep of 30 minutes or more, on the first awake round that probed (ADR 0367). A round the computer slept through is not ingress evidence. The ingress bar never reads it.
- **Webhook refusals (ADR 0235)** are the verification-layer sibling of the ingress pair, which reads a 401 as healthy. `cause` is `disabled` or `verification`. `resolution` is `accepted`, `reconfigured`, `quiet` or `removed`, exhaustive so a declaration cannot strand. They are per hook and edge-triggered, and `declared_refusals` takes the newest event per `aggregate_id`.
- **`McpServerStopped` removes the id from every `thread_summaries.enabled_mcp_servers`**, as `McpServerRemoved` does (ADR 0430). Engine shutdown emits none, so threads keep their enabled servers across a restart.
- **`McpLaunchApproved` fires once per new *launch approval***, from `McpServerStore::approve_launch`. Re-approving a pair it already holds is silent. The payload names the server and the actor, never the fingerprint or the line, since the real line holds sealed env values. The frontend bumps `mcpServersVersion` on it.
- **`McpServerDisabledToolsChanged` and `PermissionGrantsChanged` carry the resulting set in full**, never a delta, so a reader needs no folding. Settings emits only when the set changes. `McpServerDisabledToolsChanged` states both owner-set lists, `disabled_tools` and `legacy_reenabled_tools`. Its `keyed_by` is `tool-name`, or `wire-name` on a row from before ADR 0980, which Undo leaves alone. `McpServerStore::set_tools`, a cache refresh, emits nothing.
- **Config events carry what Undo needs** (ADR 0623, `crates/lucidos-engine-boot/src/engine/config_change.rs`). `McpServerDisabledToolsChanged` adds `previous` and `previous_legacy_reenabled_tools`. `McpServerRegistered` adds `created`, `RepositoryRemoved` adds `name`, `root_path` and `description` (none on an identity collapse), and `CredentialDeleted` adds `metadata`, never the value. `TriggerUpdated` and `TriggerDeleted` payloads carry `previous`, the config before, as a created payload. A trigger's own actor field rides as `actor_field`.
- **Standing tool grant changes emit `PermissionGrantsChanged`** (ADR 0677). Settings edits, remembered card picks and revocations use `tool_grants::change_standing`. `grant_file` is a typed `core::GrantFile` whose wire value is its file name. `source` says which path changed it, and `granted_in_thread_id` names the thread a card click came from.
- **Legacy grant files** are imported at boot and removed after commit. A unique index stamps the import per lane, even for an absent file. After that, the engine removes any leftover files without changing grants.
- **`ModelCreated`, `ModelUpdated` and `ModelDeleted`** make `spawn_models_registry_subscriber` reload the in-memory `ModelRegistry`, so `RoutingProvider` picks up a re-routed model without a restart.
- **Data file events.** `PUT`, `DELETE` and `POST /api/v1/data/*` emit `DataFileWritten`, `DataFileDeleted` and `DataFileEdited`. The agent file tools emit them too, with no actor, for paths outside `artifacts/` (`data_file_event` in `engine/tools/files.rs`). `Artifact*` covers `artifacts/`.
- **Device events.** `DeviceHandedOver` is one event for a whole-row move across `devices`, `preferences`, `pinned_apps`, `device_presence` and `push_subscriptions`. The per-row writes stay silent. The daily device sweep emits `DevicePushChanged` and `DeviceDeleted` with no actor.
  - `DeviceRenamed` follows a rename on the gateway (ADR 0825). A rename through this engine carries its actor. A rename the gateway signals from elsewhere carries none, and its `name` is the gateway's typed name, `null` once cleared.
  - A label change is no rename. A gateway that answers its first list only after the engine began serving announces each named device once.
  - `DeviceAccessChanged` tells open Settings pages to reload device access from the serving gateway directory. The event carries no device data.
- **`OwningAgentActed`** is written in a machine-made workspace before an owning agent's act runs there.
  - `action` is the closed `ActRequest` wire name, and `arguments_digest` binds its arguments.
  - `actor` is `MessageOrigin::OwningAgent`, naming the creator workspace and its thread.
  - The receive-act route emits it for every mutating act, and refuses the act when it cannot. A read records nothing.
  - The act's own events carry the same actor.
- **`OwningAgentSqlExecuted`** follows an owning agent's `db exec` that committed, after its `OwningAgentActed`.
  - `statement_digest` is the SHA-256 of the statement. The statement itself stays out of the log.
  - `rows_affected` is the count Postgres reported. A failed or rolled-back statement records nothing here.
  - The write ran as the workspace's agent role, so it announces nothing else. Open pages show it after a reload.

## Batches and standing applies

- **Apply All.** `ApplyAllBatchStarted` and `ApplyAllBatchCompleted` use aggregate `apply_all_batch`, `aggregate_id` the `batch_id`. The HTTP handler emits `Started`. The driver (`start_apply_all_driver`) advances the batch as `ChangeApplied` and `ChangeApplyFailed` arrive, and emits `Completed` once every member resolves. Without the pair the batch is abandoned at the first conflict.
- **Tracked single Apply.** `ChangeApplyRequested` records `attempt` (`0` for pre-tracking events, `1` for a fresh Apply, `2` for a boot-recovered retry), `commit_sha`, optional `snapshot_sha`, optional `files`, and optional `batch_id`. `apply_change` and Apply Now emit correlated `ChangeApplyAnswered { change_id, status, request_sequence }` on every return after a persisted request. On startup, `recover_interrupted_applies` inspects open tracked requests and either resumes once with `attempt: 2` or emits `ChangeApplyFailed`.
- **Standing apply.** Aggregate `standing_apply`, `aggregate_id` the `thread_id`. The sweep that armed it is a field, since cancelling a sweep drops many arms, each reporting on its own thread. Only `engine::standing_apply` emits. Every end of an arm emits exactly one of `Fired` or `Dropped`, because clients clear the armed face only on those.

## Landing lane and main check

- **Landing lane (ADR 0463).** Aggregate `landing_lane`, `aggregate_id` the `batch_id`. Only `engine::landing_lane` emits `LaneBatchStarted`, `LaneBatchBaseVerified`, `LaneBatchLanded`, `LaneBatchFailed`, `LaneMissingMergesRetried`, `LaneIntegrationPaused`, `LaneArrivalsHeld` and `LaneArrivalsReleased`. The lane keeps no table. Recovery folds these with `ChangeQueued`, `ChangeUnqueued` and each member's `ChangeApplied`.
- **`LaneBatchStarted`** carries `members`, `base_sha` and `lane_thread_id`. `base_sha` is `main` when the batch formed, where the integration branch `lane/<batch_id>` starts. Any run on the lane thread while the batch is open carries the batch (`landing_lane::lane_duty_for_run`).
- **`LaneBatchBaseVerified`** records `batch_id` and the fetched `base_sha` when the lane verifies an origin tip ahead of local `main`. Review coverage uses this upstream boundary. Recovery still checks the members from the batch's original base.
- **`LaneBatchLanded`** follows each local member's `ChangeApplied`. A remote member's source records `ChangeApplied` once it observes the landing. After a crash between the two, recovery reads `pre_sha` from the reflog of `main`.
- **`LaneBatchFailed`** carries `actor` only for a Cancel (`POST /api/v1/changes/lane/cancel`). Local members get `ChangeUnqueued { reason: batch_failed }`. The source of each remote member reads its result ref and records `ChangeUnqueued`.
- **`LaneBatchFailureRequested`** stores a remote batch's failure intent before publishing result refs. Recovery retries publication until it can close the batch.
- **`LaneMissingMergesRetried`** records that a clean lane turn left missing merges and the lane sent one follow-up turn listing `missing_change_ids`. Recovery never retries a second time once this event exists.
- **`LaneIntegrationPaused`** records that integration verification paused an open batch at `head_sha` with `reason` and deterministic `notification_id`. Recovery uses this to avoid re-failing or duplicating notifications while the batch stays open.
- **`HardenCertificateCarried`** records the previous and new heads when a disjoint catch-up inherits a full certificate. The event and marker update commit together.
- **`RemoteChangesLanded`** reports the previous and new main heads for an origin landing that includes a remote member. Software Factory reads it as a landing.
- **`LaneArrivalsHeld`** opens the *arrival hold* (ADR 0694). The batch's catch-up changed its hardened head, so it hardens again. Until it ends, the lane queues each clean arrival without a pass, so `main` holds still. Recovery reads every `ChangeQueued` inside an open hold as a held arrival.
- **`LaneArrivalsReleased`** ends it, with `cause` (`batch_landed`, `batch_failed` or `cap_reached`) and the held `arrivals` in arrival order. The cap is `ARRIVAL_HOLD_CAP`, 15 minutes from the `LaneArrivalsHeld`, restart included. A batch end with no release written also closes the hold on recovery.
- **Origin-first landing (ADR 0589).** While the gateway holds a pairing, a landing pushes before `main` moves and before `ChangeApplied`. An unreachable `origin` emits nothing: the members stay queued, and the lane snapshot's `waiting_for_origin` says why. Unpaired, the lane lands locally and pushes after.
- **Waiting for the model (ADR 0953).** A lane turn that could not reach the model emits no lane event. Its own `ResponseFailed` is the record, the batch stays open, and the lane snapshot's `waiting_for_model` says why. After a restart, recovery arms the wait again from that `ResponseFailed`, if it ended the thread's latest run.
- **`MainPushFailed`** (aggregate `main_push`, `aggregate_id` the repository root) reports a failed push after an Apply outside the lane, or after a local-first lane landing. `main` stays moved locally, and the client raises an error toast.
- **`MainFollowRefused`** (aggregate `main_follow`, `aggregate_id` the repository root) reports that local `main` could not fast-forward to a newer `origin/main`: the two diverged, or an uncommitted edit stood in the way. `main` stays where it was. The follow task sends it once per distinct reason, and the client raises an error toast.
- **`MainFollowed`** (aggregate `main_follow`, `aggregate_id` the repository root) records that local `main` fast-forwarded from `from_sha` to a newer `origin/main` at `to_sha`, because another gateway landed. Software Factory reads it as a landing, including on scheduled catch-up (ADR 0694).

### Trusted main

- **`MainTrusted`** (aggregate `source_store`, `aggregate_id` the repository root) records that the owner accepted `commit` as `main` with **Trust and build**. `actor` is the paired device. A confirmation in a terminal launch emits nothing, since no engine takes part in it.

### Software Factory main check (ADR 0464)

The owner-authorized Factory trigger writes `FactoryMainCheck*` domain facts
and owns dispatch, settlement, and repairs. It reads landings and check facts
through `GET /api/v1/events/query?after_restore=true`, which returns
`{events, restore_boundary_sequence}`. The default query still returns just
an array. The scoped read fails if the restore boundary cannot be read.

- The signed GitHub webhook emits `FactoryMainCheckWorkflowCompleted` with
  the delivery body under `payload`. It wakes the trigger but is not a verdict.
- `FactoryMainCheckFailed`, `FactoryMainCheckPassed` and
  `FactoryMainCheckRedClosed` each match the corresponding legacy subscription.
  Deliveries report the actual event name and keep the original conditions,
  including filters on `fix_thread_id`.
- `FactoryMainCheckPassed`, `FactoryMainCheckFailed` and
  `FactoryMainCheckAbandoned` carry the checked `from_sha` and `to_sha`
  commit range.
- `FactoryMainCheckFailed` can also carry `failed_phases`, a list of phase
  names. Both `FactoryMainCheckFailed` and `FactoryMainCheckAbandoned` can
  carry `no_verdict`, a list of entries with `phase`, `shard` and `reason`.
  For a historical report without shard rows, `shard` is null and `reason`
  is `not recorded`. An absent field means the event did not record it.
- Historical `FactoryMainCheckObserved` receipts compared the parsed verdict
  and findings with the built-in engine during shadow operation. `matches`
  could be null when artifacts were unavailable.

### Historical typed main-check events

The retired producer used aggregate `main_check`, keyed by `check_id`. Its
`MainCheckStarted` and `MainCheckRunLinked` rows identify the range and GitHub
run. Factory can pick up an unsettled linked run without a custody seal.
`MainCheckSuperseded` recorded a canceled pre-test run; `factory_handoff: true`
recorded a legacy handoff instead. Neither is a verdict.

`MainCheckPassed`, `MainCheckFailed` and `MainCheckRedClosed` retain their
historical payloads, including `closed` as a historical close reason.
`MainCheckAbandoned` is no verdict. Boot settlement still writes it for a
legacy run restored from before the boundary, without dispatching or
reattaching it.

## Build and version facts

These events are persisted with aggregate `engine` and aggregate ID `global`.
Their stored payload uses the standard system event envelope, with fields under `data`.

- **`EngineBuildCompleted`** records a source rebuild after delivery verification, including internal retries. Its `outcome` is `succeeded`, `failed`, or `skipped-locked`. The `duration_ms` measures elapsed time through verification, including any quiet window and retries.

  The `builds` field counts scripts launched. The `last_build_ms` field measures the final script launch through its verification. Both fields default to zero when reading older events.

  A lock skip has a null `built_head`. Otherwise, `built_head` names the checkout commit targeted by the final attempt or delivery check and can differ from the executable stamp. An aborted attempt that never reached completion has no record.
- **`EngineVersionActivated`** records the running executable once per boot on packaged and source installs. It carries `build_id`, `engine_version`, `release`, `release_dirty`, and `frontend_source_commit`. The frontend commit is null when the engine serves no frontend or its initial snapshot has no valid stamp. The build ID is the executable's embedded identity, including a dirty-diff suffix when present.
- **`EngineBootCompleted`** records one successful startup's recovery timings, after the engine socket binds and before the live router serves. `total_ms` covers the wait for the workspace's owner lock through router setup, excluding this event's write and scheduler activation. `stages` lists `{name, duration_ms, substages?}` in boot order, starting with `owner lock`, the time spent waiting for the previous engine to exit. Each substage is included in its parent's duration; durations are elapsed wall time rounded down to milliseconds. Failed boots that do not reach router setup have no record.
- **`EngineBootCompleted.previous_teardown`**, when present, holds the previous engine's shutdown: `total_ms`, `steps` in the same shape as `stages`, and `recorded_at`. A teardown cut off by its deadline lists only the steps that finished.
- **`StraySignalReceived`** records one SIGTERM the engine ignored, and who sent it. The engine's handler reads the sender's pid, uid, short name and parent pid at delivery. The engine then walks up to five ancestors from that parent.
  - `signal` is `SIGTERM`. `sender_pid` and `sender_uid` come from the kernel's `siginfo`.
  - `chain.outcome` is `resolved`, `sender_gone` (the sender was reaped before the handler ran) or `lookup_failed`. A gap never reads as "nobody": the sender's pid and uid are always present.
  - `chain.hops` lists the sender, then its ancestors. Each hop holds only `pid`, `parent_pid`, `uid`, `exe` and `name`. Argv never reaches the event. It goes only to the engine's own diagnostic log, as a private value capped at 512 bytes per hop.
  - `overflow` counts deliveries the full ring of 8 slots could not hold. `wake_failures` counts lost wake bytes. Both ride on the first record of a drain.
  - `merged_deliveries_possible` is true for a burst. The kernel merges a SIGTERM that arrives while one is pending, so a burst can hold more senders than records.

  Query it with `lucidos events query --event-type StraySignalReceived`. The gateway writes the same record, without argv, to its diagnostic log.
- **`FrontendBuildWatchRestartRequested`** records the owner's *Restart build-watch*, from `POST /api/v1/engine/build-watch/restart`. Its `aggregate_id` is the `restart_id`. A request that joins the restart in progress emits again with the same id. The restart itself lives in `crates/lucidos-app/.build-watch/restart.json`, beside the watcher, because two workspaces can serve one checkout (ADR 0438). Every engine on the checkout derives the same state from that file, and any of them settles it.
- **`FrontendBuildWatchNoticeAcknowledged`** records OK on a build-watch notice, from `POST /api/v1/engine/build-watch/ack`. Its `aggregate_id` is the `notice_id`: `stop:<pid>@<pid file mtime ms>` for a stop, or `restart:<restart_id>` for a failed restart or first build. The tracker hides a notice once this event exists for its id, so the OK holds on every device and across restarts. A new stop or restart gets a new id and shows again.
- **`ServedFrontendCommitChanged`** records a runtime snapshot swap to a different known `source_commit`. It carries the `previous_source_commit`, which is null if the old snapshot's commit was unknown. It covers both the applying workspace and peer sync on source installs. Unstamped and same-commit swaps still send the transient frontend signal.

Source build tools also emit these domain events:

- **`HardeningStarted`** is emitted by the repository hardening flow once per review round, with `thread_id`, `branch`, `head_sha`, `iteration`, and `tier`. `branch` is `null` on a detached HEAD.
- **`BuildSlotWaiting`**, **`BuildSlotAcquired`**, **`BuildSlotReleased`**, and **`BuildSlotStepCompleted`** record slot holds and nested commands. Each carries `class`, the slot class the acquisition resolved: `priority`, `ordinary` or `background`. A nested step reports the class its enclosing hold was granted, or `null` when it cannot know. The CLI's [build slot reference](../system-knowhow/lucidos-cli.md) documents the timing and delivery behavior.

## Other engine and security events

- **`EngineSupervisorRespawned`** has aggregate `engine`, `aggregate_id` the `supervisor_pid`, and no `actor`. The bash supervisor (`scripts/lib/engine_supervisor.sh`) writes `<workspace>/.lucidos/engine.last-death.json` when its child dies with an exit code other than 0, 130 or 138. The next engine emits it and deletes the sidecar at startup (`engine::supervisor_respawn_sidecar::emit_if_present`).
- **`EmailMailboxChanged`** records brokered flag or folder changes, with aggregate `email` and `aggregate_id` the account name. It carries only operation metadata, never mail content or credentials.
- **`EmailSent` carries only envelope metadata.** The body stays out on purpose, because it is user data that would fan out over SSE to every connected client.
- **`RawCredentialAccessGranted` and `RawCredentialAccessRevoked`** record app-level raw OAuth token grants (ADR 0698), with aggregate `raw_credential_grant` and `aggregate_id` the grant UUID. They carry names and identifiers, never secret values. `engine/raw_credential_cleanup.rs` revokes the grants of a removed or replaced app, with no `actor`.
- **Handshake events** use aggregate `handshake_script`, `aggregate_id` the workspace-relative path (ADR 0144). `HandshakeScriptApproved.source` is `authored`, `approved` or `seeded`. `HandshakeScriptScopeBound` fires on the first proxy call for a script whose `base_url` column is still `-`, and the proxy refuses any other host after it. `HandshakeScriptInjectsBound` records the sorted `injects` set (`c:<credential>`, `o:<provider>`) on the first proxy call that would inject one. `credential_base_url_matches` cannot judge a handshake script, because it presents the credential to the provider's token endpoint. This record does instead (ADR 0157 amendment).
- **`CredentialScopeInferred` is written once per credential at startup**, when a row with an empty `base_urls` gets the scope its own `apis.json` entry uses. A row that already has a scope is never rewritten. The inference never appends to one, because `apis.json` is the file the gate defends against (ADR 0161).
- **`ProxyModulesReloaded`** fires from `POST /api/v1/proxy-modules/reload` after the WASM map swap succeeds.

## Ongoing thread pokes (no `SystemEvent`)

`ThreadsChanged` on `GET /api/v1/events?aggregates=thread` is a *poke*, not an event.
It has no `SystemEvent` variant, no row and no trigger match, and it names no thread.

Database triggers send `ongoing_thread_changes` when a commit changes a summary, a change or an unread input.
So a writer of those tables announces nothing itself.
The landing lane and reader membership live outside those tables, and the engine pokes for them.

All open streams share one database listener (`event_bus/ongoing_pokes.rs`), which ends with the last stream.
If the listener breaks, every open stream ends. The client reconnects and reads the rows again.

## Transient frontend signals

Unless noted, these are dev-only by construction (`refresh_served_frontend_after_rebuild` early-returns when packaged), carry `sent_at_ms`, and are never persisted. Aggregate `engine`, `aggregate_id` `global`, except `FrontendPreview*` and `AppUiRefreshRequested`.

- **`AppUiRefreshRequested`** (aggregate `app`) fires from `apply_change` for an *app coding-agent thread* when a merged file is iframe-bundled (`git_ops::any_iframe_bundled_file_changed`). The SDK reloads the src of any open iframe of that app.
- **`FrontendUpdateDeferred`** fires from `run_served_frontend_refresh` when a frontend-only Apply's in-process advance is skipped because an engine version change is pending. The rebuilt `dist/` holds a client for the new engine, so the old one cannot serve it. The toast carries no Switch action, since a mixed rebuild may still be `building`. `checkEngineVersion` stays the only Switch surface.
- **`FrontendUpdateStranded`** fires when the post-Apply rebuild wait expires (`REBUILD_WAIT_TIMEOUT`, 60 s): the change built, but the `dist/` this engine serves is not the one republished. It stays distinct from `Deferred`, which means "arrives on Switch". Reusing it would say something false.
- **`FrontendUpdateStranded` fields.** `served_in_worktree` marks a stack pinned to a coding-agent worktree, whose `dist/` freezes while the shared checkout rebuilds elsewhere. `build_error` is what `.build-watch/status.json` last reported. `build_watch_stopped` reads the pidfile beside it, because a status records only the last completed build. `true` outranks `build_error`, since a stopped watch never retries. `false` also means "could not tell".
- **`ServedFrontendAdvanced`** fires on every swap of this engine's boot-pinned snapshot to the shared `dist/` (`advance_served_snapshot`). Two paths swap: the applying engine after its own frontend-only Apply, and `sync_served_frontend_if_safe` (about every 10 s) after another workspace's. The second is gated by `peer_advance_is_safe`: disk and build state, plus git-confirmed engine-source parity with HEAD (`engine_source_matches_head`). A mixed change mid-rebuild defers to the Switch flow. The frontend handler re-runs `syncClientUpdateFromBuild`, which is idempotent. An SSE reconnect re-runs the check, since nothing replays the event.
- **`EngineBuildStateChanged`** carries `state` (`idle`, `building`, `ready`, `failed`) and fires from `engine::background_build` on each background-rebuild transition, latest generation only. It prompts connected clients to re-read without a periodic client check. The handler re-runs the authoritative GET and never trusts `state`. A PWA suspended for the whole build reconciles in `onResume`.
- **`EngineVersionStatusChanged`** fires when the source engine observes a semantic status change, or first observes a connected page. Elapsed counters are excluded. Clients re-read the authoritative snapshot. The watcher idles without pages and exits for packaged installs.
- **`FrontendRefreshStateChanged`** fires when the applying engine starts waiting for the build-watch after a frontend-only Apply, and when the wait ends. A peer-sync takeover sends the end poke itself, since it aborts the task. The "Building frontend" activity follows `frontend_refresh_elapsed_ms` from the re-read, never the poke.
- **`FrontendBuildWatchStateChanged`** fires when the build-watch notice appears, changes or clears: a sustained stop, a restart in progress, a failed first build, a failed restart, or an acknowledgement. Clients re-read `frontend_build_watch` from version status. It is `null` while the watcher runs.
- **`FrontendPreviewStarted` and `FrontendPreviewStopped`** use `aggregate_id` the thread id (ADR 0055): the workspace's one preview slot is named by the thread whose worktree it serves. `Started` carries the port and never a URL, because the same workspace is `localhost` on the laptop and a Tailscale name on the phone. Only the page builds the href (`previewHref`). `loopback_only` says Vite serves this machine alone, so a page on another device shows why instead of a link. Moving the slot emits a stop for the old thread and a start for the new one, in no fixed order. So the stop handler keys on `thread_id`.

### Main repair admission (ADR 0682)

`FactoryMainCheckRepairStarted` records the repair owner before its first
prompt. Durable start provenance controls the repair's build slot class on
resume, successor, and child spawn.

Checks continue while red. Continued failures keep their repair owner. A
landed repair or a newer pass closes red. A failed verdict remains failed;
`superseded_by_fix` records a fix that landed during an older check, so that
failure cannot reopen red.

Historical `MainCheckRepairStarted` rows are keyed by `check_id` and retain
`fix_thread_id`, `started_by` (`auto` or `fix-now`), and the owner actor for
manual starts. They still determine build class for carried repairs.


### Memory extraction failures

`MemoryExtractionFailed` records one exhausted extraction operation, rather than each attempt.
It carries the memory `source`, selected `model` and final `reason`.
Reasons are `call_failed`, `unreadable_reply` and `timed_out`.
An empty facts array is a successful answer and emits no failure.
Non-artifact sources keep the existing raw-text fallback; artifacts skip it.

### Managed coding agent updates

The `coding_agent_update` aggregate covers managed operations from the Updates
popover and Coding agents settings. Its durable events are
`CodingAgentInstallStarted`, `CodingAgentInstalled`,
`CodingAgentInstallFailed`, and `CodingAgentRemoved`. Each carries the agent
id and the actor when the owner initiated the operation. The install events
carry the target version, resulting version, or error.

`CodingAgentDownloadProgressed` is transient and carries the agent id and byte
counts. `CodingAgentUpdatesChanged` tells clients to reread
`GET /api/v1/coding-agents/updates` for disk and preference state. Claude Code,
Codex, Pi, and Copilot share these events. The Pi and Copilot install event
descriptors are retained for historical rows under `pi_install` and
`copilot_install`.

After an interrupted install releases its lock, status offers a retry. Remove
preserves the lock files so concurrent engines keep locking the same inodes.
