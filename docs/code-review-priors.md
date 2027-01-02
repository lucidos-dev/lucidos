# Code-review priors — verified non-bugs

- **A file search names a linked folder when the filter reaches anything its target left out.**
  This may name a link whose gap another path already covered, and it never hides one.
  A precise judgment through nested links needs a walk over pattern states; three review rounds showed each version missed a case (ADR 0846).
  Re-flag only if a reachable left-out entry below a link's target goes unnamed.
  (`crates/lucidos-tools/src/engine/tools/search_scope.rs`.)

- **A nested Linux sandbox enforces no socket refusals of its own.**
  The kernel takes one seccomp listener per process, so the outer supervisor answers for the inner command (ADR 0968).
  The inner policy's file rules still apply, and the outer refusals do too.
  Re-flag only if an inner start loses an outer refusal, or if an outermost start runs without its supervisor.
  (`crates/lucidos-agent-sandbox/src/helper/mod.rs`.)

- **Landing delegation designates `another-host` main-check coverage.**
  Phase 4 retired the separate engine main-check preference (ADR 0464).
  `coverage.py` maps `landing_setting == "another-host"` to `another-host`, covering human landing followers and machine-made workspaces (ADR 0868).
  No cross-host probe existed before retirement.
  `coverage.py --json` reports the reason `landing-another-host` for delegated coverage.
  Re-flag only if an agent-writable file can grant coverage, or if a `here` workspace without an authorized Factory trigger gets coverage.
  (`scripts/main-check-factory/coverage.py`.)

- **Observing overflow preflight awaits its four-slot semaphore instead of failing fast.**
  Failing fast with `try_acquire` misclassifies condition-skipped and changed hooks as unavailable matches during event bursts.
  Local folder inspection rejects non-regular files before opening and completes in sub-millisecond reads, while upstream event emission is already bounded by Postgres persistence.
  Re-flag only if preflight holds a slot across database or subprocess I/O or opens non-regular files.
  (`crates/lucidos-event-hooks/src/asker.rs`, `crates/lucidos-event-hooks/src/lib.rs`.)

- **Observing hooks snapshot only the pending event and hook arguments at the asking site.**
  They never run database or Git queries synchronously before returning, so they add zero latency to the observed action.
  When exact pre-apply change facts are needed without racing Apply, hooks subscribe to `ChangeProposalChecked` or `ChangeApplyChecked`, which carry precomputed `change_context`.
  Re-flag only if an observing hook adds blocking I/O to `judge_hooks` or diverges from enforcing mode's `condition_matches` payload.
  (`crates/lucidos-core/src/engine/event_bus/hook_gate.rs`, `crates/lucidos-event-hooks/src/asker.rs`.)

- **`EventHookObserved` omits a change-specific `built_in_refused` column.**
  The event stays generic across all hooked event types while `observe_change_hooks` passes `built_in_refused` inside the script payload.
  Built-in change verdicts already persist on the thread via `ChangeProposalHeld`, `ChangeProposed`, and `ChangeApplyFailed`.
  Re-flag only if `observe_change_hooks` stops forwarding `built_in_refused` to the script payload.
  (`crates/lucidos-core/src/engine/event_bus/hook_gate.rs`, `crates/lucidos-events/src/engine/event_bus_system_event.rs`.)

- **The origin workspace authorizes a forwarded coding-agent start.**
  It checks the live grant on every request. Once the destination accepts
  the start, its remote-start policy applies. Revocation blocks later requests
  that rely on the source grant. Re-flag a request forwarded without a live
  authorization at the origin. ([ADR 0895](adr/0895-trigger-coding-agent-start-permission.md).)

- **Unset background judgment models follow the configured provider ladder.**
  `aux_purpose::default::select` chooses the first reachable recommended model across configured providers, falling back to the chat model only when none are served.
  `ReadDecision`, `ProseHandoff`, and other background tasks share this ladder; human-only preferences let the user pin a provider in Settings.
  Re-flag a stored preference being silently substituted, rather than default selection picking a configured cloud provider over a local chat model.
  (`crates/lucidos-llm/src/engine/aux_purpose/default.rs`, ADR 0107.)

- **A workspace with an engine shows no move card.**
  A row with no engine gets the warning card with "Retry move": a stopped
  workspace, or one blocked by an unfinished move (`delete_interrupted`).
  Only a retry replays that move, and restart is refused until it does.
  Every other row moves on its next restart, and its picker note names the
  reason. Re-flag an engineless row with a skip reason and no card, or a card
  whose retry the gateway always refuses.
  (`crates/lucidos-app/src/utils/workspaceRelocation.ts`, ADR 0875.)

- **Dropping `SpawnClaim` hands off queued follow-ups automatically.**
  Its `Drop` implementation closes `msg_rx`, drains every queued input, and
  re-submits orphans via `resubmit_orphans_of_failed_turn`.
  Early returns after claiming a slot do not silently lose human or
  `ReentryFromEngine` follow-ups.
  Re-flag only if `SpawnClaim::drop` stops draining or a queued variant is
  dropped by `lost_followups_to_orphans`.
  (`crates/lucidos-engine/src/engine/session_claim.rs`.)

- **Managed Claude Code uses `DISABLE_UPDATES=1`.**
  Anthropic documents this switch for managed distributions.
  It blocks the background updater and the manual install and update commands.
  Re-flag a managed invocation that omits it.
  (`crates/lucidos-agent-claude-code/src/managed.rs`,
  [Claude Code environment variables](https://code.claude.com/docs/en/env-vars).)

- **Managed coding agent updates retain published release trees.**
  Running sessions resolve an immutable release path.
  Explicit removal clears the retained trees, as specified in
  [ADR 0861](adr/0861-managed-coding-agent-installs-and-updates.md).
  Re-flag duplicate publication of the same verified release or an update
  that removes a path an existing session uses.
  (`engine/managed_binary/mod.rs`.)

- **A deletion mention offers Allow once and Deny.**
  ADR 0988 limits the request to this invocation.
  Chat carries the verdict into the card so it can withhold every standing rule.
  Re-flag a persistent choice on that card.
  (`engine/command_permission.rs`.)

- **The deletion mention check misses shell forms on purpose.**
  A variable, a folder change, a script or an unusual delete program passes it.
  ADR 0988 closes the check: the agent sandbox and the history copy protect workspaces.
  Re-flag a sandbox rule or a repair that lets a delete through, never a missed spelling.
  (`engine/command_guard/deletion_mention.rs`.)

- **A zero visual-viewport reading latches blind until a keyboard is measured.**
  The owner chose this over latching only on negative readings.
  The cost is known: a hardware keyboard measures nothing, so each focus reserves a band until reload.
  `docs/temporary-measures.md` § "Blind visual viewport" records who it misses.
  Re-flag a latch that a measured software keyboard no longer clears, rather than the hardware-keyboard cost.
  (`components/layout/MobileSwipeContainer.tsx`, `trackAppHeight`.)

- **An owed successor stays running when its start misses the grace.**
  ADRs 0560 and 0679 keep automatic successor work in In flight across the gap.
  Liveness reports `stalled`; orphan sweeps must not settle that durable intent as idle.
  Boot retries pending starts; keeping logical work active can retain queue capacity.
  Re-flag lost stalled detection or a Stop that leaves the handoff pending, rather than the absence of an expiry.
  (`engine/successor.rs`, `engine/thread_liveness.rs`.)

- **The read judge sees a handoff after its successor starts.**
  The judge reads the ending turn's handoff to interpret its progress report.
  The pending-handoff query answers whether the engine still owes a start.
  Re-flag a past turn leaking into the successor's own read decision.
  (`engine/turn_end/read_decision.rs`, ADR 0761.)

- **Remote-client retirement fails closed when storage cannot be inspected.**
  A rejected worker or cache enumeration does not prove legacy executable state is absent.
  ADR 0723 requires retirement before remote navigation; the trusted entry displays the failure and keeps its completion marker unset.
  Re-flag silent failure or remote navigation despite incomplete retirement, rather than replacing an unknown result with success.
  (`public/remote-client-upgrade.js`, `src/main.tsx`.)

- **Form synchronization uses the API client's request deadlines.**
  Both pending and resolved form reads call `json`, which defaults to a ten-second deadline.
  Holding the form-sync lock across those reads does not introduce an unbounded network fetch.
  Re-flag a read that bypasses `json` or disables its deadline.
  (`api/client/settings.ts`, `api/client/_core.ts`.)

- **Uncertain interactive deliveries persist across reloads intentionally.**
  The approved coordination plan retains uncertain requests rather than silently expiring them.
  Dismissing a page's warning does not acknowledge a possibly unpresented request.
  A new page can show the warning again; explicit Retry or form resolution settles it.
  Re-flag automatic replay or silent loss, rather than retention itself.
  (`store/interactiveDelivery.ts`, ADR 0721.)

Patterns in this codebase that **look like bugs to a fresh reviewer and are
not**. Every entry was flagged by a review agent, then dismissed by reading
the cited source. Review agents (human or LLM) should consult this file
before flagging; re-flagging an entry here requires **new evidence** (the
guard was removed, the contract changed), not re-derivation of the original
suspicion.

Maintenance: when a review dismisses a finding with evidence, add an entry
(pattern-based, not line-number-based — line numbers rot). When a code change
invalidates an entry, delete it in the same commit. Deliberate design *no*s
with deeper rationale live in `docs/adr/`; this file is for the smaller
"looks wrong, isn't" patterns that don't warrant an ADR.

## CLI

- **A plan approval SHA describes the blob at approval time.** The engine
  records that committed blob before the CLI updates its status line.
  A later status-only commit does not retroactively change the event's fact.
  `ChangeApplied.content` records content kind, not an approved-blob equality
  assertion. Re-flag if approval records an uncommitted or different blob.
  (`engine/plan_lifecycle.rs`, `crates/lucidos-cli/src/planned.rs`.)

- **The connection retry window bounds when attempts may start.** A reviewer
  asks for a final attempt after the last backoff reaches the deadline.
  `ConnectRetry` deliberately checks the elapsed time after sleeping, so it
  never starts another attempt once the window expires.
  An attempt already in flight keeps its command's response deadline.
  Re-flag only if a new attempt starts after the window expires.
  (`crates/lucidos-cli/src/http.rs`, `system-knowhow/lucidos-cli.md`.)
- **The Bash kill guard refuses a quoted mention on purpose.** A reviewer
  flags a refused `git commit -m "… pkill -f …"`, or
  `ssh box 'pkill -x a'; tail -f log` where the later `-f` counts as pkill's.
  The guard reads text, resolves every ambiguity toward refusing, and its
  message tells the agent to rephrase. The ps rule likewise refuses
  `ps -p $PID; echo ok | cat; kill $PID`: a later pipe may carry captured
  `ps` output, as in `PS=$(ps aux); echo "$PS" | … | xargs kill`. Re-flag
  only with a real shell parser that keeps every bypass test passing.

  Two narrower fixes were tried and reverted. A hand-made command-position
  check let `pkill -f` through on a later line, behind `timeout 10` or
  `sudo -u root`, and inside `bash -lc`. Seeding the scan with the quote
  state let a stray apostrophe in a comment hide a real `-f`.
  (`crates/lucidos-cli/src/cc_bash_guard.rs`.)

## Repository gates

- **Codegen checks coverage on the test executables that contain its writers.**
  A reviewer asks for freshness-only checks on every test-profile artifact.
  The CLI writer and clap tree share a binary test target; exempting it would
  also exempt source inputs used by the writer.
  `CODEGEN_COMPILE_ONLY` instead lists inspected test fixtures no renderer reads.
  A new fixture fails closed until its role is classified. Re-flag an entry
  that feeds generated output, rather than the deliberate classification gate.

- **The retired-term gate scans tracked working files and fails on missing ones.**
  A reviewer asks it to ignore unstaged deletions and include untracked files.
  Its approved contract is the tracked tree: missing tracked inputs fail closed.
  Stage a deliberate deletion before running the gate.
  Untracked files enter its scope when staged (`scripts/check-retired-terms.sh`).

- **Preserved retired code spellings carry same-line qualifiers.** A reviewer
  asks to replace repeated compatibility markers with path exceptions or enclosing context.
  ADR 0565 requires a qualifier on the mention's line; stored identifiers keep their spelling.
  The markers express that requirement without exempting whole compatibility files.
  Re-flag only if a marker conceals current terminology or a changed identifier.

## Rust engine

- **Review coverage follows the landing branch, not the default branch.**
  External repositories can use `master` or another name, but `KeepExternalBranch`
  skips proposal and Apply (ADR 0001, `external_repo_does_not_propose`).
  Following `origin/HEAD` here can exempt unlanded commits.
  Apply fast-forwards literal `main` and builds its merge worktree from it
  (`change_ops/apply.rs`), so a repository with no local `main` cannot land.
  Other code reads `default_local_branch` only to compare or spawn.
  Re-flag if Apply starts landing on the default branch.

- **A failed coverage probe never hides a later proof.** `walk_from_landing_base`
  records a probe error and keeps walking. It returns the error only when HEAD
  stays uncovered, so a pruned base on an old verdict cannot block a fresh one.
  Re-flag if the walk starts returning on the first probe error.

- **An iteration handoff keeps the review parent.** `start_successor_session`
  starts a new session on the same thread (ADR 0560). `next_review_round`
  counts that parent's rounds across session boundaries. Old `successor_of`
  chains still supply review coverage, not a second parent in the run's rosters.
  Re-flag if handoff starts creating threads again.

- **`now() <> statement_timestamp()` detects an open transaction.** Postgres
  copies the statement timestamp into the transaction start only for an
  implicit transaction. An explicit `BEGIN` and the probe each read the clock,
  at least one client round trip apart. sqlx keeps the ReadyForQuery status
  `pub(crate)`, so no exact client-side check exists. Re-flag if the probe
  leaves the simple protocol, where both reads can share one statement start.
  (`core/pool_release.rs`, `discard_leaked_transactions`.)

- **Git diffstat flags do not run textconv or external diff drivers.**
  `--stat`, `--numstat`, and `--shortstat` compute line counts directly from
  Git blobs without invoking `diff.<driver>.textconv` or `diff.external`, even
  on binary files or with `cachetextconv=true`. Allowing them without
  `--no-ext-diff --no-textconv` in `review_git_reads` is safe. Re-flag if a
  patch or pickaxe flag (`-p`, `--patch`, `-S`, `-G`, `-L`) is allowed
  unfenced.
  (`engine/command_guard.rs`, `review_git_reads`.)

- **A held self-heal does not bypass the failure budget.** Admission spends no
  attempt, but `BuildHost::run_build` exhausts the budget on a named failure.
  Its generation guard prevents a superseded task from changing that budget.
  Re-flag only if a failing current build can bypass that update.
  (`engine/engine_version.rs`, `SelfHealState::request`.)

- **An Apply that joins a running build reports `started`.** The result describes
  its request, including a join, rather than predicting a later follow-up.
  If that follow-up waits, version status exposes the hold beside Ready and
  keeps the finished version's Switch. Historical applied rows must not infer
  their coverage from that workspace-wide hold.
  Re-flag a request held immediately that reports `started`, or a hidden hold.
  (`engine/background_build.rs`, `docs/apply-change-api.md`.)

- **Device-session prechecks fail closed against an older gateway.** Its strict
  request schema refuses `check_only`; this is an explicit error before any mint.
  Falling back would bypass the paired-device refusal that the old gateway lacks.
  Update the gateway before using device sessions with the new engine.
  Re-flag if an unsupported check silently mints or grants authority.
  (`api/workspace_broker.rs`, `lucidos-gateway/src/broker.rs`.)

- **Codex's bounded stop drain can reach its deadline normally.** Neither
  Codex driver promises `OutputEnded` before process-group teardown, so the
  usage receiver can wait its full two seconds. The deadline log describes
  that bound, without claiming a missing flush or lost call. A zero wait
  loses usage when the driver finishes mapping a notification after cancel.
  Re-flag a wait beyond the bound or a capture lost within it.
  (`engine/agent_session/run_session/run.rs`, `record_usage_flushed_at_stop`.)

- **Equal billing attribution can attest fresh evidence.** A reviewer asks to
  deduplicate `CodingAgentBillingObserved` rows when their values match.
  Codex reads account, config and provider evidence before each turn; Claude's
  initialize and status replies are separate observations.
  These passive observations preserve when the CLI supplied the evidence without adding usage.
  Re-flag a repeated row with no new observation, or one counted as usage.
  (`runtime/codex_app_server.rs`, `runtime/claude_code_parse.rs`,
  `engine/agent_session/run_session/run.rs`.)

- **A drained ceiling re-entry does not strand its owed handoff.** A reviewer
  flags its conversion to a generic engine re-entry because the old session's
  ceiling-turn flags no longer apply. The drain follows that session's exit.
  Every new run claim settles its owed ceiling handoff before resolving the
  backend, so the replacement runs the successor rather than the old session.
  Another live run must have passed the same claim gate already.

  Re-flag if orphan replay bypasses that gate or skips its settlement.
  (`engine/agent_session/spawn_claim.rs` `claim_thread_waiting`, pinned by
  `the_claim_settles_the_owed_handoff_before_it_reads_the_backend`.)

- **A closed lane thread's skipped handoff stays pending.** A reviewer asks
  `successor_to_start` to end the stale engine handoff it skips. ADR 0675
  chose to emit nothing: the only enders are a person's or a session's acts,
  and an engine-written withdraw would be misattributed. The cost is one
  skipped start and a log line per boot. Lane threads have no parent, so no
  parent wake reads the handoff.

  Re-flag if a closed lane thread's pending handoff starts a turn, holds a
  parent, or blocks a user action.
  (`engine/successor.rs` `successor_to_start`, ADR 0675.)

- **The agent worktree hook installer skips the worktree config scope.** A
  reviewer asks it to honour a user's own worktree-scoped `core.hooksPath`.
  Lucidos creates these worktrees and owns that scope: every session start
  rewrites it to `.lucidos/git-hooks`, so a user value there cannot persist.
  Remembering one needs a recorded chain path, and that record pinned stale
  targets for good (UA-2327). Re-flag only if Lucidos stops owning the
  worktree's `config.worktree`. (`repo_hooks_path` in
  `crates/lucidos-core/src/engine/git_ops/worktree.rs`.)

- **An agent turn sends through a spend cap hold, a trigger's turn included.**
  A reviewer reports that scheduled trigger turns bypass the hold, since every
  `TurnSlot` declares itself interactive. ADR 0652 gates only background work:
  "the agent's own turns still send". A refused turn costs no tokens and
  probes a raised cap.

  The writer resolves before a file tool writes, also on purpose, so no
  artifact lands without its writer. Re-flag if ADR 0652 changes which callers
  a hold gates. (`crates/lucidos-engine/src/engine/model_call/mod.rs`.)

- **The read-time mask leaves secret-reference credentials out on purpose.**
  A reviewer asks `stored_secret_values` to fail closed whenever a reference
  credential exists, since its resolved value stays unmasked. Resolving runs
  `op` on every read. Failing closed would withhold every event query for any
  user who keeps a reference, so the gap is a known limitation instead.
  Re-flag only with a cheap, cached resolver.
  (`crates/lucidos-engine/src/engine/engine_impl/scripts.rs`.)

- **A beat without usable usage cannot prove it held the context.** The
  keep-alive latch deliberately fails closed when a capture has missing or
  zero input. `held_context` and its SQL form both require positive input
  before comparing the read share (ADR 0581). Excluding those captures would
  re-arm an unproven run. Copy completion logs only reported usage; the next
  tick handles captures without usage. Re-flag only if missing evidence
  permits another beat, or SQL and Rust disagree on the held predicate.

- **A withdrawn input is never read afterwards.** A reviewer reports that a
  child report a take withdrew can still be read, since it stays in the input
  ledger until the take settles. A driver answers `Withdrawn` only for an input
  it dropped: Claude Code confirmed `cancelled: true`, and a Codex driver took
  it out of its own queue. No `InputRead` can name that uuid after the answer,
  so the owed entry waits for `settle_take` alone. Re-flag only if a driver
  answers `Withdrawn` for an input it still holds. (`agent_session/child_reports.rs`,
  `runtime/codex.rs` `answer_withdraw`.)

- **A working-children wait reads its cap odds from `ChildThreadCompleted`
  event waits.** A reviewer reports that the odds never sample a parent
  waiting on working children, so that type never shows any. The type is
  `WaitType::Events` of `ChildThreadCompleted` alone, the same type an event
  wait on that kind has. `DURATIONS_SQL` samples those event waits, so the
  two share one duration list (ADR 0547). Re-flag only if the two types part.
  (`event_wait/keep_alive.rs`, `wait_durations.rs`.)

- **Two engines never write one workspace database at once.** A reviewer
  reports a race between an overlapping old and new engine. One example is the
  gateway telemetry cursor's opt-out flag, cleared by one engine while the
  other sets it. The engine takes the workspace's exclusive owner lock in
  `main.rs` before anything stateful (ADR 0438). So a successor starts only
  once its predecessor has died. Re-flag only a writer outside the engine.

- **No withdraw beats the stranded redelivery, though its lookup runs before
  the spawn.** A reviewer reports that a Remove during the startup tombstones
  a message the early snapshot then redelivers. Such a Remove waits in the run
  loop's withdraw channel, which the loop reads only after the redelivery is
  queued and marked unforwarded. The claim path needs the thread claim, which
  the starting run holds (ADR 0506). Re-flag only if a tombstone path bypasses
  both.

- **An unmeasured context can still offer a fresh session.** `card_shape`
  (`crates/lucidos-cli/src/planned.rs`) needs a readable ladder and
  `can_hand_off`, not a measured `input_tokens` value. At plan approval,
  fresh-session choices are mandatory regardless of the estimate (ADR 0708).
  Other checkpoints retain their intelligence-fit recommendation rules.
  An unreadable reply or blocked handoff keeps the floor.

- **A lane batch's integration branch may carry commits beyond its landing
  merges.** A reviewer reports that the landing check finds each member's
  landing merge anywhere on the first-parent range, so extra or reordered
  commits pass. That is the design: the lane thread's `/harden` fix commits and
  its catch-up merges of `main` sit on that branch, and the batch lands them
  whole (ADR 0463). Revert stays exact, since each `ChangeApplied` names its own
  landing merge. Re-flag only if a member could land without its own landing
  merge. (`landing_lane/integration.rs`.)
- **A mock engine's wake decision asks no model and wakes the parent.** A
  reviewer reports that `asks_no_model` treats the mock selection, which
  reports `ModelSource::ChatModel`, as no measured model, so the gate skips the
  call. That is the intended outcome. Before ADR 0448 the unforced mock
  answered in text, which is no answer, so a mock engine woke every parent
  then too. No test drives the gate on a mock and expects a filed report.
  Re-flag only if one must.
- **Two `wake-when-all-done` children finishing together can both wake the
  parent.** A reviewer reports that each fan-in reads "no batch sibling still
  working" from a post-commit snapshot, so both wake, and asks for an atomic
  claim. The double wake is accepted on purpose: the last terminal to commit
  always wakes, so no wake is ever lost. Two cards on a parent are the
  ordinary multi-child case (ADR 0451). Re-flag only if two batch children can
  both file with neither waking. (`event_bus/parent_callback.rs`.)
- **The gateway already needs `HOME` before it asserts the Lucidos home.** A
  reviewer reports that `lucidos_home::ensure()?` at the top of the gateway's
  `run()` breaks a launch with `LUCIDOS_GATEWAY_DATA` set and `HOME` unset.
  That launch never booted: `run()` also mints the local token with
  `auth::ensure_local_token()?`, which resolves the private entry `local-token` and
  fails fatally without `HOME`. Re-flag only if the token stops living under
  `HOME`. (`lucidos-gateway/src/server.rs`, `lucidos-local-token`.)

- **A Codex input still owed when its driver fails needs no settle.** A
  reviewer reports that an app-server failure (a dead child, a failed
  handshake) emits a failed `Result` without `InputRejected`, so the input
  stays owed forever. But every such path leaves the session loop, and the
  driver then sends `Exited`. `Exited` ends the coding-agent session and drops
  its `InputLedger`, so nothing waits on the input. Only a turn that fails
  while the driver lives on must name its input, and those do. Re-flag only if
  a failure path can return without `Exited`.

- **A trigger fire admitted just before shutdown begins may still start.** A
  reviewer reports a check-to-spawn race in the Thread Queue's shutdown hold:
  `held_for_shutdown` reads false under the state lock, the flag flips during
  `prepare_entry` or the admission emits, and the fire starts anyway. Admission
  under that lock is the boundary on purpose. A fire admitted before shutdown
  is already in flight, and in-flight runs finish (ADR 0429). Re-flag only if
  a fire can be admitted after the flag is set.

- **A call that names no effort runs at the model's default effort.** A
  reviewer reports a call passing `ModelSelection::default()` (a file summary,
  a memory check) with no effort, and expects the provider's default. But
  `RoutingProvider::effort_for_route` fills a missing effort from the model
  row's *default effort*, and sends none only for a model without one
  (ADR 0390). Re-flag only if a missing effort stops meaning that.

- **A side question recomputes its repo directory grants rather than copying
  the session's.** A reviewer reports privilege escalation: an agent edits
  `.claude/settings.json` and its side question gains an `--add-dir`. But a side
  question refuses every tool call (`build_cc_side_question_settings_json`), so
  a directory grants it nothing. And `.claude/` is a Claude Code protected path,
  so the edit itself needs a permission card. The session's own next spawn
  re-reads the file anyway, as Claude Code does in a clone (ADR 0327). Re-flag
  only if side questions gain a tool.

- **Completed sub-thread archiving reads only the thread's own pin.** A reviewer
  reports that it archives a member the drawer lists under Pinned. That is the
  contract: ancestors do not block, and the action runs from the parent's own
  menu. A pinned parent stays open, and so does a sub-thread the user pinned
  itself. Inheriting the root's pin hid the item under every pinned parent.
  (`refuse_completed`, `TriageRow::pinned_itself`.)

- **The archive request resolver hears a descendant settle through its
  ancestor's own events.** A reviewer reports a request stuck on
  `blocking_descendants`, since the resolver only resolves the event's own
  thread and skips unwatched ones. But when a descendant's blocking state
  flips, the bus rebroadcasts each affected ancestor's aggregate. It arrives as
  a `ChildrenCountChanged` thread event on that ancestor (`affected_ancestors`
  in `event_bus/mod.rs`). A watched ancestor re-takes its verdict on it. Re-flag only with a
  blocking change that reaches no ancestor rebroadcast (ADR 0310).

- **`POST /api/v1/threads/:thread_id/archive` gives a caller with no origin
  token the user's reach, as every thread route does.** A reviewer reports an
  agent unsetting its token to escape the shared authority check. That is
  the residual `api/thread_reach.rs` documents under "A caller presenting no
  token keeps its reach": the mutating gate refuses a caller with no credential
  at all (ADR 0169), and the detach and archive routes answer the rest the same
  way. The new route adds no reach the existing archive route did not have.
  Re-flag only with a way to present the token-less credential that the other
  thread routes refuse.

- **The archive authority check spends an Allow once grant before checking
  eligibility.** The shared gate spends at the attempt (ADR 0688). The
  archive cascade can still refuse a running or pinned target. Saved draft
  submission has a separate rule that spends inside acceptance (ADR 0651).
  Re-flag if archive changes its spending contract or hides the refusal.

- **`ThreadQueue::submit` `debug_assert!`s that a spawn is attributed, and that
  panic is the point.** A reviewer reads it as crashing on "supported" shapes,
  since `origin` and `parent_thread_id` are optional on the wire. They are
  optional so an old queued row still deserializes, and boot requeue never goes
  through `submit`. Every live producer stamps an origin or a parent, so the
  assert fires only on a new engine seed that would render Origin "Unknown". A
  release build logs and still spawns. Re-flag only with a live producer that
  legitimately submits neither (ADR 0300).

- **Apply Now's parked-question refusal is a preflight read with no lock, and
  that is enough.** A reviewer reports a race: a question asked between the
  check and the session claim is still overtaken. That window exists only on a
  mid-turn thread. There the UI offers no Apply, and ADR 0233 keeps Apply Now
  for the agent's own use. An apply prompt queued into a running session can
  overtake a later question wherever the check sits, so a lock closes nothing.
  Re-flag only with a path that reaches Apply Now on a non-running thread in
  that window (ADR 0293).

- **An explicit JSON `null` for an optional tool argument means ABSENT, not a
  type error, and that is deliberate.** A reviewer sees
  `None | Some(Value::Null) => <default>` beside a `Some(_) => Err(...)` arm and
  reads the null arm as a hole in the type check. Two handlers in
  `engine/tools/todo.rs` do it: `notes`, where null clears, and `action`, where
  null takes the write default. Several SDKs serialise an omitted optional field
  as null, so refusing it costs a round and buys nothing. The safety argument
  does not apply either: `action` is a verb selector, not an interlock, and what
  a call destroys it says in `todos`. Pinned by
  `a_null_action_is_the_write_default`, and re-flagging needs a NEW argument
  about a field where null and absent genuinely differ.

- **`voice::call` accumulating a caller's turn across several `UserTurnEnded`
  events is the rule, not a missing flush.** A reviewer sees `caller_said_more`
  append where the old code replaced, and reads it as a lost boundary. The
  boundary is deliberate: a persisted caller row is one thing the caller SAID,
  and a provider closes a transcription item for its own reasons. Reading the
  two as the same thing drew seven bubbles for one sentence (ADR 0185). What
  closes a row is the conversation MOVING: the talker saying words, the doer
  being asked, or the call ending.

- **`voice::live::caller_finished` being called on EVERY transcript delta, with
  no "is this the turn's first" gate, is deliberate.** A reviewer proposes
  gating on `talker_words.is_empty()` so a mid-answer delta cannot hand the
  caller's words over twice. It cannot anyway: `caller_finished` empties
  `caller_words` and answers with nothing when it is already empty. The proposed
  gate is worse than redundant, because `TALKER_IDLE` owns `talker_words`: a
  hole over 700 ms inside one answer empties it, and the next delta then re-opens
  a turn and cuts the caller again. Any gate that bound owns puts the caller's
  boundary back on the talker's clock. Pinned by
  `a_nine_hundred_millisecond_hole_in_one_answer_never_cuts_the_caller`.

- **`voice_resident_sections` is the one preference where an empty row and an
  absent row mean opposite things, and `get_preferences` renders `(empty)` on
  purpose.** A reviewer sees the tool listing print `(empty)` and objects: a blank
  collapses to the default for every other Text key, so the word overstates.
  A later reviewer sees `(unset)` and objects that the row exists.

  Both renderings were shipped and reverted once each. `(empty)` is the settled
  one, and it states the STATE rather than the meaning: the row exists and holds
  nothing, which is true of every key. What that state MEANS is per-key, and the
  catalog description is where each key says so. Only this key makes it
  load-bearing: `voice::resident::sections_from` reads an absent row as the three
  defaults and an empty one as no sections.

  `(unset)` is the one spelling that is actually false, because it denies a row
  that exists. A bare blank is the other rejected option: it makes no claim, but
  it is indistinguishable from a key nobody set. Re-flagging needs a second key
  whose empty value is meaningful, which would justify a `PrefSpec` field.

- **A `voice_resident_sections` read error opens the call with NO sections, and
  that is the deliberate direction.** A reviewer sees `enabled_sections` return `vec![]` on `Err` and cites the
  unknown-is-not-a-no rule. Or they note that every other voice key reads
  through a handle's total `read` (`core/preferences.rs`), which turns an
  error into the catalog default.

  Neither direction destroys anything, so that rule does not decide it. The
  choice is between handing the talker context the reader deliberately turned
  off, and one call that knows less. The second is recoverable and visible; the
  first is a silent surprise about what the assistant was told.

  Nothing is hidden either way. `assemble_block` says in words that the call
  opened with no context block and that everything must be looked up. The
  talker is told rather than left guessing, and the log line names the key.

- **A blank `model_voice_talker` falling back to the catalog default removed no
  "disable voice" switch.** A reviewer sees `voice::build::talker_model` treat an
  empty preference as unset and reach for the catalog default. That reads as
  overriding a user who deliberately blanked the key. Codex flagged it as P1.

  There was never such a switch. A preference handle's read collapses a blank
  value to unset for every key (`nonblank` in `core/preferences.rs`), so the preference layer has no
  missing-versus-blank distinction to preserve. `PrefValue::Text` rejects an
  empty value, so the agent cannot write one. Neither the catalog entry nor
  `system-knowhow/preferences.md` calls blanking a disable.

  The documented veto is the provider switch, `provider_enabled_openai`, which
  `provider_for` checks straight after the model. `voice-call-desktop.spec.ts`
  used to blank the model to force a refusal, and flips that switch instead.

  Re-flag if the handle reads grow a missing-versus-blank distinction, or if a doc
  starts describing an empty model as a disable.

- **Permission grants living under `<workspace>/.lucidos/` being agent-writable
  is the recorded non-property, not an escalation this introduced.** A reviewer
  reading `core/grants/mod.rs` correctly observes that an agent with `run_bash`
  can append to the very file gating it. Codex flagged exactly this as P1 on the
  branch that moved the files there.

  ADR 0095 decides it in as many words. Every workspace shares a uid and a
  shell, so there is no containment to be had. The property bought is semantic,
  that no decision binds outside the context it was made in. What `.lucidos/` buys over `data/config/` is narrower and real:
  the *engine's own file tools* refuse it, asserted in
  `the_file_tools_cannot_address_a_permission_grant_file`.

  The move also does not widen the escalation. The command guard classifies an
  out-of-workspace **append** as safe and wanted (`command_judge.rs`). So
  `>> ~/.lucidos/agent-allowed-commands` was ungated before this change, and
  appending is all it takes to add a grant. Only out-of-workspace *destruction*
  was gated, and truncating a grant file removes grants. Re-flag only if the
  design gains a containment claim, or if workspaces start running under
  separate uids.

- **An orphaned build outliving its `build-slot` wrapper is a weighed
  trade-off, not an oversight.** `spawn_child`
  (`lucidos-cli/src/build_slot.rs`) runs the build as a child and holds the
  slot's flock in the parent. So a reviewer correctly observes that killing
  the wrapper alone frees the slot while `cargo` compiles on. Codex flagged
  exactly this on the branch that added it.

  Two things make it narrow. The child deliberately stays in the wrapper's
  process group, so every ordinary kill reaches both: a terminal Ctrl-C, and
  the engine's `BuildProcessGroupGuard` when an explicit Rebuild restarts the
  build. The escape
  needs a deliberate single-pid SIGKILL. The OOM killer will not do it, since
  it picks the largest RSS and the wrapper is tiny.

  The fix a reviewer reaches for is worse. Clear close-on-exec so the child
  inherits the lock, and a leaked grandchild pins that slot until someone
  kills it. That is the stale-holder failure the whole design avoids. Re-flag
  only if the child gains its own process group, or if the wrapper starts
  outliving the build. (ADR 0070 § Consequences.)

- **The recommended cleanup's check-then-remove window is Tier 0's, not a new
  race.** `run_recommended_cleanup` (`worktree_cleanup_recommended.rs`) asks
  `is_finished_worktree`, re-checks only liveness, then removes. Codex flagged
  this as P1: a commit or edit landing in between is force-removed.

  The window is one `git log` long, and Tier 0 has the same one with a DB query
  added. The only writers into a thread worktree are its agent session, a spawn
  and a background task, and `ActiveThreads` is asked right before the removal.
  Reclamation preserves the branch and any commits on it.
  Re-flag if a new writer appears that `ActiveThreads` cannot see.

- **`kill_on_drop(true)` releasing the worktree admin lock without awaiting the
  child is bounded to one syscall, not a live race.** A reviewer reading
  `git_cmd_spawn` (`git_ops/mod.rs`) correctly observes that dropping the
  `output()` future signals SIGKILL and returns. The guard is therefore released
  before the child is reaped. Codex flagged exactly this as P2 on the branch
  that added the lock.

  SIGKILL is not deliverable later. The kernel stops the target at its next
  scheduling point, so at most one already-entered syscall completes and no new
  one starts. Deleting an admin directory takes a readdir, several unlinks and
  an rmdir, so a killed prune cannot finish one. Neither guarded command spawns
  a grandchild that would survive the signal. Prune spawns nothing, and the add
  passes `--no-checkout`, so no `post-checkout` hook runs.

  The fix a reviewer reaches for is worse. Awaiting the exit means replacing
  `cmd.output()` with a hand-rolled spawn, pipe drain and wait. Every git call
  in the engine goes through that helper. Get the drain wrong and a command with
  large output deadlocks on a full pipe. Re-flag if a guarded command starts
  running hooks, or if the residual window is ever observed.

- **`cancel_event_wait`'s `on` ending a whole multi-type subscription is the
  intended reading, not a leak.** `LiveWait::watches` (`event_wait/mod.rs`) is
  an `any` over the `on` list, so a wait armed with `--on A --on B` answers yes
  to both and `cancel --on A` takes the whole row. A reviewer reasonably reads
  that as contradicting the verb's promise to leave other watches alone (Codex
  flagged exactly this on 2026-08-10). It does not: a wait is ONE rendezvous
  with several triggers, spent by the first match, so there is no `B` leg left
  to be woken by once `A` is stood down. Keeping "the rest" would mean
  replacing it with a subscription the caller never armed, and nothing in this
  family mutates a wait: the persisted `EventWaitStarted` IS the wait, and
  there is no update verb. The report is honest about it, because
  `describe_subscriptions` names every event type it ended. Re-flag only if a
  wait stops being one-shot, or if the surface grows a way to narrow one.
  (ADR 0059 § Alternatives; `event_wait/agent_surface.rs`.) One narrowing is
  deliberate: a thread stopping one of several tasks an ENGINE-armed wait
  covers replaces that wait with an engine wait over the rest, keeping its
  watermark. The engine is that wait's caller, so 0059's objection does not
  apply. A model-armed wait still ends whole (ADR 0369;
  `event_wait/background_task.rs` `plan_stand_down`).

- **`graceful_kill_child_process_group`'s SIGTERM→sleep→SIGKILL does NOT race
  pid recycling.** The function (`runtime/spawn_env.rs`) signals a process
  *group* (`-pid`), sleeps the grace, then signals again — and a fresh reviewer
  may worry the pid (= pgid) could be recycled during the `sleep().await` and
  the second signal hit an unrelated group. It can't: every call site gates on
  an unreaped child (`if !child_reaped` in the CC and Codex drivers, `Child::id()`
  in `McpClient::shutdown`). The `tokio::process::Child` handle is held across
  the whole grace, and `child.wait()`/`try_wait()` run only *after* the
  function returns. The group leader (the engine's direct child) therefore
  stays an unreaped zombie for the entire grace, so its pid cannot be recycled
  before the SIGKILL.

  Re-flag only if a caller starts reaping the child before or during the call.
  (`runtime/spawn_env.rs`, `runtime/claude_code.rs`, `mcp/client.rs`.)

- **The API-drop auto-resume cannot reset its own budget, so it cannot loop
  forever.** `api_error_auto_resumes_spent` (`agent_session/resume.rs`) counts
  `ContinuationRequested{auto_resume_after_api_error}` newer than the thread's
  last `MessageReceived` or `ResponseGenerated`, and a reviewer reasonably
  worries that the resume it authorizes injects
  `CONTINUE_RESUME_USER_MESSAGE` into the subprocess and so lands a
  `MessageReceived` that zeroes the count on every pass. It does not: the
  continuation is delivered on the spawn path, not the chat path, and emits
  `ContinuationRequested` → `ContinuationStarted` → `SessionStarted` with no
  `MessageReceived` anywhere (verified against a live
  `auto_recovery_after_hang` sequence, which uses the identical dispatch).
  Consecutive drops therefore accumulate to `MAX_API_ERROR_AUTO_RESUMES` and
  stop. Re-flag only if the continuation dispatch starts emitting a
  `MessageReceived` for its injected text.

- **`starts_with`-guarded byte slicing is boundary-safe.** Sites like the
  Result-flush in `agent_session/run_session/run.rs` slice
  `result_trimmed[buf_trimmed.len()..]` only inside an
  `result_trimmed.starts_with(buf_trimmed)` guard — a byte-exact prefix match
  guarantees the index is a char boundary. Same for indices derived from
  `str::find()` matches (the match start/end of an ASCII needle is always a
  boundary). The "never slice by byte index" rule targets *arithmetic*
  indices, not guard-derived ones.
- **The CC fast-path follow-up send has no TOCTOU, and needs no counter.** In
  `chat/process/run.rs` the session lookup, the `is_live()` check and the
  `msg_tx.send` all run under one `agent_sessions.lock().await`, and the run
  loop's idle decision takes that same lock, so the external watchdog can't
  remove the session mid-sequence and the idle decision can't observe a
  half-sent follow-up. That is also why `msg_rx.len()` is an exact answer to
  "is a follow-up still unread" at the idle decision rather than a sample:
  an unbounded-channel send is synchronous, so under the lock a message that
  was sent is a message that is in the channel. A send that fails put nothing
  anywhere, so there is nothing to roll back. (Until 2026-08-07 the send site
  also bumped a `pending_followups` counter with a rollback arm; the counter
  guessed at what the channel could be asked directly, and the guess broke for
  Claude Code, which merges forwarded inputs into a single Result.)
- **`save_thread` / `unsave_thread` do stamp the actor.** They use
  `EventMeta::with_actor(actor)` on a `BusEvent::Thread` emit —
  `emit_user_system` is for `SystemEvent`s; `BusEvent::Thread` emits are a
  documented exception (`.claude/rules/rust.md` § "Mutating endpoints stamp
  the actor").
- **Command-guard preferences are read once per response, not per tool
  call.** See the comment block at the top of the agentic loop
  (`agentic_loop/run.rs`) — the toggles can't change mid-response.
- **Failed coding-agent turns deliberately do NOT auto-propose changes**
  (ADR 0400). `propose_one_held_back_change` (agent_recovery/has_diff.rs)
  emits `ProposalWithheld { turn_incomplete }` for a thread whose last turn
  did not end `Generated`, never `ChangeProposed`. Such threads recover via
  Continue. An Apply on a failed turn's diff would over-claim (same reasoning
  as ADR 0001). The `unproposed` change state keeps the Diff button visible.
- **Recovery withholds a question-parked thread's unfinished work BEFORE the
  preserve guard: deliberate, not a bypass.** In `recover_orphaned_worktrees`
  (agent_recovery/recovery.rs), `redecide_branch_work(.., finished: false)`
  runs for an actively-running branch before the
  `thread_has_unanswered_question` preserve `continue`. The commits past the
  pending row are half-finished work, so they must never ride an Apply,
  parked question or not. Boot withdraws the row without asking git, then
  withholds the branch's work. `ProposalWithheld` and `ChangeWithdrawn` move no status, so the
  card stays answerable. Re-flag only if the withhold starts landing an event
  from the preserve predicate's exclusion list.
- **Trigger threads run one indexed events-table lookup per persisted
  event** (the `is_top_level` latest-start query in
  `event_bus_projection_thread.rs`). Indexed, `LIMIT 1`, accepted cost.
- **The scheduler subscriber receives per-token events before filtering.**
  Broadcast channels deliver to every subscriber; the
  `is_per_token_streaming` blocklist filters after `recv`. Accepted
  semantics — the expensive work (trigger matching) is what's skipped.

- **`startup_permit` releases by drop on every early return** — the spawn
  semaphore permit acquired in `run_direct_agent` is an `OwnedSemaphorePermit`;
  returning the function (spawn failure, input-send failure) drops it and
  frees the slot. "Permit leak on error path" findings are misreading Rust
  drop semantics; the explicit `drop(permit)` at Init is an *early* release,
  not the only one.
- **The 10-minute hung-subprocess watchdog can fire during a long silent
  LLM thinking phase — for BOTH backends, by design.** CC's thinking deltas
  arrive as `stream_event` frames the parser drops; Codex emits nothing
  between items. Either way no AgentEvent flows, `last_event_at` stalls, and
  a >10-min fully-silent gap fires the watchdog — whose action is a
  `ContinuationRequested` auto-resume, not data loss. Flagging this for one
  backend as a new bug requires showing the OTHER signal (tools in flight,
  is_waiting) would have gated CC differently.
- **The Codex driver always closes a turn with exactly one `Result`** — the
  `!turn_terminal_seen` synthesis after child reap covers every "child died
  without `turn.completed`" shape (OOM, auth failure, partial output), and
  the interrupt path synthesizes its own. Findings claiming "no Result
  reaches the engine if drain parsing fails" miss that the synthesis does
  not depend on drain success. The driver tests pin both paths.
- **`coding_agent` fields on ThreadEvents serialize unconditionally — on
  purpose.** Events are append-only and never re-serialized back into the
  store, so there is no "legacy row round-trip" to keep wire-quiet; an
  explicit `"coding_agent":"claude-code"` on new events is self-describing.
  `coding_agent_kind`'s `skip_serializing_if` is not "the pattern" — every
  other `coding_agent` field (TextStreamed, ToolCalled, Idled, …) serializes
  always, and SessionStarted's matches them.
- **`-c model_reasoning_effort=\"high\"` passes literal quotes on purpose** —
  codex's `-c` parses the value portion as TOML, so the quoted form is a
  TOML string (and codex's documented fallback treats unparseable values as
  raw literals, so both forms work). Not a shell-quoting bug: argv is not
  shell-parsed.
- **Codex `ask_user_question` synthesizes a fresh `codex-q-<uuid>` tool_use_id
  per call on purpose** — an MCP server never sees a stable codex-side
  tool-call id, so there is nothing durable to key crash-recovery on. The
  accepted cost (documented at the synthesis site in
  `mcp_permission_server.rs`): a codex child killed mid-question re-asks on
  resume instead of replaying the persisted answer, so the user may answer
  the same question twice across an engine restart. Don't "fix" by hashing
  the question text — a legitimate repeat of the same question later in the
  session would then silently replay a stale answer.
- **Codex drivers synthesize a failed `Result` only for the IN-FLIGHT turn on
  child death; inputs still queued get none** — deliberate parity between
  the exec and app-server drivers. The engine's post-`Exited` path
  (`finalize_direct_agent` + the safety net) settles the thread terminal,
  and the lifecycle docs already accept that merged/abandoned inputs can
  produce fewer Results than inputs. Emitting per-queued-input failures
  would double-fail turns the engine has already classified.
- **Codex supports `xhigh` and `max` on the models that advertise those tiers.**
  The sample config's shorter vocabulary is not the protocol contract.
  App-server `model/list` verified both. The Codex picker derives tiers from
  `supported_efforts(ChatGptPlan, model)`; `max` requires a named model.
- **The app-server plan mapper's fresh `plan_<n>` ids do NOT fragment the
  timeline vs the exec tracker's stable item id.** A reviewer may claim exec's
  reused `todo_list` item id renders "one evolving card" while the app-server's
  `plan_seq` ids render one card per revision. Both render identically: every
  `CodingAgentToolCalled` unconditionally pushes a NEW step
  (`exchange-render.ts` `pushStep`); the `tool_use_id` is used only to pair the
  matching result onto the first unresolved step. One step per plan revision is
  also exactly how CC's TodoWrite renders (each call is a fresh tool_use_id).
  Unique ids are strictly safer for result pairing. Re-flag only if step
  grouping starts keying dedup on `tool_use_id`.
  (`runtime/codex_app_server_parse.rs`, `store/thread-events/exchange-render.ts`.)
- **Per-manager `reject_path_traversal` wrappers are deliberate, not DRY drift.**
  A reviewer may flag that `core/apps.rs` and `core/artifacts.rs` each carry a
  private `reject_path_traversal` with the same message, and that
  `commit_data_paths_added/removed` in `core/mod.rs` inline the same check —
  proposing one shared `Result`-returning guard. The consolidation point is the
  *predicate*: `core::is_path_traversal` is the single canonical guard (its doc
  says so), and every site funnels through it. The thin wrappers differ by the
  error type their layer needs (`std::io::Error` for apps, `git2::Error` for the
  git-commit helpers); a shared wrapper would force `map_err` gymnastics at half
  the call sites for a 4-line saving. Re-flag only if a wrapper stops delegating
  to `is_path_traversal` (rule drift), or the message needs to change in
  lockstep and copies have actually diverged.
  (`core/mod.rs`, `core/apps.rs`, `core/artifacts.rs`.)

- **The staged-resource resolvers (`LUCIDOS_CLI_BIN`, `LUCIDOS_SDK_DIR`,
  `LUCIDOS_SYSTEM_KNOWHOW_DIR`) deliberately do NOT share an env-or-fallback
  kernel, and `resolve_system_knowhow_dir` hardcodes the `"system-knowhow"`
  basename.** The one exception is `system-knowhow` and `system-widgets`, which
  share `core::shipped_dir::resolve_shipped_dir` because their missing-resource
  policy is the same (warn + None). Reviewers flag both: (1) "third/fourth bespoke
  env-var-else-fallback resolver — extract a shared `resolve_staged_dir`" — but
  the three implement deliberately *different* missing-resource policies (CLI:
  sibling-walk + fail-fast at spawn; SDK: log + serve a stub; system-knowhow:
  warn + None), and whether those policies should converge is the
  separately-tracked silent-degrade-vs-fail-fast question
  (`hardenproj-20260702-sdk-stub-silent-degrade`) — a shared kernel now would
  force-fit divergent contracts. (2) "use `SYSTEM_KNOWHOW_PREFIX` instead of
  the literal" — the `system-knowhow` name is a stable cross-layer contract
  hardcoded equally in shell staging scripts (`RESOURCE_NAMES`,
  `stage_runtime_assemble`), env-pair emitters, docs, and knowhow ids; a
  Rust-side constant covers none of those, so it wouldn't reduce the real
  rename surface. Re-flag only if the policies converge (then extract the
  kernel) or a same-language duplicate pair actually diverges.
  (`core/system_knowhow.rs`, `runtime/lucidos_cli.rs`, `api/sdk.rs`.)

- **The "never leave the thread `running`" settle backstop belongs at the
  CALLER of `run_direct_agent`, not inside it.** Reviewers see per-caller settle
  logic (today `agent_recovery::continue_recovery`, driven from the spawn
  consumer) and propose hoisting it into `run_direct_agent` so every caller
  inherits the floor. Only the caller knows whether it owns the turn: a caller
  whose claim found a live run (`claim_thread_or_refuse`, reporting
  `AGENT_ALREADY_RUNNING_ERROR`) owns nothing, and the `running` projection is
  TRUE. So a caller-side backstop must carve that error out (the `Nothing` arm in
  `continue_recovery`). Re-flag only if a claim stops reporting a live run.
  (`agent_session/spawn_claim.rs`, `agent_recovery/helpers.rs`,
  `engine_impl/construction.rs`.)

- **`STALE_RESUME_ERROR` is returned to the caller rather than retried inside
  `run_session`, and that is not a missing abstraction.** Three callers each
  implement their own stale-resume retry (chat, the merge/apply Tier-2 arm, the
  spawn consumer's continuation) and it looks like copy-paste begging for a
  shared internal retry. The retry *input* is what differs and it is
  caller-specific: chat re-sends the user's message, the continuation re-sends
  `CONTINUE_RESUME_USER_MESSAGE`, the merge path escalates to a fresh Tier-3
  merge session — each with its own reconstruction/prompt shape. A callee-side
  retry would have to guess. What IS shared is the decision, and that is already
  factored out per caller-family. Re-flag only if two callers' retry inputs
  converge. (`agent_session/run_session/run.rs`, `chat/process_cc.rs`,
  `claude_code/merge_session.rs`.)

- **The packaged updater's `let _ = app.emit(PROGRESS_EVENT, …)` is a deliberate
  best-effort, not a swallowed error.** A reviewer will read the discarded
  `Result` in `updater.rs::emit` as the "no hidden errors" rule being broken. It
  isn't, for two reasons that hold at every one of its call sites: a progress
  frame is *telemetry about* an operation, never the operation, so failing an
  update because a webview didn't receive a percentage would invert the
  priority; and the last two frames (`restarting-services`, `relaunching`)
  deliberately race the client teardown — `app.restart()` is next, and by then
  there may be no webview left to receive anything. Every path that can actually
  fail the update still surfaces a `Failed` frame AND returns `Err` to the
  caller's `catch` (`fail()` does both, precisely so the reason survives whichever
  channel dies first). Re-flag only if `emit` gains a caller where delivery is
  load-bearing rather than narrative.

- **`install_app_update_and_restart` calling `run.commit()` BEFORE inspecting the
  download result is ordering, not an oversight.** It looks backwards — why mark a
  run committed before knowing whether it succeeded? Because winning the commit is
  what proves no cancel took the slot, and that is the precondition for the
  `release()` on the error path being *ours* to make. Checking the result first
  would let a failed download call `release()` after a cancel had already returned
  the slot to `Idle` and a replacement run had claimed it — the exact
  whoever-transitions-to-Idle-owns-it hazard `AppUpdateRun::release` documents.
  `commit()` is a pure state transition with no side effect on the bytes, so
  committing a run that then fails costs nothing. Pinned by
  `a_cancel_that_lands_before_the_commit_wins`.

- **Command text surfaced to the user is scrubbed by `redact_postgres_secrets`
  and nothing more, on purpose.** Reviewers see a command embedded in a
  persisted / pushed string and ask for broader credential sanitisation (a
  `curl -H 'Authorization: Bearer …'` would ride through). That one helper is
  the codebase's single boundary scrub for command text, and every surface
  applies exactly it: `ToolCalled.args`, `CommandPermissionRequested.command`,
  and the command-guard trigger-block message
  (`command_permission.rs` `blocked_command_excerpt`). So a new surface showing
  the same command adds no new class of exposure, and a scrubber narrowed to
  one call site would read as a guarantee the others don't keep. The
  block message additionally orders the excerpt LAST so an OS push preview
  shows the summary and the remedy rather than raw command text. Re-flag only
  as a change to `core::redact_postgres_secrets` itself, applied at every
  surface at once.
  (`crates/lucidos-core/src/core/mod.rs`,
  `crates/lucidos-guard/src/engine/command_permission.rs`.)

- **The legacy `tailscale serve` form omits `--bg` deliberately, and the
  asymmetry with the current form is the point.** In `serve_arg_forms`
  (`crates/lucidos-app/src/mobile.rs`) the current form is
  `serve --bg --https=443 <target>` and the fallback is `serve https / <target>`
  with no `--bg`. A reviewer (Codex flagged this P1) may read the missing flag as
  an oversight that leaves the fallback running in the foreground under an
  unbounded `output()`. The flag genuinely does not exist on the CLIs the
  fallback targets: Tailscale's 1.52 rework **inverted** the default, and before
  it `serve` wrote persistent config with no foreground concept and no `--bg`, so
  adding the flag would break exactly the pre-1.52 installs the fallback is for.
  The foreground hazard is real but belongs to a different population, a CLI
  between 1.52 and the removal of the old syntax, which parses the positional
  form AND defaults to foreground. That is handled by the deadline in
  `run_serve_attempt` (`SERVE_TIMEOUT`), not by the flag. Re-flag only with
  evidence that a pre-1.52 CLI accepted `--bg`, or that the deadline was removed.
  (`crates/lucidos-app/src/mobile.rs`.)

- **`ProvisionError`'s `From<BoxError>` defaulting every unclassified
  provisioning failure to `Transient` is the deliberate direction, not a silent
  default.** A reviewer reading `crates/lucidos-gateway-storage/src/postgres.rs` sees a
  blanket conversion that assigns a *meaning* (retryable) to an error nobody
  classified, and CLAUDE.md's "No Silent Defaults" rule looks like it applies.
  The asymmetry is the point, and it is ADR-recorded (0014, 2026-08-03): the two
  wrong answers cost wildly different amounts. A wrong `Transient` spends a
  bounded, backed-off retry budget (~2 minutes) and then latches with the same
  message it would have shown immediately. A wrong `Terminal` makes the
  workspace unopenable for the lifetime of the gateway process, which is the
  2026-08-03 bug this typing exists to fix: one `docker run` failure during a
  login race killed both autostart workspaces until the user intervened. The
  default also has to be the safe one for the classification to be extendable at
  all, since an unvisited `?` inherits it. Re-flag only if the retry stops being
  bounded, or with a specific failure that is provably unfixable and still
  arrives through the default rather than through an explicit
  `ProvisionError::terminal`. (`crates/lucidos-gateway-storage/src/postgres.rs`,
  `crates/lucidos-gateway/src/server.rs::provision_failure_action`.)

- **`CredentialStore::get` and `find_by_url` excluding `oauth_client` is the
  contract, not a missed row.** Both carry `AND auth_type <> 'oauth_client'`, and
  a fresh reviewer reads that as a lookup that can silently miss a credential the
  user configured. It is deliberate and load-bearing in two directions. Since
  `20260805134838_drop_credential_name_prefixes_use_auth_type.sql`, `oauth_client`
  is the ONE type permitted to shadow a `service_name` (partial unique index), so
  an unfiltered bare-name `get` would return either row arbitrarily, and the five
  bare-name readers all want the other one: the provider keys in
  `llm/provider_build.rs` (`anthropic`, `openai`, `openrouter`, `xai`, `local`) and the
  `apis.json` resolvers. And an OAuth client registration's `auth_value` is a
  `{client_id, client_secret, ...}` JSON blob that is never a usable auth header,
  so `find_by_url` handing one to an outbound request could only leak the secret
  and fail the call. Callers that genuinely want one say so:
  `get_oauth_client` / `get_typed`, and `fetch_required_credential`'s explicit
  second attempt for an `apis.json` entry that names one. Re-flag only if the
  partial index is dropped (making names globally unique again) or if a bare-name
  caller appears that legitimately wants the registration. (`core/credentials.rs`,
  `api/proxy.rs::fetch_required_credential`.)

- **The prefix migration renaming a duplicate to `<name> (unreachable
  duplicate)` is not data loss, and not arbitrary.** Reviewers ask why it does
  not simply leave a colliding pair alone, the way the migration it supersedes
  did. Because leaving it alone INVERTS which row is live: before the migration
  every OAuth read resolves `oauth:<provider>`, so the prefixed row is the live
  registration and the bare one is unreachable by every code path; stranding the
  pair would hand the bare name to the dead row and break refresh on the working
  connection. Stranding is only acceptable when it preserves the status quo. The
  dead row is renamed rather than deleted because a migration must not destroy a
  secret the user typed, and the rename always happens (an occupied archival name
  falls back to a primary-key-suffixed one) because skipping it reintroduces the
  inversion. Re-flag only with a case where the bare row is provably the live
  one. (`migrations/20260805134838_drop_credential_name_prefixes_use_auth_type.sql`.)

- **`normalized_head` stripping an unmatched quote is a deliberate over-block,
  not a false-positive bug.** It trims quote characters off both ends of the
  head token independently, so the head of `'rm -rf /'` (whitespace-split to
  `'rm`) normalizes to `rm` and the command hard-blocks, even though a shell
  would look for a single executable literally named `rm -rf /` and report
  "command not found". A reviewer reasonably proposes stripping quotes only when
  both ends match. That is declined: the over-block costs nothing, because the
  only commands it catches are ones that cannot run either way, while tightening
  the rule is the direction that can LOSE a catastrophic detection, and this
  function is used exclusively by the two danger scans (`segment_is_safe`
  deliberately does not call it). Re-flag only with a legitimate command that a
  shell really executes and this refuses. (`engine/command_guard.rs`.)

- **`AbortCause::is_transient()` and the `paused` status verdict answer
  DIFFERENT questions and are supposed to disagree.** `RecoveryAfterRestart` is
  transient yet settles the thread at `failed`, which reads as a contradiction:
  two predicates over the same enum, three lines apart, splitting it different
  ways. Declined, and the split is the fix rather than the bug (2026-08-06).
  `is_transient` asks whether a fresh `SessionStarted` is expected, so the
  parent's `active_children_count` must not decrement; it has no actor axis and
  therefore cannot tell the user's own *Switch to new version* from a crash
  sweep. The verdict asks whether anyone is coming back for this turn, which
  ONLY the actor answers, so it keys on `promises_auto_resume` (cause
  `EngineShutdown` **and** a device actor). Keying the verdict on transience is
  what made a crash, and the boot floor handing the Continue button *back*, both
  wear the reassuring pause glyph. The apparent loose end, a transient abort that
  skips the parent decrement while the child reads `failed`, is closed elsewhere:
  `active_thread_statuses()` counts neither `paused` nor `failed`, so the boot
  `rebuild_children_counts` reconciles the parent either way. Re-flag only
  if `is_transient` gains an actor axis, or if a caller starts deriving a
  user-visible status from it again.
  (`crates/lucidos-core/src/engine/thread_events/cause.rs`.)

- **`sole_branch_containing` requires no rename evidence, and that is not the
  same laxity as branch adoption's.** The Diff view's worktree-is-gone fallback
  (`api/repositories.rs::resolve_recorded_branch`) locates a thread's work by
  asking which branch contains its last known commit, and a reviewer reasonably
  objects that a sibling cut from the tracked branch before the tracked ref was
  deleted also contains it, so the diff could show commits the thread never
  made. True, and deliberate. The comparison to make is not with *branch
  adoption* (`try_adopt_branch_at_idle`, which demands a reflog rename record
  because it retargets a whole session, including where a later Discard would
  point its `branch -D`) but with the path this fallback stands in for:
  `diff_via_worktree` diffs `base...HEAD` of whatever the worktree sits on and
  has exactly the same property. Demanding more in the fallback would make the
  two disagree about the same repository, and would answer the ordinary
  `git checkout -b`-then-delete case with "no diff" rather than the diff sitting
  right there. It is read-only, the response names the branch it resolved, and
  several candidates already refuse rather than guess. Re-flag only if this
  starts feeding a write (an apply, a branch delete, a change row).
  (`crates/lucidos-core/src/engine/git_ops/commits.rs`,
  `crates/lucidos-api/src/api/repositories.rs`.)

- **`in_flight_request_event_id` locks the `active_threads` `std::sync::Mutex`
  in a function that then `.await`s.** Reviews read that as a guard held across
  a suspension point, which on a `std` mutex would block the executor thread and
  can deadlock. It is not held: the guard is a temporary in the initializer of a
  `let`, so it drops at that statement's semicolon, and the value it yields
  (`Option<Uuid>`) is `Copy` and borrows nothing. The `.await` is in the `None`
  arm of the `match` that follows. The borrow checker enforces this rather than
  convention: binding the `&ThreadHandle` instead would fail to compile at the
  `.await`. The same shape is why the nested `handle.request_event_id.lock()`
  inside the `and_then` is safe, and the lock order (`active_threads` outer, the
  per-handle anchor inner) is the only order any caller uses, since the anchor is
  reachable only through the map. Re-flag only if the recorded value stops being
  `Copy`, or if a guard is bound to a named variable that outlives the statement.
  (`crates/lucidos-engine/src/engine/mod.rs` `in_flight_request_event_id`,
  `record_request_event_id`.)

- **The cron never-fires guard SHOULD reject a schedule whose next match is past
  the crate's year-2100 horizon.** `validate_cron_expressions`
  (`engine/tools/scheduler.rs`) rejects an expression when
  `Schedule::upcoming(tz).next()` is `None`, and a reviewer reasonably objects
  that `cron`'s `Years` unit stops at 2100, so near that boundary the iterator
  exhausts for schedules that are calendar-satisfiable (e.g. `0 0 9 29 2 *`
  queried after Feb 2096, since 2100 is not a leap year) and the guard calls them
  impossible. The objection is factually right about the horizon and wrong about
  the consequence: **the scheduler consults the same oracle**. `run_task_loop`
  (`scheduler/task_runner.rs`) calls `next_occurrence_multi` each pass and returns
  `Ok("no more occurrences")` on `None`, and `TriggerConfig::next_run` reports
  nothing upcoming. So a horizon-blocked trigger genuinely does not fire under
  this engine, and accepting it would recreate precisely the silent non-firing
  the guard exists to eliminate. Rejecting keeps guard and runtime in agreement,
  which is the property that matters; the fallback diagnosis names the horizon
  (`CRON_SEARCH_HORIZON_YEAR`) so the message is not a dead end. Re-flag only if
  the runner stops using `upcoming()` (e.g. gains its own unbounded search), or
  if the crate's year bound is lifted, at which point the two move together
  anyway. (Raised by a Codex review on 2026-08-07.)

- **A `data/`-relative path helper that splits on `/` alone is NOT a Windows
  bug, because there is no Windows build.** Reviews flag any path predicate or
  splitter that assumes a forward slash (`is_vendored_path` in
  `core/artifacts.rs` is the current example) on the theory that
  `Path::to_string_lossy` would yield `\` separators on Windows and the check
  would silently pass everything. Lucidos ships two shapes, the macOS
  `.app`/`.dmg` and the headless tarball for macOS + Linux; `install.sh`
  refuses any OS other than Darwin or Linux and no release carries a `.msi`
  (`CLAUDE.md` § One-Click Install). Every producer of these strings is
  `list_searchable_data_files`, which builds them as
  `format!("{prefix}/{rel}")` on a Unix host. A stray `\`-normalizing call
  elsewhere (`knowhow::id_from_path`) is historical, not evidence of support.
  Re-flag only if a Windows target lands, at which point the fix is one
  normalization at the walk, not per-predicate. (`core/artifacts.rs`,
  `engine/chat/process/workspace_prompt_footprint.rs`.)

- **Binding an `i64` into `make_interval(secs => $n)` is correct, not a
  reinterpreted float.** `make_interval` declares `secs` as `double precision`,
  so the event-wait window queries look like they hand Postgres eight bytes of
  int8 to read as a float, which would collapse a 180-second window to a
  denormal near zero and silently empty it. Flagged that way by a Codex review
  on 2026-08-07. It is not what happens: sqlx declares the parameter's type in
  `Parse` from the bound Rust type, so Postgres resolves
  `make_interval(secs => int8)` and applies the standard implicit int8 to
  float8 cast to the *value*. There is no bit reinterpretation across a
  declared type boundary. Measured directly through sqlx's binary protocol:
  `SELECT EXTRACT(EPOCH FROM make_interval(secs => $1))` with an `i64` 180
  returns exactly 180. `the_lookback_window_is_measured_by_the_database_clock`
  is also two-sided on this by construction, since it puts one row 120s back
  and one 240s back and demands exactly the first: a zero interval would
  return neither and an oversized one both. Re-flag only with evidence that
  sqlx stopped sending the parameter type, which would show up as that test
  failing rather than as a reading of the SQL.
  (`engine/event_wait/mod.rs`, `engine/event_wait/register.rs`, ADR 0053.)

- **`tool_arg_entity_repair` decoding the same key for one tool and not
  another is the design, not an inconsistency.** A reviewer sees `name`
  rewritten for `trigger_groups` and untouched for `proxy_request`, or
  `summary` rewritten inside an `emit_event` payload while its sibling `name`
  is not, and reads the asymmetry as an oversight. The allow-list is scoped per
  TOOL precisely because the same word is prose in one schema and an identifier
  in another: a trigger group's `name` is its label, `proxy_request`'s resolves
  an entry in `data/config/apis.json`, and `env_vars`' is a variable name. A
  tool with no row is declined whole, which is also how every third-party
  `mcp__<server>__<tool>` is handled: by never having claimed to know its
  schema, rather than by a special case. Entries are **full paths from the
  argument root**, not leaf keys, so there is no exclusion list to check
  against and no "but a nested X also matches" gap: `new_value.message`,
  `env.name`, `on.condition.name` and `payload.details.summary` are simply not
  the listed paths. An array index is not a path segment, so
  `questions.options.label` covers every option. Re-flag only with a listed
  (tool, path) pair whose value is demonstrably an identifier or opaque data
  rather than prose the user reads.
  (`engine/tool_arg_entity_repair.rs`, `docs/temporary-measures.md` §2.)

- **The merge-ownership guard letting an apply through during the Tier-2 /
  Tier-3 startup window cannot move `main`** (2026-08-11, Codex). Those tiers
  open the `MergeConflictDetected` pairing inside their spawned task, before
  `run_direct_agent` registers the session, so for a moment
  `decide_merge_ownership` sees an open pairing with no resolver named and
  returns `CallerMayMerge`. That reads as the guard's whole premise leaking. It
  does not merge anything: arriving at a resolution at all means
  `catchup_and_ff_to_main` ALREADY failed on this branch, and in that window
  nothing has merged yet, so a concurrent apply's ff fails identically and it
  spawns another merge attempt rather than advancing `main`. The alternative,
  an in-memory claim held across the spawn, is the wedging shape ADR 0060
  rejects by name. Tier 1 has no window at all: it binds the session before it
  opens the pairing. Re-flag only with a path where the ff can SUCCEED between
  the pairing emit and session registration.
  (`engine/change_ops/mod.rs`, `engine/change_ops/apply.rs`, ADR 0060.)

- **`BACKGROUND_PROCESS_RULE`'s `${TMPDIR:-/tmp}/$(basename "$PWD").log` example
  is unique per session, not a shared path** (2026-08-13, Codex). The rule tells the agent
  to redirect a chatty command's output so a long log never floods its context,
  and builds the example path from the worktree's basename. A `/tmp` name reads as
  collision-prone across concurrent sessions. It is not: the engine prompt
  reaches only engine-spawned sessions, and every one runs in
  `deterministic_worktree_path`'s `thread-<short_thread_id>` directory, whose
  collision namespace is `(workspace, thread)`. It deliberately does NOT use the
  worktree-local `.lucidos/` that `/harden` and the `run-e2e` skill write to:
  those are Lucidos-checkout-only, while four of the seven prompt flavors run in
  an external repo or an app worktree, where an untracked `.lucidos/` log would
  dirty someone else's tree. Re-flag only if worktrees stop being named per
  thread. (`agent_session/prompts.rs`, `agent_session/resume.rs`.)

- **A `continue` in the agentic loop's no-tool-calls branch cannot burn the
  tool-call cap** (2026-08-13, Codex). Flagged against the *wake check*. The
  worry is a turn that has just exhausted `max_tool_calls` losing its final
  answer. The forced round would hit the cap check and return the generic cap
  message, with no model call behind it.

  It cannot happen, and the reason is where the counter moves.
  `tool_calls_made += 1` fires at exactly one site, inside the tool-execution
  path of the NON-empty branch. So the empty branch is entered holding whatever
  count the top of that round held. That count already passed
  `tool_calls_made >= max_tool_calls`, or the loop would have returned before
  the model was called at all.

  The forced round therefore sees the same count and is not capped. The round
  backstop is not a route either: it is `max_tool_calls + NON_TOOL_ROUND_SLACK`,
  and the slack is 100, sized for exactly this class of non-tool `continue`.
  Re-flag only if the empty branch starts advancing `tool_calls_made`, or if the
  slack is removed. (`engine/agentic_loop/run.rs`, `NON_TOOL_ROUND_SLACK` in
  `helpers.rs`.)

- **The branch-create retry reusing one worktree path cannot strand itself on a
  leftover directory** (2026-08-13). `FreshBranch::create_worktree`
  (`agent_session/spawn.rs`) loops on the same `wt_path`, re-deriving only the
  branch name. A reviewer reasonably asks what happens if the losing
  `git worktree add -b` left the directory behind: the next attempt would fail
  on "path already exists", which `branch_name_is_taken` deliberately does not
  match, so the spawn would die with a confusing error.

  Git does not leave it. A name-taken failure aborts before the directory
  exists, verified directly against git 2.50.1. It is also exercised by
  `a_lost_branch_race_retries_until_it_wins`, where one task retried six times
  at one path and succeeded. Do not "fix" this by clearing the directory inside
  the loop: that puts a destructive call on a retry path, against the
  failure-path cleanup rule, to no purpose. Re-flag only with a git version
  that leaves the path behind on a name-taken abort.
  (`agent_session/spawn.rs`, `git_ops/branch_name.rs`.)

- **A Stop that cancel-stamps a question and hits `SESSION_ALREADY_WAITING`
  cannot strand the row at `running`** (2026-08-16). `claude_code_stop`
  (`api/claude_code.rs`) resolves the pending card first, and
  `UserQuestionAnswered` moves the projection to `running` whatever the answer
  kind. `interrupt_agent` then returns that `Err` for an idle session, without
  settling. A reviewer reasonably reads a permanent `running` row out of the
  pair.

  The state it needs is unreachable. A pending card means the asking call is
  still blocked, in the PreToolUse hook for Claude Code or the MCP call for
  Codex. That block is what stops the turn completing, so the session cannot be
  `is_waiting`. Every other route resolves the card first, a follow-up
  superseding it and the preserve contract withholding Continue from a
  question-parked thread. Re-flag only if a backend gains a way to finish a turn
  with its question call still open.
  (`api/claude_code.rs`, `engine/claude_code/control.rs`,
  `engine/agent_question.rs`.)

- **An error path that abandons an `McpClient` without calling `shutdown` still
  kills the server process.** A reviewer reads a bare `return Err(...)` in
  `connect`, `handshake` or `discover_tools`. Noting that
  `tokio::process::Child` does not kill on drop by default, they conclude the
  spawned server is orphaned. Codex flagged exactly this on the branch that
  made a failed `tools/list` fail the connect.

  `impl Drop for McpClient` SIGKILLs the server's whole process group, so every
  abandoned client takes its descendants with it. Tokio's orphan reaper then
  collects the server. That is
  the whole reason `shutdown` exists as a separate method: it is the *graceful*
  path, which also waits, not the only path that kills. Pinned by
  `a_failed_tools_list_is_a_start_failure_not_an_empty_server`, which blocks on
  the stub process actually exiting.

  Re-flag if the `Drop` impl is removed, or if a field is added that must be
  torn down in an order `Drop` does not give.
  (`crates/lucidos-mcp/src/mcp/client.rs`.)

- **The rename shipped no alias, no doc line and no migration, and that is the
  decision.** `WorkingUnderstandingWritten` and `ContextKeptOpen` replaced
  `ScratchpadWritten` and `ContextKept`. Neither carries a `serde(alias)`, a
  `LEGACY_TYPE_NAME_ALIASES` entry, or a `Legacy alias:` line in
  `thread-events.md`. Codex read the missing reader as an upgrade dropping every
  thread's notes.

  There are no rows to read. The mode has only ever run in the maintainer's own
  eval, whose workspaces are disposable, so no workspace holds either row.
  Aliases for rows that do not exist are dead code.

  The `Legacy alias:` line went with the alias, on purpose.
  `.claude/rules/system-knowhow.md` requires that exact form for the
  workspace-audit **retired-event-name check**. Keeping it would claim the
  engine still reads the old name, which no code does. The cost is named and
  accepted: the audit cannot tell a dead `ScratchpadWritten` subscription from a
  workspace domain event.

  The renamed **preference key** is the same finding wearing a second face,
  and Codex flagged that one too. `self_curated_context_mode` reads nothing
  written under `context_mode_experimental`, the name it replaced, and there is
  no migration. There is no stored value to carry forward. Only the eval ever
  set it, and each run writes its own rows. The two schedule keys beside it are
  new, so they have no predecessor at all.

  Re-flag if the mode ships on by default, or if a workspace is found holding
  either row: a reader would then be back-compat rather than dead code. The
  same reasoning covers `ContextKeptOpen` and the retired keys.
  (`crates/lucidos-chat/src/engine/chat/process/working_understanding.rs`,
  `crates/lucidos-core/src/core/preferences.rs`,
  `system-knowhow/thread-events.md`,
  `docs/plans/2026-08-24-self-curated-context-mode-engine-half.md`.)

- **The working understanding's `[TODO]` parse accepts `waiting` and
  `abandoned`, which `todo_write` refuses, and that asymmetry is the design.** A
  reviewer finds `todo_write_impl` rejecting both statuses from the LLM with a
  stated reason, then finds `parse_todo_line` mapping the same two words
  straight into `TodoItem.status`. It reads as a guard the new write path
  dropped. Two review angles raised it independently.

  The two paths are not the same act. A tool call is the model ASSERTING a
  status. The `[TODO]` heading is the model rewriting a list the engine just
  rendered TO it, and the render prints those two words on purpose: ADR 0109's
  amendment says re-entry is exactly when what became of an item matters most.
  Refusing the word would drop the whole line, so the item would vanish from
  the list rather than keep its state.

  The plan settles the syntax in as many words: the two engine-written statuses
  "take the same shape with a word in the bracket, so one rule covers all five
  marks". The residual is that a model can assert one fresh. It costs one round
  of a wrong mark in the prompt bar, and the next write corrects it, because the
  checklist is replace-whole.

  Re-flag with evidence that a model asserts one unprompted, or if the render
  ever stops echoing the engine's word: the round-trip is the whole reason the
  parse accepts it.
  (`crates/lucidos-chat/src/engine/chat/process/working_understanding.rs`,
  `crates/lucidos-tools/src/engine/tools/todo.rs`,
  `docs/plans/2026-08-24-self-curated-context-mode-engine-half.md`.)

- **`segment_heads` and `segment_heads_as_written` resolve the same token two
  different ways ON PURPOSE, and merging them reopens a bypass.** A reviewer
  reads the pair as copy-paste drift: one basenames the head, the sibling right
  beside it does not, and both walk the same segments. The obvious cleanup is
  to keep one.

  They sit on opposite sides of the grant lane. `segment_heads` DERIVES what an
  "Always allow" click stores, and basenaming is right there: `/usr/bin/git
  push` should store `git`. `segment_heads_as_written` is what a stored grant
  is MATCHED against, and basenaming is wrong there: it would let `Bash(ls:*)`
  cover `data/bin/ls`, a binary the agent writes in-workspace with an ordinary
  Safe write and then runs with no card. The Safe fast path refuses a
  path-qualified head for exactly that reason
  (`a_path_qualified_head_never_settles_safe`).

  The asymmetry has a visible cost, and it is not a bug either: a grant stored
  from `/usr/bin/aws …` covers a later bare `aws …` and not a later
  `/usr/bin/aws …`. The grant file header says so.

  Re-flag only with evidence that the matching side can basename safely.
  Pinned by `matching_reads_the_head_as_written_while_derivation_basenames_it`
  and `a_stored_grant_never_covers_a_path_qualified_head`.
  (`crates/lucidos-guard/src/engine/command_guard.rs`.)

- **The Python import proof checks a module's name, not where it resolves.**
  A workspace file named like an allowlisted module (`json.py`) shadows the
  standard library, and the guard still settles `import json` as Safe. That is
  not a regression: before the allowlist every import settled Safe. The guard
  aims at screwups and does not stop deliberate evasion (ADR 0002), and a
  shadowing module is one.

  Re-flag only with evidence that ordinary workspaces hold such files.
  (`PY_COMPUTE_IMPORTS` in `crates/lucidos-guard/src/engine/command_guard.rs`.)

- **`reset_worktree_and_idle` resetting to a literal `main` is deliberate, not
  a missed default-branch resolution.** A reviewer sees `default_local_branch`
  used elsewhere in the same file. The literal then reads as an oversight that
  breaks an external repo defaulting to `master`. A 2026-08 hardening round
  changed it and had to change it back.

  The apply pipeline that runs immediately before it publishes to `main`:
  `catchup_and_ff_to_main` and `ff_main_to_branch` both take the literal. Resolving
  the real default here makes the reset base disagree with where the work
  landed. On a repo carrying both `main` and a different `origin/HEAD`, the
  reset then rewinds the session branch off the applied commits. A wrong base
  is worse than a stale one, because this call moves a branch ref and then runs
  `clean -fd`.

  The whole family moves together or not at all:
  `reset_worktree_to_main_after_apply`, `reset_worktree_to_main_after_discard`,
  `settle_discarded_branch`'s `git branch -f`, and the merge helpers. That is
  tracked as `harden-hardcoded-main-branch-in-change-ops`. Re-flag only as part
  of migrating all of them, never one site.
  (`crates/lucidos-agent-session/src/engine/agent_session/apply_now.rs`.)

- **`git_failure_reason` sitting beside `git_ran_ok` is not duplication to
  collapse.** The two match the same three arms and differ only in keeping
  stdout, so a reuse pass flags one as redundant.

  Stdout is the whole point. `git commit` announces "nothing to commit" there
  rather than on stderr, and `stage_and_commit_logged` has to tell that
  expected case apart from a real failure. `git_ran_ok` discards stdout by
  design, because a mutating call's caller wants the error and nothing else.
  Merging them hands every `git_ran_ok` caller a message with git's chatter in
  it. Re-flag only if the "nothing to commit" discrimination moves elsewhere.
  (`crates/lucidos-core/src/engine/git_ops/commits.rs`,
  `crates/lucidos-core/src/engine/git_ops/mod.rs`.)

- **An unauthenticated caller writing `last_refused_at` is the point of the
  column, not an unguarded write.** `POST /webhooks/:id/deliver` is public by
  construction, so a reviewer reads `stamp_refused` as letting anybody on the
  internet write the `webhooks` table. A refusal nobody records is the
  eight-hour silent outage the ingress work exists to catch. The whole value of
  the column is that it separates arrived and was turned away from never
  arrived.

  The write is narrow. It updates two columns on one existing row, never an
  insert, so there is nothing to grow. The reason string is engine-authored,
  from `verify`'s refusal enum plus two literals, and never carries sender
  bytes. The probe's own refusal is skipped by `is_probe_token`, so a healthy
  workspace does not stamp itself every 15 minutes. A stamp that fails is logged
  and dropped, because a lost observation must never fail a delivery that
  already verified.

  The flood cost is bounded and accepted. An unsigned POST already costs a row
  read and an HMAC verify. The stamp adds one UPDATE to a request that already
  hit the database. Re-flag only if the reason string starts carrying
  sender-supplied text, or if the stamp becomes an insert.
  (`crates/lucidos-api/src/api/webhooks.rs`,
  `crates/lucidos-core/src/core/webhooks.rs`, ADR 0143.)

- **The refusal stamp deliberately emits no event, so a live page does not learn
  about a refusal until it refetches.** `webhooksVersion` bumps on
  `WebhookCreated`, `WebhookUpdated` and `WebhookDeleted` only
  (`entityReferences.ts`). A reviewer sees the new timestamps sitting outside
  that set and proposes a fourth frame for the stamp.

  It would hand an unauthenticated caller an event-emission primitive. Anybody
  who can reach the funnel could append to the events table on demand, and every
  SSE client and every trigger would see it.

  The stamps are forensics, read when somebody goes looking, and the page
  refetches when it opens. The live signal for a dead ingress is the scheduler's
  own declaration, which no caller can provoke. Re-flag only if the stamp moves
  behind authentication, or if a live refusal counter becomes a stated
  requirement. (`crates/lucidos-app/src/store/actions/entityReferences.ts`,
  `crates/lucidos-api/src/api/webhooks.rs`, ADR 0143.)

- **`AuthType::Secret` stays in the `CRED_*` fan-out, unlike `oauth_client`.** A
  reviewer reads the one exclusion in `named_credential_env_vars` and proposes a
  second. A webhook signing secret has exactly one reader, `verify`, which reads
  the table. So the `oauth_client` reasoning looks to apply: broadcast into
  every `run_bash` / `run_python` / scheduled script for no reader.

  The premise is wrong for this type. `secret` is deliberately GENERIC, a shared
  secret with no transport role, and a webhook signing secret is only its first
  user. Reading one as `CRED_<NAME>` from a script is the ordinary reason to
  save it. Excluding it would make a credential the user saved go missing with
  no error. That is the failure the same module's doc comment names, when it
  explains why `credential_env_vars_for` filters nothing.

  The webhook half of the exposure is also not new: before this type existed the
  same secret was saved as `api_key`, which is in the fan-out too. Re-flag only
  if `secret` stops being general (a webhook-only type would take the
  `oauth_client` treatment), or if the fan-out itself moves to an opt-in.
  (`crates/lucidos-core/src/core/credentials.rs`.)

- **A quoted engine log line carries TWO labels, and the `log!` string is only
  the second.** A reviewer compares a log line quoted in a doc or an ADR against
  the `crate::log!` call and reports a mismatch: the doc says
  `[browser_origin] refused …` while the code writes `"[API] refused …"`. The
  conclusion is that nobody can grep for the quoted prefix.

  Both are real and both are printed. The engine's `log!` prepends
  `module_label(module_path!())` (`crates/lucidos-engine/src/lib.rs`), whose
  default arm is the module's own last segment. So `api::browser_origin` emits
  `[browser_origin]`, and the message's own `[API]` follows it. The full line is
  `<stamp> [pid:N] [browser_origin] [API] refused …`, and a grep for either
  prefix finds it.

  Re-flag only where the quoted label matches NEITHER the module segment (after
  `module_label`'s rename table) nor the message string.

- **`json!({ key_variable: value })` uses the variable's VALUE as the key, not
  the literal identifier.** A reviewer reads `json!({ arg: {…} })` beside
  `json!([arg])` and concludes the property is literally named `arg` while
  `required` names `reason`. Under `additionalProperties: false` that would be a
  schema the model cannot satisfy, so it reads as a feature-killing bug.

  `serde_json`'s `json!` evaluates an object key expression rather than
  stringifying it, so both sides get the same name. Asserted rather than argued:
  `the_asking_and_answering_tools_each_take_one_required_argument` checks the
  property BY NAME against `required` and reads its `type`.

  Re-flag if that assertion is weakened back to a bare `properties.len() == 1`,
  which is the shape that let the doubt stand.

- **The three `resolve_*_permission` lane functions are near-identical on
  purpose, and a shared generic would be the wrong seam.** A reviewer counts
  three ~35-line bodies doing the same six steps over one `PermissionState`
  type. It then proposes a generic resolver with a lane parameter, or a trait.

  Each step differs by lane in a way a parameter cannot carry. The pending map
  is a different field on the engine. The grant derivation takes a different
  argument shape per lane: a command string, a `(server_id, tool)` pair, a tool
  `input` JSON. The emitted event is a different `ThreadEvent` variant.
  Collapsing them means a trait with three impls, whose bodies are the three
  differences and whose shared part is six lines of glue. The lanes were already
  parallel this way before voice existed, in four families at once: the emit
  helpers, the grant recorders, the superseded sweeps and the orphan sweeps.

  Re-flag if a fifth lane appears. Re-flag too if a change to the resolution
  contract has to land in all three at once, and one of them is missed.

- **`Call::delegated` checks `parked_on` at the ask, not at the pairing,
  and the residual race is accepted.** A reviewer traces a delegation whose
  transcript is still in flight. The doer can park in that window, and
  `settle_the_pending_utterance` then wakes it anyway.

  It is a read-then-act check, deliberately the same strength as `doer_for` on
  the typed path, and for the same reason: closing it means holding a lock
  across `EventBus::emit` and a turn spawn. The window is the transcript's own
  lag, and reaching it needs a PREVIOUS turn to park inside it. What it costs is
  one superseded card, which is what every delegation did before the refusal
  existed. Re-checking at the pairing site is worse rather than better. The
  talker was already told "Taken.", so a silent drop there leaves it believing
  work started.

  Re-flag if the pairing site gains a way to tell the talker it changed its
  mind, or if the wake stops going through single-flight admission.

- **The webhook ingress egress check reads `local-egress-blocked` from a
  reference-port comparison, and that ambiguity is priced in (ADR 0172).** A
  reviewer will object that a relay answering on 443 while the funnel port stays
  silent could be a real ingress fault. The check would then suppress the outage
  it exists to catch. The mechanism is real, and the ADR names it as the one
  fault this reading cannot tell apart.

  It is accepted because the concrete funnel-port faults do not have that shape.
  A listener that went away answers with a reset, and `answers_on` counts a
  reset as an answer. The wedge ADR 0143 was built for completes the handshake
  and dies in TLS, which is also an answer. A relay that is gone is silent on
  443 too, which reads `Unknown` and changes nothing. A relay-side drop would
  also have to hit all three A records the same way, where a local filter hits
  them all by construction. The suppression is logged, so it is never silent.

  A stricter off-path leg was weighed and lost: a control that serves nothing on
  the funnel port is silent in the blocked case AND the healthy one, so it
  changes no verdict. `8.8.8.8:8080` silent beside `1.1.1.1:8080` connecting, on
  one network in one minute, is the measurement that settles it.

  Re-flag with evidence that a Tailscale relay drops a funnel port rather than
  resetting it, or if `answers_on` stops counting a refusal as an answer.

- **`Call::began_saying_it`'s emptiness check is load-bearing, even though two
  of its three callers guard on the same predicate first.** A reviewer reads
  the inner `!words.trim().is_empty()` as a third copy of a rule already
  applied by the `TalkerTurnEnded` arm and by `take_what_was_still_held`.

  The third caller is `talker_said`, which takes RAW deltas. Every provider
  forwards blank ones as they arrive, and a stretch dated by one would read
  from before the talker spoke. So the guard belongs where the date is taken,
  and the two callers that also guard do so for their own reasons: each is
  assigning `last_turn_transcript` under the same condition.

  Re-flag only if `talker_said` gains a guard of its own, which would make the
  inner one genuinely dead.

- **`judgment::select::provider_switch` is collapsed with opposite defaults by
  its callers, and both are deliberate.** It returns `Option<bool>`, so
  each site names its own fallback where a reviewer can see it. That is the
  idiom `.claude/rules/rust.md` sets for a probe that could not run.

  `system_one_for` takes `unwrap_or(false)`, which looks wrong beside
  `provider_build::read_provider_switches` answering `true` on the same class
  of failed read. The defaults are opposite because the fallbacks are. For one
  of the six, `false` DROPS a configured provider and the workspace may be
  unable to answer at all. For a judgment site, `false` asks its chat model,
  and the module header states that rule ("every doubt resolves to `chat`").

  `judgment_available` takes `unwrap_or(true)`, inverting its own file's rule,
  and that is the second half of the same reasoning. It gates the `judge` tool,
  which has no chat path to fall back to. Shutting the gate withdraws a
  capability and rewrites the turn's tools cache tier, which
  `read_turn_capabilities` says never to do on an unknown. An absent key still
  closes it, so an unknown never opens the gate alone (ADR 0223).

  Re-flag only if a judgment site loses its chat model, or if the tool gains
  one. Either would move a default rather than merely look like it should.

- **`change_action_refusal` reporting a thread watching an event as
  `ThreadSettling`, not `ThreadParked`, is correct.** A reviewer sees an idle
  thread whose Apply is withheld and expects the parked reason. But a live
  event wait ends by itself, so `standing_verdict` waits through it (ADR 0266).
  The refusal points the caller at the standing apply for that reason.
  `ThreadParked` is what is left: a question card, or a failed turn still
  holding a wait.

  The gate, the resolver and the UI read one definition of a settling thread:
  `SETTLING_THREAD_SQL`, mirrored by `available_thread_actions`. A thread both
  on a question card and holding a wait is parked, since only the user ends
  the card.

  Re-flag only if `standing_verdict` and `SETTLING_THREAD_SQL` diverge, or if
  the resolver starts re-taking a verdict on `EventWaitDelivered` or
  `EventWaitExpired`.

- **`AuxModelSource` collapsing to `Option` at every production call site is
  the point, not dead structure.** A reviewer sees `resolve_selection` treat
  `Turn`, `BackendPinned` and `AgentModel` alike in one match arm, and
  `.prefs()` survive only in tests. The enum then reads as an `Option` with extra steps.
  Its consumer is the invariant test, not the resolver:
  `every_purpose_owns_exactly_one_model_preference` matches every arm with no
  wildcard, so a purpose reading no model preference has to name WHICH kind of
  nothing it reads. ADR 0242 records why an exemption line was refused.

  Re-flag only if the test stops asserting per-arm membership, which is the one
  thing that would leave the enum carrying nothing.

- **An auxiliary call whose `provider.chat(...)` errors records no
  `ContextCaptured`, by the same convention every caller follows.** A reviewer
  sees `.await?` before `capture.record(...)` (title, change summary) and
  reports an unrecorded attempt. But an errored call returns no `LlmResponse`
  and so no usage, and the Token Cost app reads only rows carrying a `usage`
  block. A row with none adds nothing it can count. Every attempt that returns
  a response IS recorded, a rejected one included (ADR 0242).

  Re-flag only if a provider starts returning usage on its error path, which
  would give such a row something to carry.

- **A metered call wrapped in a timeout does not lose its row.** A reviewer
  sees `tokio::time::timeout(deadline, capture.chat(...))` and reports that
  the deadline also covers the record. It does, but the record cannot be cut
  short: `AuxCapture::emit` runs it as its own task and only awaits it, so a
  caller the timeout drops leaves it running (ADR 0381).

  Re-flag if the emit stops being spawned.

- **An enum whose every variant is `#[cfg]`-gated out still compiles.** The
  gateway's `slowness::pressure::PressureReading` gates `MacOs` and `Linux`
  on their own OS, so on any other OS the enum has no variants. A reviewer
  reads that as a compile error. It is not: Rust accepts an empty enum, the
  derives handle it, and a `match self` with every arm gated out is exhaustive
  over an uninhabited type. A `rustc -D warnings` build of that exact shape
  exits 0. Re-flag only with a use that needs a value of the type, such as a
  constructor outside the gated platform modules.

- **Every stored `MemoryCorrected` row carries `deleted_summaries` or
  `removed`, so "old `wrong_fact` rows replay nothing" is wrong about the
  data.** A reviewer sees the replay ignore `wrong_fact` and `search_query`,
  and concludes an older row with only those fields finds nothing to delete.

  No such row exists. Both versions of the retired `Event::memory_corrected`
  factory wrote `deleted_summaries`: the first had no `wrong_fact` at all, the
  second added it beside the list. Current rows carry `removed`. The replay
  matches on those lists only, because keyword matching on `wrong_fact` deleted
  facts the user never corrected. Re-flag only with a real row that has neither
  list. (`engine/memory/correction.rs`.)

- **Text search ranks only the lines it collected before its cap.** A reviewer
  reports that a better-ranked line in an unscanned file can be left out once
  the 5,000-line cap is hit. That is the contract. The scan reads the newest
  files first and stops at one shared line budget, which also bounds its
  memory.

  The response then says `truncated`, and the Text tab asks the reader to
  refine the query. A true top 5,000 would need a full scan with a bounded heap
  on every keystroke. Re-flag only if the Text tab stops saying it was cut.
  (`engine/text_search.rs`, ADR 0383.)

- **A session's first prompt writes no `CodingAgentPromptSent`.** A reviewer
  reads `undelivered_input`'s exclusion of messages a `CodingAgentPromptSent`
  names as dropping the opening prompt too. The spawn hands the first prompt
  straight to the ledger and the agent (`run_session/run.rs`, "The first prompt
  is the first owed input"). Only a forwarded follow-up writes the event.
  Re-flag only if the spawn path starts writing one for its first prompt.
  (`agent_recovery/undelivered_input.rs`.)

- **A failed keep-alive beat keeps its `keep_alive_beats` stamp.** A reviewer
  reads a transient prefill failure as a missed retry, since the stamp then
  skips the thread as `BeatInFlight` until its window passes. All three beat
  routes stamp before they send, and a refused beat is never retried by design
  (ADR 0556 safety rules). Re-flag only if that ADR starts promising a retry.
  (`engine/event_wait/keep_alive.rs`.)

- **Codex's `exec` pragma `yield_time_ms` is not capped at 30 s.** A reviewer
  applies the shell tool's 30 s cap to the code-mode `exec` pragma, and calls
  the 24 h question pragma a no-op. A `// @exec: {"yield_time_ms": 120000}`
  cell held open 50 s on codex-cli 0.164.0. Re-flag only with a Codex release
  that clamps the pragma. (`codex_exec_question_rule` in
  `engine/agent_session/prompts.rs`.)

- **Awaiting a live session's prompt oneshot needs no wall-clock bound.** A
  reviewer asks for a timeout on `wait_for_prompt_turn`, fearing a stuck
  session never answers. The in-loop and external watchdogs drop a silent
  session, which drops the queued prompt's sender, so the wait returns `Err`.
  A long, active turn is legitimate, and `/harden` can take most of an hour.
  Re-flag only if a session can stay silent in `agent_sessions` past the
  watchdogs. (`spawn_apply_after_session_harden` in
  `engine/claude_code/spawn.rs`, `engine/agent_session/external_watchdog.rs`.)

- **A missing containment root under a linked `data/` is not an escape.** A
  reviewer reads `resolves_outside` calling a missing root contained as a
  hole: with `data` linked elsewhere, the first `data/artifacts` write lands
  outside the workspace. A `data` symlink onto another volume is a supported
  layout (`runtime/python.rs`, `cc_settings.rs`), so that write lands where
  the user moved `data/`. A link at the tree level or below is refused by
  `join_data_contained`. Re-flag only with a root whose missing part sits under
  a link the product does not support. (`core/contained_path.rs`.)

- **A file use after a containment check is a hole unless it is pinned.** This
  entry once said the window gains no privilege. The agent sandbox (ADR 0645)
  made that untrue: an agent can place a link that it cannot read through. The
  engine opens such a path through a *pinned path*, which refuses a link swapped
  in later (ADR 0950). Re-flag only a plain `fs::` call on a path that
  `join_contained` or `join_data_contained` returned, with no reason listed in
  `agent_file_use_tests.rs`. (`core/pinned_path.rs`.)

- **The engine's working directory in an MCP launch fingerprint is stable.**
  A reviewer reads `std::env::current_dir()` in the fingerprint as drifting
  with wherever the gateway was started, which would drop every launch
  approval. The gateway spawns each engine with `current_dir` set to the
  workspace directory (`spawn_engine` in `lucidos-gateway/src/stack.rs`). The
  spawn really runs there, so a relative command depends on it. Re-flag only
  with an engine spawn path that leaves its working directory unset.
  (`McpManager::launch_fingerprint` in `mcp/mod.rs`.)

- **A migration the branch itself added may still change before it lands.** A
  reviewer reads any edit under `migrations/` as breaking sqlx's checksum on
  databases that applied it. The rule in `.claude/rules/db.md` binds a
  migration on `main`. Before Apply no workspace has run the branch's engine:
  engine tests build fresh databases and e2e recreates its own. Re-flag only
  when the edited migration file is already on `main`
  (`git cat-file -e main:<path>`).

- **A main repair with no thread events is retried once per restart.** A
  reviewer reads a repair whose start failed before its first event as a
  forgotten refusal. A restart starts such an unprompted repair again, by
  design, and only once per restart. A failed turn writes `ResponseFailed`,
  which keeps the repair waiting across restarts. Re-flag only with a path
  that retries more than once per restart.
  (`a_restart_restarts_an_unprompted_flaky_repair_under_its_owner` in
  `main_check/integration_tests.rs`.)

## Desktop client (Tauri, macOS)

- **Ordinary closes retain every packaged app window.** Cmd-W and red-button
  closes hide pages; New Window can therefore grow the retained session.
  ADR 0816 removes individually closed windows from the arrangement. A retention
  cap or discarding closed pages contradicts the approved contract (ADR 0718 and
  `docs/plans/2026-11-16-consistent-desktop-window-close.md`).
  Re-flag only if deliberate teardown or development stops genuinely closing.
- **Native notification taps may reuse a retained hidden window.** Native tap
  targeting chooses by workspace, then prefers a shown or minimized window over
  a hidden one (`window_target::preferred_label`). A hidden window is still a
  valid target when no other window is on the workspace (ADR 0718). Re-flag if
  a tap lands in another workspace or fails to show its target.

- **`unread_targets` returning `(Option<String>, String)` is a deliberate
  asymmetry, and collapsing it to two `Option`s reintroduces a shipped bug.** A
  reviewer will read the tuple as an inconsistency (both halves are "a label or
  nothing") and propose the tidier `(Option<String>, Option<String>)`. The two
  surfaces clear by opposite means. The Dock tile clears with AppKit's
  `setBadgeLabel(None)`, so `None` is the working call there. The menu-bar item
  clears only by being WRITTEN an empty string: `tray-icon`'s macOS backend
  (`set_title_inner`, 0.24.1) puts its `setTitle:` call inside `if let Some(..)`
  and does nothing on the `None` arm, so `tray.set_title(None)` updates the
  crate's cached `attrs.title` and leaves the old text on the status item
  forever. That shipped: an install whose unread count fell to zero read bell 0,
  Dock tile blank, menu bar frozen at 8. Both call sites carry the reasoning
  inline, and `a_cleared_tray_title_is_an_empty_string_the_tray_will_actually_write`
  pins it. Re-flag only with evidence that `tray-icon`'s macOS `set_title_inner`
  handles `None` by clearing the button title.
  (`lucidos-app/src/lib.rs` `unread_targets` / `apply_unread_indicator`,
  `lucidos-app/src/notifications.rs` `set_tray_title`.)

- **`calc(<length> / <number>)` is supported in the packaged WKWebView, and a
  claim that it is not is refuted by the header already shipping it.** A
  reviewer will see the halving term in the desktop header
  (`--header-band-lift`) and warn that WKWebView on
  the declared minimum (macOS 11, Safari 14) rejects division inside `calc()`,
  making the custom property invalid and silently discarding every rule that
  consumes it. It does not. Division by a unitless NUMBER is CSS Values Level 3
  and has been in Safari since 6; what arrived later is Values Level 4 TYPED
  arithmetic, dividing by a value that itself carries a unit
  (`calc(10px / 2px)`), which this codebase does not use anywhere. The decisive
  evidence is local rather than a spec date: `--header-band-lift:
  calc(var(--titlebar-inset, 0px) / 2)` is the load-bearing term for the whole
  band-centred header and has shipped in the packaged macOS app since that
  header landed, so were the construct invalid the bar would already be visibly
  broken on the only build it applies to. Re-flag only with a typed division
  (units on BOTH sides), or with an observed failure on a named OS version.
  (`lucidos-app/src/styles/panels/shell.css`, the desktop `:root` block.)

- **The unread badge loop recording `last` only after `run_on_main_thread`
  returns `Ok` is not redundant error handling.** A reviewer may read the
  `match` as ceremony around an infallible call and want the older
  `let _ = handle.run_on_main_thread(..)` back. Nothing reads the tray title or
  the Dock tile back, so `last` is the loop's ONLY account of what is on screen,
  and the `last != Some(total)` guard suppresses every rewrite of a value it
  believes it already applied. Banking a hop that was never queued therefore
  pins both surfaces at a stale count permanently rather than for one tick.
  Re-flag only if something starts reading the applied value back.
  (`lucidos-app/src/desktop.rs`, the macOS unread-indicator thread in `launch`.)

- **The key-code text guard runs unconditionally on purpose, and gating it on
  Tauri does not buy what a reviewer expects.** `installNoKeyCodeText`
  (`utils/noKeyCodeText.ts`, and its SDK twin) cancels a `beforeinput` whose
  data is entirely key codes, by `isKeyCodeTextInsertion` in the SDK's
  `textEntry.ts`. It installs in the web build too. Codex flagged that twice in
  one hardening run, once against the original 0xF700-0xF8FF bound and again
  after the narrowing: a browser client can no longer type a private-use glyph
  in the range through an IME.

  The C0 control codes the rule now also refuses carry no such cost. No IME or
  keyboard layout commits one as text, and tab and both line breaks stay
  allowed.

  The mechanism is real and the trigger is remote. The insertion has to be
  ENTIRELY key codes, and a paste puts its content on
  `dataTransfer` and leaves `data` null, so pasting one is untouched. What is
  left is an IME or a Character Viewer committing a lone glyph in a 72-codepoint
  window Apple assigns to keys.

  The gate is not the remedy for that. A Character Viewer glyph is likeliest on
  macOS, so a Tauri-only guard keeps the collateral where it hurts and drops the
  protection everywhere else. The fallthrough is now known to need tao's
  content view (`docs/temporary-measures.md` has the row). Still, an
  unconditional guard costs nothing a browser can type. Narrowing the bound to
  the last assigned constant was the real answer, and it is applied.
  Re-flag only with a client that demonstrably types such a glyph, or with
  evidence the fallthrough cannot reach a browser.

## Frontend

- **A compose submission ends the restoration journal even if a newer draft survives.**
  Consumption is the approved journal boundary (ADR 0710).
  Keeping entries whenever the stored text differs can revive content already sent from another device.
  A newer draft may have replaced the submitted draft before acceptance obtained its row lock.
  Re-flag only with an exact submission/restoration identity contract that distinguishes those histories.
  (`core/store/threads/compose.rs`, `consume_compose_slot`.)

- **Chat Stop restoration survives a lost response through durable compose.**
  Removal and restoration commit together; the removal stores the exact compose report (ADR 0710).
  Stop responses, SSE and subsequent reads reconcile compose rather than append again.
  Transport errors still surface; repeating Stop does not replay a second restoration.
  Re-flag if a stale compose write can erase restored text or images, or Edit appends after Stop won the removal.
  (`api/client/chat.ts`, `engine/consumption_claim.rs`.)

- **Ongoing opens judge reached positions by turn, including saved rows.**
  A reviewer asks to compare a saved row against a failure card within its turn.
  The approved decision in ADR 0680 treats any position inside the target turn as reached.
  Rows resolve their owning turn just as line and turn anchors do.
  This preserves the reader's place within that turn.

  Re-flag only if the product changes its reached rule to compare individual steps.
  (`store/thread-events/exchange-anchors.ts` `readerHasReached`.)

- **A widget box's `body.scrollWidth` counts a sideways spill.** Reviewers
  read `overflow-x: clip` on `body` in `sdk_iframe.css` and expect a clipped
  `scrollWidth`. In a box, `holdStillInBox` sets `overflow: hidden` on both
  `<html>` and `<body>`, so the body is a scroll container and reports the
  spill. Re-flag only if that hold stops covering the body.
  (`packages/lucidos-sdk/src/widgetFrame.ts`, `contentWidth`.)

- **A clamped XL widget box pans from a wheel or trackpad over its frame.**
  Reviewers see the hidden scrollbar and the frame covering `.widget-box-scroll`,
  and report that only a bridge could move the host scroller. The browser chains
  a sideways wheel out of a frame whose root cannot scroll. A probe in Chromium
  and WebKit moved the parent's `scrollLeft` by the full delta. Re-flag only if
  the frame's root becomes scrollable sideways or the scroller sets
  `overscroll-behavior` on the frame side. (`WidgetBox.tsx`, `chat/widgets.css`.)

- **A spec's `browser.newContext({...})` keeps the project's context options.**
  A reviewer sees a fresh context that passes only `serviceWorkers` and reports
  that it loses `ignoreHTTPSErrors`, the viewport or the proxy. Playwright's
  test runner fills every key the call omits from the project config
  (`runBeforeCreateBrowserContext`). Re-flag only a key passed explicitly as
  `undefined`, which overrides the inherited value.

- **A feed notice that takes `meta` still appears when SSE sets its field in
  place.** A reviewer applies the cache-warm-line fix to `StoppedChildNotice`,
  `ContinuedInNotice` and `ContinuedFromNotice`, since SSE mutates `meta`. But
  `@preact/signals`' `shouldComponentUpdate` skips a render only when the last
  render read a signal or held hook state, and a notice rendering null did
  neither. Once shown, `successorLinkTitle` reads `threadMap`, which every SSE
  flush replaces. `CacheWarmLine` broke because it holds hook state. Re-flag
  only a notice that gains a hook or reads a signal before its null return.

- **The memory choice's Use Tree is enabled for a model the estimate cannot
  price.** A reviewer reports that Use Tree waits only for the estimate, so an
  unpriced compactor model starts Tree with no price shown. That matches the
  Start Tree dialog in Settings, which allows an unpriced model on purpose: a
  local model has no price to show. The tiles say "No estimate for this model"
  rather than hiding it, so the user sees there is no figure. Re-flag only if
  Start Tree starts requiring a price. (`components/settings/MemoryChoice.tsx`.)
- **A failed pending-intent write shows the server's state; it does not keep
  or retry the intent.** A reviewer sees a failed request drop its intent (an
  MCP tool switch, a row intent, a notification read) and asks to resend it.
  ADR 0437 settles that a refused write shows the server's state and says why
  with a toast, and a retry is the path it replaced. Re-flag only a failure
  that drops the intent with no toast. The one resend allowed is
  `retryTransient` on an idempotent write, such as the notification read: it
  runs before any verdict, because a timeout or a lost connection is not one.

- **A keepMounted modal's exit drawing does not bring back the iOS ghost
  pixels.** A reviewer cites the file-search fixes and reads the fading copy
  `overlayExitDrawing.ts` leaves as the same removed fixed layer. That ghost
  came from the overlay sitting inside the swipe track's
  `will-change: transform` layer, which it no longer does: `SearchEverywhere`
  and `FileSearchModal` now mount in `OverlayLayer` at the app root. Their live
  container still never leaves the DOM. Every other backdrop modal adds and
  removes a fixed layer on each open and close. Re-flag only with an iOS PWA
  ghost seen after the drawing landed.

- **An overlay field keeps a header the composer already hid.** A reviewer
  reports that `useHideOnScroll` skips an overlay field without restoring the
  header, so a menu opened from the composer keeps the collapsed spacer. That
  is the rule working: an overlay's field moves nothing behind it, either way.
  Restoring the header would slide it and shift the transcript under the
  overlay, the flicker the skip exists to stop. `keepsHeaderAway` holds it on
  the composer's focusout for the same reason. Re-flag only if overlays stop
  being the opening surface.

- **`refreshChangesState()` never rejects, so awaiting it needs no `try`.** A
  reviewer reports an unguarded `await` that strands the caller's error path
  when both fetch attempts fail. But the function's last `.catch` swallows a
  transport or abort error and turns any other into a `failed` `Loadable` plus
  a toast. It never rethrows. A caller tells a read that did not land by
  comparing `changes.value` before and after (`endClaudeCodeAndApply` in
  `store/actions/chat-claude-code.ts`). Re-flag only if that last `.catch`
  starts rethrowing.

- **A send's unsent message record is queued, not awaited, before its POST.**
  A reviewer reports that a reload before the IndexedDB write commits loses the
  record (`persistSendingMessage` in `store/unsentMessageRecords.ts`). The gap
  is the few milliseconds a warm connection takes to commit. The restore pass
  opens that connection at startup, and iOS gives a backgrounded page seconds
  before it suspends it. Awaiting would break the pinned synchronous dispatch
  of a lone send (`chat-send-serialization.test.ts`). Re-flag only with a
  measured commit time that a user action can reach.

- **The focus-ring walk measures a scroller against its scrollable extent, not
  its visible scrollport, on purpose.** A reviewer reads this as letting a cut
  ring pass. `e2e/focusRingClip.ts` asks whether ANY scroll position shows the
  whole ring, so a row the scroller hides passes: its ring shows once the user
  scrolls to it. The bug class is a ring no scroll position can reveal, since a
  shadow adds nothing to scrollable overflow. Measuring the scrollport would
  flag every row below the fold.

  Re-flag only with a ring the walk passes that no scroll position shows whole.

- **Search Everywhere's delay gate does not restart on a keystroke while a
  search is still out.** A reviewer reports the loader appearing on the old
  query's clock. `useDelayedFlag(pending.length > 0)` stays armed because the
  palette really is still waiting, and the pre-split code held `loading` across
  keystrokes the same way. Restarting it would drop the loader for a frame and
  bring it back 300ms later, the blink `frontend.md` § Async Data Loading
  forbids. A cleared query does restart it, since recents request nothing.
  Re-flag only with a path where no category is out and the loader still shows.

- **The refresh indicator's holds ignore the animation speed scale, even
  where a scaled transition outlasts them.** A reviewer reports that at a slow
  diagnostic speed the check's grow-in (`--duration-slow`) is cut short by
  `REFRESH_DONE_HOLD_MS`, then reverses into the fade. The holds in
  `components/layout/RefreshIndicator.tsx` set how long each state stays
  legible. They are not timers that wait out a transition, so
  `scaledDurationMs` does not apply, and the file says so. Only the slider's
  slow end reaches the overlap, which is a diagnostic setting. Re-flag only
  when a hold starts gating something beyond the icon's own look.

- **An `export` in an SDK source file is not the app-facing SDK surface.** A
  reviewer reports that removing or renaming one breaks apps that import it.
  Apps load the IIFE `sdk.js` and reach only `window.lucidos.*`. That is
  what `src/index.ts` re-exports and `browser.ts` installs. A module like
  `pullToRefresh.ts` is reached only by the host, through its
  `@lucidos/<name>` alias. Re-flag only when `index.ts` re-exports the symbol,
  or `system-knowhow/js-sdk.md` documents it.

- **`whenLoaded`'s document `pointerdown` listener is not a hand-rolled
  dismiss.** `utils/lazyComponent.tsx` adds a capture listener while a surface
  waits on its chunk. A reviewer reads it against the frontend rule that every
  overlay dismisses through `<Overlay>`. Nothing is open yet at that
  point: the listener cancels an open still waiting on the network, so a late
  open cannot land on whatever the user moved to. It removes itself once the
  open lands or is cancelled, and the surface then opens through `<Overlay>`
  like any other (ADR 0288). Re-flag only if it outlives the pending open.

- **A bare URL in `linkifyPaths` never ends in `.`, `,`, `;`, `:`, `!` or `?`,
  and that is the GFM rule, not a truncation bug.** A reviewer points at a URL
  that genuinely ends in one (`…/wiki/Hello!`) and reads `URL_IN_TEXT`'s last
  character class as changing its destination. GFM's extended autolink trims
  the same trailing punctuation, so marked already does this to every
  `https://` URL in prose. The linkifier only sees what marked left alone, and
  it must agree with marked. Sentence-final `file:///tmp/a.pdf.` is the common
  case, and an agent can still write `[x](url!)` for the rare one.

- **A failed confirm fetch that parks the repository list on `failed` is the
  Loadable contract, not a lost cache.** `installUnregisteredRepoTargetReset`
  in `store/actions/compose.ts` refetches the list before dropping a compose
  target missing from it. A reviewer reads a failed refetch replacing a usable
  loaded list as the background check breaking the picker.

  Every refetch of that list does the same, the `RepositoryRemoved` one
  included. `.claude/rules/frontend.md` requires a failed load to look
  different from an empty or stale one. The picker retries a failed list when
  it opens (`retryFailedDestinationLists`), and the watch re-checks once that
  load lands. Re-flag only with a path that parks the list on `failed` and
  never offers the retry.

- **A backfill re-point that stores `grown` over a claim is not a lost
  claim.** A reviewer sees the re-point effect in `ThreadView.tsx` call
  `storeEdge`, which defaults to `kind: 'grown'`. It then reads every history
  landing as relabelling a deep link's or the chevron's claim, so the claim
  outlives its visit (ADRs 0232, 0631).

  The navigation reads never reach it. Both hold through `readerOnlyHold`,
  whose null keys match nothing in `anchorAfterBackfill`, so the re-point
  stores nothing. A read that adds nothing drops its hold first
  (`settleHistoryRead`). What remains is the reader's own scroll folding a page
  in front of the window, and that window is the reader's to keep.

  Re-flag with a navigation path that stores `grown` through `storeEdge`, or a
  hold that names a turn for a deep-link page or the chevron's read.

- **The composer row's 0.750 ink fraction is the GEOMETRIC extent, with the
  stroke excluded.** A reviewer computes a glyph's painted extent by hand, as
  geometry plus half a stroke on each side, and gets 0.833. Against the 0.750
  the row documents, that reads as an oversized glyph. Two reviewers did this in
  one round, and acting on it made a correct glyph a ninth too small.

  On the geometric basis every glyph in the run agrees. `TodoListIcon` and
  `ImageIcon` are `rect x=3 width=18` in a 24 box, and `EventWaitClockIcon` is
  `r=6` in a 16 box. All three are 0.750, and all three are 0.833 with the
  stroke. So the two bases are each self-consistent and the comparison only
  works within one. `styles/__tests__/follow-toggle-ink.test.ts` now derives the
  number and says which basis it is on.

  Re-flag only with a measurement, never with arithmetic off the path data. A
  glyph whose derived fraction differs from `--run-ink` is a real finding.

- **A shipping comment may cite a `docs/plans/**` path, even though the release
  strips that directory.** A reviewer reads the private-data rule, sees that
  `scripts/release-to-lucidos.sh` drops `docs/plans/**`, and flags the citation
  as a pointer the public mirror cannot resolve.

  It is the established convention: 107 files under `crates/lucidos-app/src`
  carry one, including `utils/webkitRepaint.ts`, `utils/tapGesture.ts` and
  `styles/components.css`. The plan path is a durable NAME for the reasoning,
  which is what the prose rule asks a comment to link rather than restate.
  `./scripts/check-knowhow-refs.sh` resolves such paths against the repo, where
  they exist, and the release never rewrites comments.

  Re-flag on two things only. The path itself carrying private data. Or a
  `system-knowhow/**` file citing a plan, since that ships as guidance the
  engine LLM acts on rather than as a reader's footnote.

- **`min-height: 1lh` beside a `text-box-trim` is load-bearing, not
  redundant.** A reviewer sees a rule trim the line box and then state a
  minimum height equal to it. They read the second as cancelling the first.
  It does not. The trim shrinks the CONTENT box to the cap band, which is what
  makes the glyph the thing being centred. `1lh` puts the ELEMENT's box back
  where it was, so the trim costs no layout.

  Three things ride on the box staying put, and none is visible from the rule.
  A section header stays the same height collapsed and expanded, which is
  the jump `styles/section-header.css` documents. A `background-clip: text` shimmer
  keeps a positioning area covering the whole glyph. A pill sized by its line
  box keeps its pill.

  Every site is `styles/badges.css` or the `@supports` block in
  `styles/section-header.css`, and `styles/__tests__/badge-glyph-centring.test.ts`
  pins each one. Re-flagging needs a site whose box may genuinely shrink.

- **An answer's 409 on a retry counts as sent, and that trade is deliberate.**
  The quiet retries (`withQuietRetries`) re-post an answer whose attempt got no
  reply. If that attempt did land, the retry meets the documented duplicate 409
  (`answer_question_idempotent_409_on_duplicate`). `answerThreadQuestion`
  therefore reads a 409 on any attempt after the first as landed, and raises no
  toast.

  A reviewer may object that the 409 could also mean another device answered
  first. Either way the question is no longer waiting, and the persisted
  `UserQuestionAnswered` arrives over SSE a moment later and shows what was
  recorded. A first-attempt 409 still toasts "no longer waiting".

  Re-flag only with a way to tell the two 409s apart that costs no engine-side
  submission id, or with evidence the handler stopped being idempotent.

- **A guest agent's turn renders as the Lucidos Agent in the actor chip on
  purpose. The user meets one entity, and the split is internal.** A reviewer
  reading `originMode`'s `agent` case correctly observes that
  `{ kind: 'guest', label }` collapses to mode `agent`. So `actorInitiator`
  draws the Lucidos glyph and the "Lucidos Agent" label, and the guest's own
  label never reaches the timeline. Codex flagged exactly this as P2 on the
  branch that added the variant.

  ADR 0149 decides it. The talker speaks as Lucidos in the first person, and the
  persona never changes hands. A chip naming a second participant would show the
  user a split they were deliberately never shown. The attribution is still on
  the event, which is what a later surface can read to say a turn was spoken.

  What the split IS for is `engine/chat/process/history.rs`, where the doer
  must not read a guest's turn as its own prior turn. That is a different
  reader with the opposite requirement, and ADR 0150 covers it.

  Re-flag only for a guest that is not the voice *talker*. The one-entity
  decision is about voice, and does not generalise on its own.

- **`touchActivated` rules on a press by TRAVEL, not by whether the finger
  lifted inside the button's rect. The rect version was tried and it broke the
  bug it was guarding.** `utils/tapGesture.ts` runs the composer's Send inside
  the gesture because WebKit drops the synthetic click when the keyboard
  dismisses. A reviewer correctly observes that a `touchend` goes to the element
  the touch STARTED on. A press that slid off therefore arrives looking like a
  tap, and the reach is for a containment test against
  `getBoundingClientRect()`. Two reviews reached for it, one of them Codex's.

  Containment is a CLIENT-space test, and the iOS keyboard is what moves client
  space: the button travels while the finger holds still. Real taps then read as
  slid-off presses, were declined in silence, and fell back on the click WebKit
  was dropping. That is the dead Send button, reported twice, the second time
  against the containment test itself. Travel in screen space answers the same
  question without a moving frame, at the threshold `createTapGate` beside it
  already uses.

  Re-flag only with a case travel cannot separate, and never by reintroducing a
  client-space measurement. `tapGesture.test.ts` § "survives the layout moving
  under the finger" carries the reproduction.

- **A total function over an enum keeps every arm, including one today's
  callers never reach. That is not dead code.** `openModeLabel` in
  `utils/workspaceWindow.ts` names both `WorkspaceOpenMode` values, and one
  combination cannot arise right now: it is only ever called with a row's
  ALTERNATE mode, and `alternateOpenMode` never answers `separate` under Tauri.
  So `openModeLabel('separate')` cannot take its `'Open in new window'` arm in
  production, and a reviewer reads it as an unreachable branch against
  CLAUDE.md's no-dead-code rule.

  Deleting it would make the function WRONG for an input its signature accepts.
  The next surface to label a row's DEFAULT mode hits that arm at once. It would
  then get "Open in new tab" on the desktop client, silently. The rule targets
  code that can never be right to run, not a branch that is correct and
  currently unvisited. The test that pins the arm is pinning the contract, not
  asserting live behaviour.

  Re-flag only if the enum itself loses the variant, or if the function stops
  being total (an arm that throws, or a default that guesses).

- **`answerableQuestionId` reads the DOM rather than the thread projection, and
  the staleness a reviewer sees is not removable by reading the store instead.**
  `scrollState.ts` decides whether a send is really an answer by asking the
  newest `.question-body`. Two reviewers flagged the same shape on the branch
  that added it: use the send path's thread state, and drop
  `question-body-terminated` from `DEAD_QUESTION_CLASSES` because a terminated
  body carries no id anyway.

  The DOM is not the weaker source here. `scrollState` may not import `store` at
  all (see `parseNavigatedTurn`), and for a MULTI-SELECT answer the DOM is
  strictly fresher: `setPendingAnswer` swaps in `AnsweredBody` on the tap, while
  `effectiveThreadStatus` waits for SSE. For a typed answer neither knows until
  the event lands, so moving the read to the store keeps the same window.
  The window costs a landing anchored on the card instead of the new row, and
  both rest at the live edge (ADR 0080).

  The terminated entry is belt to a brace on purpose, matching `turnIsQueued`
  in the same module: recognise a state POSITIVELY, never by an absent
  attribute. An id added to `TerminatedQuestionBody` would otherwise make a dead
  card answerable with nothing failing. Re-flag only if the module gains a
  legitimate `store` import, or if the card stops carrying its state in a class.

- **`tabIndex={-1}` on a toast or confirm-dialog scroll box takes away no
  keyboard scrolling, because that surface's own Tab cycle never reached it.**
  Chrome promotes an overflowing scroller to a Tab stop when it holds no
  focusable child. A reviewer therefore reads the attribute as removing what
  Chrome just granted. Codex flagged both boxes as P1 on the branch that added
  them.

  Neither was reachable. `handleToastKeyDown` (`components/shared/Toast.tsx`)
  intercepts every Tab inside a toast that owns a button, and cycles
  `a[href], button` only. The overlay Tab rule (ADR 0335) wraps at the confirm
  dialog's two buttons. Its `trapTargetIndex` acts at the boundaries and
  answers null in between. `.confirm-details` sits before
  both in DOM order, so native movement only ever steps Cancel to OK. A plain
  scroller is not click-focusable either. The attribute states in the DOM what
  the trap already enforced, and stops the promotion racing it.

  The file preview modal is the counter-case and is written the other way. Its
  body is meant to be a stop in the dialog's Tab cycle. So
  `.file-preview-modal-body` declares `tabIndex={0}` with a role, a label and
  the shared `--focus-ring`. Re-flag only if a toast or the confirm dialog grows
  a Tab cycle that includes its scroll box.

- **`sessionCanInstall` subtracts `installer-rerun` rather than requiring
  `desktop-app`, and that asymmetry is deliberate.** (It was inside
  `canInstallUpdateHere` until ADR 0142 split the session half out.) A reviewer reads the
  release check's `install` field as "what can act on this offer". They then
  propose `install === 'desktop-app'`, so an unrecognised layout
  (`install: null`) offers no action. Codex flagged exactly this on the branch
  that added the field (ADR 0108).

  The field describes the **gateway's own** executable layout, not the client's.
  `isTauri()` is the conjunct that answers "can this session install", and it is
  already required. A Tauri client is a `.app` by construction and always has a
  working updater. So `install` is only ever used to SUBTRACT the one case where
  a Tauri session must not reach for it: a gateway that is a headless install.

  Requiring `desktop-app` would withhold a working button in two live states. A
  bundle whose layout `install_shape` stops recognising would show an offer it
  cannot take, silently. And a Tauri DEV client has no `latest` at all
  (`supported: false`), so `install` is `undefined` there and the dev
  engine-health update affordance would disappear. Re-flag only if a Tauri
  client can front a gateway it did not spawn.

- **A clickable toast whose handler is idempotent needs no `acted` guard, and
  the two that carry one say why in the comment.** The `BackupFailed` toast's
  `onClick` (`store/actions/thread-sync.ts`) dismisses and navigates with no
  re-entry flag. Two siblings in `store/actions/in-app-notification-toast.ts`
  set `acted` / `opened` first, so this reads as a missed guard. Two of three
  hardening angles flagged it on the branch that added it.

  The guard's own comment states its precondition: Toast.tsx fires `onClick`
  raw and the DOM lingers across the async dismiss render, so a double-tap must
  not re-run a **non-idempotent** open (`openAppById`,
  `focusThreadOrBootstrap`). A settings deep link is not one. `removeToast`
  reassigns only while the key is present. `pushEntry` returns `null` on
  `statesEqual` with the entry at the cursor. `revealContentPane` twice is a
  no-op. So the second tap changes nothing.

  Re-flag when the handler gains a side effect that is not idempotent: a POST,
  a counter, an id-minting open. Not for the shape alone.

- **The system-theme watcher registers its own resume listeners instead of
  calling `onPageWake`, because it needs the case `onPageWake` drops.**
  `preferences.ts` binds `visibilitychange` / `focus` / `pageshow` by hand.
  `utils/pageVisit.ts` already exports a coalesced subscription over that exact
  set, so this reads as a missed reuse.

  `onPageWake` fires only when a hide PRECEDED it: `comeBack()` returns early
  unless `away`, and `away` is set only by `pagehide` or a `hidden`
  `visibilitychange`. A window that merely lost focus never went hidden. A Mac
  that slept through an OS appearance flip hears nothing on the way back.
  Repairing that is half of why the watcher exists (ADR 0092). The iOS-only
  `onPageResume` is a worse fit again: it also arms a click-swallow.

  Re-flag only if `onPageWake` starts firing on a bare focus, or if the theme
  watcher stops needing the desktop case.

- **The iOS repaint toggle's `entry.restoreTop!` is guarded by the
  `nudgedTop !== undefined` test beside it, in both readers.** A reviewer sees a
  bare non-null assertion in `utils/iosRepaint.ts` and asks what happens when
  `restoreTop` is unset. One synchronous block in rAF1 writes both fields, and
  nothing else writes either. So `nudgedTop` being set is exactly the proof
  `restoreTop` is. Both readers ask that question first: `restoreNudge` guards
  its restore on it, and `nudgedTransform` returns a zero delta without touching
  `restoreTop`. Re-flag only if a second site starts setting `nudgedTop`, which
  would break the pairing.

- **A browser clamping the nudge write is a pre-existing yield, not a drift.**
  Fractional layout can leave a container scrollable by less than a pixel. The
  write then lands short, and `restoreNudge` finds a value it did not write. It
  DECLINES, by design: it never clobbers a concurrent writer, and it cannot tell
  a clamp from the reader.

  A reviewer reads that decline as a stranded offset. The alternative, reading
  `scrollTop` back to learn the true delta, costs a forced layout between the
  two writes for a sub-pixel case. Re-flag only with a report of a container
  left visibly off.

- **The repaint nudge may run during a landed deep link's glide.** A reviewer
  reads `forceWebKitRepaint` gating on the RESOLVE rather than the claim, and
  says a nudge mid-glide disrupts the landing. It cannot. `animateScroll` reads
  `scrollTop` once, on its first frame, and then only writes absolute
  positions. Its next frame overwrites the nudge, and `restoreNudge` yields.

  The deep-link glide is a plain navigation, so `onScroll` has no landing to
  cancel for it. Chevron glides already run beside streaming nudges. Gating on
  the whole claim left the transcript blank for its four seconds. Re-flag only
  if the tween starts re-reading `scrollTop` mid-glide.

- **A new deep-link claim clearing `_pendingEventScrollLandedOffEdge` cannot
  resurrect a ride, because the thread's RECORD is the durable guard.** The flag
  (`components/chat/scrollState.ts`) says the last landing rested off the live
  edge, and it resets when a claim begins. A reviewer correctly observes what
  that costs. A second link claiming right after a first landed off the edge
  clears the one piece of state saying that landing ended the ride. Codex
  flagged exactly this, twice, on the branch that added the flag.

  The in-place resume never runs on that state alone. Both callers read the
  thread's *reading position* first, through `replayRecordedFollow`, which
  resumes only for a record that carries a standing follow. An off-edge landing
  retires the ride before it records (`recordDeepLinkLanding`). So what it
  writes is the BARE place, and a beat later there is nothing to resume. The
  *follow seed*'s own branch (`recorded === null`) reaches the same resume, and
  the same landing gives that thread a record too.

  What is left is the save's own debounce, a couple of hundred milliseconds in
  which the record still reads live-edge. Reaching it needs a second link
  claimed AND an attach or page wake inside that window. Widening the flag's
  lifetime does not close it either, since `releaseClaim` clears the flag on the
  same path. Re-flag only if the resume stops reading the record first, or if
  the landing stops recording an offset.

- **The derived live `Thinking` row carrying no `created` is deliberate, and no
  consumer reads a missing one.** Every other `pushStep` in
  `store/thread-events/exchange-render.ts` stamps the source event's `created`,
  so the one in the `needsLiveThinkingRow` branch reads as an omission that
  will render an invalid timestamp. It cannot: the row is DERIVED from the
  turn's live state and corresponds to no event, so there is no honest
  timestamp to stamp (`frontend.md` § No Silent Defaults), and both consumers
  handle its absence, `InlineStep` because it never reads `created` at all and
  `StepDetailModal` because its timestamp is behind `{step.created && …}`. The
  field is optional on the `ResponseEvent` step variant for this reason.
  Re-flag only if a consumer starts reading `created` unguarded, or if the row
  acquires an event of its own. (`store/thread-events/exchange-render.ts`,
  `components/chat/chat-exchange-parts.tsx`, `components/chat/StepDetailModal.tsx`.)

- **A portaled `Dropdown` menu inside a backdrop modal mounts in that modal's
  panel, not `<body>`. So it is never "hidden behind the modal it belongs to".**
  A backdrop `<Overlay>` provides its panel through `PortalTarget`
  (`components/shared/Overlay.tsx`), and a nested `portal` overlay mounts
  there. The Tree memory confirm's model picker needed it first.

  On a phone the modal and the menu sit inside `.mobile-swipe-pane`. Its
  `translateZ(0)` makes it their containing block. But the pane sits at the
  screen's origin when shown (measured: top 0, full height), so the menu's
  viewport coordinates still land right. Re-flag only if a containing block
  between the menu and the screen moves off the origin.

- **`sendCompose`'s catch cannot be reached by a failed chat POST, so a reviewer
  reasoning about "the send failed after the draft was cleared" is describing an
  unreachable state.** The shape is a magnet: `sendCompose` clears the draft, a
  post-send compose write persists that clear, and the catch restores the text
  with `patchDraft` and schedules nothing, so it reads as "the engine keeps an
  empty draft while the composer shows text, and a reload loses it". Two
  independent Codex review passes raised it on 2026-08-06 (once as P1, once as
  P2 via the queued-write variant). What refutes it is `sendMessage`
  (`store/actions/chat.ts`): **it never rejects.** Its only awaits are
  `getWebviewContent()` inside its own `try/catch`, and `sendSlot.waitForTurn` /
  `submitChat(body)` inside a `try/catch` whose every branch (transport error,
  HTTP error, unknown) handles the failure and returns, rendering a failed
  in-thread exchange or toasting. So the only thing that can reject inside
  `sendCompose`'s try is `awaitThreadStarted`, i.e. `POST /threads` failed. On
  that path `startComposeIfNeeded` has ALREADY run `rollbackOptimistic`
  synchronously before the rejection propagates, which deletes the thread from
  `threadMap` and clears the draft, so there is no server row to hold a stale
  clear (`pushNow` awaits the same rejected promise and returns early) and
  nothing to lose. A re-push scheduled there would be dead code. Re-flagging
  this needs NEW evidence that `sendMessage` gained a throw path, not a fresh
  re-derivation from the catch block's shape.

- **Space on a focused choice-card button activates it; it does NOT type a
  space into the prompt.** A reviewer tracing `shouldTypeToFocusPrompt`
  (`hooks/useKeyboardShortcuts.ts`) sees that a bare Space with no modifiers on a
  non-text-input target returns true, notes that a `<button>` is not a text
  input, and concludes that Space on a seeded question option or permission
  button gets swallowed into `execCommand('insertText', ' ')` instead of
  activating the button, contradicting the choice-card contract. The clause that
  refutes it is the one already in that predicate:
  `!(e.key === ' ' && isThreadTranscript(e.target))`. `isThreadTranscript` is
  `el.closest('.thread-content') !== null`, NOT an identity check on the scroll
  region, and every card renders inside `.thread-content` (`ThreadView.tsx`
  renders `renderExchanges(...)` as its children), so a choice button matches and
  the carve-out fires. Enter is unaffected either way. Re-flag only if a card
  surface moves outside `.thread-content` (a portal, an overlay), which would
  break the carve-out for real.
  (`hooks/useKeyboardShortcuts.ts`, `utils/dom.ts` `isThreadTranscript`,
  `components/chat/ThreadView.tsx`.)

- **`threadEntryFocusTarget` omitting the `activeElementIsIdle` guard that its
  sibling seed applies is structural, not an oversight.** A reviewer may note
  that `shouldSeedChoiceFocus` describes four clauses as "a refusal to steal
  focus from something the user is doing", that `threadEntryFocusTarget` applies
  only two of them (hover-pointer, prompt-has-text), and that the one it skips
  guards the path whose target is a permission GRANT button, so an unrequested
  navigation (a sibling thread's `NavigationRequested`, a notification deep link)
  could park focus on "Allow once". The guard is inapplicable there by
  construction: that function runs on a thread SWITCH, where the active element
  is by definition whatever caused the switch (the drawer row just clicked, the
  search result, the deep link), so an idle check is false on EVERY invocation
  and the card would never be reached, including in the ordinary user-clicks-a-
  waiting-thread case the feature exists for. The switch also already moved focus
  before this change: the prior code called `focusIfNeeded(promptEl)`
  unconditionally, so the delta is only WHERE focus lands, never whether it
  moves. The residual risk is bounded by the always-visible ring
  (`@media (hover: hover)` on `.permission-body[data-role="card-choices"]
  .action-btn:focus`) plus the `isElementOnScreen` check, which together mean a
  focused grant button is on screen and ringed. Re-flag only with a real signal
  for "the user initiated this switch" to gate on, not with the asymmetry alone.
  (`components/chat/choiceCardNav.ts`; `docs/plans/2026-08-04-choice-card-keyboard-focus.md`.)

- **`extractLocalFileTarget` claiming a protocol-relative `//host/path` href is
  the accepted residual, and every obvious close is worse.** A reviewer sees an
  extractor documented as "absolute POSIX path" whose `href.startsWith('/')`
  test also matches `//example.com/x`, which HTML resolves as a same-scheme URL,
  and concludes a real external link is being handed to the OS opener. The read
  is right; the consequence is not. On the web path `openLocalFile` toasts a
  disk path. A `//` target still goes to `window.open`, so a protocol-relative
  URL opens in a new tab, i.e. exactly the correct behavior. And returning `null` for `//`
  makes it strictly worse: the chat handler's terminal guard (ADR 0038) is the
  next branch, so a legitimate external link would be swallowed with a
  "points nowhere" toast instead of opening. Closing it properly means teaching
  the terminal guard about protocol-relative URLs as well, for an href shape no
  model writes (they emit full `https://` URLs, and the bare-URL linkifier only
  matches `https?://`). Re-flag only with a case where the Tauri branch's
  `openExternal` is reached with one, or evidence the shape occurs in practice.
  (`crates/lucidos-app/src/utils/linkifyPaths.ts`,
  `crates/lucidos-app/src/store/actions/artifacts.ts`,
  `crates/lucidos-app/src/components/shared/markdownLinkClick.ts`.)

- **`initiateEngineRestart` dismissing the `engine-new-version` switch toast on
  a spawn-FAILURE path is intentional; the badge is the recovery affordance.** A
  reviewer (Codex flagged this P2) may note that `initiateEngineRestart` dismisses
  the "New version available → Switch to new version" toast up front, and on the
  engine-still-alive failure catches (`ApiError` / Tauri string reject) leaves
  `engineVersionReady` true — so `checkEngineVersion`'s rising edge
  (`ready && !engineVersionReady`) never re-shows the toast, and the switch toast
  is gone until readiness flips again. This is deliberate: (1) recovery is intact
  via the control-panel badge + reload glyph — `engineNewVersionReady()` is
  `engineVersionReady.value` in dev, still true, so the glyph long-press → Restart
  → `initiateEngineRestart` retries (the plan's designated *persistent* affordance;
  the toast is the ready-time convenience). (2) The obvious "fix" — resetting
  `engineVersionReady = false` on failure to force a re-toast — would open the
  client-refresh ordering gate `!(restartRequired || engineVersionReady)` while the
  OLD engine is still running, violating a core invariant of
  `docs/plans/2026-07-01-version-toast-single-surface-and-client-ordering.md`
  (client must never refresh ahead of the engine switch). Dismissing at the top
  (not deferred to after the request) is what gives the instant single surface the
  fix exists for. Re-flag only if the badge/glyph recovery path is removed.
  (`store/actions/chat-changes.ts` `initiateEngineRestart`,
  `store/actions/engine-update.ts` `checkEngineVersion`,
  `components/layout/ControlPanel.tsx` `engineNewVersionReady`.)
- **`removeEventListener(type, fn, { capture: true })` DOES remove a listener
  added with `{ capture: true, passive: true }`.** A reviewer seeing an
  `addEventListener(…, { capture: true, passive: true })` paired with a
  `removeEventListener(…, { capture: true })` may flag a "listener leak" from
  the asymmetric options. It isn't one: per the DOM spec, listener removal
  matches on `(type, callback, capture)` ONLY — the `passive` and `once` flags
  are explicitly NOT part of the match. The minimal `{ capture: true }` on
  removal is the idiomatic, correct form (the navigation focus marker's
  gesture-clear listeners in `components/shared/focusMarker.ts` `applyNavFocus`
  use exactly this). Re-flag only if the `callback` reference or the `capture`
  flag actually differs between add and remove. (`components/shared/focusMarker.ts`.)
- **`.thread-content` (the `tabindex=0` transcript scroll region) deliberately
  shows NO focus outline in any focus state.** A reviewer (Codex flagged this as
  a P2 a11y regression) may note that removing `.thread-content:focus-visible`'s
  outline drops the only visible keyboard-focus cue on the direct-focus paths
  (Tab into the pane, the `⌘⇧2` / Search-Everywhere `focusPaneMainControl`) where
  no per-turn `.nav-focus-stuck` marker is applied. This is a deliberate,
  maintainer-requested visual call: a whole-pane accent ring around the entire
  conversation while arrow-scrolling reads as chrome, not affordance, and the
  keyboard-scroll *function* (Arrow/Page keys, focus landing via `paneFocus.ts`)
  is fully preserved — only the ring is gone. Navigation that lands on a specific
  turn still shows the `.nav-focus-stuck` marker. Re-flag only if the maintainer
  reverses the preference. (`styles/chat/input-messages.css` `.thread-content:focus`,
  `components/layout/paneFocus.ts`.)
- **A deep-link's PULSE element can differ from its SCROLL target — the scroll
  deliberately targets the whole `.chat-exchange`, not the pulsed panel.** A
  reviewer may flag that `scrollToChangeAndPulse` (and `scrollToEventAndPulse`)
  pulse a descendant panel (`.response-panel` on a proposing turn, `.initiator-panel`
  on a resolution card / event) while `scrollToSelectorAndPulse` scrolls (via
  `smoothScrollToElement`) to the `.chat-exchange`, so for an exchange with an
  atypically tall `.initiator-panel` (a user prompt taller than the viewport) the
  pulsed `.response-panel` can land below the fold. This is deliberate: the scroll
  MUST target the `.chat-exchange` because only it carries the `scroll-margin-top`
  gap that keeps the focus highlight from being clipped under the fixed header /
  sticky title (commit `9884ece31`) — retargeting the scroll to the pulse panel
  would regress that. The pulse-vs-scroll split is inherent to scoping the
  highlight (fixing the original "whole turn highlighted" bug); the below-fold
  case needs the tall-initiator edge AND is degraded feedback, not a broken
  landing (the user still scrolls to the exchange; the sticky highlight persists on
  the panel). Re-flag only with a concrete fix that keeps the `.chat-exchange`
  scroll-margin behavior intact. (`components/chat/scrollState.ts`.)
  **Amended 2026-08-05:** "only the `.chat-exchange` carries the
  `scroll-margin-top`" is no longer the whole rule. A STEP-level event carries
  its own `data-event-id` on the card that renders it (today the `ResponseFailed`
  failure card), and `chat/response.css` now gives `.chat-exchange [data-event-id]`
  the same clearance at all three breakpoints, so that deep-link scrolls to AND
  pulses the card, with no pulse-vs-scroll split at all. The prior still holds
  unchanged for the two split cases: an exchange-START event (scroll the turn,
  pulse its `.initiator-panel`) and every `data-change-id` landing. A reviewer
  proposing to retarget THOSE scrolls at the pulsed panel is still wrong.
- **RETIRED 2026-08-08 (the deep-link deadline's recovery scroll).** This prior
  defended a `watchUserAction`-gated scroll to the newest turn when a deep-link's
  target never rendered. Both the scroll and its gate are gone: the transcript no
  longer moves on the app's own initiative at all, so a dead link reports through
  `onUnresolved` and leaves the reader where they are. Kept as a row rather than
  deleted, because a reviewer reading `ad48eadad` (which removed an
  unconditional snap) or `2026-08-05`'s recovery (which added a gated one) is
  reading two live-looking commits about a behaviour that no longer exists. The
  current rule is in `docs/glossary.md` § Reading position and
  § Navigation scroll. Flag a NEW recovery scroll here as a regression.
- **Turn-nav anchors on the marked turn when present, and only falls back to
  `scrollTop + gap` scroll-position stepping when there's no marker.** Turn-nav
  (`components/chat/scrollState.ts`) lands a turn's top `gap` px below the
  container (the `.chat-exchange scroll-margin-top` clearance). `pickTurnTarget`
  chooses the step mode: when the nav focus marker sits on a listed turn it steps
  by INDEX from that turn (`anchorIdx + direction`); otherwise it steps by scroll
  position via `pickTurnIndex` (comparing `tops[i]` against `scrollTop + gap`). The
  index anchor is what makes turns that share a CLAMPED scroll position reachable —
  after collapsing the last turn, the collapsed turn and an appended "Change
  applied" card cluster in the last (no-scroll-room) viewport, where pure
  scroll-position stepping keys off a pinned `scrollTop` and re-selected the same
  turn (the change card was unreachable — the reported bug). A marker means the
  user has NOT scrolled since the last nav (any scroll gesture retires its ref, even
  while the highlight itself holds), so index
  stepping is unambiguous; the no-marker fallback still handles the
  first-press-from-scroll case and the tested mid-turn "prev snaps to the current
  turn's top" read (both happen precisely when no marker is present), so that
  behavior is preserved. Re-flag only with evidence that a clustered turn is NOT
  reachable via the marker anchor, or that the mid-turn/first-press fallback
  regressed. (`components/chat/scrollState.ts` `stepThreadTurn` / `pickTurnTarget`.)
- **The thread drawer's `id={navKeyDomId(...)}` on rows + section headers does
  NOT violate `frontend.md` "No `id` on dual-rendered components".** The rows
  (`ThreadRowContent`, `ComposingThreadRow`) and section headers carry real DOM
  `id`s because the drawer container is the single keyboard tab stop
  (`role="tree"`, `tabindex=0`) and points `aria-activedescendant` at the active
  row's id — which strictly requires an id, the one thing roving-tabindex would
  avoid but the chosen aria-activedescendant model needs. It's safe because
  `ThreadDrawer` is single-mounted: `App.tsx` mounts only the visible layout's
  pane tree (`mobile ? <MobileSwipeContainer/> : <ThreadDrawer/>`), a breakpoint
  swap is an unmount-then-mount (never two copies coexisting), and within one
  mounted drawer only one view renders at a time and a thread renders once — so
  ids are unique. The rule's hazard (two simultaneous layout copies → wrong-copy
  resolution) is absent. Cross-component lookups still use the `data-` pattern
  (`openHighlightedThreadActions` queries `[data-thread-nav=…]`, like the
  pre-existing highlight scroller), not `getElementById`. Re-flag only if a
  second `ThreadDrawer` can mount concurrently. (`components/drawer/ThreadDrawer.tsx`.)
- **`paneFocus.ts`'s `FOCUSABLE` excluding `[tabindex="-1"]` on EVERY native
  term (not just the trailing `[tabindex]` term) is intentional, not an
  over-broad selector.** A `<button tabindex="-1">` is non-tabbable by native
  Tab, so the per-pane trap must skip it too; the old selector matched it via
  `button:not([disabled])` and let the trap cycle onto it (a latent defect — it
  could land on `aria-hidden` file inputs / the change-actions placeholder).
  This makes the drawer a genuine single tab stop (its mouse-only row buttons are
  `tabindex=-1`) and aligns the trap with native semantics. Re-flag only if a
  control needs to be a trap stop *while* `tabindex=-1` (a contradiction).
  (`components/layout/paneFocus.ts`.)
- **`dispatchForwardedChord` setting `focusedPane = 'content'` for ALL
  forwarded chords — including `toggleThreadDrawer` (⌘⇧1) — does NOT violate
  "the drawer toggle never sets focus" (commit 585274dc3).** That rule governs
  what `toggleThreads` *itself* does (unchanged: plain show/hide, signal-only
  fallback only when closing a drawer that holds focus). The reconciliation is
  a separate fact: a chord forwarded from an app iframe proves the user is in
  the content pane (iframe keydowns only fire when the iframe has focus), and
  iframe pointer events never reach the host's `focusPane('content')` handler,
  so `focusedPane` is otherwise stale. Setting it for *every* forwarded chord
  (not just the three-state toggles that read it) is the more correct design,
  not over-reach: it also fixes `toggleThreads`' close-case housekeeping —
  with a stale `focusedPane === 'drawer'`, closing the drawer from inside the
  app would wrongly bounce focus to `'thread'` (pane.ts line 95); reconciling
  to `'content'` first skips that. Narrowing the set to only the toggles that
  read `focusedPane` would re-introduce the staleness. Re-flagging needs
  evidence that a forwarded chord can originate from an iframe NOT in the
  content pane.
- **`<Overlay>`'s `data-overlay-anchor` marking uses an absolute
  `removeAttribute`, NOT ref-counting like `openOverlayCount`** — and that's
  fine. The asymmetry looks like a leak-in-reverse (two concurrently-open
  overlays sharing one anchor node → the first to close strips the attribute
  while the other still wants it), but no such usage exists: a toggle anchors
  exactly one overlay, and stacked overlays have distinct anchors. The inert
  count is ref-counted because every overlay shares the one `<html>`
  `data-overlay-open` flag; the anchor attr is per-node and per-overlay, so
  set/remove on the captured node is correct. Re-flagging needs a real call
  site where one DOM node is the `anchor` prop of two simultaneously-open
  `<Overlay>`s.
- **`stepThreadPaneWidth` DOES cancel a pending drag snap** — it routes
  through `setSplitRatio`, whose first line is `cancelPendingSnap()`. Only
  `stepThreadDrawerWidth` needs the explicit call because it mutates
  `threadDrawerWidth` directly. The two step paths are symmetric in effect,
  not in spelling.
- **`computeDrawerStepWidth` with a negative/too-small `maxPx` is a no-op,
  not a clamp-to-minimum** — the `if (maxPx < MIN_DRAWER_WIDTH) return null`
  guard runs before any clamping, so an unmounted `.content-row` (offsetWidth
  0) can't lock the drawer at its minimum.
- **`splitRatio` collapse predicates use exact float comparisons on
  purpose** — `=== 0` / `>= 1` are the same predicates `SplitLayout` uses
  for `data-thread-collapsed` / `data-content-collapsed`, and collapsed
  states are only ever *written* as exact `0` / `1` (drag keeps the ratio
  off the edges by 1px; snaps and toggles write the literals). Float-drift
  scenarios ("ratio lands at 0.9999") describe states the layout treats as
  not-collapsed too, so the toggle behavior stays consistent.
- **`e2e/*.spec.ts` use literal localStorage keys** (`lucidos-split-ratio`,
  …) rather than importing `SPLIT_RATIO_KEY` — deliberate: the literal in
  the spec is a canary that the *persisted* contract didn't silently change.
- **A `browser.newPage()` inside an e2e `beforeAll` / `afterAll` DOES resolve a
  relative API URL.** A reviewer reads the ad-hoc page as one built outside the
  config. The relative `page.request.put('/api/v1/preferences?key=…')` then
  looks certain to fail on a missing `baseURL`, taking the hook's restore with
  it.

  Playwright's `browser` fixture hands `newPage` the config's `use` options,
  `baseURL` included, and a worker-scoped hook cannot take the `page` fixture at
  all. Measured on 1.60. A `composer-row-fit-mobile.spec.ts` run whose last test
  set `voice_enabled` to `true` leaves the workspace reading `false`, which only
  the `afterAll` wrote.

  Re-flag if Playwright drops that inheritance, or if the hook switches to a
  browser it launched itself, which has no config to inherit.
- **The Escape-capture handler cannot starve the keybinding recorder.**
  `handleEscapeCapture` (useKeyboardShortcuts) and the recorder's listener
  (KeyboardShortcutsSection) are both capture-phase listeners on `document`
  — the same node — and `stopPropagation()` does not suppress other
  listeners on the same node (only `stopImmediatePropagation` would). The
  recorder always receives Escape regardless of registration order.
- **`refreshThreadEvents` owns its own user-facing surface, and cannot
  reject.** A genuine verdict reaches the user through one keyed card for the
  whole fan-out; a transient rejection (a cancel, the client deadline, a
  stale-connection `TypeError`) is deliberately silent, because the fan-out
  issues one request per loaded thread and the debounced connection dot owns a
  sustained outage. The justifying comments at the call sites are the carve-out
  contract (`.claude/rules/frontend.md` § best-effort telemetry). Because every
  path is caught, a `.catch` on a call to it is dead code rather than a
  silencer: the ones in `connection.ts` and `chat.ts` were removed on
  2026-08-04, and `schedulePendingCleanup` reads its `Promise<boolean>` return
  instead (a `.catch` there had made the force-drop unconditional). Don't
  reintroduce one.
- **The heartbeat's `invoke('heartbeat').catch(() => {})` (startClient, main.tsx)
  is a local no-op, not a swallowed IPC failure.** Since the tauri 2.11 ACL
  regression, `invoke` itself (`utils/tauri.ts`) records every outcome through
  `utils/ipcHealth`, which writes durable `[Client/ipc]` lines to engine.log —
  first failure immediately, then rate-limited, plus a recovery line. The signal
  is taken at the one chokepoint precisely so call sites need not each report;
  the same holds for the `console.warn`-only handlers in
  `store/actions/native-push.ts`. Re-flag only if `invoke` stops feeding
  `recordIpcOutcome`. (ADR 0028.)
- **`appFilters` / `repoFilters` / `triggerFilters` returning `[]` until
  loaded is deliberate** (documented at each site): filter *options* would
  mislabel as "(deleted)" without the registry; this is not Loadable
  masking of displayed data.
- **SSE-driven status signals are `signal<T | null>`, not `Loadable<T>`.**
  `memoryRebuildProgress`, `backupProgress`, `recoveryProgress` and
  `embeddingModelStatus` all follow this. The `Loadable<T>` rule governs a
  view's async DATA source, where "loading" and "failed" must render
  differently from "empty". These are live status feeds whose primary writer is
  the event stream, with a REST snapshot as a secondary writer for a client
  that connected mid-operation; `null` means "nothing known yet", which
  correctly renders as no indicator. There is no fourth state any consumer
  would branch on, and a failed snapshot read is the frontend.md best-effort
  telemetry carve-out (an unsolicited startup/resume probe, self-recovering via
  the next frame). Re-flag only if one of these gains a view that must
  distinguish "still loading" from "read failed".
- **`threadMap` never evicts threads in-session — by design.** Discarded
  drafts stay with `state='discarded'` (replays would 410 otherwise); page
  reload is the eviction. Consequently `perThread` bump signals and
  `lazyChanges` grow in lockstep with `threadMap` — pruning them alone fixes
  nothing real.
- **`App.tsx` single-mounts the visible pane tree, while header chrome
  still dual-renders** (`ControlPanel` in both `AppHeader` and
  `MobileAppHeader`). Both halves are intentional — don't "fix" either
  direction. The no-`id` rule still binds.
- **`thread.events` is append-only with deduped seqs** — `handleEvent`
  refuses to re-set an existing seq, nothing deletes entries, and wholesale
  rebuilds replace the Map object. The incremental grouping cache
  (`exchange-grouping.ts`) and any future memoization keyed on the Map
  depend on this; see the contract comment at the `thread.events.set` site.
- **The spinner can blink off for `SPINNER_DELAY_MS` at the map-wait →
  events-loading boundary on slow cold starts.** ThreadView's two loading
  phases render `ThreadEmptyState` at different tree positions, so the
  remount restarts `DelayedSpinner`'s delay. Accepted trade-off: carrying
  spinner state across that remount would need module-level timer state for
  a rare, cosmetic path (iOS PWA cold start with slow event loads).
- **`delayedFlagEffect` is deliberately exported** from
  `hooks/useDelayedLoading.ts` even though `useDelayedFlag` is its only
  non-test consumer — it's the fake-timer-testable kernel of the spinner
  delay (this repo has no DOM test rig for hooks). Don't inline it back.
- **`extractLocalFileTarget` excluding only `/data*` and `/apps*` (not
  `/knowhow`, `/artifacts`, `/triggers`, …) is deliberate scope, not a leak.**
  The helper (`utils/linkifyPaths.ts`) classifies a chat anchor href as a real
  local-disk target to hand to the OS opener. It runs LAST in
  `ChatExchange.handleLinkClick` — after the `.artifact-link`/`.app-link`/
  `.nav-link` class handlers and after `extractAppIdFromHref`/
  `extractNavTargetFromHref`. The `/data` and `/apps` guards exist only to catch
  the absolute sub-paths those extractors *decline* (an artifact sub-file like
  `/apps/<id>/styles.css`, or `/data/artifacts/x.pdf` when the artifact rewriter
  didn't run). A bare-absolute workspace path under another prefix
  (`/knowhow/x.md`, `/artifacts/x.pdf`) is NOT a shape the LLM/engine produces —
  they emit `data/`-prefixed or relative paths, and a known artifact is
  rewritten to `.artifact-link` (claimed by the earlier class handler) before
  this fallback is reached. Such an href was ALSO already broken before this
  branch existed (it 404'd against the app origin via the `/data/*`-only static
  mount), so OS-opening it instead changes one dead link into another, not a
  working path into a broken one. Re-flag only with a real producer that emits
  an absolute `/knowhow|/artifacts|/triggers/…` anchor the user is expected to
  click. (`utils/linkifyPaths.ts`, `components/chat/ChatExchange.tsx`.)
- **The snapshot-staleness guards in `thread-loading.ts` (`upsertThread`
  status, `applyEventRows` overlay) keyed on `last_activity` do NOT miss
  status changes whose event omits `last_activity`** (e.g. `ChangeProposed`,
  absent from `LAST_ACTIVITY_EVENTS`). The guard only *suppresses* a snapshot
  that is provably OLDER than already-applied live state
  (`snapshot.lastActivity < meta.updatedAt`); it never has to be the channel
  that delivers a status flip. Live SSE applies every status change via its
  per-event aggregate in `handleEvent` regardless of `last_activity`, and any
  genuinely-later event that makes a refresh "stale" means SSE already holds
  the more-current view. `info.last_activity`, `currentAggregate.lastActivity`
  and `meta.updatedAt` are the SAME monotonic `thread_summaries.last_activity`
  column, so the lexicographic `<` is a valid causal-freshness test — not a
  cross-clock compare.
- **The whole boot-splash stylesheet is in px, not rem, on purpose. It is NOT a
  violation of the "all sizes rem" rule.** The app's `<html>` font-size is scaled
  by `var(--user-ui-scale)` (`base.css`, and 112.5% by default in `mobile.css`),
  while the gateway boot splash is an isolated document at the browser default
  with no access to that scale. One rem value therefore paints at two sizes
  across the cold-boot→workspace seam, which the two documents cross mid-launch
  on the SAME url: at 137.5% scale the mark was 330px in the app and 240px on the
  gateway, and it visibly grew (plus a shifted status line) the moment the app
  document took over. Every length in that block is pinned instead, and both
  sides assert there is no rem in it. The rem rule honors user scale; this is the
  deliberate case where scale must NOT apply. Re-flag only if the gateway splash
  gains UI-scale awareness. (`crates/lucidos-app/index.html`, the block between
  the `lucidos-boot-splash-css` markers.)
- **The gateway splash `include_str!`s `crates/lucidos-app/index.html` and slices
  the stylesheet + mark out of it. That cross-crate reach is the fix, not a
  layering smell.** The splash renders when no engine is reachable, so it cannot
  link a stylesheet; before this it carried a hand-kept copy of every value, and
  the copies drifted (the seam bug above). Sharing the file makes the two
  surfaces one splash by construction. `include_str!` is a build dependency, so
  cargo rebuilds the gateway when index.html changes, and `files_require_restart`
  lists index.html for the same reason. Re-flag only if a real shared-asset
  pipeline appears (a build step that can inline a `.css` file into index.html at
  first paint), which would be the cleaner home for it.
  (`crates/lucidos-gateway/src/proxy.rs` `app_splash_css` / `app_mark_svg`.)

- **Provider-settings components treat a non-`loaded` credentials Loadable as
  "not configured" — sibling-wide pattern, failure surfaced at the section
  level.** `ApiKeyProviderSettings`, `AnthropicProviderSettings`, and
  `LocalProviderSettings` all compute `existing` via
  `status === 'loaded' ? find(...) : undefined`, so a failed credentials fetch
  renders the unconfigured Save flow instead of a per-row error. This reads as a
  "failed must look different from empty" violation, but the credentials-load
  failure is surfaced by `SettingsView`'s `LoadableError` on the credentials
  list, and the three siblings deliberately share one shape. A fix belongs as a
  cross-component change (all three + a section-level gate), not a one-file
  divergence in whichever component a diff happens to touch. Re-flag only as a
  deliberate cross-component cleanup, or if `SettingsView` loses its
  section-level error surface. (`components/settings/ApiKeyProviderSettings.tsx`,
  `AnthropicProviderSettings.tsx`, `LocalProviderSettings.tsx`,
  `SettingsView.tsx`.)
- **Mobile header titles are ABSOLUTELY TRUE-centered on the row middle, with a
  symmetric `max-width` reserve that clamps a long title's left edge past the
  leading icons — this is the explicit product requirement, not the between-icons
  flanking-spacer variant (which was tried and reverted for reading off-center).**
  `.mobile-header-title` (`styles/mobile.css`) is `position:absolute; left:50%;
  transform:translate(-50%,-50%)` plus a symmetric `max-width` reserve, so it
  sits on the viewport/row axis (like the pane dots + desktop header) regardless
  of the leading (thread-drawer toggle or hamburger + nav, or filter) and
  trailing (actions) cluster widths. That reserve is DERIVED from
  `--header-nav-cluster-width`, not the `calc(100% - 10.5rem)` constant this
  entry used to quote: the threads row's Lucidos mark sits on the nav cluster's
  trailing edge now, and a rem constant agrees with a clamped cluster at exactly
  one ui-scale (they kissed at 150%). Do not "restore" the constant. The
  requirement was stated as *"they should be centered, as long as they don't
  overlap the left-side icons; if centering would overlap, move them right so the
  left edge clears the rightmost left icon."* The symmetric reserve delivers both:
  a short title reads centered; a long one clamps + ellipsizes with its left edge
  just past whatever the reserve is sized to clear. That used to be the widest
  leading cluster at ~5rem; on the one row still using this class it is the
  Lucidos mark on the nav cluster's edge, which is further in. An in-flow
  flanking-spacer title
  (commit `14a512b8b`, reverted) satisfied no-overlap but centered BETWEEN the
  clusters, so it drifted off the row middle whenever the clusters differed in
  width — the "Appearance/Threads not centered" report. **Accepted right-side
  residual (do NOT re-flag):** because the reserve is symmetric and the CONTENT
  header's trailing action cluster is variable and can be wide (app/file previews:
  refresh/open/fullscreen/notifications + toggles ≈ 4–5 icons), a very long content
  title's ellipsis tail can pass *visually* under those trailing icons on a narrow
  (375px) viewport — the tail end of the true-center trade-off the user chose over
  the off-center flanking layout. It is tap-safe (see below) and the alternatives
  are worse (off-center flanking was rejected; a reserve wide enough to clear 5
  icons would truncate common content titles to ~60px). Overlap handling: the
  title box is `pointer-events:none` (taps fall through; brand's visible children +
  the content title re-enable them), and `.mobile-header-row .content-header-actions`
  is `z-index`-lifted so a long CONTENT title's ellipsis tail can't intercept an
  action (only shows through behind it). The brand's long **workspace name** can't
  spill over the left icons because `.pane-header-brand-label` is bounded to the
  centered box (`max-width:100%`) so `.workspace-name-label` ellipsis-truncates
  within it. That truncation — NOT the name-hide budget — is the no-spill
  guarantee, which is why `ConnectionStatus.tsx` MUST keep summing the trailing
  `.pane-header-spacer` width into `available`: the absolutely-centered mobile
  brand is shrink-to-content, so `brandLabel.clientWidth` has no slack past the
  text, and the spacer is the room the name occupies. Dropping that spacer term
  collapsed the budget to the text width and latched the name hidden — the
  "workspace name gone from the brand" regression. (Desktop has no spacer siblings
  and a fixed-width brand-label with its own slack, so the sum is a no-op there.)
  Guarded by
  `e2e/mobile-threads-title-alignment-all.spec.ts` (center ≈ row middle + left edge ≥
  leading cluster). Re-flag only if the title loses `position:absolute` (regresses
  to off-center) or the content actions lose their `z-index` lift. The content
  title's tap tooltip (`e2e/tooltip-swipe-dismiss-mobile.spec.ts`) works because
  `.mobile-content-title` re-enables `pointer-events`.
  (`components/layout/MobileAppHeader.tsx`, `components/layout/ConnectionStatus.tsx`,
  `styles/mobile.css` `.mobile-header-title` / `.mobile-content-title`.)

- **A few CSS custom properties are referenced but never defined — that is the
  point; they carry a `var()` fallback.** A scan for "undefined custom property"
  flags `--border-subtle` (`chat/response.css` `.resume-note-body`, `steps.css`)
  and `--accent-contrast` (`pages.css`) as broken references. They are not: every
  use passes a second argument — `var(--border-subtle, var(--border-color))`,
  `var(--border-subtle, var(--bg-tertiary))`, `var(--accent-contrast, #fff)` — so
  the property is an OPTIONAL override hook with a working default, and CSS
  resolves it to the fallback when the token is absent. `--thread-drawer-width`
  (`drawer.css`) is the same shape. **The hook is live, not decorative**, which
  is what makes collapsing one a behavior change rather than a cleanup: the
  style remote's `applyStyleOverrides` sets ANY name passing
  `isValidOverrideName` onto `<html>`, so a user can retune these. A nightly
  sweep collapsed all four to their fallbacks as "dead code" and had to revert.
  Two more that look undefined for different reasons: `--toast-accent` is
  declared per-type inline
  (`.toast-warning { --toast-accent: … }`), so a line-anchored `^\s*--x:` grep
  misses it, and `--user-ui-scale` / `--app-height` / `--thread-depth` are set
  from JS at runtime. Re-flag only a `var(--x)` with NO second argument whose
  token is absent from every `:root`/theme block and never assigned from JS.

- **`path_is_in_cc_worktree` deliberately exists in THREE copies (bash, gateway,
  engine) — do not "extract the duplicate".** A reviewer will flag the same 8-line
  predicate in `scripts/lib/workspace.sh`, `crates/lucidos-gateway/src/stack.rs`, and
  `crates/lucidos-core/src/paths.rs` as a DRY violation. There is no shared home: one
  copy is bash, and the gateway crate has NO dependency on the engine crate (check
  `crates/lucidos-gateway/Cargo.toml` — the two are independent binaries by design), so
  sharing would mean adding a workspace member crate for one function. Each copy carries a
  doc comment naming the other two. Re-flag only if a shared crate already exists for
  another reason, or if the three implementations have actually diverged in behaviour —
  they are pinned by unit tests on each side (`stack::tests::detects_coding_agent_worktree_paths`,
  `paths::tests::flags_coding_agent_worktree_paths`, and
  `workspace_test.sh::test_worktree_predicate_classifies_paths`). See ADR 0021.

- **The System page's "Client" row shows a build id, not a version — and the engine's
  CalVer must NOT be baked into the bundle to "fix" that.** A reviewer will see
  `Client 1ba1c823d933` next to `Engine 2026.07.27.1` and read it as an unfinished
  row, or will find that `crates/lucidos-app/vite.config.ts` once had an
  `engineVersionPlugin` (removed) and conclude this reverted the `addWatchFile` fix in
  e337cc980. Neither holds. The web client has no version of its own: the only thing
  identifying it is `CLIENT_BUILD_ID`, which is also the exact value the refresh badge
  compares against the build id in the served HTML shell, so the row and the badge agree by
  construction. Baking the engine's VERSION in instead produced a value frozen at
  bundle-build time that drifted on every engine-only Apply (nothing rebuilds the
  frontend when only `VERSION` changes), showing two disagreeing numbers no reload
  could reconcile. Re-baking on each bump is worse, not better: every engine-only
  change would then emit a byte-different bundle → new `sw.js` BUILD_ID → a "refresh
  to sync" toast whose whole payload is a version string, destroying the property that
  a pure engine-only *Switch* surfaces nothing (`store/actions/connection.ts`). And
  e337cc980's `addWatchFile` fed `resolveClientVersion`'s "(latest: X)" comparison,
  which was itself deleted later as a phantom-update source — so the plugin had no
  remaining consumer but this one display row. Tauri keeps a real Client version (a
  versioned shell with a real updater). Pinned by
  `components/settings/clientVersionSource.test.ts`; re-flag only if the web client
  gains a genuine version of its own.

- **The file preview modal closes on a `panelOverlay` IDENTITY change, and that
  is not over-eager.** `FilePreviewModal`'s `useSignalEffect` compares
  `panelOverlay.value` against the object captured when the preview opened, so a
  reviewer reasonably asks what happens when the overlay is re-set to an
  equivalent value: the modal would close for a non-navigation. Every writer of
  `panelOverlay` was walked, and there is no such writer. Each one is either a
  real navigation (`openApp`, `openFilePreview`, `openUrl`, the form/notification
  openers, `setActiveMenu`), a teardown (`entityReferences` nulling the overlay
  when the open app/file is deleted underneath), or history restore
  (`navigation.restoreState`), and in all three, closing a glance layered over
  the old pane is the wanted behaviour, Back included. The app-refresh path that
  WOULD re-set an equal app-ui overlay does not exist: `AppUiRefreshRequested`
  goes through `appRefreshKey`, never `panelOverlay`. A value-equality check
  would be strictly worse here, since it would keep the glance alive across a
  genuine re-navigation to the same file. Re-flag only if a writer appears that
  re-sets `panelOverlay` for a non-navigation reason.
  (`components/files/FilePreviewModal.tsx`, `store/actions/filePreviewModal.ts`.)

- **The preview components reading their view state from a context is not an
  indirection to inline.** `LineNumberedCode`, `FilePreviewInline` and
  `RepoFileContent` read the selection, the scroll target, the Source toggle and
  the edit state through `usePreviewViewState()`. The Files panel gets the
  global signals by default, and the file preview modal provides a fresh set per
  open. Reading the globals directly looks simpler. But a link in agent prose
  opens the modal over a Files preview, so both would share one highlight and
  one scroll target.

  The old borrow-and-restore design held only while the modal was app-only.
  Pinned by "each preview reads its own view state" in
  `components/files/__tests__/line-numbered-pan-layout.test.tsx`.
  (`components/files/previewViewState.ts`, `docs/plans/2026-10-08-transcript-file-links-open-the-preview-modal.md`.)

- **The navigation focus marker's entrance bloom does NOT revert `96b2c8e2a`,
  which removed an entrance animation "per user request".** A reviewer running
  `git log` on `styles/global/host-components.css` will find that commit deleting
  a `nav-focus-fill` keyframe at the user's explicit ask, then find
  `nav-focus-spotlight-on` added back on 2026-08-05, and reasonably call it a
  silent reversal. It is not: the user asked for the bloom directly in the thread
  that repainted the marker from an outline frame into a background highlight, as
  an approved fork of `docs/plans/2026-08-05-nav-focus-marker-spotlight-highlight.md`
  ("Approve, with the bloom"). A later explicit instruction outranks an earlier
  one. The two animations are also not the same thing, which is why the old
  request does not carry over, and the distinction is the DESTINATION, not the
  direction: `nav-focus-fill` ramped DOWN to **transparent**, so the fill was
  purely an entrance flourish and missing it (a glance away, a slow iOS load)
  meant missing it entirely, with only the border left behind.
  `nav-focus-spotlight-on` ends at the marker's **persistent resting wash**, which
  then stays until the user acts. A look-away can miss the turn-on ramp; it
  cannot miss the marker. Be precise about what IS given up, so a reviewer reading
  `96b2c8e2a`'s literal words ("shown instantly on landing") finds them addressed:
  instant-on is genuinely gone, and that is the deliberate content of the later
  request. (The first cut of the repaint was additionally
  decay-only, starting brighter and settling down, so it was never missable at
  any frame. The user then asked for a real turn-on, and it ramps up from
  transparent as of 2026-08-05. The persistence is what makes that safe, and it is
  the property to defend: a ramp ending in nothing is the thing `fd61d7af9`
  removed.) The ramp's shape is pinned by
  `components/shared/__tests__/nav-focus-marker-paint.test.ts`. Known and accepted
  alongside it: `⌘↑`/`⌘↓` turn-nav marks a different element per press, so
  stepping through a transcript turns on once per press, which is wanted here (it
  is what draws the eye to the new landing). Re-flag only if the user asks for the
  entrance animation to go away again. (`styles/global/host-components.css`.)

- **A test that awaits a frame under `vi.useFakeTimers()` is NOT broken by
  `src/test-setup.ts`'s synchronous `requestAnimationFrame` stub.** A reviewer who
  finds that stub (`(cb) => { cb(0); return 0; }`) will conclude that any
  same-tick assertion made after an event which schedules an rAF must fail,
  because the callback would already have run. It does not, for two independent
  reasons: the stub is installed only `if (typeof globalThis.requestAnimationFrame
  === 'undefined')`, and `vi.useFakeTimers()` replaces `requestAnimationFrame` with
  a timer-driven one for the duration of the suite regardless, so
  `vi.advanceTimersByTime(n)` is what runs the callback. Verified by probe on
  2026-08-05 (a throwaway spec asserting the callback has NOT run immediately after
  scheduling, then HAS run after an advance, passed on both counts). The canonical
  users are the navigation focus marker's ref-lifetime cases in
  `components/shared/__tests__/focusMarker.test.ts`, which assert that
  `navFocusElement()` survives the dismissing event and is null one frame later.
  Re-flag only with evidence that the Vitest config stopped faking rAF, in which
  case those tests fail loudly rather than silently.
  (`crates/lucidos-app/src/test-setup.ts`, `components/shared/__tests__/focusMarker.test.ts`.)

- **The navigation focus marker's hold is wall-clock, and it running out in a
  hidden tab is an accepted limit, not a bug.** A reviewer will notice that
  `NAV_FOCUS_HOLD_MS` and then `NAV_FOCUS_FADE_MS` both keep counting while the
  document is hidden (`setTimeout` is throttled in a background tab but still
  fires, and the class removal is the JS timer's job, not the animation's), so
  landing, pressing a key, and immediately switching tabs means returning ~3s
  later to no marker. That is real, and it is deliberately not fixed. It is not
  a regression: before the hold existed the same keypress dismissed the marker
  outright and it was gone 0.4s later, so the hold strictly lengthened the
  window. It is not the case the persistence guarantee covers either
  (`fd61d7af9` protects a user who has NOT engaged; this path opens with a
  keydown, which has dismissed the marker by design since `96b2c8e2a`). And the
  fix, tracking `document.visibilityState` so the hold measures visible painted
  time, adds another pausable clock to a module in which every bug found so far
  has been a clock-interaction bug (the stale ref across the dissolve, the frame
  stranded by hidden-tab timer ordering, the hold anchored before the ramp
  instead of after). Re-flag only with a report of it actually bothering someone,
  which would justify the added state. (`components/shared/focusMarker.ts`.)

- **Cutting `NAV_FOCUS_FADE_MS` to 0.8s does NOT undo the round that lengthened
  it.** A reviewer running `git log` on `components/shared/focusMarker.ts` will
  find the dissolve walked 0.4s to 1.5s to 2.5s across three rounds of direct
  user feedback, the last of them answering "the light turns down almost right
  away", and then find it cut to 0.8s, and reasonably call it a silent reversal
  of a user request. It is not, for two reasons. A later explicit instruction
  outranks an earlier one, and this one was explicit ("turning off the lights
  should be a little faster ... make it maybe 800ms"). More importantly the two
  requests are about different phases: what actually answered "turns down almost
  right away" was `NAV_FOCUS_HOLD_MS`, the guaranteed 2s at FULL brightness added
  in the same round, and the hold is **untouched** here. Lengthening the dissolve
  alongside it was the part that overshot, because the dismiss is triggered BY the
  action that moves the user on, so a long drain is time the marker spends going
  out after they have stopped looking. Time at full is the hold's job; the
  dissolve only has to avoid blinking off. The relationship is pinned both ways by
  `nav-focus-marker-paint.test.ts` (slower than the turn-on, and at most a
  second). Re-flag only if the user asks for a slower dismiss again, or if a
  change cuts the HOLD, which is the value that request was really about.
  (`components/shared/focusMarker.ts`, `styles/global/host-components.css`.)

- **The login agent's install swallows every failure on purpose, and that is
  not the fail-fast violation it looks like.** `ensure_login_agent_installed`
  (`crates/lucidos-app/src/desktop.rs`) logs and returns on a plist it cannot
  build, resolve, write, or bootstrap, which reads exactly like the
  "log-and-proceed instead of failing fast" pattern `/harden` Phase 2.5 hunts
  for. The difference is what the dependency is *for*: the login agent buys the
  NEXT boot a client in the menu bar, and nothing in the running session depends
  on it. Failing the client's startup (or its service install, which happens on
  the same path) over it would cost the user a working app to gain nothing, and
  the degraded state is not silent-and-broken but simply the behaviour every
  build before 2026-08-06 had, namely opening the app by hand. The one failure a
  user would actually chase, `open` never succeeding at login, does say so:
  the script echoes why it gave up to `client-login.err.log`. Re-flag only if
  something in the live session starts depending on that agent.
  (`crates/lucidos-app/src/desktop.rs` `ensure_login_agent_installed`,
  `login_launch_script`.)

- **An OAuth flow recorded with `provider: null` deliberately matches any
  completion.** `handleOAuthAccountConnected`
  (`store/actions/oauth.ts`) fronts the window only when `oauthAuthFlow` names
  the provider the event carries, OR when it names no provider at all, and that
  second arm reads like a hole in the check. It is the only thing the agent path
  can say: the engine's `OAuthAuthorizationRequested` form request
  (`engine/tools/credentials.rs`) carries `purpose: "oauth"` and a URL, no
  provider, so the page opening it does not know which provider it is
  authorizing. Plumbing one through would not close the gap either, because the
  navigate is scoped to the focused thread and two windows viewing that thread
  would record the SAME provider. The distinguisher would have to be per-window,
  which the event has no notion of. The residual is bounded: a stale marker from
  an abandoned agent-started flow fronts its own window once, in the same
  workspace, right after the user's own OAuth action, and never creates or
  unhides a window. Re-flag only if the navigate payload gains a per-window
  identity to key on. (`store/actions/oauth.ts`,
  `crates/lucidos-tools/src/engine/tools/credentials.rs`.)

- **There is no hidden duplicate transcript, so no "the hidden mount steals the
  shared scroll state" bug.** `App.tsx` mounts ONE layout tree, `SplitLayout`
  or `MobileSwipeContainer`, gated on `viewportIsMobile`; each renders
  `ThreadPane` once, and `ThreadPane` renders `<ThreadView/>` or
  `<CreateThreadView/>` from one ternary. So `.thread-content` exists once, and
  a finding of the shape "on mobile both the visible and hidden transcript
  attach, and if the hidden one runs last it claims the global" is describing a
  mount that was removed (dual-mounting fanned every signal write out to two
  subtrees). Two things keep inviting it and neither is evidence: the
  `isElementVisible` gates, which are real but exist for containers laid out at
  0x0 (a collapsed desktop split, mobile's zero-height `.content-row`), and the
  phrase "the hidden dual-mount copy" still used around this file as shorthand
  for an element with no box. Re-flag only if a second simultaneous mount is
  reintroduced in `App.tsx`, which the header of `scrollState.ts` now states as
  the premise to check. (`components/chat/scrollState.ts`, `App.tsx`,
  `components/layout/ThreadPane.tsx`; raised by the Codex reviewer on
  2026-08-09 against the live-edge reading position.)

- **`AppHeader`'s local `isInteractive` is NOT a duplicate of `utils/dom.ts`'s
  `isInteractiveTarget`, and consolidating them would change behavior in both
  directions** (2026-08-10, the workspace picker's window drag region). The two
  read as copy-paste and a reviewer will reach for the DRY rule, especially once
  a second drag region imports the shared one. Compare the selectors before
  doing it. The header's carries two header-only surfaces the shared one has no
  business knowing about, `.hamburger-panel` and `.thread-toggle`, so switching
  would make both draggable and break the gate they exist for; and the shared
  one carries `textarea`, `label`, `[role="button"]` and `[contenteditable]`,
  which the header would newly exempt. A drag gate is a per-surface policy, not
  one predicate: the picker wants the broad DOM answer because its whole
  background is the region, the header wants its own list because it is a strip
  of named controls. The DRY rule binds "when you touch a file" anyway, and a
  diff that adds a caller of the shared helper elsewhere has not touched
  `AppHeader.tsx`. Re-flag only with the two selector lists shown to be equal.
  (`components/layout/AppHeader.tsx`, `utils/dom.ts`,
  `components/picker/WorkspacePicker.tsx`.)

- **`followSentMessage` deciding BEFORE the optimistic row renders is the
  point, not a timing bug** (2026-08-10, the brand-new-thread pin). It asks
  `hasLiveEdgeToRide` about the transcript as it stands at send time, and both
  call sites (`PromptInput.submit`, `addPendingMessage`) run before the row is
  in the DOM, deliberately: `addPendingMessage` calls before its own
  `threadMap` write for exactly this reason. A reviewer reasonably observes
  that a thread which currently fits can be pushed past the fold by the new
  message itself (a long paste, or a brand-new thread's long first message),
  so nothing arms and the tail of what they just wrote sits below the viewport
  (Codex flagged this on the commit that added the rule). The observation is
  accurate and the proposed fix, deferring the decision until the row exists,
  re-creates the reported bug: a brand-new thread then reads as "one turn, and
  scrollable", arms, and drags the reader down through the first reply, which
  is the entire complaint. Leaving them at the top of their own long message is
  the intended outcome: they wrote it, they read down through it, and the
  chevron is one tap. Re-flag only with evidence that the two call sites moved
  after the render, or that the rule itself changed.
  (`components/chat/scrollState.ts`, `store/actions/chat.ts`.)

- **A superseded deep-link's late resolve retiring the standing follow is
  consistent with the landing it is attached to** (2026-08-10, same commit).
  `tryResolve` runs `stopFollowingBottom()` on the line above
  `smoothScrollToElement`, unconditionally, while the resolve BROADCAST below
  it is gated on `_pendingEventScrollClaim === claim`. A reviewer reasonably
  proposes gating the retirement the same way, since a first link superseded by
  a second keeps observing until its own deadline and can resolve late. Gating
  only the retirement makes it worse, not better: the stale call scrolls the
  container either way (the pin, the scroll and the pulse are all ungated by
  design, so a link that finally finds its target still lands), and a reader who
  has just been moved must not be left following. The two belong on the same
  line so they cannot disagree. Re-flag only if the late landing itself is made
  to stand down, in which case the retirement goes with it.
  (`components/chat/scrollState.ts`.)

- **`reachableScrollTop` rounding the anchor correction does NOT throw away
  subpixel precision the engines would have kept** (2026-08-11, Codex).
  `withScrollAnchor` (`components/chat/CreateThreadView.tsx`) measures the
  anchor through rects, in doubles, and then rounds the one number it writes,
  which reads as undoing the precision the measurement just won: `scrollTop` is
  a double on the way in and out, so an unconditional `Math.round` looks like up
  to half a pixel of self-inflicted drift. The engines do not keep the fraction.
  Measured on a seeded 12-turn transcript at a 105% root: WebKit stored **2377**
  for a written **2377.8** and the reader moved 0.8px, and Chromium stored
  **2499** for **2498.8**, at both device pixel ratios. WebKit TRUNCATES where
  Chromium rounds, so handing the engines the fraction is not neutral, it hands
  iOS up to twice the desktop's error; rounding first took the worst press in
  that run from 0.75px to 0.39px. The residual under half a pixel is the floor
  for any anchor correction, because layout is fractional and a scroll offset is
  not. Re-flag only with a measurement showing an engine that stores a
  fractional `scrollTop` it was handed.
  (`components/chat/CreateThreadView.tsx`,
  `e2e/turn-control-holds-the-reader-still-all.spec.ts`.)

- **Multiplication inside `calc()`, custom properties included, is not an
  unsupported-browser risk here** (2026-08-12, Codex). The context viewer's
  indent ladder computes a row's inset as `calc(var(--context-row-inset) +
  var(--context-depth) * var(--context-indent))` (`styles/steps.css`), where the
  depth substitutes a bare number, and a reviewer flagged the whole declaration
  as dropped on older WebKit, taking the tree's hierarchy with it. The premise
  is wrong twice over. It is CSS Values 3, in Safari since well before any
  macOS this app runs on, and Playwright's WebKit resolves the ladder to
  8/24/24/40px exactly as Chromium does. More decisively, the app cannot run at
  all on an engine that lacks it: EVERY `--duration-*` token is
  `calc(<literal> * var(--duration-scale))` (`styles/global/base.css`, pinned by
  `styles/__tests__/duration-scale-guard.test.ts`), so every transition in the
  app would be dead, and the desktop split's divider is
  `calc(var(--co) + var(--ddo) + var(--sr) * (100% - var(--co) - var(--ddo)))`
  (`styles/panels/shell.css`), a unitless var times a parenthesized expression,
  which is strictly more than the ladder asks for. Re-flag only with a named
  engine, in the supported set, measured dropping one of these declarations.

- **One shared toast column is the chosen design, not a revert of the per-pane
  fix.** `34098b4c2` gave each pane its own `.toast-column`, so a toast raised
  in one pane could not push the other pane's toasts down. A reviewer who finds
  every toast back in a single stack will read that as the same bug returning.

  It is a supersession, decided with the user and recorded in
  `docs/plans/2026-08-13-toast-banner-dialog-taxonomy.md` § Settled Decisions.
  The old bug is unreachable rather than tolerated: it needed two panes each
  holding their own toasts, and there is now one stack for all of them. Origin
  moved off the axis entirely, and each message goes to the surface matching its
  weight instead. The placement picker and the per-pane columns are gone, and
  `styles/__tests__/toast-corner-geometry.test.ts` pins the one corner stack.

  Re-flag only if per-pane columns come back AND a toast in one pane again
  displaces the other's.

- **An optional chain on state a guard already narrowed is load-bearing when
  the reader is a hoisted function.** A component early-returns on
  `devices === null`, so `devices.length` reads as safe below it. Inside a
  nested `function` declaration it is not: the declaration is hoisted above the
  guard, so TypeScript resets the narrowing and `devices.length` is
  `TS18047: possibly 'null'`.

  So `(devices?.length ?? 0)` in such a body is not dead defensiveness, and
  "simplifying" it fails the type check. This was flagged and reverted during
  the hardening of `PairedDevicesSection`'s revoke confirm. The narrowing holds
  in JSX and in an arrow function assigned after the guard, which is why it
  looks inconsistent.

  Re-flag only if the reader stops being a hoisted declaration, or the state
  stops being nullable. (`crates/lucidos-app/src/components/settings/PairedDevicesSection.tsx`.)

- **The header-control wash is written three times on purpose, and hoisting it
  to a token on the bar breaks it.** A reviewer sees
  `background: color-mix(in srgb, var(--header-fg) var(--header-control-veil), transparent)`
  in three rules of `styles/panels/shell.css` (a header `.icon-btn` hovered,
  toggled on, and both at once) and proposes one `--header-control-bg` on
  `.pane-header`. It cannot work. The browser substitutes a `var()` inside a
  custom property on the element that DECLARES that property. So the hoisted
  copy resolves the veil against the bar's resting `0%`, and every state
  inherits a transparent wash.

  The alpha is the only thing the states vary, so the wash belongs where the
  alpha is declared, on the same element. The same fact is what makes the badge
  ring work: `.app-header .badge` mixes the veil ON THE BADGE, so it reads the
  veil the control under it raised.

  Re-flag only with a shape that keeps the substitution on the state element.
  (`crates/lucidos-app/src/styles/panels/shell.css`, pinned by
  `styles/__tests__/header-badge-ring.test.ts`.)

- **The prose path matcher stopping at `?` or `#` is deliberate, not a
  truncation bug** (2026-08-21). `artifacts/report.html?v=2` links only
  `artifacts/report.html`, leaving `?v=2` as text. A reviewer reads that as an
  extension cut short at punctuation, and Codex flagged it.

  It is what the cached-list matcher already did with a query string.
  `extractDataPathTarget` strips a query and a fragment anyway, so the
  `data-path` is identical either way. `FILENAME_CONTINUES` therefore omits `?`
  and `#` on purpose while rejecting `-_~+%`, which really would continue the
  filename.

  Re-flag only if `extractDataPathTarget` starts preserving a query string.
  (`crates/lucidos-app/src/utils/linkifyPaths.ts`.)

- **A hyphenated word before a sub-tree name can match, and is left alone**
  (2026-08-21). The prose boundary accepts `-`, so `foo-knowhow/a.md` offers
  `knowhow/a.md` as a candidate. It looks like the `system-knowhow` prefix
  being sliced in half.

  `system-knowhow` itself is safe by construction: its match starts earlier, and
  earliest-start wins in `resolveMatches`, so the inner `knowhow` is never
  reached. What is left needs an English word hyphenated onto a sub-tree name
  and a real filename after it. Rejecting `-` as a boundary would cost more than
  that case is worth.

  Re-flag with a case that reads as ordinary agent prose.
  (`crates/lucidos-app/src/utils/linkifyPaths.ts`.)

- **The waiting indicator naming MORE sub-threads than the server counts is
  the honest direction, not an off-by-one.** `awaitedSubThreads`
  (`components/chat/WaitingPanel.tsx`) resolves rows from `threadMap` and
  subtracts only in one direction: a shortfall becomes an "and N more" row, and
  a surplus is listed. Codex flagged the surplus as P2 on the branch that added
  the panel, asking for the rows to be capped to the server's count.

  A capped list would hide a child the engine flags as awaited. The cut would
  also land on the newest child, which is the one that just started and the
  reason the count is briefly behind. Every listed row is a real sub-thread of
  this parent that the engine flags `awaited_by_parent`, the same flag the
  count counts (ADR 0672).

  The asymmetry with the `count <= 0` early return is deliberate and is the
  performance gate: the count decides WHETHER the thread is waiting on children,
  the map only names them, and the prompt row re-renders on every `threadMap`
  flush. Re-flag if a caller starts treating the row list as a counter, or if
  the count becomes the fresher of the two.
  (`crates/lucidos-app/src/components/chat/WaitingPanel.tsx`.)

- **An e2e `afterEach` that restores global workspace state asserts on purpose,
  even though a failed restore then reds a test whose body passed.** A reviewer
  reads the `enableMobileHeaderSticky` teardown in the four specs that turn the
  mobile header pin off. Seeing the helper's own `expect(res.ok())`, they
  propose a quiet restore, so teardown can neither mask nor invent a verdict.

  Quiet is the worse failure. `mobile_header_sticky` is a GLOBAL preference, and
  the e2e database resets only between projects. A restore that fails in silence
  hands live hide-on-scroll to every later spec in the project.

  The 2026-08-24 nightly is what that costs: `trigger-groups` lost its Save. The
  mousedown landed on the button and the mouseup on the wrapper, after the
  header shifted the form. That reads as a product bug in a spec which never
  touched the preference. A loud teardown names the real fault instead.

  Re-flag if the preference becomes per-context rather than global, or if the
  suite starts resetting the database between specs. Either would make a failed
  restore harmless.
  (`crates/lucidos-app/e2e/helpers.ts`.)

- **A reveal-on-type filter box answers a bare printable key and nothing else,
  which is the whole design, not a gap.** A reviewer notes that a hidden filter
  takes no paste and no IME key (`key: 'Process'`), one being a modifier chord.
  The search then reads as unreachable for those users.

  Neither reaches a box that is not there. Composition needs a focused editable
  target. An IME therefore does not start on the list div: the raw latin key
  comes through, reveals the box, and composes from the second character. Paste
  with nothing focused to paste into is a no-op wherever it lands, and the model
  list is short enough to arrow through. `Dropdown` has shipped this shape
  across every menu in the app since 2026-06, and `ModelSelectionPicker` matches
  it on purpose (`components/shared/typeahead.ts`).

  Re-flag with a report from a real IME user, or if a menu grows a list long
  enough that arrowing stops being an answer. Fix it in `typeahead.ts` for both
  menus, never in one.

- **A disabled `touchActivated` returning WITHOUT spending the tap gate is the
  contract, not a leak.** `onTouchEnd` bails on `!enabled()` before it touches
  the gate, so a press the gate recorded at `pointerdown` is still held. Codex
  flagged that as P2 and asked for a spend or a cancel on the way out.

  Spending there is the bug, not the fix. `enabled` means the touch path stands
  down and **the click path is left whole**, which
  `stands the touch path down while disabled, leaving the click path whole`
  asserts. Ruling on the gate is that path's job. A press spent on the way out
  hands it a clean slate, and the scroll the gate exists to catch then activates
  the button.

  The residue Codex describes is real and documented. `ActivationGate`'s own doc
  names it: an unspent press rules on the next activation arriving with none of
  its own, such as a keyboard Enter. Four things must line up to reach it:

  - the press goes past the threshold
  - the mode flips between the pointerdown and the lift
  - no click arrives
  - a keyboard or programmatic activation beats the next finger to the button

  A later `down()` overwrites the press outright, so an ordinary tap clears it.
  Re-flag with a fix that clears the residue and still leaves the click path a
  press to rule on. A report of a real dead keyboard activation does it too.

- **`useHideOnScroll`'s `rebasedTop` stamp has no explicit expiry, and must not
  grow one.** A reviewer sees a stamp set on each of our writes and never
  `-1`-ed on a timer, and reads it as state that outlives its event: a later
  navigation landing at the same offset would be misread as the old anchor, so
  the header would stay hidden instead of revealing.

  It cannot. A later navigation is itself a write of ours, so it re-stamps the
  offset and reveals the bars at the write (`onRebasedScroll`). The stamp is
  also spent by POSITION, on any scroll event landing more
  than a pixel away, and again when the container changes. A scroll event fires
  only when `scrollTop` actually changes. An event AT the stamped offset
  therefore means the container moved away and back inside one coalesced frame.
  The intervening write's own kind is then what the scroll class's `kind` reads. The 1px
  tolerance is there to let the iOS repaint nudge spend it.

  Expiring it eagerly would defeat the thing it was added for. An anchor
  correction's scroll event can arrive LATE, after the navigation window has
  closed and after another mark overwrote the kind. The position is the only
  evidence left that the write was ours.

  Re-flag with a reproduction: a header that stays hidden after a real
  navigation, with the offset it landed on.

- **`readScrollAnchor` scanning the transcript's children is NOT a duplicate of
  `recordAnchor`'s scan, and unifying them was weighed and declined.** Both walk
  the turns inside `.thread-feed` against the container's top and skip boxless
  ones, so a reviewer reads the second as copy-paste of the first.

  They answer different questions, and the difference is load-bearing both ways.
  `recordAnchor` (`scrollState.ts`, inside `makeScrollObservers`) wants ANY
  turn to hold the reader still across a reflow, with or without an id. Above the
  first one it deliberately answers null, so the correction is a no-op there.
  `readScrollAnchor` (`scrollAnchor.ts`) must name a child that survives a
  reload, so it takes only a `data-event-id` one. It falls back to the earliest
  turn, because "above the first turn" is a real reading position.

  They differ in shape too. One keeps the element, the other a rounded offset.
  Rounding `recordAnchor`'s would put sub-pixel error into a correction that
  ADR 0078 rounds at the write instead.

  Two turns being named differently by the two is therefore correct, not drift.
  Re-flag only if a THIRD scan appears, or if one grows a skip rule the other
  needs (see ADR 0152 for what each is for).

- **`anchorTargetTop`'s SUBTREE `querySelector` is deliberate, not a missed
  `:scope >`.** `readScrollAnchor` only ever names a direct child of
  `.thread-content`, so scoping the lookup to children reads as strictly
  cheaper: the walk's calls are all misses, and a miss over the subtree visits
  every element under it.

  It would also stop resolving a real anchor. A single queued follow-up is a
  direct child; once a second joins it, both move inside
  `<details class="queued-message-group">`. An anchor recorded before that move
  still names the turn, and only the subtree form finds it.

  The nested `data-event-id` a reviewer worries about (`.exchange-error`) cannot
  be returned instead. It carries a `ResponseFailed` id, which is not in
  `EXCHANGE_START_TYPES`, so no recorded anchor can name it. The exchange root
  precedes it in document order anyway.

  Re-flag with a measurement on a real thread, not with the asymptotics.

- **`windowReachesIndex` having no caller outside `threadWindow.ts` is the
  module's convention, not dead code.** Its only production caller is
  `windowMustReachIndex` fourteen lines below it, so an export reads as
  unnecessary surface.

  `countWithinBudget` has exactly the same shape: exported, called in-module by
  `seedRenderCount` and `expandRenderCount`, tested directly. The file header
  says why, the helpers existing so the window arithmetic is unit-tested without
  a component. Narrowing one of the pair and not the other is the drift.

  Re-flag only if the module stops testing its arithmetic directly.

- **`deadKeystrokeProbe`'s `input` listener is deliberately NOT gated on
  `isMobile()`, while its `beforeinput` one is.** A reviewer reads the two
  listeners side by side, sees one guard, and calls the other an oversight.
  Codex flagged exactly that on 2026-08-29, as desktop noise mixed into an iOS
  investigation.

  The gate is per VERDICT, not per module, and the docstring says so.
  `input-never-arrived` asks whether WebKit delivered the edit it announced,
  which is an iOS PWA question. `keystroke-lost` asks whether the draft took
  the box's value. That is platform-independent, and a real defect wherever it
  happens.

  It also costs nothing on a healthy desktop. The comparison re-reads the box
  at settle time, so every legitimate composer rewrite reads as healthy and
  writes no line: the slash menu emptying the field, a send clearing it. Each
  line carries the viewport block too, so a desktop episode and a phone episode
  are told apart on the line itself.

  Re-flag if a desktop false positive is actually observed in the log, or if
  the settle-time re-read is removed.

- **`seen-target.ts` roots its `IntersectionObserver` at the WINDOW while
  its verdict measures the transcript's band, and that is not the latching bug
  `useOnScreenInTranscript` warns about.** A reviewer reading the hook's comment
  goes looking for the same shape elsewhere and finds it one file over. The two
  really do measure different boxes: `isInViewport` reaches `isElementOnScreen`,
  which bands on the active scroll element.

  What makes it safe is that the observer is not the only notifier there. That
  watch also resamples on navigation, on a store change, on a DOM mutation and
  on a dwell timer. So an intersection entry it never receives is picked up by
  the next trigger. The hook has ONE notifier, so a missed entry there is
  permanent, which is why it roots at the verdict's own box.

  Re-flag if that watch loses its other resample triggers and comes to depend on
  the observer alone.

- **The prompt row's standing apply leaves the mobile keyboard up, and that is
  the point of it being a toggle.** A reviewer sees `StandingApplyButton` wear
  `.icon-btn` rather than `.action-btn`, notes that
  `installActionBtnBlurListener` matches `.closest('.action-btn')`, and reports
  a lost keyboard dismissal. Codex flagged it as P2 the day the pill became an
  icon.

  The listener's own comment says what it is for: an action button EXITS the
  compose state, so the keyboard raised while composing should drop with the
  tap. Arming a standing apply exits nothing. It sets a mode the engine acts on
  later, and the reader is usually mid-draft when they reach for it.

  Its neighbours settle it. The follow toggle, the call toggle and the WIP
  preview toggle all sit in this row, all carry `.icon-btn`, and none of them
  blurs. Under the pill this control was the one mode-arming button that took a
  reader's keyboard away. Re-flag only if arming comes to close the thread.

- **A *live utterance* row is matched by count alone, and a transcript event
  from a PREVIOUS call can still clear one. There is no client-side identity to
  match on.** A reviewer traces `handleEvent`'s tally against `writeRow`'s
  count-1 reset and points out the window: an old call's event, delayed past a
  hangup and a redial, increments the tally and clears the new call's first
  row. The suggested fix is to compare the voice session.

  **Superseded in part: the match is no longer a count.** A row is claimed by
  the WORDS it carries (`claimUtteranceRows`). An old call's event therefore
  clears a new call's row only when the caller repeated the sentence verbatim.
  What stands is everything below about the session id and the clocks: neither
  is available, and the words are the identity this entry calls missing.

  **The client is never told the session id.** ADR 0149 keeps it dumb, and
  `voice/frames.ts` carries no such field on any frame, so a call cannot name
  itself. The thread EVENTS do carry one, which is what makes the suggestion
  look reachable, and it is not: classifying the first event of a new call needs
  the id before that event has arrived.

  Timestamps are the other tempting correlation and are worse. The row's
  `created` is the browser's clock and the event's is the engine's. A browser a
  few seconds ahead would read every legitimate event as older than its row. No
  row would then clear on words, and every one would sit until its bound. That
  trades a rare lost pulse for a common stale bubble.

  The window needs an SSE event delayed across a hangup, a redial, a session
  open and 120 ms of speech. It costs one pulse vanishing a second early.
  Re-flag only if a call gains a client-visible identity.

- **RETIRED. The dead-press rescue no longer dispatches anything**, so the prior
  that defended its `activated` line is void. It argued that every path which
  could eat the dispatch was spent by the time it fired. That was about whether
  the LINE was honest, and it never asked whether the dispatch was WANTED.

  It was not. The settle clicked the commit face on a tap 138 px from Send and
  sent a draft nobody asked for. The commit is gone
  ([ADR 0225](adr/0225-composer-never-sends-by-itself.md)), and
  `deadPressProbe.ts` now dispatches no click on any path.

  Kept as a record, because the shape of the mistake is worth having. The prior
  answered a reviewer's narrow objection convincingly and in doing so made the
  wider one look settled. **A prior that defends a mechanism's honesty says
  nothing about its authority to act.**

- **The dead-press settle never presses anything, and a reviewer proposing it
  again is reopening a reversal.** A reviewer reads `commit-withheld` and sees
  an obvious improvement: the app knows the press died on Send, so run it. That
  is exactly ADR 0183, and exactly what ADR 0225 reversed after it fired wrongly
  on a real user.

  The evidence that would justify bringing it back is named in 0225: a run of
  `commit-withheld` lines at a `reachPx` of zero. Read the ledger before
  proposing it, and propose it as an ADR rather than as a review comment.

  **`commit-withheld` no longer exists.** The machinery that produced it was
  deleted by [ADR 0228](adr/0228-composer-recovers-on-the-keyboard-close.md), so
  the evidence above would have to be re-instrumented first. That is deliberate
  and does not lower the bar.

- **The composer probe no longer hit-tests a face at its own centre, and adding
  that back needs evidence rather than intuition.** A reviewer sees a probe for
  a dead button with no reachability check and proposes the obvious one: ask
  `elementFromPoint` at the face's centre, and repair when it answers something
  else.

  That check shipped for four rounds and was deleted by ADR 0228. It answered
  `unreachable: 0` through every episode it was built for, all thirteen checks
  of the last one included. The reason is structural: the face hit-tests to
  itself while the page receives no touches, so the question cannot see the
  state. It also cost a hit test and a computed-style read per face every three
  seconds, forever, on the phone that is already struggling.

  `silent-since-keyboard` is what replaced it. Propose the hit test again only
  with a ledger line showing a face that failed it.

- **The composer's stray verdicts are gated on the keyboard being UP, and that
  is a noise bound rather than an oversight.** A reviewer notices the wedge is
  keyboard-DOWN by definition and concludes the gate blinds the probe in exactly
  the state it exists for. The observation is correct, and it is recorded in
  ADR 0228.

  Dropping the gate writes a line for every scroll and every tap anywhere in the
  app, four a second. A ledger whose value is that a line is unusual cannot pay
  that. The `silent-since-keyboard` line carries `sinceInputMs` beside
  `sinceKeyboardMs` instead, so one line shows an input arrived after the close
  and went unnamed.

- **`renderMarkdown`'s post-sanitizer passes parse the document, and the parse
  is not waste to optimize away.** A reviewer sees `inDom` build a DOM per
  render, next to a `marked` parse and a DOMPurify parse, and proposes the
  string transform it replaced: one `replace` per pass, no third parse.

  Those string passes were both injection sinks, and the cause is structural.
  The HTML fragment serializer escapes `&`, `"` and U+00A0 inside an attribute
  value, and leaves `<` and `>` alone. So `<td` and `<img` reach the pass
  verbatim inside a `title`, and no regex can tell those from a real tag. Each
  pass splices into the tag it thinks it found. One put a column label in
  attribute-name position, and the other freed a real `<img onerror>` out of a
  `title` into element position.

  Two narrower repairs look sufficient and are not. A quote-aware tag pattern
  closes only one of the two `<td` shapes, and it makes the scan quadratic: a
  quoted run crosses every `>` between its quotes, and the serializer emits a
  raw `'` inside a value. Measured over 124 KB of one crafted span, 0.17 ms
  for `[^>]*` against 481 ms quote-aware. Counting quote parity before
  splicing closes neither shape, because a false start inside a value can
  carry even parity.

  The cost is paid where it is cheapest. `inDom` gates on the document
  mentioning `<img` or `<table` at all, so the streaming buffer, re-rendered
  per token, usually pays one substring search. On a document that does carry
  one, the parse measured 1.14x to 1.21x of the DOMPurify pass already there.

  Re-flag with a shape that keeps the parse and removes a pass, or with
  evidence the gate stopped covering the streaming path. Never with a string
  transform.

- **A settings component may read `credentials.value` with no loader of its
  own.** The obvious call sites look conditional: `store/startup.ts` fetches
  credentials only for `settingsSubview === 'accounts'`, and
  `openSettingsSubview` only for `key === 'accounts'`. A reviewer reading those
  two concludes a component on Models or Permissions renders against a
  permanently `not-loaded` signal.

  `SettingsView` holds its own mount effect calling `loadCredentials()` on a
  `not-loaded` signal. It sits beside the same effect for devices, OAuth
  accounts, chat models and repositories. Every settings subview renders inside
  it, so the fetch happens once per visit whichever subview is open.

  Re-flag only if that effect leaves `SettingsView`, or for a credential reader
  mounted OUTSIDE it.

- **`markHeldScroll` schedules a frame on every held write, and the churn during
  a glide is deliberate.** An efficiency-minded reviewer sees
  `rideSettlesOnTheEdge()` on a function a tween calls sixty times a second.
  They read the `cancelAnimationFrame` plus `requestAnimationFrame` pair as
  waste that belongs behind a guard.

  The pair is what COALESCES the check: one frame pending at a time, and each
  round supersedes the last one's question. A guard keyed on "is a tween
  running" would skip the frame the tween's LAST write schedules. That frame is
  the one verifying where the glide came to rest, which is one of the two sites
  the check exists for (ADR 0222). The body itself costs two number reads, and
  returns early while `_scrollAnimRaf` is set.

  Re-flag only with a measurement showing the pair on a scroll path, or if
  `settleTheRide` grows work beyond its guards.

- **An auxiliary `ContextCaptured` never reaches `exchange.steps`, so it cannot
  be what broke a queue verdict.** `isUningestedMessage` asks whether every
  step in a message's exchange merely landed there, and its exemption list
  names only `UNANCHORABLE_ASYNC_EVENTS`. Read that predicate alone and the
  conclusion looks closed. An *auxiliary model call* fires on a new message,
  files a step in the waiting message, and takes it out of the queue. The
  memory extractor and the title generator are the two that fire there. Both
  carry no `request_event_id`, and the waiting message really is `current`.

  `foldEvent` drops it first: `if (isAuxiliaryCapture(event)) return`, keyed on
  `purpose` being present and not `turn`. No auxiliary capture is ever a step
  of any exchange, which is also why it cannot bind a snapshot to a turn's row.

  Chased once as the cause of a queued message reading "Requesting" while the
  running turn read "Done". The real cause was `canQueueBehind` omitting
  `PromptInjected`. Re-flag only if `foldEvent` stops calling
  `isAuxiliaryCapture`, or if a capture starts arriving without a `purpose`.

- **The transcript's `keydown` arm deliberately has NO `e.target === el`
  check.** A reviewer reads `keydown` bubbling into a container listener and
  proposes one, citing `scrollState.ts`, which does make that distinction.

  The two handlers ask different questions. `scrollState` decides whether to
  stamp a reader GESTURE. Its own comment says a scroll key on a descendant
  "can still scroll the transcript", marking it a reveal instead. This handler
  decides whether to ask for older history, and a descendant is the ORDINARY
  case there: a choice card parks focus on its own button, and the browser
  scrolls the nearest scrollable ancestor for any key that button does not
  take. A target check would refuse the reader exactly where focus usually
  sits, which is the freeze the arm exists to end (ADR 0232).

  What separates a consumed key from a scrolling one is `e.defaultPrevented`,
  which this bubble-phase listener reads after the control's own handler has
  run. That is the guard, and it is already there.

  Re-flag only if the handler stops reading `defaultPrevented`, or if it grows
  a side effect a stray key could not safely take.

- **A *continuation fragment* wears NO `data-event-id`, so nothing that reads
  the attribute has to allow for one.** A reviewer sees a helper resolve the
  resting turn through that attribute. They then reason that the fold stamps
  the fragment with its first step's id, so the lookup answers for a step.

  The id exists on the exchange and is deliberately withheld from the DOM.
  `exchangeStarterId` (`store/thread-events/exchange-anchors.ts`) returns
  `undefined` for a fragment. Both `ChatExchange`'s root and `stampedEventIds`
  read it, so the attribute and the claim cannot drift. Stamping it would make
  one row of a turn addressable, and would collide with the failure card when
  that step IS the failure.

  Re-flag only if `exchangeStarterId` starts answering for a fragment.

- **A page of older history reporting whether it GREW the map cannot stall the
  fill, because a duplicate-only page is unreachable.** A reviewer sees
  `backfillOnePage` return `prependEventRows`'s answer rather than
  `snapshot.events.length > 0`. They note that `noteHistoryFloor` advances the
  cursor either way. They then read a page of rows the client already holds as
  a fold that reports nothing and freezes the walk.

  The cursor forbids that page. `get_thread_events_page`
  (`core/store/mod.rs`) selects `(created, sequence) < ($2, $3)` strictly. The
  floor is always the oldest row the client holds: `noteHistoryFloor` takes
  `events[0]`, and the live path only ever appends newer. So every row a page
  carries is older than everything held, and the two answers coincide. An EMPTY
  page cannot claim more either, `has_more` being `rows.len() > limit`.

  Re-flag if the cursor becomes inclusive, if a page is ever fetched without
  `before`, or if anything starts inserting events older than the floor.

- **An appearance key falling back from the served value to its local mirror
  is deliberate, `motion` included.** A reviewer sees `seeded()` in
  `packages/lucidos-sdk/src/boot/appearanceBoot.ts`, or `prefs['motion'] ||
  wsLocalGet(...)` in `ui.ts`. It reads a stale mirror as outliving a deleted
  preference.

  A device-scoped value can be absent from a served object for harmless reasons,
  such as a device id that changed. `resolveThemeModePreference` documents the same
  precedence for the same reason: a missing server value must not clobber what
  the device last settled on. The shell also clears the mirror whenever the
  engine serves no value (`cacheServedValue` in `store/actions/preferences.ts`),
  so a real reset reaches the next load.

  Re-flag only if the shell stops clearing the mirror on an absent served value.

- **A LEADING mark at the start of a line needs no word joiner.** The disk
  usage page's worktree swatch opens its title, inside the link button. A
  reviewer applies `frontend-css.md`'s "an icon never wraps away from its
  label" rule and asks for the `.explainer-slot` joiner after it.

  The joiner cannot help there. Nothing precedes the mark, so a break after it
  happens only when the mark plus the first word is wider than the whole line.
  Chromium and WebKit then break at the joiner anyway, which a render at a
  narrow width confirms, trailing direction included. The joiner guards a
  TRAILING icon, where earlier text can wrap in front of it.

  Re-flag only with a render where the mark drops while the mark plus the
  first word fits on one line.

- **A touch menu judges "keyboard up" by focus alone, not by a shrunk
  visual viewport.** A reviewer reports a field left focused after the user
  hid the keyboard (Android Back). `keyboardHolder` then names it, and the
  menu's filter box raises the keyboard again. The viewport check it asks for
  misses an iPad with a hardware keyboard, since that viewport never shrinks.
  Typing there would go back into the prompt. Playwright's emulation never
  shrinks it either, which would leave the behaviour untested.

  The miss costs one keyboard over a menu the user can type into. Re-flag only
  with a signal that tells a hidden soft keyboard from a hardware one
  (`components/shared/keyboardHandoff.ts`).

- **Only a coarse pointer hands the keyboard back on a step with no text
  field.** A reviewer reports that a phone-width window with a mouse skips the
  hand-back in `CodingAgentControlMenu` and `ModelSelectionPicker`, so the
  keyboard drops. That window has a physical keyboard, so nothing drops, and
  focusing the list is what keeps its arrow keys live. `keyboardHolder` still
  follows the touch layout, because `Dropdown` leaves its trigger unfocused
  there. Re-flag only with a fine-pointer device that shows an on-screen
  keyboard.

- **An unread Tree backfill state opens the confirm on purpose.** In
  `MemoryModuleSection.tsx`, `choose('tree')` asks `treeBackfillStarted()`. A
  reviewer objects that a click before the read lands, or after it fails,
  shows a returning user the first-time confirm. That is plan
  invariant I4: unknown reads as never started, because the confirm is the
  side that never spends money unasked. Re-flag only if skipping the confirm
  stops costing money, or the read becomes synchronous.
  (`store/actions/treeBackfill.ts`,
  `docs/plans/2026-10-07-tree-memory-settings-polish.md`.)

- **`settlesEndedTurn` matching every coding-agent `metadata` row does not
  misroute a follow-up's first row.** A reviewer reads it as sending a new
  turn's `BackgroundBashStarted` into the canceled turn before it. Only the
  Lucidos chat tools emit that row, so it never carries the `claude_code`
  channel. And `turnSettledLate` moves a row only when the earlier turn ended
  without an idle, while a stopped turn always writes `CodingAgentIdled`.
  Re-flag only if a coding-agent turn can end with no idle and its successor
  starts without a `SessionStarted`.
  (`store/thread-events/exchange-grouping.ts`.)

## Scripts (bash)

- **Linux PostgreSQL needs collection before and after a fresh pgvector build.**
  A reviewer proposes moving collection after the conditional extension build.
  `pg_config --sharedir` executes before that build and requires PostgreSQL's shared libraries too.
  The first collection makes it runnable; the second covers newly built extensions.
  Re-flag if PostgreSQL supplies a standalone `pg_config` without those dependencies.
  (`scripts/lib/stage_runtime.sh`, ADR 0577.)

- **A cargo test command may carry several name filters.** A reviewer reports
  that `test-engine.sh -- -- --exact a b` fails because libtest accepts one
  positional filter. libtest takes any number, and `--exact` applies to each,
  so `hs_engine_tests_command` retries every failed test in one run.

- **The engine input manifest reads absolute dep-info paths.** A reviewer
  reports that `engine_manifest.sh` drops relative dep-info paths when run
  outside the repository root. Cargo writes absolute paths into an uplifted
  `.d` file unless `build.dep-info-basedir` is set, and this repo sets none.
  Re-flag only if that setting appears.

- **The stale debug object prune checks cargo's lock, then deletes without
  holding it.** A reviewer reports a race: a cargo takes `.cargo-lock` after
  the last check in `prune_stale_debug_objects` and loses objects mid-link. But
  the delete list holds only generations that existed at listing time and that
  no binary links. A cargo starting later writes new generation names and
  hardlinks reused objects from the incremental cache, never from old `deps`
  names (ADR 0408). Re-flag only if rustc starts reading old generation names.

- **`scripts/lib/prose_scan.sh` measures sentence LENGTH on colon-split
  units, not on terminator-split sentences.** A reviewer reads a comment with
  one colon and a long run of words before the next period. They count it as
  one sentence against the 25-word cap in `.claude/rules/prose.md`, and flag
  it. `flush_para()`'s length pass splits on `/[.!?:]+/`, not `/[.!?]+/` (the
  pass used for the paragraph's sentence COUNT). The reason: a colon stands
  in for an em dash here (`.claude/rules/em-dashes.md`), so each half of a
  colon-joined pair is its own measurable unit.

  `./scripts/check-prose.sh` is the deterministic source of truth, and it
  already ran clean on the cited lines. Re-run it rather than hand-counting
  the whole sentence. Re-flag only a colon-split half over 25 words, or an
  actual `check-prose.sh` hit.

- **Several positional test filters after `--` are valid libtest input.** A
  reviewer sees `./scripts/test-engine.sh -- -- runtime::codex::driver_tests
  runtime::codex_app_server::driver_tests` in `scripts/lib/harden_suites.sh`
  and claims the harness takes only one filter. It takes any number and runs
  the union: that exact command reported `running 16 tests`, all passing.
  `CLAUDE.md` documents the same form. Re-flagging needs a failing run.

  The same goes for the early run's `ENGINE_TEST_ARGS='-- -- --skip …'`.
  `test-engine.sh` consumes the first `--`, so cargo sees one, and that run
  reported `16 filtered out`: the two driver modules.

- **`record_instance_port`'s `2>/dev/null || true` is deliberate, even though
  the marker it writes is load-bearing.** `install.sh`'s helper carries a long
  comment saying the `<data>/port` marker is the whole of instance discovery
  (no marker means invisible to `uninstall.sh --list` and unremovable by
  `--all --purge`), and then tolerates its own write failing, which reads like
  the silent-degrade the comment argues against. Three reasons it stays. Both
  call sites write it immediately after a `mkdir -p "$data"` that is itself
  `|| die`, so the directory provably exists and is writable a line earlier;
  the only remaining failure is a filesystem going read-only mid-install, which
  the very next step (`exec`ing the gateway, or health-checking the service)
  fails on anyway. The tolerance is inherited from `register_service`, where it
  is load-bearing in the other direction: a marker write must never abort an
  otherwise-successful registration. And the observable consequence is now
  asserted end to end rather than assumed, by `install-smoke.yml`'s front-door
  rungs 5-8 (`--list` must show the instance; `--all --purge` must remove the
  data dir and the shared runtime) and by `service_test.sh`'s marker +
  `service_list_instance_names` assertions on both foreground paths. Re-flag
  only with evidence of a real path where the write fails while the install
  otherwise succeeds. (`install.sh` `record_instance_port`.)

- **The em-dash hook's four `jq` calls must NOT be short-circuited by grepping
  the raw payload first.** `.claude/hooks/em-dashes.sh` spawns `jq` up to
  four times per `Edit` (tool_name, file_path, old_string, new_string), and the
  obvious optimization is to `grep -qF` the banned characters over the raw stdin
  and `exit 0` when absent, since a field cannot carry what the payload does not.
  It is not safe as written: JSON may encode the character as a `\uXXXX` escape
  rather than as raw UTF-8 bytes (`JSON.stringify` does not escape non-ASCII,
  but nothing in the hook contract promises it never will), and a raw-bytes grep
  would then wave the write straight through, silently disarming the primary
  gate. Decoding is exactly what the `jq` calls are for. A fast path would have
  to match the escape forms too, and the few milliseconds saved per edit do not
  pay for that coupling. Re-flag only with evidence that the payload encoding is
  contractually raw UTF-8. (`.claude/hooks/em-dashes.sh`.)

- **`dev-runtime.md` / `build-release.md` list scripts in `paths:` that their
  bodies never name — that over-match is deliberate.** Reviewers flag that
  `dev-runtime.md` matches `scripts/lib/{sleep,preflight,host_load_guard*,webkit_reaper*}.sh`
  and `scripts/lib/{sigterm_contract_test,wait_for_engine_shutdown_test}.sh`
  while its prose never mentions them — so a session editing one of those loads
  ~9.5k of rules that don't describe it. That is the chosen trade. The two rules
  are the ONLY ones matching anything under `scripts/`, so a path dropped from
  both gets **no rule at all**, and a silently-absent rule is indistinguishable
  from a rule that doesn't exist (the exact risk the split was warned about).
  Those libs are dev/e2e process infrastructure — supervisors, teardown
  contracts, host-load and WebKit reaping — living in the same lifecycle world
  the file's gateway/e2e sections describe, so the loose match is the safer
  side of the trade. Also do NOT re-derive "the lists should be `scripts/**`":
  a catch-all on either file defeats the split, since a build-script edit would
  again pull all 58.6k. Re-flag only if a third rule starts covering `scripts/`,
  or if one of those libs grows a home in another rule file.
  (`.claude/rules/dev-runtime.md`, `.claude/rules/build-release.md`, CLAUDE.md
  § rules index.)

- **Under `set -e`, a short-circuited `[ cond ] && action` does NOT exit the
  script — but `x="$(cmd)"` DOES.** These two look equally innocent and are not.
  Bash exempts "any command executed in a `&&`/`||` list except the command
  following the final `&&`", so when `[ "$rc" -ne 0 ] && overall_rc=$rc` takes
  the false branch the list returns 1 and execution continues — the idiom is
  safe at the end of a loop body, an `if` branch, or a top-level line (verified
  empirically; it is used throughout `scripts/lib/e2e.sh` and
  `scripts/e2e-browser.sh`). It is unsafe only as the LAST statement of a
  *function*, where the 1 becomes the function's return value. By contrast a
  bare assignment from a command substitution takes the substitution's exit
  status and IS subject to errexit: `set -e; x="$(exit 3)"` exits 3 on the spot.
  So a helper whose last command can fail (a `find`, a `grep`, an `awk`) must
  end `|| true` before its output is captured that way — see
  `_first_build_input_newer_than` in `scripts/lib/e2e.sh`, where a transient
  `find` error would otherwise abort the whole e2e run rather than just
  rebuilding. Flag the assignment form; don't flag the `&&` form.

- **`VAR=x some_function` does NOT leave `VAR` set after the function returns —
  so a test that asserts on `$VAR` afterwards can only ever pass.** A variable
  assignment prefixed to a *function* call is scoped to that call in bash's
  default (non-POSIX) mode and restored on return, unlike the same prefix on an
  external command. `HOST_LOAD_SAMPLER_PID="" HOST_LOAD_GUARD_DISABLE=1
  start_host_load_sampler` followed by `[ -n "$HOST_LOAD_SAMPLER_PID" ]` therefore
  reads empty even when the function really did spawn a sampler and assign the
  pid — a vacuous assertion that reports "not started" for both outcomes
  (verified empirically on bash 3.2). Assert on a side effect the function writes
  outside its own scope instead — a pidfile, a marker, a log line. Flag this shape
  in tests; the production call sites are unaffected because they read the
  variable *inside* the same call. (`scripts/lib/host_load_guard_test.sh`
  § `test_sampler_disabled_with_the_guard`.)

- **A single-quoted `trap` body that contains a double-quoted command path
  runs the command correctly — the quotes are not literal.**
  `trap '"$BIN/pg_ctl" -D "$DATA" -m fast stop || true' EXIT` registers the
  literal string at trap-set time (single quotes), then re-parses it as a
  shell command at fire time — at which point the inner double quotes are
  ordinary quoting (removed during parsing) and `$BIN`/`$DATA` expand. It does
  NOT try to exec a command literally named `"$BIN/pg_ctl"`. Verified
  empirically: the trap invokes the real binary with correctly expanded,
  space-safe argv. (`scripts/prototype/desktop-pg-pgvector-spike.sh`.)

- **`curl … | sh` pipes only STDIN; STDOUT stays the terminal.** In a
  `curl -fsSL …/install.sh | sh` invocation the pipe connects curl's stdout to
  the shell's stdin (fd 0); the shell's stdout (fd 1) and stderr are inherited
  from the controlling terminal. So a child script's `[ -t 1 ]` (stdout-is-a-tty)
  test is TRUE under the documented one-liner — e.g. `install.sh` runs
  `scripts/web-dev.sh`, whose `elif [ -t 1 ]` branch prints the listening line
  and returns (it does NOT take the blocking `wait`-on-supervisor branch), so
  the installer's success banner is reached. A reviewer reasoning "piped, so no
  tty → it hangs" has conflated stdin with stdout. The only invocation that
  makes fd 1 a non-tty is an explicit redirect (`curl … | sh > file`), which is
  not the documented path. (`install.sh`, `scripts/web-dev.sh` tail.)

- **`sloc.awk` resets string state at every line break on purpose, and the
  multi-line-string misreads that follow are the smaller error.** A reviewer
  notices `classify()` takes one line at a time, so a line inside a Rust raw
  string or a JS template literal that begins with `//` is booked as a comment,
  and reasons that an unterminated `/*` in such a string could eat the rest of
  the file. Both readings are correct about the mechanism and wrong about which
  way to trade. Measured 2026-08-03: 57 Rust lines and 12 TypeScript lines
  tree-wide, 0.02% of code, and 49 of the 57 are `//` comments inside JavaScript
  embedded in a raw string, so they are comments by any reading. Carrying the
  state means matching `r#"` to the `"#` with the same hash count and tracking
  unterminated `"` across lines; getting that wrong books an entire file as
  code and silently deletes its comment count, which is orders of magnitude
  worse than 69 lines. Per-line reset confines every misparse to one line. The
  runaway direction is already covered: the unterminated-block canary exits
  non-zero and names the file, and it is silent across this whole tree. Re-flag
  only with a measurement showing the multi-line share has grown materially, or
  with a tracker whose failure mode is bounded. (`.claude/skills/project-stats/sloc.awk`
  header § KNOWN LIMITS, fixtures in `sloc_test.sh`.)

  **Python docstrings are the one exception, and they meet that second bar.** A
  reviewer seeing `in_pydoc` carry across lines reads it as the reset above
  being violated. It is the exemption the entry invites: a docstring IS the
  comment in Python, so per-line reset does not misread a few lines, it books
  every docstring as code. The tracker is bounded the way the entry asks. It
  arms only for `.py`, matches an unescaped delimiter, and an unterminated run
  at end of file warns and exits non-zero. Re-flag only for a shape the
  fixtures miss, naming it.

  **The `has_comment = 1` at the head of that branch does NOT capture blank
  lines**, and the same reading is available against `in_block` above it. Both
  branches sit inside `while (length(s) > 0)`, which an empty line never
  enters, so `classify()` returns with both flags clear and the caller books
  the line blank. That is cloc's partition: a blank line inside a comment block
  is blank. The `python: docstrings are comments` fixture pins it with a blank
  line inside a module docstring. Read the loop guard before flagging this one.

- **`sloc.awk` decides Python docstring position from ONE line of memory, and
  bracket depth is the wrong upgrade.** A reviewer sees `py_prev_cont` remember
  only the previous line's last character, builds the case
  `QUERY = (` / `"select "` / `"""from table"""`, and proposes bracket depth
  instead.

  The gap is real and measures near zero. Count a bare string-literal line
  followed by a line-head triple quote: 0 hits in a 2,483-opener repo, 7 in a
  48,734-opener one, 0 in a third.

  The remedy costs far more than 0.01%. Depth counting must skip brackets inside
  strings and comments, which needs the cross-line string state the entry above
  rejects. Getting that wrong drifts silently and forever.

  That is not hypothetical. The throwaway depth counter written to size this
  residual reported 334 hits. Its first three examples were `def` signatures
  whose next line held an ordinary docstring, because brackets inside SQL
  strings had pushed the depth positive. One line of memory can mislabel one
  run. A drifting depth mislabels every run after it.

  Re-flag only with a corpus where the concatenation shape is material.
  (`.claude/skills/project-stats/sloc.awk`, `py_prev_cont`.)

- **`sloc.awk` closes a Rust block comment at the FIRST `*/` even though Rust
  block comments nest, and that is measured, not overlooked.** The language rule
  is real, so a reviewer correctly observes that `/* outer /* inner */ tail */`
  leaves ` tail */` read as code. Depth-counting was implemented on 2026-08-03
  and reverted the same day on the numbers. This tree contains no nested block
  comment; the only construct that ever incremented the counter was a false
  `/*` inside the glob `'**/*.md'` in the system-prompt raw string
  (`engine/chat/process/system_prompt.rs`, opened at the `r#"` on line 433).
  Because closing then needed two `*/`, that single-line misparse ran on past
  its own line and moved 5 lines of prompt text from code to comment, all of
  them wrong. A false `/*` inside a string is common (globs, regexes, URLs) and
  a nested comment is rare, so depth-counting amplifies the frequent error to
  fix the rare one, and it forfeits the per-line confinement the entry above
  depends on. Re-flag only alongside cross-line string tracking, which would
  remove the false opens first, or with a real nested comment in the tree.
  (`.claude/skills/project-stats/sloc.awk`, the `rust: block comments close at
  the first */, deliberately` fixture in `sloc_test.sh`.)

- **The e2e lock's emit capture records an empty `$LUCIDOS_WORKSPACE` as
  ABSENT, and that cannot address an event anywhere the live value would not**
  (2026-08-09, `_e2e_capture_emit_env`). The tempting flag is precise about the
  CLI and wrong about the consequence: `resolve_from_env` really does
  `env::var(..).ok()`, so `Some("")` is distinct from `None`, and the capture
  really does collapse the two. What the two forms then DO is the part to check.
  `Some("")` joins `.lucidos/ports` onto an empty root, giving a path relative to
  the process cwd, with no fallback if it is missing. `None` walks up for the
  same file starting AT that same cwd (`walk_up_for_ports` tests `start_dir`
  before its parents). So wherever the empty form resolves at all, the walk-up
  resolves to the identical directory on its first iteration, and wherever the
  empty form errors, it addressed nothing to diverge from. The capture pins the
  cwd alongside the workspace precisely so this holds at both ends of a hold.
  Re-flag only if the CLI stops starting its walk-up at the cwd, or if something
  begins setting `LUCIDOS_WORKSPACE` to the empty string deliberately.
  (`scripts/lib/e2e_lock.sh`, `crates/lucidos-cli/src/workspace.rs`.)

- **The `drafts:65` leaked-Continue window is nav-to-nav, so it says nothing
  about which mobile-webkit phase runs first.** A reviewer reads the phase order
  in `_run_browser_project_body` and finds the incident in
  `docs/e2e-test-decisions.md`. They object that running the CC phase first puts
  every navigation spec inside the documented lifetime of a leaked Continue
  process.

  Both ends of that incident are NAV specs. Neither
  `coding-agent-question.spec.ts` (the leak) nor `drafts-all.spec.ts` (the victim)
  calls `pickComposeDestination`, so both land in the navigation phase whichever
  order runs. What the split changed there was alphabetical distance: it removes
  the CC-destination files that used to sit between them, which brings the victim
  ~40s closer to the leak. That is a property of the split, not of the order, and
  reversing the order does not touch it.

  The order is decided on memory. The reasoning sits in the block comment above
  `run_specs_chunked`, and in the "cheap half goes first" section of the decision
  doc. Re-flagging needs a leak whose SOURCE is a CC-phase spec and whose victim
  is a nav one, with a measured window, not this incident.

## CI workflows

- **`front-door`'s payload gate on `push: rc/**` racing the RC publication is
  the chosen design, not an oversight.** Reviewers flag that the job fetches
  `https://rc.lucidos.dev/install.sh` the moment the rc branch is pushed, while
  the RC copy is published by a separate, asynchronous step — so an ordering
  skew reds a perfectly good release candidate. The mechanism is real; the
  conclusion isn't. Three reasons it stays: (1) the race is inherent to the
  requirement "check the RC payloads on every `rc/**` push", not to any one
  assertion — with the baked-version check removed, an unpublished route still
  soft-404s and rung 1 still reds at the HTML sniff; (2) fail-closed is the only
  correct posture for a gate, since a gate that cannot see its artifact must not
  pass, and the diagnosis names the likely cause verbatim ("the site publisher
  has not published this RC's installer yet"); (3) the payload legs are
  independent of the rest — they red alone, and `smoke` / `dmg-verify` /
  `tarball-smoke` are unaffected. (Since `front-door-macos` was added there are
  three payload legs — `front-door` plus its two macOS matrix legs — reading the
  *same* origin, so an unpublished RC reds all three at once. That is one
  failure reported three times, not three independent findings.) The
  "trigger after publication" alternative IS what the *production* front door
  does (a publisher-fired `workflow_dispatch` after `SitePublished`); the RC
  gate deliberately runs earlier so nothing reaches the real path unchecked.
  Re-flag only with new evidence that the publisher cannot publish before the
  rc push — in which case the fix is a bounded poll for the matching baked
  version, NOT dropping the assertion.
  **That bounded poll now EXISTS, for a second and distinct race (2026-07-31).**
  The publisher does publish before the rc push (`release.sh` blocks on
  `scripts/lib/release_rc_front_door.sh` until the origin serves the candidate),
  but that wait polls from one machine and therefore observes exactly ONE
  Cloudflare POP, while a runner resolves to another whose edge cache can still
  hold the previous release's copy. v0.18.3 and v0.18.5 both reddened a
  front-door leg on that alone, and on v0.18.5 only `macos-latest` reddened
  while `macos-15-intel` and `ubuntu` read the correct version off the same
  origin, which is a per-POP cache rather than an origin regression. Rung 1
  therefore re-reads a mismatch, and only a mismatch on the push arm, to a
  bounded budget with a cache-busting query nonce plus no-cache headers, warns
  loudly when it converges late, and still exits on expiry. So a reviewer
  proposing "retry the version check" is describing what is already there: the
  live question is only whether the budget or the cache-busting still fits the
  observed lag, and the arming wait's single vantage point stays deliberately
  unchanged so the next failure of this shape is unambiguous.
  (`.github/workflows/install-smoke.yml` § front-door, `scripts/release.sh`
  § `print_rc_gate_handoff`.)

- **`front-door-parity`'s asymmetric severity is deliberate, and so is its
  checkout.** Two things about that job read as inconsistencies and are not.
  (1) *Production serves a route the candidate does not* is FATAL while the
  reverse is only a WARNING. Reviewers propose symmetry. It would be wrong: an
  in-flight candidate that ADDS a publish route legitimately leads production
  until publish, so a symmetric gate reds the daily cron through every such
  release window. The direction is not left uncovered either, it is covered
  later and harder: once the GA publishes, production's own served installer
  declares the route and `front-door` rung 1 reds fatally on it. Likewise
  "missing at both" is a warning because that is `front-door`'s verdict to give,
  in the same daily run. (2) It runs `actions/checkout` while `front-door`
  pointedly does not. The no-checkout rule protects the *subject* of the test:
  front-door's whole input must be what the origin serves. Parity's subject is
  still the two origins, and `front_door_parity.sh` derives every route set from
  the served scripts; the tree is only the measuring instrument, which is what
  buys ShellCheck coverage and a hermetic test. Re-flag only if the harness
  starts reading routes from the checkout.
  (`.github/workflows/install-smoke.yml` § front-door-parity,
  `scripts/lib/front_door_parity.sh`.)

- **`release-tarballs.yml`'s delete-then-upload attach loop cannot clobber a
  signed macOS tarball.** Reviewers read the automatic `release: published`
  attach — which runs for all four matrix entries, macOS included, and deletes
  any same-named asset before uploading — next to the claim that the signed
  macOS tarball comes from `build-dmg.sh --emit-tarball`, and conclude that CI
  overwrites a signed asset with an unsigned one. It cannot: **nothing else
  ever attaches a headless tarball.** `build-dmg.sh`'s only `gh release upload`
  sends exactly the DMG + `Lucidos.app.tar.gz` + `.sig` + `latest.json`, and
  `release.sh` never passes `--emit-tarball` — so `--emit-tarball` is a
  capability no release flow invokes, and every `lucidos-<ver>-<triple>.tar.gz`
  on a Release came from this workflow. (Confirm on any release by asset
  timestamps: on v0.17.0 the DMG trio landed at 04:08:53 and all eight headless
  assets at 04:19–04:51.) The macOS tarballs a user downloads are therefore
  unsigned, which is accepted rather than accidental — a `curl`-fetched file
  carries no `com.apple.quarantine` xattr so Gatekeeper never assesses the
  runtime (ADR 0027's reasoning), and `install.sh`'s `verify_runtime_executes`
  runs the gateway once at install time so a refusal is loud and immediate.
  Re-flag only if a release path starts attaching a signed headless tarball
  (then the clobber ordering becomes real), or if macOS begins quarantining
  curl-fetched files.
  (`.github/workflows/release-tarballs.yml` § attach step, `scripts/build-dmg.sh`
  `gh release upload`, `.claude/rules/build-release.md` § Linux tarballs via CI.)

- **`front-door` and `front-door-macos` duplicate their step bodies ON PURPOSE,
  and the asset preflight is duplicated with them.** A reviewer meets two nearly
  identical validate steps, two payload sniffs, two ~80-line preflights and two
  health polls, and proposes a composite action, a `needs:` chain, or a shared
  `scripts/lib` helper. All three break something load-bearing. The jobs must
  report **independently**: a Linux-only outage must not hide the Mac verdict or
  the reverse, which a shared job or a `needs:` edge would do. `front-door` must
  keep **no checkout**, since its entire input has to be what the origin serves,
  so a `scripts/lib` helper is unavailable to it by construction (that rule is
  what `front-door-parity` is explicitly carved out of, and it pays for the carve
  by not being a front-door job). And a composite action is a third dialect on
  top of two host families that genuinely differ, in the launch shape (`launchd`
  exits 0; the container holds the foreground) and in bash version (Apple ships
  3.2, hence `${FD_HDR[@]+"${FD_HDR[@]}"}` on the macOS side only). The real
  hazard of duplication, silent divergence, is answered with a test rather than
  a refactor: `scripts/lib/front_door_gate_test.sh` runs every invariant **once
  per job**, so a fix landing in one job reds. Re-flag only with evidence the two
  have diverged in a way that test does not cover, and then extend the test.
  (`.github/workflows/install-smoke.yml` § front-door + front-door-macos,
  `scripts/lib/front_door_gate_test.sh`.)

- **`front_door_gate_test.sh`'s file-wide `# shellcheck disable=SC2016` is the
  correct scope, not a blanket silencer.** Every needle in that file is LITERAL
  shell text to find inside the workflow (`"$INSTALL_PID"`, `$tarball_url`,
  `$RUNNER_TEMP/front-door-payloads`), so the `$` must reach `grep` unexpanded.
  Expanding any of them, all unset in the test's own shell, would turn the needle
  into the empty string and the assertion into a vacuous pass, which is the one
  failure a drift test cannot afford. Per-line disables were considered and are
  worse here: nine of them across the file, each restating the same reason. Note
  that even the `FASTFAIL=...` assignment trips SC2016, so hoisting needles into
  variables does not avoid it. Re-flag only if the file grows a use of single
  quotes where expansion WAS intended.
  (`scripts/lib/front_door_gate_test.sh` header.)

## Plugins & triggers (ADR 0019)

- **The `trigger.toml` projection is gitignored-by-`.git/info/exclude`, and that
  degrades gracefully (to untracked files) when `.git` is a worktree *file*
  rather than a dir.** `ensure_trigger_toml_gitignored` (`triggers/definition.rs`)
  writes `<ws>/.git/info/exclude`; in a git worktree `.git` is a file, so the
  write silently no-ops and the projected `trigger.toml` files show as untracked.
  This is INTENDED and acceptable: real Lucidos *workspaces* are normal repos
  (`.git` is a dir), and the files are a derived read-model regenerated from
  events anyway — untracked is harmless. Re-flag only if workspaces start being
  provisioned as worktrees. (`triggers/definition.rs`.)

- **The boot rebuild rewrites every `trigger.toml` unconditionally (no
  content/mtime compare).** `rebuild_trigger_definitions` runs once at boot in
  `spawn_blocking` over a handful of triggers; the writes are deterministic
  (identical bytes when unchanged) and the files are gitignored, so there's no
  git churn and the cost is negligible. Not worth a content-equality
  short-circuit. (`triggers/definition.rs`, `scheduler/mod.rs` boot path.)

- **`appSearchOpen` / `appSearchQuery` are deliberately shared by the Apps and
  Plugins panels.** Only one of the two panels is visible at a time, so one
  search-state pair serves both (the store comment says so). A leftover query
  can carry across a panel switch — this is the same accepted behavior the old
  Installed/Store tabs had, not a new correctness break. Re-flag only if the
  panels become simultaneously visible. (`store/store.ts`, `store/actions/apps.ts`.)

- **`get_recent_threads` dropping the `proposed` out-of-window
  bypass does NOT lose work behind the archive curtain.** The outer `WHERE` only
  returns inbox rows + the contiguous archived window — it no longer force-loads
  an archived row whose `coding_agent_change_state` is `proposed`. This looks like it violates the
  "archived-with-pending-changes routes to Current" invariant
  (`display_section`, test `archived_with_pending_changes_routes_to_current`), but
  archived + `proposed` is an UNREACHABLE state: `ChangeProposed`
  (the event whose pending `changes` row the state follows) and `CodingAgentIdled` both
  transition the thread `to_inbox` (`thread_lifecycle.rs` transition table), so a
  proposed CC thread is always inbox; `is_blocking` removes the Archive action
  while an in-workspace change is pending; and the external-repo archive cascade
  emits `ChangeApplied` (clearing proposed) before `ThreadArchived`. The
  `display_section` arm is a defensive property, not proof of reachability.
  Re-flag only if a path is added that writes a pending `changes` row WITHOUT a
  `ChangeProposed`/`to_inbox` transition. (`core/store/threads/summaries.rs`,
  `engine/thread_lifecycle.rs`.)

- **`base.css` is NOT served to app iframes — host-only theme tokens belong in its
  theme blocks.** `/api/v1/sdk-iframe.css` is exactly two `include_str!` pieces
  (`crates/lucidos-api/src/api/sdk.rs`): the engine's own `sdk_iframe.css`
  (which carries its OWN "keep in sync with base.css" token mirror) plus
  `shared-components.css`. A reviewer may flag a new host-chrome token in
  `base.css`'s `html`/`html[data-theme-mode]` blocks (e.g. `--focus-pill-*`) as
  "ships to every app iframe" or "belongs in `host-components.css`" — both wrong:
  base.css never reaches apps, and `.claude/rules/frontend.md` explicitly keeps
  ":root/theme token blocks" in `base.css` (`host-components.css` is for component
  *rules*, not tokens; `--header-gradient`/`--titlebar-strip-bg` are the
  host-chrome-token precedent). The js-sdk.md "Theme variables" drift rule applies
  only to tokens added to `sdk_iframe.css`/`shared-components.css` themselves.
  Re-flag only if the token is added to one of those two served files without the
  doc row. (`styles/global/base.css`, `crates/lucidos-api/src/api/sdk.rs`.)

- **BOTH bodies carry an explicit `font-size` now, and so do form controls.
  Deleting either one to "let it inherit" is a bug that has shipped three
  times.** The host body is `--font-size-md`. The app iframe body is
  `--font-size-sm`, the chat prose step (ADR 0319), so do not "restore" it to
  `md` to match the host. This entry used to say the opposite for the host, on
  the theory that every host text element names its own token, so the host
  body's computed size was a value nothing rendered at. It carried a re-flag
  clause, *"re-flag only if the host shell starts rendering real body text at the
  unstyled root size"*, and on 2026-08-12 that clause fired: Settings > System >
  What's New shipped release notes larger than the version heading above them,
  because `.whats-new-notes` styled its padding and stopped. The theory required
  100% coverage forever, and one miss renders visibly wrong, so the host was
  given the same default as the iframe on 2026-08-13.

  **Why the failure is always "too big".** The root is
  `var(--user-ui-scale)`, which is exactly `--font-size-xl` (`1rem`, labelled
  "section headings"), while the host body is `--font-size-md` (`0.8125rem`)
  and chat prose is `--font-size-sm`. Text that reaches the root is therefore
  well ABOVE prose, not "unstyled".
  Reviewers reading a too-large surface should look for a MISSING declaration
  before looking for a wrong one.

  **Three separate deletions, so the history is the point of this entry.**
  `2a742266b` (2026-06-19) dropped the iframe's `body { font-size: 0.875rem }`
  reasoning that it "made app text permanently smaller and the user's UI-scale
  preference look ignored". Both halves were wrong: `0.875rem` is a `rem`, so it
  tracked the root the whole time, and 14px sat at the TOP of the host's range
  rather than below it. That was measured against the host body's *computed*
  size instead of against any pixel the host paints. Restored as
  `--font-size-md` on 2026-08-05 after a user reported apps rendering a scale
  step larger than their threads. The host's own absence caused What's New, and
  the control gap caused `.welcome-dismiss` to paint in Arial while sizing
  itself correctly from a token.

  **Controls are a separate default, not the same one.** A control inherits
  nothing from `body`: the UA stylesheet applies the `font` shorthand to it.
  `base.css` hands the family and size back with LONGHANDS on
  `input, textarea, select, button`, and the shorthand must never be used there,
  because it also resets `font-weight` and `font-feature-settings` (which would
  give Fira Code's ligatures back to every control at once). `html` is
  deliberately absent from that selector list: `font-size: inherit` on the root
  would override the ui-scale declaration, both being element selectors.

  Pinned by `api::sdk::tests::iframe_body_is_sized_from_the_type_scale`,
  `styles/__tests__/text-defaults-guard.test.ts`, and the rendered
  `e2e/type-scale-all.spec.ts`. Re-flag if any of the three defaults goes missing,
  or if a `font` shorthand appears on the control rule.
  (`crates/lucidos-api/src/api/sdk_iframe.css`, `styles/global/base.css`.)

- **`openScaleModal` deliberately does NOT blur the UI-scale trigger button, and
  the trigger uses plain `.settings-option`.** A reviewer (Codex did) may flag
  that the value button stays `:focus`'d under the full-screen scale modal, so a
  focus ring "could" show behind the dim backdrop on WebKit/iOS, and propose
  blurring it on open. This was actually tried (a `document.activeElement.blur()`
  in `openScaleModal`, plus a `.settings-value-button` class overriding the
  outline) and **reverted at the user's explicit request** — the retained focus
  ring behind the modal is original, long-standing behavior AND, empirically, is
  NOT the "weird halo" users report: that halo is the *mobile slider thumb* (the
  old `background-clip:padding-box` + transparent-border trick shrank the visible
  dot to 1.25em and let iOS's default thumb bleed through; fixed by the solid
  2.5em thumb in `toggle.css`). iOS also does not persist a focus ring on a
  `<button>` after a tap. Re-flag only with evidence the *value button's* ring is
  actually visible behind the modal AND is what a user reported. (`components/
  shared/scaleModalState.ts`, `styles/settings/toggle.css`.)

- **`thread_has_unactuated_continuation` defaults to `false` (= emit anyway) on a
  DB error — deliberately.** Reviewers flag that a transient DB failure on this
  guard query lets `resume_pending_switches` emit a fresh `ContinuationRequested`
  while the startup orphan re-dispatch separately drives an older unactuated one —
  two event ids for one thread past the per-EVENT idempotency set. That trade-off
  is chosen: the alternative (skip the emit on error) can silently strand a
  user's auto-resume, which is the exact zombie bug the mechanism exists to fix.
  The double-actuation corner needs a transient DB failure precisely on the guard
  query AND a scan-vs-commit timing race, and is bounded downstream by the spawn
  claim (`agent_session/spawn_claim.rs`, ADR 0442): the second actuation finds the
  first run's entry and spawns nothing. Never two live `--resume` subprocesses.
  Re-flag only if the claim is removed or the default flips.
  (`crates/lucidos-agent-session/src/engine/agent_session/spawn_dispatcher.rs`,
  `crates/lucidos-engine-boot/src/engine/engine_version.rs`.)

- **The Notifications "Unread" tab has no inline `failed`-state error surface —
  deliberately.** Reviewers flag that `NotificationsView` renders
  `unreadNotifications` for the "Unread" tab, and `loadUnreadNotifications` never
  sets `'loading'` or `'failed'` (it applies in place so the bell badge never
  blinks to 0 on a reload), so a *total* cold-start outage — every unread load
  failing from app-start through panel-open — leaves the Unread tab on a
  delay-gated skeleton forever instead of a `<LoadableError>`. That is chosen:
  the unread set is a best-effort poll (`.claude/rules/frontend.md` §
  "Carve-out: best-effort telemetry") whose failure IS surfaced — the debounced
  connection dot and the "Unread count is stale — couldn't reach the engine after
  3 tries" toast (`unreadLoadFailures`) — just not inline in the tab. A skeleton
  is the least-bad inline option: a blank panel looks broken, and rendering "No
  unread notifications" on an outage would be a FALSE empty (violates "failed must
  look different from empty"). Any single successful load heals it permanently,
  and reconnect / resume / any SSE all retry. The single-source design (Unread tab
  == badge source) is the whole point — routing the tab back through the
  `failed`-capable `notifications` browse fetch would reintroduce the badge/list
  drift this fixed. Re-flag only if the badge stops deriving from
  `unreadNotifications`, or if `loadUnreadNotifications` gains a surfaced failure
  state that the view could read without blinking the badge.
  (`crates/lucidos-app/src/components/notifications/NotificationsView.tsx`,
  `crates/lucidos-app/src/store/actions/notifications.ts`.)

- **Only the `data/` writable root is width-checked; the git-common-dir root is
  not — deliberately.** Reviewers notice the asymmetry in
  `codex::sandbox_writable_roots`: the resolved `data/` path goes through
  `widens_past_the_workspace` (which refuses `data -> .` / `data -> /`, so a
  symlink can relocate the sandbox hole but never widen it), while the git
  common dir is pushed straight on. The guard is absent there because the case
  is unreachable, not because it was forgotten: the git root comes from `git
  rev-parse --git-common-dir`, which always answers with a `.git` directory
  belonging to the worktree's own repository. For it to contain the workspace,
  the workspace would have to live *inside* `<repo>/.git/` — not a layout the
  engine can produce. Adding a guard for it would be unreachable defensive code
  on a security-sensitive path, where an unreachable branch is strictly worse
  than none (it reads as a real case and invites someone to "fix" it). Both
  roots ARE canonicalized, which is the property the seatbelt actually needs —
  that one is load-bearing and covered by
  `the_git_root_is_canonicalized_too_not_just_the_data_root`. Re-flag only if
  the git root ever starts coming from somewhere other than git's own
  resolution (e.g. a config-supplied path).
  (`crates/lucidos-agent-codex/src/codex.rs`.)

- **`TriggerRunHistory.created_at` is DB-clock on purpose, and its
  fail-open case is accepted.** A reviewer who has just read the clock-skew
  fix in `triggers/run_history.rs` will notice that `last_run` is carefully
  engine-clock while `created_at` is plain `events.created`, and flag the
  `SlotPredatesTrigger` check as failing open under the very skew the fix
  addresses. That is correct and known: `TriggerCreated` carries no
  engine-clock timestamp in its payload, so there is nothing else to read.
  The consequence is bounded — a brand-new trigger fires *once* for a slot it
  never existed for, which is exactly the behavior that predates the check —
  and it can never produce a double-fire, because that is guarded by
  `last_run`. Making it exact means adding an engine-clock field to the
  `TriggerCreated` payload, which would only help triggers created after the
  change. Re-flag only with a proposal that also covers legacy rows, or if
  `last_run` ever starts feeding on a DB-clock value again.
  (`crates/lucidos-engine/src/triggers/run_history.rs`.)

- **The no-Lucidos-source spawn guard does NOT break cross-workspace
  `run_coding_agent` — the forwarding path returns before it.** Reviewers see
  `if folder_input.is_none() && !crate::paths::has_lucidos_source()` in
  `agentic_loop_special_tool.rs` and flag that a packaged install can no longer
  route a folder-less spawn to a `workspace="dev"` target that *does* have a
  checkout. It can: the `workspace_arg` branch a few lines above returns
  `cross_workspace_run_coding_agent(...)` outright, so a cross-workspace call
  never reaches the guard, and the receiving engine applies its own check via
  `run_session`'s `unregistered_lucidos_root`. The guard is local-spawn-only by
  position, not by an explicit `workspace.is_none()` term — which is what makes
  it read as unguarded. (Codex flagged exactly this on 2026-07-29; the *prompt*
  wording was genuinely over-broad and was scoped, but the code was correct.)
  Re-flag only if the cross-workspace early return moves below the guard.
  (`crates/lucidos-agent-loop/src/engine/agentic_loop_special_tool.rs`,
  `crates/lucidos-agent-session/src/engine/agent_session/run_session/run.rs`.)

- **A blank `client_secret` on an `oauth_client` credential is a deliberate
  choice, not a missing validation.** Reviewers see `prepare_oauth_flow` and
  `refresh_oauth_if_needed` accept an absent/blank `client_secret` where they
  used to `ok_or("Missing client_secret")`, and the modal no longer marking the
  field `required`, and flag it as a dropped guard that will produce a broken
  half-configured credential. It is the feature: `ClientAuth::from_secret`
  reads a blank secret as OAuth's *public client* (RFC 8252) and authenticates
  the redemption with PKCE (`S256`) instead — the correct shape for a desktop
  app, and the only way a Microsoft Entra "Mobile and desktop applications"
  registration can be redeemed at all (a secret there fails with
  `AADSTS90023`). The confidential path is unchanged and pinned by snapshot
  tests over the authorize query params and the exchange form pairs. Re-flag
  only if a code path starts sending PKCE *and* a secret together, or omits
  the secret on the refresh leg while sending it on the exchange leg (the two
  legs must agree on client type).
  (`crates/lucidos-core/src/core/oauth.rs`,
  `crates/lucidos-app/src/components/credentials/CredentialModal.tsx`.)

- **`CALLBACK_HOSTS` accepts `[::1]` even though the IPv6 bind is
  best-effort.** `resolve_redirect_uri` runs before `CallbackListener::bind`,
  so it cannot know whether `::1` actually bound, and a reviewer will flag the
  window where an IPv6 override is accepted on a host that then falls back to
  IPv4-only. Accepted: no provider is known to require the IPv6 literal (it is
  documented as the last-resort form), the fallback logs
  `IPv6 loopback [::1]:… unavailable`, and the flow still fails inside the
  existing 120s timeout rather than silently succeeding wrong. Re-flag with a
  provider that actually needs `[::1]`, or if the bind result becomes available
  before the resolve.
  (`crates/lucidos-core/src/core/oauth.rs`.)

- **`emit_or_log` after a committed write is the engine's contract, not a
  dropped error.** Reviewers see a store method commit its row in one
  transaction and then emit through `emit_or_log`, and flag that a transient
  failure inside `emit` is swallowed while the method still reports success,
  so the write can land without its projection/SSE event. Accepted: every
  `SystemEvent` emitter in the engine works this way (`emit_or_log` logs under
  `[EventBus] <ctx> emit failed`), `EventBus::emit` owns its own transaction so
  there is no caller-owned tx to join, and propagating would report failure for
  a write that actually succeeded, sending the user into a retry against a row
  that already exists. `RepositoryStore::register` is the worked example: the
  cost is one missed live refresh, and nothing durable is lost because a live
  repo's name resolves from the `repositories` row itself and the next client
  load refetches the list. Re-flag only where the emit is the ONLY record of
  the state change (nothing re-derivable from the committed row), or once
  `EventBus` accepts a caller-supplied transaction.
  (`crates/lucidos-core/src/core/repositories.rs`,
  `crates/lucidos-core/src/engine/event_bus/mod.rs`.)

- **A store mutator taking `&EventBus` is the design, not a layering
  violation.** Reviewers see `core/` stores depending on the engine's EventBus
  and flag the inversion, or propose returning the event for the caller to
  emit. Accepted, and load-bearing: an event the caller emits is an event the
  next caller forgets, which is precisely how an agent-registered repository
  stayed invisible in every client's list. ADR 0032 makes the write path own
  the announcement, `core::announced_surfaces` classifies every surface, and
  source-scan tests fail a reachable writer that does not emit. Re-flag only
  with a concrete alternative that keeps the emit unskippable.
  (`crates/lucidos-core/src/core/announced_surfaces.rs`, `docs/adr/0032-a-state-write-owns-its-announcement.md`.)

- **A new table needs a registry entry, and "it has no consumer yet" is a
  classification, not a reason to skip one.** Reviewers propose deferring the
  decision until something listens. The registry's `Silent { reason }` arm is
  that decision, recorded, and the completeness test refuses a table without
  one. The point is that the next person re-decides instead of re-discovering.
  (`crates/lucidos-core/src/core/announced_surfaces.rs`.)

- **`POST /api/v1/triggers/run` stamps no actor, and that is the feature.**
  Reviewers read `.claude/rules/rust.md` ("mutating endpoints stamp the
  actor") and flag the handler. Two reasons it does not apply. The handler
  emits no `SystemEvent` of its own: the run's `TriggerExecuted` /
  `TriggerCompleted` come from the queue executor, exactly as for a scheduled
  fire. And an actor on those events is precisely the tell that would make an
  *off-schedule run* distinguishable downstream, which the design says it must
  not be (nothing has to learn a third kind of run, and `catch_up_decision`
  keeps reading `last_run` as "did this work happen"). Re-flag only alongside
  a decision to make manual runs distinguishable, which is a payload addition
  to `TriggerExecuted`, not a change to this handler.
  (`crates/lucidos-api/src/api/triggers.rs`,
  `crates/lucidos-engine/src/engine/engine_impl/trigger_runs.rs`,
  `docs/plans/2026-08-02-trigger-run-action.md`.)

- **The run action's in-fire recursion guard is in `trigger_runs`, not in
  `check_scheduling_tool_in_trigger`, and it does not cover the HTTP path.**
  Reviewers notice `run_trigger` missing from the scheduling-tool guard's match
  arm, or that a script trigger can reach the run endpoint over HTTP where the
  `ACTIVE_TRIGGER_ID` task-local is unset. Both are known. The guard is
  stricter than that function's contract (it refuses self-id too, because
  self-run recurses where self-pause terminates) and has to hold for the HTTP
  and CLI surfaces, which never reach that function, so stating it twice would
  drift. The HTTP gap is bounded by design: a trigger asking to run itself is
  already active, so the cron fire coalesces and comes back as
  `already-running`. Re-flag only with a way to propagate trigger context
  across the HTTP boundary.
  (`crates/lucidos-tools/src/engine/tools/scheduler.rs`,
  `crates/lucidos-engine/src/engine/engine_impl/trigger_runs.rs`.)

- **`upload_staged_assets` still `--clobber`s its artifacts while the previous
  `latest.json` is live, and that is the deliberate residual.** Reviewers see
  `gh release upload … --clobber` and note that on a corrective re-upload
  (`release.sh --attach-notarized` swapping in the stapled DMG) the release
  already carries a manifest, which stays readable for the seconds its payload
  is being deleted and re-uploaded. That is true, it is documented at the site,
  and the two obvious closes are worse: removing the manifest first turns a
  possible 404 on the payload into a guaranteed one on the manifest for the
  whole upload, and skipping artifacts already on the release needs an identity
  test GitHub does not offer (it exposes no asset checksum, and name-plus-size
  would admit shipping a stale updater payload). The change that mattered is
  done: the FIRST publish no longer advertises a payload before it exists, which
  is where the 8h06m v0.16.0 window came from. Re-flag only with a way to make
  the re-attach upload just the DMG, which is a change to what `release.sh` asks
  for rather than to how this function honours it.
  (`scripts/lib/release_upload.sh`, F8 in
  `docs/audits/2026-08-02-macos-update-path-audit.md`.)

- **A Settings `data-search-anchor` must render UNCONDITIONALLY, never inside a
  `Loadable`'s loaded branch.** This entry was first written the other way round,
  dismissing the concern, and the escape clause it left ("re-flag only with a
  caller that can realistically fire before its target's data loads") was
  satisfied within the same change: adding `access:network` and
  `coding-agents:repositories` to the search index gave both anchors a caller,
  Search Everywhere, that fires from a COLD Settings open. `SettingsView`'s
  scroll effect does one `querySelector` on the commit where the subview mounts
  and then clears `settingsScrollTarget` whether or not it matched, and its deps
  (`[settingsScrollTarget.value, settingsSubview.value]`) do not change when a
  child's fetch lands, so there is no retry: the jump silently drops the user at
  the top of a long page. Both sites now render the section header (and its
  anchor) in every state and gate only the body. A source scan cannot catch a
  regression here (an anchor inside a never-taken branch still reads as
  present), so this ledger entry is the guard: when you add an anchor, check it
  is outside the Loadable.
  (`crates/lucidos-app/src/components/settings/NetworkAccessPage.tsx`,
  `SettingsView.tsx` `repositoriesSection`.)

- **`hasRenderableResponseContent` counts a `step` as drawn even though
  `responseBody` closes it when `showSteps` is off.** Reviews read that as an
  incomplete mirror: with steps collapsed the renderer draws no row for them,
  so a boundary holding only a step would supposedly still open an empty panel.
  It does not. `getEventToggleState`'s `showStepsToggle` is the same predicate
  (`some(isStepMechanics)`), so a step present means the body always renders the
  "Show steps" button: visible content, and the affordance that reveals the
  rest. The predicate is about whether a panel is worth opening, not about which
  of its rows are currently expanded, and threading `showSteps` into it would
  make an exchange's panel appear and disappear as the user toggles a global
  preference. The narrower shape the concern usually reaches for, a lone
  `CodingAgentToolResult`, produces no step at all: that arm only resolves a
  pending step, it never pushes one. Re-flag only if `showStepsToggle` stops
  keying on the same predicate, which would make the button genuinely absent.
  An `event_wait` needs none of this reasoning since 2026-08-08: it is a
  *transcript marker*, not step mechanics, so no toggle can hide it and it is
  drawn whenever it is present.
  (`crates/lucidos-app/src/store/thread-events/exchange-render.ts`,
  `store/event-rendering.ts` `getEventToggleState`.)

- **The event-wait routes bind the caller's thread only when the caller HAS
  one.** `refuse_event_waits_for_another_thread` refuses a request whose
  thread-bound origin token names a different thread than the path, and lets an
  UNTOKENED request through. Reviews read the second half as the check being
  incomplete: any local process could then list or stop any thread's
  subscriptions. The asymmetry is deliberate and is the narrower of two
  choices. The realistic actor is an agent, and an agent is by construction a
  Lucidos-spawned subprocess carrying a token it cannot re-point, so the check
  covers exactly the caller whose isolation the tools promise. An untokened
  caller is the ordinary local API surface that every sibling
  `/threads/:id/...` route already trusts (`continue`, `answer-question`,
  `archive`, and the register route itself), and archiving a thread already
  stops all of its subscriptions, so refusing here would move a trust boundary
  without closing the capability. Widening it is a cross-cutting decision about
  the whole local API, not a property of these three routes: re-flag only with
  that decision made, or if an agent path is found that reaches them without a
  token.
  (`crates/lucidos-api-threads/src/api/threads/actions.rs`, ADR 0052.)

- **The *plugin catalog cache* clones its rows on the way out, and that is the
  cheap side of the trade.** `merge_with_registry` clones every cached plugin
  that survives the registry filter, and a reviewer reaches for a borrow or an
  `Arc`. The caller consumes the result at once and then mutates it twice, so a
  borrow buys nothing. An `Arc` in the cache would add an atomic to every access
  to dodge a clone the request pays anyway. Re-flag only with a measurement
  showing the clone dominates.
  (`crates/lucidos-core/src/core/plugin_catalog_cache.rs`, ADR 0243.)

- **`applyMarketplaceMutation` spreading the previous `scanning` and
  `scanned_at` forward is deliberate.** A reviewer reads the spread as carrying
  a stale flag. The mutation changed the registry, not the scan behind the
  plugins, so the engine's last answer is still the client's truest. Blanking it
  would claim the rows have no age, and the refresh it fires corrects it anyway.
  Re-flag only if the spread starts carrying a field the mutation invalidates.
  (`crates/lucidos-app/src/store/actions/plugin-marketplaces.ts`.)

- **A scan that fails outright still leaves the update-notice marker alone, and
  that ordering is unchanged.** A reviewer tracing `scan_into_cache`'s early
  returns reads the empty-registry marker clear as newly unreachable. That
  branch still runs before the installed-plugins read and before the scan,
  exactly as it did when the code was one function. Only a registry the engine
  cannot READ skips the clear, which was true before too. Re-flag only if the
  empty-registry check moves after another fallible step.
  (`crates/lucidos-engine/src/scheduler/plugin_updates.rs`.)

## Settled architecture questions

- **A device hand-over checks only the id it adopts, not the old id.** A
  reviewer reads that `claims_another_device` never checks `old_device_id`,
  so one paired device can absorb another's row. That grants nothing new:
  any identified caller can already rename or delete any device
  (`/api/v1/devices/:device_id/name`, `DELETE /api/v1/devices/:device_id`).
  Every paired device carries the same authority, and `gateway_users` says a
  user is identity without authority. Re-flagging needs a design that gives
  devices per-person authority first, not a check on this one route.

- **A legacy pin migrates to nothing.** A reviewer reads that old
  `WidgetPinned` rows draw no chip and asks for a migration that turns each
  into a dashboard tile. ADR 0621 chose this on purpose: one-offs would flood
  a dashboard, and the widget's inline card stays in the transcript. Only
  Home's old pins seed the dashboards. (`engine/dashboard.rs`.)

- **No shared turn-lifecycle orchestrator across the agent-session loop and
  the chat agentic loop** — ADR 0003. The seam already exists
  (`lifecycle.rs` pure decision functions + the typed terminal helpers).
- **External-repo coding-agent threads stay out of the change/dot/blocking
  machinery** — ADR 0001.

- **A rule cut from a tool schema is not a rule lost when the static system
  prompt states it** (2026-08-07, tool-schema budget trim). The trim's whole
  method is that where the prompt and a schema both carry a policy, the schema
  keeps a pointer or nothing and the prompt keeps the rule, so a reviewer
  reading only the diff sees deletions that look like dropped rules. The
  plugins "do NOT claim it succeeded" instruction was flagged this way and is
  in `system_prompt.rs`'s PLUGINS section verbatim. Before flagging a removed
  instruction, grep `system_prompt.rs`, `process_helpers.rs` and the
  `system-knowhow/*.md` body the schema now names. Re-flagging needs evidence
  that NO surface carries it, not that the schema no longer does.

- **`scaledDurationMs` is called at render time in three components and inside
  an effect in a fourth, and both are correct** (2026-08-09, animation-speed
  scale). A reviewer will read the split as an oversight in whichever direction
  they notice first: either "these three needlessly re-render when the slider
  moves" or "ContentPane's fuse never picks up a slider change". Neither is a
  bug, because the two shapes are asking for different things. A render-time
  read (`ThreadDrawer`, `ThreadView`, `AppUiInline`) feeds a `useLingeringFlag`
  whose linger is a *prop* held across renders, so it MUST subscribe or a
  mid-animation slider change would leave the old linger in place; the resulting
  re-render costs nothing at the rate a human drags a slider. An effect-body read
  (`ContentPane`'s nav-cover fuse) is evaluated fresh on each navigation, which
  is the only moment its value matters, so subscribing would buy a re-render for
  a value that is already re-read at every use. Re-flag only with evidence that a
  site's timer can now outlive a slider change without re-reading it.
  (`store/store.ts`, `components/layout/ContentPane.tsx`.)

- **A `SpawnRequest::Continue` spawn does NOT get a recovery system prompt, so
  `RESTART_NOT_REJECTION_RULE` does not reach it** (2026-08-10,
  answered-after-idle answer delivery). A reviewer looking at the
  `answered_after_idle` resume will reasonably assume the restart-not-rejection
  note from `docs/plans/2026-06-26-cc-restart-not-a-rejection.md` already covers
  it and flag the resume message's own framing as duplication, or flag "soft
  tension" between the two texts. It is neither: `resolve_run_worktree_context`
  selects `recovery_system_prompt` **only** when its `recovery_worktree`
  argument is `Some`, and the SpawnConsumer's Continue call passes
  `conflict_worktree` into that slot, which is `None` unless
  `resolve_continue_conflict_duty` found a merge duty. So an ordinary
  continuation runs on the plain `worktree_system_prompt` and carries no
  restart-not-rejection note at all, which is exactly why the framing has to
  ride in the message. Count the positional arguments before concluding
  otherwise: `run_direct_agent` takes sixteen, and `recovery_worktree` is the
  ninth. Re-flag only with evidence that the Continue path started passing a
  real recovery worktree or a `system_prompt_override`.
  (`engine/engine_impl/construction.rs`,
  `engine/agent_session/run_session/spawn_context.rs`.)

- **A fold key left in `collapsedExchanges` while `canCollapse` is false is
  intended, not a leak** (2026-08-10, turn collapse control). Reviewers land on
  this twice, from opposite ends: "the key is never pruned, so the fold
  re-applies and snaps a live turn shut with no user action", and "the reveals
  clear the key unconditionally, discarding a fold the user made deliberately".
  Both describe the same design and neither is a bug. `isCollapsed` is
  `canCollapse && has(key)`, so a step-only turn with the steps control off
  reads as unfolded while it is drawing nothing, and folds again when a row
  becomes drawable. That is the fold being honoured, and the two states are
  visually identical anyway (the control is unlit and the body is empty),
  which is what makes the transition invisible in practice. Pruning the key on
  the `canCollapse` false edge would silently discard the user's fold on every
  steps toggle; gating `expandExchange` on `canCollapse` would reintroduce the
  dead click it was added to remove, because the turn a reveal fires on is
  usually uncollapsible *because* the thing being revealed is hidden. Re-flag
  only with evidence that the two states became visually distinguishable, or
  that a key can be created for a turn the user never folded.
  (`components/chat/ChatExchange.tsx`, `store/store.ts`.)

- **The turn header's `align-items: flex-start` does NOT un-centre its icons,
  because every field is pinned to one row unit** (2026-08-10, turn header
  alignment; supersedes the entry that defended the centred version). This file
  carried the opposite prior for half a day: with `align-items: center`, a
  wrapped `.response-meta` / `.initiator-meta` is the tallest item on the row,
  so the chip and the turn controls centre against BOTH its lines and the
  executor's name lands half a line below the status. That was defended as a
  trade, on the grounds that flex-start would un-centre the icons against the
  label on every ordinary one-row header. The user reported the drop anyway,
  and the trade turned out to be avoidable: the headers now align at flex-start
  AND size every field to `--turn-header-line` (the chip via a min-height that
  adds back the padding its negative margin cancels, the turn controls
  directly, the cluster's first field directly), so the fields are equal-height
  and flex-start resolves to what centring gave. Measured in Chromium and
  WebKit: the one-row header is unchanged to the pixel, and the stacked status
  moves from 6.5px above the name's centre to exactly on it. So a reviewer
  proposing a return to `center`, or reading a lone field's min-height as
  redundant, is reading half the pair: neither half works alone, and dropping
  one field's unit drifts that field alone off the line. Pinned as a set in
  `styles/__tests__/turn-meta-stacking.test.ts`. Re-flag only with evidence
  that a field stopped resolving to the unit.
  (`styles/chat/response.css`, `styles/chat/input-messages.css`,
  `styles/global/base.css`.)

- **`was_attached: true` is unreachable, so an "attached wake loses its jump"
  finding is refuted by ADR 0049** (2026-08-10, the jump moved to the wake
  card). The reasoning is sound on its face and Codex produced it: an attached
  `EventWaitDelivered` is followed by the paired `await_event` `ToolResult`
  rather than by the `PromptInjected` that renders `EventDeliveryBody`, so
  moving the `Go to event` link off the arming row would leave such a delivery
  with no route to its matched event. What makes it moot is that the attached
  shape was retired on 2026-08-06 (ADR 0049, *Every event wait is detached*):
  **`was_attached` appears in no Rust file at all**, so the engine cannot emit
  one, and every delivery writes a `PromptInjected` re-entry anchor. The field
  survives only on the frontend wire type and its fixtures, for rows persisted
  before that date. Putting the link back on the arming card to serve those is
  the wrong trade twice over: the user removed it from there deliberately (it
  pointed at something that happened hours after the moment that card records),
  and a link appearing only on pre-2026-08-06 threads is inconsistent by
  construction. Re-flag only with evidence that the engine emits an attached
  delivery again, which would mean ADR 0049 was reversed.
  (`components/chat/chat-exchange-parts.tsx`,
  `store/thread-events/thread-event-types.ts`.)

- **`tryRestore` asking nothing about the container's position is the guard, not
  a missing one** (2026-08-10, scroll-memory restore window). The restore's
  retries write a saved offset over whatever `scrollTop` currently is, with no
  "has the reader moved" test beside them, and that reads as the yank the
  reader-owns-the-scroll rule exists to prevent. The test is there, one level up
  and asked correctly: the whole wait is retired by the reader's first GESTURE
  (`watchUserAction`, wheel / touchmove / pointerdown / keydown), so a retry can
  only ever run for a reader who has done nothing. A position test was tried
  first and removed after three reviewers independently refuted it: the app
  writes `scrollTop` all through that window without a navigation stamp (the
  browser clamping a shared container when shorter content swaps in,
  `restoreAfterReflow` across a pane resize, the render window compensating for
  prepended height, the iOS repaint nudge's ±1px five times per open), so a
  pixel delta reads our own writes as the reader and abandons the position for
  good. Re-flag only with evidence that an input event can reach `document`
  without the reader, or that a path arms the observers without arming the
  watch. (`hooks/useScrollMemory.ts`, `utils/userAction.ts`.)

- **The submit landing's FREEZING glide standing down for a same-owner tween is
  unreachable, not a missed supersede.** `glideToLiveEdge`
  (`components/chat/scrollState.ts`) leaves an in-flight glide of the same owner
  alone. A reviewer reasonably asks whether the hold's frozen last glide should
  outrank that, since a live-target tween is the chase the freeze exists to end.

  It cannot arise. A freeze is only ever asked for by `honourLanding`, and its
  three callers each exclude a running tween. `honourGrowth` returns on
  `_scrollAnimRaf !== null`. `animateScroll`'s `onDone` runs after
  `endScrollAnim`. And `followSubmit`'s direct call installs a landing whose
  resolver cannot answer on that same round: `awaitsNewTurn` needs a CHANGE from
  the snapshot it just took, and a card resolver's `drawnAtStart` equals its own
  reading.

  So the bypass is dead defensive code. A test for it cannot be written without
  driving the freeze from a path production has not got. Re-flag only if a
  freeze gains a caller that can run during a tween.
  (`components/chat/scrollState.ts`.)

- **The trash's optical correction reaching the queued-message trash too is the
  point of it, not spillover** (2026-08-11, Codex). `.icon-btn.row-icon
  .trash-icon` (`styles/global/host-components.css`) grows the glyph by the
  ratio of two measured fills, and `.queued-message-remove` carries `row-icon`,
  so the correction lands on the queued trash as well as the trigger group
  heading's. That reads as a targeted fix leaking onto an unrelated control,
  and the comment's "the pencil it sits beside" makes it read that way twice
  over, since nothing sits beside the queued one. The pencil is the REFERENCE
  for how much of its box a glyph in this icon set paints, not the reason: the
  trash under-fills wherever it renders, so the correction is right at every
  site taking this box, and the user asked for both places to grow in the same
  breath ("Same trash as queue? I guess we can make it taller both places?").
  Scoping it to `.trigger-group-delete` would put the two trashes back at
  different sizes in one nominal box, which is the inconsistency the shared
  class removed. Re-flag only with evidence that a `row-icon` site wants the
  UNCORRECTED glyph, which would be an argument for a second box, not a
  narrower selector. (`styles/global/host-components.css`,
  `styles/__tests__/trash-icon-optical-size.test.ts`.)

- **`onResize` writing the live edge twice for a box change that also grew the
  transcript is idempotent, not a redundant scroll** (2026-08-13). The box-change
  branch and the growth branch are two of `keepTheLiveEdge`'s three callers, so a
  resize that changes the box AND grows the content under an armed reader who was
  on the edge satisfies both, and the second call writes `liveEdgeTop(el)` again.
  That reads as a double write to a fresh reviewer, and it is, but it targets the
  same number: nothing between them changes `scrollHeight` or `clientHeight`, so
  the assignment is a no-op the browser fires no scroll event for. Collapsing
  them is not free, because the box-change caller is also the condition whose
  fallthrough runs `restoreAfterReflow`, and `honourGrowth` returns early on a
  pending landing, so folding the two would leave a box change with a landing in
  flight holding neither the correction nor the edge. That state is unreachable
  today (`armFollowOn` clears the landing and a submit made while armed installs
  none), and depending on it to place a write is exactly the coupling the early
  return should not acquire. Re-flag only if the callers stop sharing
  `keepTheLiveEdge`, or if something between them can change the container's
  geometry. (`components/chat/scrollState.ts`.)

- **`classify_build_failure` naming a `cargo clean` remedy for a build script
  that failed on a missing path is a SUGGESTION, not a repeatability verdict**
  (2026-08-14). The recognizer looks like it is deciding something load-bearing,
  and an earlier revision of it genuinely was: it set `repeatable` from that
  shape, which removed the toast's Retry button. Codex flagged it correctly:
  the same output comes from a build script whose input is genuinely absent,
  where a rebuild fixes it and a clean does not.

  The verdict now takes BOTH the recognized shape AND an observed repeat, which
  is why it looks redundant. Each half answers a false positive the other
  causes. The shape alone fires on a genuinely missing input. Repetition alone
  fires on two unrelated errors sharing one generic line (`error[E0308]:
  mismatched types`), which is a user midway through fixing things.

  Re-flag only if one half is dropped, or if a remedy string gains the power to
  remove an affordance on its own.
  (`crates/lucidos-engine-boot/src/engine/engine_version.rs`,
  `crates/lucidos-app/src/store/actions/engine-update.ts`.)

- **`arm_question_resume_if_live` guards on `Canceled` alone while its three
  neighbours share `answer_resolves_without_resume`** (2026-08-15). It reads as
  an inconsistency somebody forgot to sweep, and it is deliberate.

  The shared predicate answers "does the engine owe this answer a follow-on
  turn?", and `Canceled` and `Superseded` both answer no. This function asks a
  different question: "is a live subprocess about to keep running?" A canceled
  thread is being torn down, so there is nothing to arm. A superseded one is
  not: it wakes, finishes the turn it was in, and reads the follow-up after
  that. Arming it is what stops those post-answer events being dropped as
  post-terminal stragglers.

  Re-flag only if `Superseded` stops implying a live continuing session, or if
  a third answer-less kind appears and needs sorting into the two groups.
  (`crates/lucidos-event-wait/src/engine/agent_question.rs`, ADR 0082.)

- **`lucidos-eval` passes its database URL as a `psql` argument** (2026-08-18).
  Looks like the `DATABASE_URL`-in-argv leak `.claude/rules/rust.md` bans, and
  it is a different situation.

  That rule is about the AGENT running `psql` through the Bash tool. The URL
  then lands in the persisted tool-call payload the steps UI renders.
  The eval harness is a binary spawning its own subprocess, so there is no
  transcript. The base is an operator-supplied local dev credential, and it is
  the only string that carries host, port and credentials for every arm.

  Re-flag if the harness runs `psql` through an agent tool, or if the base
  starts holding a credential that is not a local dev one.
  (`crates/lucidos-engine-bin/src/bin/lucidos-eval/workspace.rs`.)

- **A `CodingAgentToolResult` clears the event-wait park unconditionally, with
  no `tool_use_id` match** (2026-08-19). Reads as too broad, because an
  unrelated result would end the park while the wait's own call is pending. So
  a reviewer reaches for matching the wait's id against the result's.

  That match is not expressible. A wait a CODING agent arms comes through the
  CLI route, which mints its own `cli-<uuid>` for `EventWaitStarted.tool_use_id`
  (verified on a real thread). No `CodingAgentToolResult` ever carries that id,
  so an id-gated arm never fires and the park never ends. The chat agent's
  `await_event` does carry the model's id, and its result is a plain
  `ToolResult`, which this arm does not touch.

  What is left is honest. A coding-agent tool result means that subprocess is
  alive and answering, which is the opposite of a parked turn. An abandoned park
  produces none.

  Re-flag if the CLI route starts recording the agent's own tool id, or if the
  arm widens to the chat agent's `ToolResult`.
  (`crates/lucidos-app/src/store/thread-events/exchange-render.ts`.)

- **The 8-char short thread id keying a worktree directory is a system-wide
  identifier, not something the diff endpoint chose** (2026-08-21). Codex
  flagged it twice on the branch that taught `get_thread_cc_diff` to fall back
  to `deterministic_worktree_path`: two thread uuids sharing a prefix resolve
  to one directory, so one thread's diff could answer for the other.

  The observation is right and the altitude is wrong. `SHORT_THREAD_ID_LEN` is
  8 (`git_ops/worktree.rs`), and two consumers weigh more than this reader.
  `resume::resolve_worktree_path` hands both colliding threads the same spawn
  target, so they would share a worktree before anyone clicked Diff. And
  `worktree_cleanup_ops::parse_thread_short` recovers a full uuid by prefix
  lookup, then deletes what it resolved. A guard on the read side alone leaves
  both, and makes the Diff button stricter than the thing that built the tree.

  What the branch DID owe is the unknown-id case, which was new: an id naming
  no thread reaching a real one's worktree, unscoped. That is closed by
  `thread_owns_a_coding_agent_worktree`.

  Re-flag if the residual case is raised against `short_thread_id` itself, with
  the spawn and cleanup consumers in scope. A read-side-only guard is the fix
  this entry rejects.
  (`crates/lucidos-api/src/api/repositories.rs`.)

- **The classifier pin reaches an arm through the harness's own `boot_engine`
  and not through the gateway's `spawn_engine`.** That is the harness topology,
  not a gap in the pin. A reviewer notices that `arm_engine_env` sets
  `LUCIDOS_FORCE_QUERY_CLASSIFICATION`, while
  `lucidos_gateway::stack::spawn_engine` builds its own set through
  `engine_env_overrides` and would spawn an unpinned engine.

  It would, and nothing about the pin changes that. The harness boots each arm
  itself, on the port the gateway registry already holds. The gateway therefore
  adopts that engine on the first proxy hit, rather than spawning a second one
  against the same database. A gateway spawn happens only if an arm engine has
  died, and such an engine loses the arm's whole configuration rather than just
  the pin: the harness's port, its resolved TLS pair, everything `boot_engine`
  passes. The run is already invalid at that point, and the void that pinning
  replaces is still in `analyse.rs` to catch the retrieval half of it.

  Re-flag if the gateway gains a path that spawns an arm engine on a healthy
  run, or if the harness stops booting its arms itself.
  (`crates/lucidos-engine-bin/src/bin/lucidos-eval/workspace.rs`, `crates/lucidos-gateway/src/stack.rs`.)

- **`DEVICE_ID_KEY` looks origin-global and is not.** A reviewer reads
  `localStorage.getItem('lucidos-device-id')` and notes that the gateway serves
  every workspace from one origin. The conclusion is that a migration guarded on
  that value runs once per browser, skipping every workspace but the first.
  Raised against the gateway device-identity adoption, where it would
  have stranded each later workspace's push subscription and preferences.

  It does not, because `installWorkspaceStorage` (`utils/workspaceStorage.ts`)
  overrides `getItem`/`setItem`/`removeItem` on the `localStorage` instance and
  prefixes every key with `ws:<slug>:`. `GLOBAL_KEYS` is the entire exemption
  list and holds only cross-workspace keys. That file says the device id in as many words:
  each workspace has its own device identity, deliberately. So the read is
  per workspace, and the migration runs once per workspace.

  Re-flag only if `lucidos-device-id` joins `GLOBAL_KEYS`, or if a caller reads
  it through a realm that bypasses the override. That file's header enumerates
  the three that do: the `index.html` FOUC IIFE, the engine-served
  `sdk-prefs.js`, and the SDK's `_storage.ts`. A fourth fails the build, at
  `no-raw-storage.test.ts`.
  (`crates/lucidos-app/src/utils/workspaceStorage.ts`,
  `crates/lucidos-app/src/utils/deviceIdHeader.ts`.)

- **A *model selection* is saved as two preference writes, and that is not a
  torn pair.** A reviewer reads `saveModelSelection`
  (`store/actions/preferences.ts`) and sees `savePreference(modelKey, …)` then
  `savePreference(reasoningKey, …)`. A network error between them leaves the
  new model stored beside the old effort, so the stated pairing is broken.

  The two writes really are sequential, and the pattern predates the helper.
  `setChatModelSelection` saves `chat_model`, then `chat_reasoning_efforts`.
  What makes it survivable is that **neither
  end trusts the stored pair**. The picker clamps for display
  (`clampToOffered`), and `RoutingProvider::effort_for_model` clamps the request
  at the wire. A stale effort is therefore a value nothing acts on. That is why
  the pair is stored as two independent keys rather than one JSON value
  (ADR 0107). The failed write also surfaces: `savePreference` toasts.

  Re-flag if either clamp is removed, or if a caller starts reading the stored
  effort without one. Re-flag too if `PUT /api/v1/preferences` grows a
  multi-key write, which would make the pairing free.
  (`crates/lucidos-app/src/store/actions/preferences.ts`,
  `crates/lucidos-core/src/llm/reasoning.rs`.)

- **`pairing_label_for` drops the gateway's label when the header's device id
  differs from the body's.** It looks like a needless refusal. It covers the
  hand-over window, where a client still registers its old `localStorage` id
  while the gateway names the new one. Taking the label there would name two
  rows alike, on the Devices page and in the agent context. Re-flag if register
  stops taking the device id from the body.
  (`crates/lucidos-engine/src/api_shared/actor.rs`.)

- **The three underline affordances are not one class waiting to be extracted,
  and the audience split is why.** `.accent-link`
  (`styles/global/shared-components.css`), `.event-name-link`
  (`styles/chat/event-rows.css`) and `.event-wait-subscription-filter`
  (`styles/chat/waiting-indicator.css`) each carry a button reset plus the same
  40% accent underline, ramping to full on hover. Read as copy-paste, that
  argues for one shared atom the three compose with.

  The first of the three cannot compose with anything. `shared-components.css`
  is `include_str!`d by the engine and served to every app iframe. So a base
  class living there ships to apps, and one living anywhere else is unreachable
  from it. Moving `.accent-link` out is worse still, since it is
  part of the documented app-facing class contract. That leaves a two-copy
  extraction across two chat files, where the copies already differ in what
  they do with colour: `.event-name-link` keeps its chip background and darkens
  it on hover, and the other two only tint text.

  Re-flag if a fourth copy appears. Re-flag too if the two chat rules converge
  on identical colour behaviour, which would make a chat-local base class carry
  its weight.

- **Two glossary entries still say "panel-less" where the term is now
  *Escape-only registrant*, and that is deliberate.** `docs/glossary.md`'s
  § Overlay stack and § Thread filter panel each use the adjective in a
  descriptive clause. A reviewer applying `.claude/rules/glossary.md`'s
  one-name-root rule reads that as a half-finished rename.

  Both clauses sit inside single-line paragraphs of ten and eight sentences,
  several of them well over the word limit. `scripts/check-prose.sh` scores an
  edited line as added. So retouching either one to swap two words makes every
  pre-existing breach in that paragraph a failure to fix. `.claude/rules/prose.md`
  forbids exactly that: "Never start a repo-wide sweep on your own." The term
  itself IS defined once, in the paragraph appended to § Overlay stack. Neither
  older clause claims to be a definition or an exhaustive list.

  Re-flag when either paragraph is being rewritten for its own sake, which is
  when the swap becomes free. Re-flag too if a THIRD spelling appears, since the
  argument here is only that the two survivors are ordinary adjectives.

- **A parked cron fire does NOT get re-fired by the missed-slot catch-up, even
  though it emits no `TriggerExecuted`.** `catch_up_decision` appears to gate on
  `TriggerExecuted` alone. A reviewer tracing the Thread Queue's
  boot handoff (ADR 0133) concludes the duplicate moves to the scheduler.

  It does not. The function takes `max(in_memory_last_run, history.last_run)`,
  and the in-memory half comes from `triggers/replay.rs`, which stamps
  `config.last_run` on **`TriggerStarted`** as well as on `TriggerExecuted`. A
  fire that started and then parked has already stamped its slot, so the
  decision reads `Skip(AlreadyRan)`. Only `history.last_run` is
  `TriggerExecuted`-only, and it is the weaker of the two inputs.

  Re-flag if the replay stops stamping `last_run` on `TriggerStarted`, or if
  `catch_up_decision` drops the in-memory input.

- **`ReleaseCheck::update_config` keeps `enabled: Option<bool>` even though its
  one field means no caller ever passes `None`.** A reviewer reads a single-field
  partial update as dead flexibility, and the wasted read-parse on the `Some`
  path as free to delete.

  The partial shape is ADR 0132's recorded decision: `updates.toml` is
  machine-global, every gateway on the machine writes it, and the write is a
  partial update that re-reads first. Collapsing to `enabled: bool` also turns a
  body naming no field from a settle into a 422. That is a wire change for a
  case nothing sends. ADR 0139 removed the second field and deliberately left
  the shape.

  Re-flag if ADR 0132's partial-update clause is superseded, or if a second
  field never returns and the wire contract is being revised for another reason.

- **`clampPanTransform` zeroing the pan at `scale <= 1` is correct now that the
  image popup can zoom below 1.** A reviewer sees that `zoomFloor` lets the
  scale fall under 1. That happens for an image whose own pixels sit below the
  fitted view. The early return then reads as a pan the function discards.

  It discards nothing. The image is a flex child of the popup slide under
  `max-width: 100%; max-height: 100%`, so its unscaled box never exceeds the
  container. At any scale at or below 1 the drawn image is inside the container
  on both axes. `overflowX` and `overflowY` are then both 0, so the full branch
  clamps to the same `(0, 0)` the early return answers.

  Re-flag if the popup's image loses that CSS containment, or if a caller starts
  passing an `imgW` measured somewhere the container does not bound.

- **`SpokenReplyGenerated` carries no turn identifier, and a barge-in still
  cannot land it in the wrong exchange.** A reviewer sees an event that groups
  by position alone. A barge-in produces a new `MessageReceived` and a cut-off
  spoken reply. So the reply looks free to land under the caller's follow-up
  instead of under the answer it interrupted.

  The order is fixed by the two events' own causes, not by luck. The client's
  gate fires after 120 ms of continuous speech (`voice/bargeIn.ts`). So
  `response.cancel` goes out near the START of the utterance, and
  `response.done{cancelled}` returns one round trip later. `UserTurnEnded` maps
  from `input_audio_transcription.completed`, which cannot arrive until the
  caller STOPS speaking, plus transcription latency on the same socket. So the
  cancel is acknowledged first, `record_spoken` emits first, and the reply takes
  the lower sequence. `run_call`'s loop is serial, so nothing reorders them
  after that.

  Re-flag if the gate moves to end-of-utterance, or if the engine stops sending
  `response.cancel` on `barge_in`. Also re-flag for a provider whose finished
  response is reported out of band from its transcription.

- **A `WorkDelegated` row IS drawn for the reader, through the history API.**
  A reviewer greps the SSE grouping path and finds
  `store/thread-events/exchange-grouping.ts` saying the event "draws nothing
  wherever it lands". They then read any claim about the caller SEEING one as
  wrong.

  A thread has two render paths and that comment covers one. The live path
  folds the event into an exchange and paints nothing. The reload path is
  `core/store/messages/build.rs`, whose `"WorkDelegated"` arm builds a
  `SessionMessage` with the `[Asked for you]` prefix, and `api/history.rs`
  serves those to the client as the transcript. A reported call showed one on
  screen, which is the evidence ADR 0200 was written from.

  Re-flag only if `build.rs` stops emitting the arm, or if `history.rs` stops
  serving `SessionMessage` to a client.

- **A `ROUTE_REACH` row binds the shell realm, and a standalone app tab
  escaping it is the recorded limit, not a hole in the row.** A reviewer
  narrowing or reading a row in `api/app_reach.rs` sees `enforce_app_reach`
  pass an unstamped request straight through. They conclude the refusal is
  worthless, because the same app in its own browser tab calls the route
  directly.

  The premise is right and the conclusion does not follow. ADR 0231 states the
  limit in its own words. Such a tab is a top-level document on the engine's
  origin, so no classification can bind it. The table is a boundary inside the
  shell and a contract everywhere else. There is nothing to gate on either:
  ADR 0156 decision 1 holds that nothing is unforgeable downward, so that tab
  IS the shell to the engine. The escalation also buys nothing there, since the
  realm already reaches `/credential-value`, `/changes/:id/apply` and
  `/restart`.

  Re-flag only with a distinct origin per app, which would make the tab
  attributable and turn this into a real gap. Pinned by
  `an_unstamped_call_is_untouched`.

## Product copy

- **An event-type chip showing plain words, with the raw type only on its
  tooltip, is not an accessibility regression.** A reviewer sees
  `data-tooltip={chip.name}` on an inert `<code>` in `eventNameChip`
  (`components/chat/EventRow.tsx`) and on the waiting panel's plain span. It
  reads the raw type as hidden from keyboard and screen-reader users.

  The plain phrase (`plainEventName`) IS the accessible content: it says what
  the event means, which the raw type never did for most readers. The raw type
  is optional detail for someone writing a subscription. Touch reaches it by
  long press, as every `data-tooltip` does. A pressable chip also names the raw
  type in its `aria-label`. See
  `docs/plans/2026-09-25-waiting-rows-speak-plain-words.md`.

  Re-flag only if a surface drops the raw type entirely, or shows it nowhere a
  pointer or a long press can reach.

- **"apps and automations you describe" is the settled positioning line, and
  "automations" there is not a stray synonym for *trigger*.** A glossary-minded
  reviewer reads the word as a near-synonym the canonical-term rule bans, since
  `system-knowhow/glossary.md` names **trigger** and **scheduled task** and
  defines no *automation*.

  The word is the plain-English umbrella in marketing copy, not a competing name
  for the `Trigger` type. It leads `README.md`, which is the canonical
  positioning, and the same phrase carries the welcome message, the setup
  interview and the compose copy. The maintainer restored "builds and runs" to
  that line deliberately, to match the hero line on lucidos.dev.

  Re-flag only where **trigger** is the canonical word: technical prose, a tool
  schema, a type name, a DB column.

- **`CredentialRequested` changed shape with no serde default, deliberately.**
  It was `{ provider }` and is now `{ request_id, payload }`, a persisted *form
  request*. "Old rows stop deserializing" is right about the mechanism and wrong
  about the data: the `{ provider }` variant was
  defined in the enum's first commit and never had a production emitter. So no
  row with that shape exists, and the transient `CredentialPromptRequested` left
  none either. Re-flag only with evidence of a real `{ provider }` row.
  (`engine/thread_events/event.rs`, ADR 0275.)

- **The child cap's check-then-spawn is not a race within one parent's
  response.** A reviewer reads `check_thread_recursion_guard` counting live
  children and then `thread_queue.submit` as a window two concurrent
  `run_thread` calls can both pass. They cannot both be in flight from one
  response: only the read tools in `PARALLEL_SAFE_TOOLS`
  (`engine/agentic_loop/helpers.rs`) run beside each other, and `run_thread`
  is not one. Each spawn writes its child row (the eager `MessageReceived` in
  `prepare`) or its queued `thread_queue` row before the next call counts.
  Re-flag only if `run_thread` joins that list, or one parent can run two
  responses at once. (`engine/chat/recursion_guard.rs`, ADR 0380.)

- **A set-aside change has no `thread_unsettled` to honour.** A reviewer reads
  the Changes panel's set-aside row, or the thread banner's Discard, gating on
  the client's `threadUnsettled(thread)` and asks for the change-level
  `thread_unsettled` flag instead. That flag lives in `PendingThreadState`,
  inside `ChangeState::Pending`, and `enrich_pending_state` fills it for
  pending changes only. A `ChangeState::SetAside` change serializes without
  it, so on a set-aside change it always reads absent. Re-flag only if the
  engine starts sending thread state on set-aside changes.
  (`core/changes.rs`, `store/store.ts`.)

- **An optional preference's `read` already treats blank as unset.** A
  reviewer sees `prefs::X.read(pool).await.unwrap_or_else(|| default)` on a
  `Pref<Optional>` and argues a cleared Settings field stores `""`, which then
  reaches the wire as an empty value. It cannot: `Pref<Optional>::read` and
  `try_read` pass through `nonblank`, which trims and returns `None` for an
  empty string. `try_stored` does not, so a caller reading the raw row filters
  blank itself. Re-flag only a `try_stored` caller that skips that filter.
  (`core/preferences.rs`, `llm/judgment/endpoint.rs`.)

- **Libtest takes many positional filters.** A reviewer sees the shard rerun
  pass every failed test name as a positional argument to one `cargo test`
  call and says libtest accepts only one. It accepts any number: each is a
  filter, and `--exact` makes each an exact name. The rerun then checks that
  the passed count equals the name count, so an unmatched name cannot pass.
  Re-flag only a runner that is not libtest. (`scripts/lib/e2e_flaky.sh`.)

- **The agent role password rotates at every boot, by design.** A reviewer
  sees `agent_role::provision` set a new password per boot and argues two
  engines on one database invalidate each other's `LUCIDOS_DATABASE_URL`. One
  engine serves a workspace database. Two overlap only for a switch, where
  the old one is going away and its open connections keep working (ADR 0509).
  Re-flag only a design where two engines serve one database for good. (`core/agent_role.rs`.)

- **`agent_role::provision` failing the boot on a leftover write privilege is
  the design.** A reviewer sees the closing sweep return an error and argues a
  log line would be kinder. A revoke naming the role cannot remove a grant to
  `PUBLIC` or a group, so the sweep is the only thing that reports one. The
  machine-made origins skip it on purpose and keep their writes (ADR 0760).
  Re-flag only a sweep that misses a write path. (`core/agent_role.rs`.)

- **A sealed value with the right key id is trusted at boot.** A reviewer
  wants the boot check or `secrets discard` to open every sealed value, to
  catch a truncated ciphertext. Only the engine role writes a secret column,
  so a corrupt one means a damaged database, not a lost key. Its read fails
  loudly, and saving it again fixes it, while a lost key loses every secret
  at once. Re-flag only a writer that can store a value the key cannot open.
  (`core/secret_store/boot.rs`.)

- **A null effort in the switch estimate means "unchanged".** A reviewer reads
  `fetchSwitchEstimate(..., null)` as a reset to the default effort that the
  estimate then misses. On a coding-agent thread the Default row sends only
  `set_model` and never `set_reasoning_effort`, so the effort really does stay.
  A chat pair carries a null effort only for a model with no effort tiers.
  Re-flag only a pick that clears an effort the thread already holds.
  (`api/client/successor.ts`.)

- **A failed new-chat folder pick toasts even after the reader moved on.**
  `prefillNewChatDestination` shows the warning before its focus guard, on
  purpose. The guard only stops the picks from landing on another draft. The
  requester's failed request is still news to the reader. Re-flag only a
  toast that fires for a request nobody made.
  (`store/actions/newChatPrefill.ts`.)

- **`refreshApps` in a new-chat prefill is not a second reload restore.** A
  reviewer reads it as able to reopen the saved app over the new chat. The
  restore is a one-shot inside `loadApps`, which boot already ran or has in
  flight, and `refreshApps` joins that load. Reading the list through
  `listApps` instead breaks the Loadable guard.
  (`store/actions/newChatPrefill.ts`.)

- **An `ENGINE_ALLOWED_TOOLS` prefix rule such as `Bash(lucidos request-read:*)`
  is not a shell bypass.** A reviewer reads `:*` as letting
  `lucidos request-read yes && <anything>` through `--allowedTools` with no
  card. Claude Code parses shell operators before it matches a prefix rule, so
  a compound command needs every segment allowed. Splitting the entry into
  exact `yes` and `no` commands buys nothing. Re-flag only with a Claude Code
  release that matches a prefix across an operator.
  (`crates/lucidos-agent-claude-code/src/mod.rs`.)

- **A paused provider's reason belongs in `SETTING_CANNOT_APPLY`.** A reviewer
  reads `pings_paused` there as hiding a setting that still applies once the
  pause ends. The set names reasons no setting changes *now*, and it already
  holds the temporary `provider_paused` and the historical `prefill_paused`. The link's only
  lead for such a reason would be "Set up the keep-alive in", which misreads a
  pause. (`crates/lucidos-app/src/components/chat/CacheKeepAlive.tsx`.)

- **A required field on a stored variant that never shipped needs no serde
  default.** A reviewer reads `utc_offset_mins` on `CapSource::Learned` as
  breaking statuses stored before it, and the candidate query with them. The
  diff against `main` is the shipped state: the `learned` kind first lands in
  the same change, so no stored status lacks the field. Re-flag only when
  `main` already emits the variant without the field.
  (`crates/lucidos-core/src/engine/thread_events/keep_alive_status.rs`.)

- **Unreadable sealed remote credentials stop gateway startup deliberately.**
  The gateway must not silently drop remote pairings or replace a missing key.
  ADR 0618 requires an actionable refusal and restoration of the original key.
  An empty remote store still loads without a key, so new installations work.
  Re-flag if startup hides the error or overwrites sealed credentials.
  (`crates/lucidos-gateway/src/remote_gateways.rs`.)

- **Cleanup requires exact database and activity observations, even for manual selection.**
  Missing databases or unavailable activity deliberately disable freezing.
  The approved workspace-cleanup plan requires failed observations to preserve resources.
  Re-flag only if the failure is hidden or partial observations authorize deletion.
  (`crates/lucidos-gateway-storage/src/cleanup_actions.rs`, `observed_workspace_fingerprint`.)

- **Resource publication excludes competing gateways throughout cleanup effects.**
  `ResourcePublicationLock` deliberately spans dumps, moves, drops and restore.
  Releasing it between observation and effects lets another registration claim the resource.
  Contention returns an actionable conflict before mutation, including across source and packaged gateways.
  Re-flag only if an effect runs without exclusion or the conflict is hidden.
  (`crates/lucidos-gateway-storage/src/cleanup_actions.rs`.)

- **An eval resume without its original owner pin must refuse driving.**
  Pins retain original authority or explicit absence forever; legacy missing pins prove neither.
  Inferring absence during resume would silently replace the run's authority.
  The approved cleanup contract preserves resources and reports the refusal.
  Re-flag only if a resume refreshes authority or deletes without a validated original pin.
  (`crates/lucidos-engine-bin/src/bin/lucidos-eval/gateway.rs`, `pin_run_owner`.)

- **A batch format introduced in the current branch has no legacy production batches.**
  Cleanup batches first land with this branch; main has no cleanup_actions module.
  Revising their confirmation contract before landing needs no upgrade bypass.
  Re-flag when main already publishes batches under the replaced contract.
  (crates/lucidos-gateway-storage/src/cleanup_actions.rs.)

- **Named cleanup confirmation deliberately matches the displayed phrase exactly.**
  Names and paths can contain Unicode; copying the displayed phrase preserves its form.
  A different normalization must not silently authorize a distinct filesystem name.
  Re-flag when copying the displayed phrase cannot confirm the same frozen resource.
  (crates/lucidos-app/src/components/picker/CleanupManager.tsx.)

- **The SDK full screen trace never observes the promise `requestFullscreen` returns.**
  A handler on that promise marks it handled and hides the app's own `unhandledrejection`.
  A rejected request therefore logs as `never-opened` after the wait, with no reason.
  Re-flag only if the trace changes what the app's call returns or how its rejection surfaces.
  (`packages/lucidos-sdk/src/fullScreenTrace.ts`, `wrapMethod`.)

- **ZIP advisories need an API reachability check.** The AES premature-EOF,
  symlink-target allocation and dual-header parser advisories describe specific
  APIs. The engine disables AES support and never calls the decrypting readers.
  `read_text_from_zip` reads a bounded entry through `ZipArchive::by_name`.
  Plugin `extract_zip` validates each central-directory name and writes that
  same entry itself. Neither caller uses `ZipArchive::extract_internal` or
  `ZipStreamReader`, so the reported extraction paths are absent here.

  Re-flag if those APIs become reachable, dependency features change, or a new
  advisory affects these bounded reads or validated writes. This finding does
  not certify unrelated uses in transitive dependencies.

- **A bare `window.localStorage` read in the host shell is not a boot risk.**
  A reviewer notes that reading the property can throw a `SecurityError` in a
  storage-blocked context, before any `try` around `getItem` runs. It was
  raised against `trackAppHeight`'s `keyboardBandMemory(window.localStorage)`.

  The host app never reaches that code in such a context.
  `installWorkspaceStorage` (`utils/workspaceStorage.ts`) and `utils/motion.ts`
  touch `localStorage` unguarded at boot, before any component mounts. Guarding
  one later site changes nothing for a user.

  Re-flag if the boot path gains a storage fallback, or if the site runs in an
  app iframe or another realm the host boot does not cover.

- **Storage pressure counts stay in the owning workspace's diagnostic log.**
  The browser reports counts and sizes by fixed category without sending
  storage keys or values. The generic client log accepts arbitrary payloads,
  so it treats every payload as private even when the category is known.
  A maintainer export can show that quota was reached. Reading the inventory
  requires access to the owning workspace's log.

  Re-flag if the inventory is missing there or exposes keys or values.
  (`crates/lucidos-api/src/api/internal.rs`.)

- **A device-id adoption that finishes after its boot deadline is meant to.**
  A reviewer notes that `withDeadline` stops waiting but does not cancel
  `adoptGatewayDeviceId` or `adoptRelayedDeviceId`. So a late result can switch
  the page's id after boot registered the old one.

  That switch is the convergence. Each adoption commits only after its
  hand-over lands, and the hand-over moves the row boot registered. Ignoring a
  late result would leave the page sending an id whose row has just moved. Its
  next registration would then split the device in two.

  Re-flag if an adoption commits before its hand-over resolves, or if boot
  registers anything that the hand-over does not move.

- **Unread people-message delivery intentionally has no expiry.** The approved
  delivery policy retries pending targets with stable notification identities.
  Offline native clients may receive an unread message after reconnecting.
  Reading it cancels recovery; receipts prevent completed targets from replaying.
  Backoff bounds repeated attempts at an hour. Expiring pending intent would
  restore the restart-loss gap this feature fixes.

  Re-flag if a read notification retries, a completed target replays, or retries
  lack backoff. An old unread notification reaching an offline recipient is
  the intended durable-delivery behavior, not a stale transient frame.

- **A draining engine never reads as healthy to a gateway probe.** A reviewer
  notes that a gateway restarting during an engine's Stop drain could take the
  engine back, since it still answers `/api/v1/health`.

  The stop signal marks the engine shutting down before anything drains
  (`begin_teardown` in `main.rs`). From then on, health answers 503
  `shutting_down`, and the probe reads a non-success status as not healthy.
  So `boot_all` leaves the workspace stopped.

  Re-flag if health keeps answering 200 during a drain, or if the probe starts
  reading a 503 body.

- **Fit renderer expiry bounds selected requests too.** The approved renderer
  contract gives credentials 120 seconds from registration, not an unused-only
  TTL. Selection does not renew authority. A report after expiry must refuse,
  even while the fit operation waits; its result remains explicitly unchecked.
  Launchers register immediately before each check.

  Re-flag if expiry produces
  a passing fit note or selection silently extends credential lifetime.
  (`engine/widget_fit_sessions.rs`, `docs/widget-fit-renderer.md`.)

- **Push own-count fallback must wait for a known gateway reader.**
  `scheduler/push.rs::unread_counts_by_device` uses `gateway_users::known()`.
  Before the first directory answer, `current()` looks like an empty single-reader
  directory even when the gateway has multiple users. Counting as Team then
  leaks a shared total into personal badges. An omitted badge during that window
  is intentional.

  Re-flag only if the directory becomes known and a valid
  recipient still cannot get their own count. Legacy direct-engine subscriptions
  retain single-reader counts; unidentified gateway recipients never use them.

- **Focus newest toast includes a timed toast's close X.** The shortcut
  reaches the first control of the newest toast that offers one. Every timed
  toast now offers its X, so a newer passive toast takes priority over an
  older Retry action. This matches the shortcut's contract in the glossary.
  Escape dismisses the focused toast; the shortcut can then reach the next.

  Re-flag if focus skips the newest toast with controls or moves there without
  the user invoking the shortcut.
  (`components/shared/Toast.tsx`, `focusNewestToast`.)

- **Passing retries accept standalone test edits outside the retry subset.**
  ADR 0689 explicitly allows PASS after exclusively standalone test/spec commits
  since the last full round started, including no commits. The retry runs only
  what failed. Requiring every changed test to run would restore coverage that
  this approved policy deliberately forgoes. Product edits, fixtures, imported
  helpers and unverifiable history still require the full set.

  Re-flag only if the classifier admits those excluded paths or loses the
  original full-round baseline. Rust test modules referenced by product files
  conservatively require RERUN; rejecting uncertain consumers is also deliberate.

- **Codex config/read returns an MCP object even with no configured servers.**
  A live app-server probe with a fresh, empty `CODEX_HOME` returned
  `config.mcp_servers: {}`. The side-question driver requires this object
  before disabling inherited servers and forking. A missing or non-object
  value fails closed; accepting it as empty could leave inherited tools enabled.
  Re-flag only with a supported CLI response that omits the object.

- **Crash mount breadcrumbs count resource churn, including images and history.**
  The counters describe mounted resources, not active decoders or unanswered
  questions. Icons and historical question bodies intentionally contribute.
  The twelve-event ring retains recent churn; it does not reserve slots for
  semantic importance. Periodic resource samples remain in a separate ring.
  Re-flag if code or documentation claims these are only live question cards
  or videos (`utils/crashMonitor.ts`, `utils/crashBreadcrumbs.ts`).

- **Video posters preserve the existing reload behaviour after intent.**
  A player starts without a media source until play, scrub or full screen.
  After intent, returning on screen reloads its saved position as before.
  The approved poster scope preserves that behaviour, including paused clips.
  Re-flag if an untouched player loads media, or release stops unloading it.
  (`system-widgets/lucidos-video-player/index.html`, ADR 0709.)

- **The external mixed-trust regression must pass `managed=false`.**
  It proves that the admin probe rejects while another loaded rule admits an admin,
  despite password-only disk rules. It then checks that external provenance refuses admission.
  Passing `true` would falsely designate that external fixture as bundled provisioning.
  The separate stale-HBA regression exercises the defense checks with managed provenance.

  Re-flag if the fixture stops asserting the successful alternate connection or rejected admin probe.
  (`runtime/agent_sandbox_native_tests.rs`, ADR 0720.)

- **The older-engine authentication warning has no planned sunset.**
  Adoption can discover an older binary after any number of gateway upgrades.
  The conditional warning and admission refusal name the owner's Switch action without restarting that engine.
  They implement permanent compatibility guidance, excluded from the temporary-measures registry.
  Re-flag if a release limit or a concrete removal condition is introduced.
  (`lucidos-gateway/src/server.rs`, `runtime/agent_sandbox.rs`, ADR 0720.)

- **The ORT mirror proof deliberately rejects cache-only build output.**
  `block-ort-upstream.sh --assert` requires a mirror fetch in every discovered output.
  A second build-script run can reuse dfbin and emit no fetch line.
  That output cannot certify its origin, so the CI proof fails closed.
  The source smoke workflow wipes dfbin and build outputs before installing.

  Re-flag with evidence that this workflow runs ort-sys twice after that wipe;
  accepting any mirror line would let stale evidence mask an uncertified output.
  (`scripts/block-ort-upstream.sh`, `scripts/lib/onnxruntime_block_test.sh`.)

- **A peer-served client never runs B's service worker.**
  `serve_peer_client` refuses only `sw.js` by path, which looks like a gap.
  `relay_timed` refuses every worker request first, through
  `remote_browser::worker_request`, before any shell or asset branch.
  `trusted_pairing_never_runs_a_b_worker` pins it for any asset path.

  Re-flag only with a route into `serve_peer_client` that skips that guard.
  (`crates/lucidos-gateway/src/relay.rs`, `relay_trusted_tests.rs`.)

- **The mailbox broker accepts partial IMAP FETCH responses.**
  async-imap 0.10.4's `Fetch::body` matches a body section without a section
  selector and ignores its origin field. `BODY[]<0>` therefore works with the
  broker's bounded `BODY.PEEK[]<0.N>` requests. The fake mailbox returns that
  origin form in the broker tests. Re-flag with a failing parsed response or
  a dependency change that narrows the accessor's match.
  (`core/email/mailbox.rs`, `core/email/mailbox_tests.rs`.)

- **Key rotation keeps the retired cache's serial as a network replay floor.**
  Once a retired key leaves `TRUSTED_KEYS`, the engine cannot verify its old
  signature. `read_verified` still rejects that cache, while `publish` enforces
  its serial against network replays of older replacement-key feeds. Local
  tampering of `~/.lucidos/coding-agent-verdicts/` can already delete the file
  or replace binaries directly. Re-flag only if a tampered trusted-key cache
  escapes `VerifyError::Invalid` or `read_verified` accepts a retired key.
  (`engine/coding_agent_updates/verdict_cache.rs`, `verdicts.rs`, ADR 0863.)

- **`GithubChecksumRelease::check` requires valid checksums before reporting a release.**
  Settings checks and the verdict producer share `latest_hint` so neither
  advertises or records a half-published release whose `SHA256SUMS` file is
  missing or corrupt. Claude Code's `latest_hint` already validates its full
  manifest, and `release_artifacts` fails on missing checksums anyway.
  Re-flag only if a valid release with intact checksums fails `check`.
  (`engine/managed_binary/github_checksums.rs`, `lucidos-agent-verdicts.rs`.)

- **Splash handover re-probes compatible peers that omit `CLAIM_BOUND_CONTRACT`.**
  On reload after `remote_opening_page`, `open_document` serves a prepared shell
  only when `verdict.binding.is_some()` and `validate_cached_open` confirms the
  binding with the peer. Unbound legacy peers cannot verify whether their
  contract changed during the handover window, so `open_document` intentionally
  evicts and re-probes without racing another splash. Re-flag only if a bound
  peer repeats its probe or an unbound peer skips validation.
  (`crates/lucidos-gateway/src/relay.rs`, `open_document`.)

- **A pending voice store write holds a cut and the mic frames behind it.**
  `Relay::during` lets PCM pass only while no speaker change or reply boundary
  is queued, so a barge-in keeps its place in the caller's order. The browser
  stops playback locally at once. A store write stalled for about 5 s fills the
  128-step queue and ends the call as fallen behind, which is intended.
  Re-flag a cut that waits on something other than the pinned operation, or a
  queue that can grow without bound.
  (`crates/lucidos-voice/src/voice/call.rs`, `Relay::during`.)

- **A voice delegation waits for the words of every committed item.**
  `Call::forward` refuses a tool call with `NEVER_HEARD` while an item is
  committed but its transcript has not given evidence. So a second utterance
  that commits before the first reply's delegation lands refuses that request
  too. This fails closed, because the engine cannot tell which item's words the
  tool call spends, and the refusal tells the talker to ask again.
  Re-flag a refusal the talker never hears, or one that outlives the blank item.
  (`crates/lucidos-voice/src/voice/call.rs`, `Call::forward`.)

- **A Pi turn keeps its pinned billing provider after the route moves.**
  The native Vertex endpoint checks only that Vertex matches the session's pin, so a mid-turn route move to OpenRouter refuses nothing.
  The OpenAI-compatible path behaves the same way across wire families: it falls back to a same-family route that bills the pinned provider.
  The pin was approved before launch, and the idle route-drift respawn moves the next turn onto the new route through the gate (ADR 0906).
  Re-flag only if a call can bill a provider other than the approved pin, or if an idle session keeps a drifted route.
  (`crates/lucidos-agent-pi/src/pi_model_route/vertex.rs`, `crates/lucidos-agent-pi/src/pi_model_route/dispatch.rs`.)

- **Sender argv in the engine's own diagnostic log crosses no boundary.**
  `stray_signal::log_line` writes each hop's argv as a `private` value, so the
  owner view and this workspace's agents can read it. The log adds no exposure:
  all workspaces on a machine share one OS user, and `ps` already shows any
  process's argv. The event,
  the maintainer bundle and the gateway log stay argv-free. Re-flag argv that
  reaches one of those three, or a gateway that runs workspaces as separate
  OS users.
  (`crates/lucidos-engine-bin/src/stray_signal.rs`, `log_line`.)

- **A trigger program check decides on a config snapshot taken before `spawn_blocking`.**
  `trigger_program_action` clones the live config under the read lock, then matches grants and denies on the blocking pool.
  The old lock was released before the command ran, so a revocation after the read always let that run proceed.
  The snapshot moves the read point, not the guarantee, and a crashed check still fails the run with no grant.
  Re-flag only if the snapshot outlives one decision or is cached across calls.
  (`crates/lucidos-guard/src/engine/command_permission.rs`, `trigger_program_action`.)
