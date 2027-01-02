# Temporary measures (the impermanence registry)

The single registry for **things in the codebase that are meant to end and carry a
concrete condition for when.** A temporary measure is anything we added knowing
we'd remove it — a workaround until upstream fixes X, a diagnostic that only
exists to chase a bug, a crutch for a model mistake, a feature flag awaiting
cleanup, a back-compat shim with a real removal trigger. Left untracked, every one
of them silently becomes permanent. This file is where they live so removal stays
an intention with an owner and a trigger, not a someday.

This generalizes the old single-category `model-tolerance-measures.md` (now folded
in as one typed section). Every measure goes here, with a removal condition, the
moment it lands — see [`.claude/rules/temporary-measures.md`](../.claude/rules/temporary-measures.md).

## The inclusion test

For every candidate, ask one line:

> **Is this meant to go away, and is there a concrete condition for when?**

**Yes → it belongs here.** No → it belongs elsewhere (see OUT, below).

## Explicitly OUT (so this registry doesn't become a tech-debt swamp)

These are *not* temporary measures — don't add them here:

- **Permanent back-compat / old-data tolerance** — serde aliases for old events,
  parsers that accept a legacy wire shape, defaults for missing historical fields.
  Real requirements that never leave. (Site-local comment is enough.)
- **Site-local suppressions** — `#[allow(...)]`, `@ts-expect-error`,
  `// eslint-disable`. Harden flags those at the site, not here.
- **Permanent design decisions / accepted non-bugs** — these live in
  [`docs/adr/`](adr/README.md) and [`docs/code-review-priors.md`](code-review-priors.md).
- **General refactor wishlist / "tech debt" with no concrete end condition** —
  that's backlog material / [`docs/plans/`](plans/). If you can't write a concrete
  removal condition, it fails the inclusion test.

## How to read an entry

Every entry — across all four sections — uses the same fields:

| Field | Meaning |
|---|---|
| **Added / Opened** | Date the entry landed. |
| **Lives in** | The file(s) / site that carry the thing. `n/a` for a pure investigation. |
| **Impermanent because** | Why this is meant to end (the model mistake it papers over, the upstream bug it works around, the question it chases) — not a permanent requirement. |
| **Removal / resolution condition** | What concretely has to be true to drop it, and how to verify it's safe. "Eventually" is not a condition. |
| **Status** | `open` / `active` (in place) → `resolved` / `removed` + date. Kept as history — never delete a row. |
| **Investigation** | *(measures only)* the parent-investigation id this measure exists to serve (see § Open investigations). Closing the investigation surfaces every measure now eligible for removal. |

When you remove a measure (or close an investigation), set its status to
`removed` / `resolved`, add the date, and leave the entry as a record — don't
delete the row. Also revert any paired docs/wording the measure softened (the
entry's removal condition should name them).

---

## 1. Temporary measures & workarounds

### Global view trial page

- **Added:** 2026-12-31
- **Lived in:** `crates/lucidos-app/src/components/global/` and the client mode in
  `crates/lucidos-app/src/utils/clientMode.ts`.
- **Impermanent because:** it was an iPhone trial of workspace frames in the
  frontend preview.
- **Removal condition:** remove it when the trial ends.
- **Status:** `removed` on 2027-01-01. The trial ended, and one client now switches
  workspace instead (`docs/plans/2027-01-01-global-view-one-client.md`).

### Workspace switch trial button and test handle

- **Added:** 2027-01-01
- **Lives in:** `crates/lucidos-app/src/components/layout/SwitchTrialButton.tsx`, its
  slot in `crates/lucidos-app/src/App.tsx`, its row in
  `crates/lucidos-app/vite/smallLazyChunks.ts`, and `window.__openInWorkspace` in
  `crates/lucidos-app/src/main.tsx`.
- **Impermanent because:** nothing in the UI can switch workspace in place until
  the global list exists. The button lets a phone try the switch in a frontend
  preview. The handle lets `e2e/workspace-switch-all.spec.ts` call it.
- **Removal condition:** Phase 8 of
  `docs/plans/2027-01-01-global-view-one-client.md` adds the global list. Then the
  spec opens threads from the list, and both go. To verify, search the tree for
  `SwitchTrialButton` and `__openInWorkspace`.
- **Status:** `active`

### Read sightings without a read request generation

- **Added:** 2026-12-24
- **Lives in:** the `ThreadReplySeen` check in
  `crates/lucidos-core/src/engine/event_bus/mod.rs` (its `summary_version`
  arm), and `summary_version` in `ReplySeenBody`
  (`crates/lucidos-api-threads/src/api/threads/read_request.rs`).
- **Impermanent because:** a client built before ADR 0933 sends only the
  summary version. A peer gateway can serve such a client for this workspace
  (ADR 0807), so the version check stays for it. That client can still meet
  the 409 after a silent summary write.
- **Removal / resolution condition:** the workspace-client contract's
  `MIN_SUPPORTED_VERSION` (`crates/lucidos-gateway-stamp/src/workspace_client.rs`)
  rises past 5, so every served client sends the generation. Then make
  `read_request_generation` required and drop the version arm.
- **Status:** active

### MCP tool switches sent by wire name

- **Added:** 2026-12-31
- **Lives in:** `wire_name` in `McpToolSwitchRequest` and `switched_tool_name`
  (`crates/lucidos-api/src/api/mcp.rs`), and the `wire_name` that
  `setMcpToolDisabled` still sends (`crates/lucidos-app/src/api/client/mcp.ts`).
- **Impermanent because:** a client built before ADR 0980 sends only the wire
  name, and an engine built before it reads only the wire name. A peer gateway
  can pair either with the other (ADR 0723), so both halves stay.
- **Removal / resolution condition:** the workspace-client contract's
  `MIN_SUPPORTED_VERSION` (`crates/lucidos-gateway-stamp/src/workspace_client.rs`)
  rises past 6, so every client and engine speaks `tool_name`. Then make
  `tool_name` required and stop sending `wire_name`.
- **Status:** active

### Voice echo loudness log and playback sink switch

- **Added:** 2026-12-24
- **Lives in:** `crates/lucidos-app/src/voice/{ports,echoLevelLog,call}.ts`.
- **Impermanent because:** the device comparison needs both playback paths and a loudness trace.
- **Removal condition:** remove the switch and log when Phase 3 records the gate decision in `docs/plans/2026-12-24-voice-echo-path-barge-in.md`.
- **Status:** active

### Voice echo regression witnesses

- **Added:** 2026-12-24
- **Lives in:** `crates/lucidos-app/src/voice/echoMatrix.test.ts`, `skipRedWitnesses`.
- **Impermanent because:** the matrix still models raw echo rather than the browser's residual echo.
- **Removal condition:** remove the flag when Phase 3 settles the matrix echo model and accounts for each witness.
- **Status:** active

### Upstream fallback before verdict key rollout

- **Added:** 2026-12-10
- **Lives in:** `VerdictSource::production` and the upstream check and install routes in
  `crates/lucidos-engine/src/engine/coding_agent_updates.rs`.
- **Impermanent because:** binaries must stay installable before Lucidos publishes
  a signed feed and ships its public key. See [ADR 0885](adr/0885-unified-managed-coding-agent-updates.md).
- **Removal condition:** the live feed verifies with the key in a shipped Lucidos
  build and includes a compatible release for each agent and supported platform.
  Make the signed path unconditional for production. Keep explicit e2e fixtures.
- **Status:** active

### `LUCIDOS_ENFORCE_OWNER_APPROVAL` dual-support rollback toggle

- **Added:** 2026-12-09
- **Lives in:** `crates/lucidos-engine/src/api_shared/actor.rs`
  (`OwnerApprovalMode::DualSupport` and `owner_approval_mode`).
- **Impermanent because:** exists only as an emergency rollback toggle during
  rollout of the ADR 0883 permission-card approval boundary.
- **Removal / resolution condition:** remove after two releases with enforcing
  mode active in production and no rollout regressions. Delete `DualSupport`
  and the env var read, leaving unconditional enforcement.
- **Status:** active

### Turn state recovery history fallback

- **Added:** 2026-12-07
- **Lives in:** branch recovery, chat orphan recovery and cut-fire settlement.
- **Impermanent because:** workspaces upgrading to the projection keep their
  existing recovery behavior while the background fill catches up.
- **Removal condition:** the second release after the projection ships. Run the
  fill to completion before any recovery reads on direct upgrades, then drop
  the history paths and their selection checks.
- **Status:** active

### Temporary `api/chat.rs` orphan-chain shim and facade anchor in `lucidos-agents-api`

- **Added:** 2026-12-07
- **Lives in:** `crates/lucidos-agents-api/src/api/chat.rs`
  (`process_orphan_chain` and the two `const _: ()` dead-code anchors).
- **Impermanent because:** Wave D Round 3 runs Unit 5 (`lucidos-agent-loop`)
  and Unit 6 (`lucidos-api-threads`) in parallel. Keeping this shim avoids
  editing Unit 5's `engine/**` files and untouched Round 1/2 facades while
  both builders are active.
- **Removal / resolution condition:** Wave D Round 3 merges Unit 5 and
  Unit 6 and Phase 4 drops temporary facades. Route orphan-chain callers in
  `lucidos-agent-loop` and `lucidos-agents-api` through one shared owner,
  delete `crates/lucidos-agents-api/src/api/chat.rs`, and verify
  `make lint` passes.
- **Status:** `removed` (2026-12-07 — deleted `crates/lucidos-agents-api/src/api/chat.rs` and dead Round 3 facades at Round 3 merge; `wiring/agent_host.rs` calls `lucidos_api_threads::process_orphan_chain` directly).
- **Investigation:** n/a. Tracked under
  `docs/plans/2026-12-06-crate-stack-wave-d.md`.

### Legacy `.claude/` path normalization in codegen and harden-suites

- **Added:** 2026-11-29
- **Lives in:** `codegen_undeclared_inputs` in `scripts/lib/codegen.sh` and
  `hs_normalize_paths` in `scripts/lib/harden_suites.sh`.
- **Impermanent because:** Vitest fixtures and remaining `.claude/` path
  references still read through the symlinks until the Rust-lanes track updates
  them to `.agents/`.
- **Removal / resolution condition:** Every remaining fixture and script input
  points at `.agents/` directly. Verify `scripts/lib/codegen_test.sh` and
  `scripts/lib/harden_suites_test.sh` pass after removing both rewrites.
- **Status:** `active`.
- **Investigation:** n/a. Tracked under `docs/plans/2026-11-29-coding-agent-dev-parity.md`.

### Main check shadow comparison

- **Added:** 2026-11-26
- **Lives in:** `scripts/main-check-shadow/` and its hardening gate.
- **Impermanent because:** The reader compares the engine and hosted
  verdicts while the engine owns dispatch and repair. The observation week
  passed. The Factory controller uses the shared workflow reader.
- **Removal / resolution condition:** The Factory owns dispatch and repair.
  Verify that neither delivery path uses the shadow reader, then remove it
  and its gate. Keep the historical event declaration queryable.
- **Status:** `removed` on 2026-12-28. The Factory owns dispatch and repair, and
  no trigger called the reader. Its shared-reader cases moved to
  `scripts/main-check-factory/test_github_ops.py`.
- **Investigation:** n/a. The W1.4 main check plan owns it.

### Manifest tools that run in-process

- **Added:** 2026-11-20
- **Lives in:** `LEGACY_IN_PROCESS` in
  `crates/lucidos-agents-api/src/engine/tools/route_dispatch_tests.rs`, and
  each listed domain's `LlmExecution::LegacyInProcess` in
  `crates/lucidos-capabilities/src/lib.rs`, with its handler arm in
  `engine/tools/mod.rs`.
- **Impermanent because:** A manifest tool runs the route its CLI calls, so
  a route's gate binds both (ADR 0751). These domains predate that rule and
  keep hand-written handlers that can drift from their routes.
- **Removal / resolution condition:** The list is empty. Move one domain at a
  time. Mark it `Route` and move into a route anything its handler does that
  the routes lack. Delete the handler, its `tn::` constants and its list
  name. `only_the_listed_legacy_domains_run_in_process` checks each step.
- **Status:** `active`. Fifteen domains listed; `models` moved first.
- **Investigation:** n/a; `docs/plans/2026-11-20-one-gate-for-every-ladder-edit.md` owns it.

### Bootstrap snapshot type is hand-written

- **Added:** 2026-11-19
- **Lives in:** `BootstrapSnapshot` in
  `crates/lucidos-app/src/api/client/bootstrap.ts`.
- **Impermanent because:** No Rust type exists to generate it from. The engine
  route serializes its slice table and has no snapshot struct. The wire-types
  crate that generates REST types has not landed (roadmap rank 8).
- **Removal / resolution condition:** The wire-types crate is on `main` and
  holds `BootstrapSnapshot`. Then replace the interface with the generated
  type. Verify with `npm run typecheck` and `wire-types-have-one-spelling.test.ts`.
- **Status:** `active`. The client uses the type on startup, resume and stream repair.
- **Investigation:** n/a; `docs/plans/2026-11-19-bootstrap-snapshot.md` owns it.

### Bootstrap 404 fallback

- **Added:** 2026-11-19
- **Lives in:** the `route-missing` answer of `fetchBootstrap`
  (`crates/lucidos-app/src/api/client/bootstrap.ts`) and its branch in
  `createBootstrapRequester` (`store/bootstrapRequester.ts`).
- **Impermanent because:** A client can be newer than its engine: a remote
  workspace on an older release, or a build waiting for its switch. Such an
  engine answers 404, and the client then runs the slice loaders.
- **Removal / resolution condition:** The oldest engine release a client may
  reach serves `/api/v1/bootstrap`. Check it against the release counter, then
  delete the answer and its branch in `pass`. Keep `loadNarrowly` and each
  table row's `load` and `after`: they also read a slice the snapshot lacks.
- **Status:** `active`. The wired client uses narrow reads when an older
  engine returns 404.
- **Investigation:** n/a; `docs/plans/2026-11-19-bootstrap-snapshot.md` owns it.

### Flat release notices for older desktop apps

- **Added:** 2026-11-22.
- **Lives in:** The release notice route and bootstrap slice. They serve
  `notices`, `next_id` and the per-item action fields to older frontends.
  The resolve route also accepts the older first-item answer.
- **Impermanent because:** A desktop app can bring its own frontend to a newer engine.
- **Removal condition:** The minimum supported desktop frontend includes the
  grouped release notices. Remove the legacy fields and single-id answer together.
- **Status:** active.

### Legacy trigger category grants

- **Added:** 2026-11-19.
- **Lives in:** Trigger config replay, the command guard's category authorization
  and migration path, and the conditional trigger program grants release notice.
- **Impermanent because:** Older workspaces hold category grants. Each covered
  invocation records a restricted program grant during the migration window.
- **Removal condition:** Retire category authorization and automatic grant
  recording on upgrade. Keep historical data for the one-time owner review.
- **Status:** `removed` on 2026-11-19. The owner chose immediate retirement and explicit
  approval of programs evidenced by past runs.

### Legacy log lines during typed migration

- **Added:** 2026-11-16
- **Lives in:** The engine and gateway logging macros and call sites.
  The shared diagnostic log renderer handles their untyped records (ADR 0717).
- **Impermanent because:** Legacy sites lack compile-time value classification
  while the typed `log!` migration proceeds. Maintainer bundles render them
  as `<unstructured line>` so they cannot expose conversation text.
- **Removal / resolution condition:** Migrate every engine and gateway site,
  then delete `log_legacy!`. Verify no references remain with
  `rg 'log_legacy!' crates/`, and run compile-fail and renderer marker tests.
- **Status:** `open`; planned for migration, not yet installed.
- **Investigation:** n/a; the diagnostic-bundle implementation tracks removal.

### Diagnostic fault UI adoption

- **Added:** 2026-11-16
- **Lives in:** The `InternalFaultRecorded` and `DiagnosticBundleSent` rows in
  `crates/lucidos-app/src/store/actions/sse-event-coverage.test.ts`.
- **Impermanent because:** Phase 6 installs the persisted fault signal before
  phase 10 installs the Debugging count and report UI. No current shell surface
  holds either state.
- **Removal / resolution condition:** In diagnostic-bundle phase 10, wire both
  events to the Debugging view's refresh signal, including SSE gap recovery,
  and remove both `NO_UI_STATE` rows. Verify the count changes on a fault and
  resets only after a successful send, including reconnects.
- **Status:** `resolved` 2026-12-09. Both events refresh Debugging through
  the SSE gap-aware version signal; the temporary exemptions are gone.
- **Investigation:** n/a; the approved diagnostic-bundle plan owns adoption.

### Saved-draft approval availability

- **Added:** 2026-11-11
- **Lives in:** `api/thread_reach.rs::proposable` and `api/owner_approval.rs::checked_request`.
- **Impermanent because:** The typed saved-draft service has no supported transport yet. An approval card would promise an unavailable action.
- **Removal / resolution condition:** Wire the shared service to HTTP, tool and CLI surfaces under ADR 0651. Verify ordinary-send serialization and transport authorization before enabling approvals.
- **Status:** `resolved` 2026-11-13. HTTP, the `threads` tool and the CLI now share `DraftSubmissionService::submit_as_agent`, and `submit-draft` cards are proposable.
- **Investigation:** n/a

Diagnostics, scaffolding, and "workaround until upstream fixes X" code.

### Undo key monitor for URL previews

- **Added:** 2026-10-28
- **Lives in:** `crates/lucidos-app/src/preview_undo.rs`; its builder call,
  `register` and `unregister` in `crates/lucidos-app/src/panel_preview.rs`;
  `install_key_monitor` in the `setup` hook of `crates/lucidos-app/src/lib.rs`.
- **Impermanent because:** wry's `WryWebView::perform_key_equivalent` returns
  NO for a child webview (its FIXME for tauri#9426). So the Edit menu takes
  Cmd+Z, and a page with its own undo stack, such as Google Docs, never sees it.
- **Removal / resolution condition:** wry's `perform_key_equivalent` no longer
  special-cases `is_child`, so a child webview gives the page the key first.
  Then delete the module and its call sites. Check by hand that Cmd+Z undoes
  in a preview, both in a Google Doc and in a plain text field.
- **Status:** `active`.
- **Investigation:** none.

### Prefill beats stay off while their misses are unexplained

- **Added:** 2026-10-26
- **Lives in:** `PREFILL_BEATS_ENABLED`, `prefill_memory` and `SkipReason::PrefillPaused`
  in `crates/lucidos-event-wait/src/engine/event_wait/keep_alive.rs`;
  `Remembered::PrefillPaused` in the adjacent `remembered_requests.rs`;
  `CacheKeepAliveNotKeptReason::PrefillPaused` in
  `crates/lucidos-core/src/engine/thread_events/keep_alive_status.rs`;
  and its text in `crates/lucidos-app/src/components/chat/CacheKeepAlive.tsx`.
- **Impermanent because:** prefill beats missed caches that real requests read.
  A live probe proved the cause: the old cut sorted the request's JSON keys,
  and the gateway keys its cache on the raw bytes (ADR 0581 § Probe result).
  The fix sends the turn's own bytes, and regression tests pin both cuts.
- **Removal / resolution condition:** the fix has landed, so enable the
  constant in its own change and watch a live beat hold the turn's cache.
  Stop emitting `prefill_paused`, and remove its scheduling-only states.
  Keep its wire variant and UI text so historical events and projections
  remain readable. Update `thread-events.md` to mark it historical.
- **Status:** `removed` 2026-10-26: the beat cut now sends the turn's own bytes
  (10 of 10 first beats held, against 3 of 10 with sorted keys, Fisher p 0.003).
  The switch and the scheduling-only states are deleted. The wire reason,
  its generated union member and its UI text stay, marked historical.
- **Investigation:** none.

### Prefill byte-order probe

- **Added:** 2026-10-26
- **Lives in:** `crates/lucidos-engine/src/engine/event_wait/prefill_order_probe.rs`;
  its route in `crates/lucidos-agents-api/src/api/claude_gateway.rs`;
  `lucidos claude-gateway probe-prefill-order` in `crates/lucidos-cli/src/main.rs`
  and `claude_gateway.rs`; its section in `system-knowhow/lucidos-cli.md`.
  `ContextPurpose::PrefillProbe` stays after removal, so its rows still read.
- **Impermanent because:** it answers one question. Does a prefill beat's key
  order decide whether the Claude gateway serves it the turn's cache? Plan:
  `docs/plans/2026-10-26-prefill-beat-byte-order-probe.md`.
- **Removal / resolution condition:** the probe has run on the gateway and its
  table is recorded in ADR 0581. Delete the module, route, command and doc
  section, and keep the purpose as a retired variant.
- **Status:** `removed` 2026-10-26. Key order was the cause: the turn's own
  bytes held 10 of 10 first beats, sorted keys 3 of 10 (ADR 0581).
- **Investigation:** none.

### Claude 5.6 throughput proxies

- **Added:** 2026-12-21
- **Lives in:** `docs/plans/rung-estimate-inputs/openrouter_speed.csv` and its README.
- **Impermanent because:** Neither AA nor OpenRouter reports speed yet. Time bands borrow throughput from each 5.5 predecessor.
- **Removal / resolution condition:** When either source publishes throughput for a model, replace its proxy and regenerate the bands.
- **Status:** `open`
- **Investigation:** none.

### Sonnet 5.6 compactor seeds

- **Added:** 2026-12-21
- **Lives in:** `crates/lucidos-memory/src/engine/summary_tree/compactor_models.rs`.
- **Impermanent because:** Sonnet 5.6 borrows Sonnet 5.5 token and latency estimates until measured.
- **Removal / resolution condition:** Replace the shared seeds when a compaction eval reports Sonnet 5.6 tokens and latency at low and medium.
- **Status:** `open`
- **Investigation:** none.

### Opus 5.5 ignores its single coding index row

- **Added:** 2026-10-20
- **Lives in:** `CODING_UNMEASURED` in
  `.claude/skills/update-lucidos-models/estimate_rungs.py`.
- **Impermanent because:** AA's Coding Agent Index measured Opus 5.5 at max
  only, and there it scores below Sonnet 5.5 at max. One point cannot place the
  model's other efforts, and the owner judged Opus the stronger model. So its
  coding scores equal its general scores, and max reads as xhigh.
- **Removal / resolution condition:** AA's coding index measures Opus 5.5 at
  two or more efforts. Then empty `CODING_UNMEASURED`, regenerate the rung
  estimates and update the pinned ladder tests.
- **Status:** `resolved` 2026-12-21. AA measures Opus 5.5 at Medium and Max.
- **Investigation:** none.

### The lane batch borrows the Tier-3 merge session

- **Added:** 2026-10-13
- **Lives in:** `Driver::hand_to_resolver` in
  `crates/lucidos-engine/src/engine/landing_lane/driver.rs`, and the
  `engine/change_ops/apply.rs` and `run_session/completion.rs` rows of
  `only_the_lane_and_the_app_path_move_main` in `landing_lane/lane_tests.rs`.
- **Impermanent because:** Phase 1 of the landing lane
  (`docs/plans/2026-10-12-landing-lane.md`) ships before its resolver. A batch
  member goes to the existing per-change Tier-3 merge session instead. That
  session merges the branch head rather than the snapshot, lands members one at
  a time, and moves `main` itself. So a batch is not yet landed or failed whole.
- **Removal / resolution condition:** Phase 2's lane thread resolves the batch
  on the integration branch and lands it through the lane. Then delete
  `hand_to_resolver`, swap `footprint::batch_footprint` for the integration
  branch's `base..head`, and drop the interim rows from the scan test. Verify
  with that test and the plan's batch tests.
- **Status:** `removed` 2026-10-13. The lane thread resolves a batch on its
  integration branch, and its completion lands the batch whole
  (`landing_lane/integration.rs`). `hand_to_resolver` is gone, the batch
  footprint reads `base..integration head`, and the scan test names only the
  lane and the app path.
- **Investigation:** none.

### chromiumoxide is vendored for a pipe transport

- **Added:** 2026-10-12
- **Lives in:** `crates/vendor/chromiumoxide/`, wired in by `[patch.crates-io]`
  and `exclude` in the root `Cargo.toml`. The patch is every commit after the
  one that added the directory: `git log -p crates/vendor/chromiumoxide`. The
  prose gate's `crates/vendor/` exemption in `scripts/lib/prose_scan.sh` exists
  for it.
- **Impermanent because:** chromiumoxide 0.7 reaches Chrome only over
  `--remote-debugging-port`, and CDP has no auth. Any local user could then read
  the agent browser's cookies and run script in its logged-in sites. The patch
  adds `--remote-debugging-pipe`. It also deletes `no_sandbox()` and refuses
  every switch in `SANDBOX_WEAKENING_SWITCHES`, so no caller can launch Chrome
  outside its sandbox (ADR 0457).
- **Removal / resolution condition:** a chromiumoxide release launches Chrome
  over a pipe, so its changelog names a pipe transport. Move the engine to it,
  and keep `the_agent_browser_listens_on_no_tcp_port` passing. Upstream still
  has `no_sandbox()`, so move the switch refusal into the engine first. Keep
  `the_agent_browser_renderers_are_sandboxed` and
  `chrome_refuses_every_sandbox_weakening_switch` passing. Then delete the
  vendored copy, the patch entry, the `exclude` and the prose exemption.
- **Status:** `active`.
- **Investigation:** none.

### ort-sys is vendored for an ONNX Runtime mirror

- **Added:** 2026-10-28
- **Lives in:** `crates/vendor/ort-sys/`, wired in by `[patch.crates-io]` in the
  root `Cargo.toml`. The patch is every commit after the one that added the
  directory: `git log -p crates/vendor/ort-sys`. The `exclude` and the prose
  gate's `crates/vendor/` exemption are shared with chromiumoxide.
- **Impermanent because:** `ort-sys` 2.0.0-rc.9 downloads a static ONNX Runtime
  from `parcel.pyke.io` with one attempt and no second source. A pyke blip failed
  three release CI legs, and an outage blocks every from-source build (ADR 0595).
  The patch fetches from our mirror first, then pyke, with retries.
- **Removal / resolution condition:** an `ort-sys` release lets a build name its
  download origin, or a pure-Rust runtime replaces `ort`. Move the engine to it,
  point the origin at the mirror, and keep the CI hosts-block legs passing with
  `parcel.pyke.io` unreachable. Then delete the vendored copy, the patch entry,
  the scripts `mirror-onnxruntime.sh` and `check-onnxruntime-mirror.sh`, and the
  hosts-block steps.
- **Status:** `active`.
- **Investigation:** none.

### Shared-fetch reload of app frames

- **Added:** 2026-10-10
- **Lives in:** `crates/lucidos-app/src/components/apps/appFrameSharedLoads.ts`,
  wired into `AppFrame.tsx`. Pinned by
  `components/apps/__tests__/app-frame-shared-loads.test.tsx`.
- **Impermanent because:** WebKit shares one in-flight fetch of a subresource
  between frames, owned by the frame that started it. Removing that frame mid-load
  fails the fetch for every frame still waiting. Every app frame loads the SDK
  script and stylesheet, so a sibling drew unstyled HTML with no SDK. Seen on
  iPhone as a white sound player in a reply that held three of them. Chromium
  fetches per frame and never hits it.
- **Removal / resolution condition:** the canary
  `crates/lucidos-app/e2e/webkit-shared-fetch-canary-mobile.spec.ts` fails its
  first test on `mobile-webkit`, because the siblings keep their files or no
  longer share the fetch. Verify the same on iOS Safari, then delete the module, its wiring in `AppFrame.tsx`,
  its unit test and the canary.
- **Status:** `active`.
- **Investigation:** none.

### Video frame stall repaint

- **Added:** 2026-11-08
- **Lives in:** `repaint`, `watchFrames`, `settleFrameClock` and `repaintIfStalled` in
  `system-widgets/lucidos-video-player/index.html`.
- **Impermanent because:** Safari stops drawing a video while it is scrolled
  out of view. On iPhone, inside a widget iframe on the transformed thread
  pane, it sometimes never resumes once back in view. The clock and scrubber
  run on over one frozen frame. The player watches presented frames through
  `requestVideoFrameCallback`. When the clock gets 1.5 s ahead of the last
  frame, it seeks to the current position, which makes Safari draw again.
  A clip out of sight lets go of its media and reloads at its position on
  return, so it draws afresh. That is a permanent memory measure, not part of
  this one. A page shown again rebuilds the video layer and nudges
  paused media by 0.001 s, keeping the controls in sync. This path works
  without frame callbacks.
- **Removal / resolution condition:** remove the repaint and frame-watch functions and play a
  video-only clip in a thread on a current iOS Safari. Leave it on screen
  through a long play, and hide and show the page. A scroll away no longer
  tests this, since it reloads the clip. It must keep drawing in both cases.
  Then delete them and their listeners.
- **Status:** `active`.
- **Investigation:** none.

### Video full screen trace

- **Added:** 2026-11-08
- **Lives in:** `enterFullScreen` in
  `system-widgets/lucidos-video-player/index.html`.
- **Impermanent because:** on iPhone the full screen button stopped working
  for a whole app session. The native player request was accepted and then
  never opened. The toast carried a trace of what fired meanwhile.
- **Removal / resolution condition:** a restart of the Lucidos app fixed
  full screen in the video player and the tour carousel alike. iOS was
  stuck, and the player was never the cause. The trace, the readiness
  line and the removed `translateZ(0)` rule are gone or restored.
- **Status:** `resolved` 2026-11-08. The SDK now traces full screen in every
  app frame to the engine log. The toast says iOS may be stuck.
- **Investigation:** none.

### Paused full screen video overlay

- **Added:** 2026-11-26
- **Lives in:** `frozen`, `freeze`, `thaw`, `stopFreezing` and the end-margin
  freeze in `system-widgets/lucidos-video-player/index.html`.
- **Impermanent because:** on macOS, WebKit covers a paused video in element
  full screen with a VisionKit image analysis overlay
  (`VKCImageSubjectHighlightView`). It takes every click, so the clip can
  never start again. That hits the desktop app's WKWebView, with or without
  our code. So the player never pauses in standard full screen: it freezes
  at playback rate 0 and stops just before the end.

  Its own bar comes into full screen, because the browser's pause button
  would really pause. WebKit's `TextRecognitionInVideosEnabled` flag is no way
  out: turning it off kills the web content process when full screen opens.
- **Removal / resolution condition:** a macOS WebKit release where a paused
  video in element full screen still takes clicks. Check it in a WKWebView
  with element full screen on: full screen a bare `<video>`, pause it, wait
  five seconds, then click play. If it plays, delete the freeze functions and
  pause normally.
- **Status:** `active`.
- **Investigation:** none.

### Stale debug object prune

- **Added:** 2026-10-10
- **Lives in:** `list_stale_debug_objects` in `scripts/lib/stale_objects.sh`,
  called by the daily deps prune in `scripts/lib/stale_dep_groups.sh`.
- **Impermanent because:** cargo and rustc never delete superseded debug
  object generations under unpacked split-debuginfo. The pile made Gatekeeper's
  check on each proc-macro load take minutes (ADR 0408).
- **Removal / resolution condition:** a cargo build of a binary no longer
  leaves its previous `.rcgu.o` generation in `target/<profile>/deps`. Verify on
  a toolchain bump: build the engine twice with one edit in between, then count
  the generations of `lucidos_engine-*` objects. One generation means upstream
  cleans up, so delete the library, its test, its call sites and the
  `dev-runtime.md` bullet.
- **Status:** `active`.
- **Investigation:** none.

### Stale incremental dir prune

- **Added:** 2026-11-09
- **Lives in:** `prune_stale_incremental_at` in `scripts/lib/stale_incremental.sh`,
  called by `prune_stale_cargo_builds`.
- **Impermanent because:** cargo clears the session dirs inside an incremental
  crate dir and never removes the crate dir of a configuration that stopped
  being built. One main checkout reached 110 GB (ADR 0635).
- **Removal / resolution condition:** stable cargo removes unused units from a
  build dir by itself. Verify on a toolchain bump: build the engine, change
  `RUSTFLAGS` and build again, wait out cargo's gc window, then count the
  `incremental/api-*` dirs. One dir means upstream cleans up, so delete the
  library, its tests, the call in `with-build-slot.sh` and the
  `stale_incremental*.sh` entry in `dev-runtime.md`'s `paths:`.
- **Status:** `active`.
- **Investigation:** none.

### Stale cargo dependency group prune

- **Added:** 2026-12-09
- **Lives in:** `_list_stale_dep_groups` in `scripts/lib/stale_dep_groups.sh`.
- **Impermanent because:** stable cargo does not reclaim build outputs for
  configurations that no longer run.
- **Removal / resolution condition:** stable cargo expires unused `deps/`
  outputs. Build two configurations and run only the newer one past cargo's
  retention window. If cargo removes the older outputs, delete this selector
  and its test. Keep the debug generation selector until its own condition holds.
- **Status:** `active`.
- **Investigation:** none.

### Loopback TLS device cut

- **Added:** 2026-11-19
- **Lives in:** `cut_devices_once` in
  `crates/lucidos-gateway-base/src/gateway_event_log.rs`, called at boot in
  `server.rs`, and its tests in `gateway_event_log_tests.rs`.
- **Impermanent because:** loopback moved to https with a hardened device
  cookie (ADR 0745). Every device paired before that holds a credential the
  new rules would not have minted, so the first boot revokes them all once.
  A gateway that already ran the cut has its marker and skips it.
- **Removal / resolution condition:** the oldest release a user can upgrade
  from carries ADR 0745. Lucidos records no upgrade floor today. Remove once
  one exists in the tree and sits at or above the release that ships this.
  Delete the function, its boot call, its tests and `DEVICE_CUT_MARKER`.
- **Status:** `active`.
- **Investigation:** none.

### Split of comma-joined GitHub scopes at boot

- **Added:** 2026-12-27
- **Lives in:** `OAuthStore::split_joined_github_scopes` in
  `crates/lucidos-content/src/core/oauth.rs`, called from
  `crates/lucidos-engine/src/engine/engine_impl/construction.rs`.
- **Impermanent because:** older engines stored GitHub's `repo,read:user`
  answer as one scope, so Settings called both refused. New connections store
  them apart. Only accounts connected before that need the correction. It runs
  in Rust because the token endpoint that identifies GitHub is sealed.
- **Removal / resolution condition:** the oldest release a user can upgrade
  from carries this correction. Lucidos records no upgrade floor today. Remove
  once one exists in the tree and sits at or above the release that ships this.
  Delete the function, its boot call, its `ExemptWriter` row and its two tests.
- **Status:** `active`.
- **Investigation:** none.

### Respawn engines older than the https loopback

- **Added:** 2026-11-20
- **Lives in:** `LOOPBACK_TLS` in
  `crates/lucidos-gateway-stamp/src/workspace_client.rs`, read by
  `calls_gateway_over_tls` in `crates/lucidos-gateway/src/stack.rs`, and
  `keyless_until_respawned` in `boot_all` in `server.rs`, with their tests.
- **Impermanent because:** an engine built before ADR 0745 calls its gateway
  over plain loopback http, and the new gateway answers with a 301. A gateway
  reload hands every engine its key, so no idle re-key replaces the other
  workspaces' engines. Dropping the key of an engine that lacks the capability
  respawns it once idle.
- **Removal / resolution condition:** the same upgrade floor as the loopback
  TLS device cut above. Remove `keyless_until_respawned`, its boot call and
  `calls_gateway_over_tls`. Keep the capability: it costs nothing.
- **Status:** `active`.
- **Investigation:** none.

### The upgrade build runs in place

- **Added:** 2026-12-29
- **Lives in:** the `ENGINE_BUILD_ONLY` branch of `launch_from_source_store` and
  `say_relaunch_needed` in `scripts/lib/source_store.sh`, with their tests in
  `source_store_test.sh`.
- **Impermanent because:** an engine from before the source store starts the new
  `web-dev.sh --engine-build` and expects the binaries in the checkout's
  `.launch/`. So that one build runs in place while the checkout has no store.
  Once a store exists, the call fails with a text that asks for a relaunch, and
  the old engine shows it in its toast.
- **Removal / resolution condition:** the same upgrade floor as the split of
  comma-joined GitHub scopes above, at or above the release that ships the
  source store. Then drop the branch and `say_relaunch_needed`. Keep the row for
  an agent worktree, which builds in place for its own reasons.
- **Status:** `active`.
- **Investigation:** none.

### Left-packed button rows awaiting the sweep

- **Added:** 2026-10-03
- **Lives in:** `LEFT_PACKED_PENDING_SWEEP` in
  `crates/lucidos-app/src/styles/__tests__/button-rows-pack-right.test.ts`.
- **Impermanent because:** the rule that a row of action buttons packs right,
  primary last, arrived after these rows were built. The list lets the guard
  bind every new row now, while a sweep thread renders each old one before
  changing it.
- **Removal / resolution condition:** the list is empty. Each row is either
  right-aligned or, where its parent already places it, made explicit with its
  own `justify-content` and a comment saying why. Verify with that test file
  passing with an empty set, then delete the constant.
- **Status:** `removed` 2026-10-03. All 17 rows were rendered and now state
  their packing: 13 by naming the parent that places them, two by packing
  right, and two by a comment on why they stay where they are. The constant is
  gone, and the guard fails on any left-packed row. Per-row outcomes:
  `docs/plans/2026-10-03-sweep-left-packed-button-rows.md`.
- **Investigation:** none.

### Toast placement picker

- **Added:** 2026-08-13
- **Lives in:** six sites, all in `crates/lucidos-app/src/`.
  - `toastPlacement` + `ToastPlacement` + `isToastPlacement` in `store/store.ts`
  - its persistence effect in `store/effects.ts`
  - the placement argument to `toastLayout` in `components/shared/toastColumns.ts`
  - the `data-toast-placement` attribute in `components/shared/Toast.tsx`
  - the shape rules in `styles/components.css`
  - the Placement row on `components/settings/CommunicationSurfacesPage.tsx`,
    and `TOAST_PLACEMENT_OPTIONS` in `communicationSamples.ts`
- **NOT the gallery.** The surface gallery those last two sit on is permanent,
  kept so these surfaces can be iterated on. Only the placement picker is
  temporary, and the gallery outlives it.
- **Impermanent because:** It exists to choose ONE shape for the toast stack.
  Per-pane columns, a centred card and a full-bleed bar were each rejected on
  how they look. So the candidates ship together purely to be compared in the
  running app, via the frontend preview. All but one are dead once a shape is
  picked.
- **Removal / resolution condition:** The user picks a shape. Then delete the
  signal, its guard, the effect, the Placement row, `TOAST_PLACEMENT_OPTIONS`,
  the `data-toast-placement` attribute and the losing shapes' CSS. Drop the
  placement argument from `toastLayout` with them. If a cross-pane shape wins,
  `ToastItem.pane` and the per-pane columns go too, per Phase 4 of
  `docs/plans/2026-08-13-toast-banner-dialog-taxonomy.md`. Verify with a
  tree-wide search for `toastPlacement` and `data-toast-placement`, which must
  return nothing, and with the geometry test that phase adds for the winner.
- **Status:** `removed` 2026-10-12. Decision 6 of the plan above picked the
  bottom-right corner, a cross-pane shape. The picker, the losing shapes,
  `ToastItem.pane` and the per-pane columns are gone, so the stack is one
  column. The tree-wide search is empty, and
  `styles/__tests__/toast-corner-geometry.test.ts` pins the corner.
- **Investigation:** none.

### Angle brackets kept out of `data-label`

- **Added:** 2026-09-19
- **Lives in:** `stackLabelText` in
  `crates/lucidos-app/src/utils/markdownEngine.ts`, pinned by
  `a header's angle brackets never reach the stacked-card label` in
  `markdownEngine.test.ts`.
- **Impermanent because:** it compensates for a defect in another module.
  `renderMarkdown`'s own passes parse the document now, but its OUTPUT is a
  string that `utils/linkifyPaths.ts` re-scans with `html.split(/(<[^>]+>)/)`.
  That splitter is not quote-aware, and the HTML fragment serializer writes
  `<` and `>` raw inside an attribute value. So a `>` in a column header ends
  the splitter's idea of the tag mid-attribute, and the linkifier splices an
  `<a href=…>` into what is left. The template's own quote then closes the
  real value, and the rest of the label parses as attribute NAMES. Verified to
  produce a live `onmouseover` handler on the `<td>` from plain markdown.

  `linkifyPaths` had the same hole for any attribute with a raw `>` in it.
  Its `splitTags` now closes that hole for every attribute, `data-label`
  included. Before the split, it spots a tag cut inside a value and writes
  each bracket in a value as an entity. So this strip is now a second layer.
- **Removal / resolution condition:** a `<` or `>` inside an attribute value
  cannot end a tag early in `linkifyPaths`. `splitTags` meets this, pinned by
  `linkifyPaths.attributes.test.ts`. Delete `stackLabelText`'s `replace` in
  its own change, and confirm both that test and the pinning test above pass
  with a header carrying `>`.
- **Status:** `removed` 2026-09-27. The `replace` is gone, and the pinning
  test now asserts a header's `>` survives with no handler after linkifying.

### Client probe audit evidence

The [client probe pass](investigations/2026-11-21-client-probe-pass.md)
records the current evidence and runtime costs. For the client rows below,
a recorded audit must name the build, device/browser, exercised scenarios,
sample count, observations and verdict. Record sanitized findings, never raw
user content. Cite the fix or upstream attribution and its verification.
A quiet log, elapsed time, or absence of open readers alone proves nothing.

For a usage-window condition, record the window and positive exercise of the
affected interaction, including the expected diagnostic coverage. An unobserved
interaction is not a passing sample. Close the named investigation explicitly.
Before deleting shared helpers, search current callers and preserve consumers
outside the retired probe.

### Focused-field reveal probe

- **Added:** 2026-09-19
- **Lives in:** `crates/lucidos-app/src/hooks/useFocusedFieldVisible.ts`
  (`reportEpisode`, one `postClientLog('mobile', 'focus-reveal', …)` at the end
  of each settle window).
- **Impermanent because:** pure telemetry chasing a bug. The keyboard reveal
  lands correctly on some opens and wrong on others, and the behaviour cannot be
  reproduced off-device: Playwright has no software keyboard and never shrinks
  the visual viewport. Three theoretical fixes failed before this, which is the
  failure `docs/plans/2026-04-02-ios-header-keyboard-fix.md` already recorded for
  the same surface. The breadcrumb carries what a screenshot cannot: the visual
  viewport, the published band, the container and field geometry, the offset the
  reveal asked for, and where the container actually landed.
- **Removal / resolution condition:** when the **keyboard-reveal placement
  investigation** (`ios-keyboard-reveal-placement`) is closed, that is, the
  reveal is confirmed stable on-device over a representative run of forms.
  Record a passing device audit as described above. Then delete
  `reportEpisode`, its `lastSeen` bookkeeping and its diagnostic imports.
- **Status:** active
- **Investigation:** `ios-keyboard-reveal-placement`

### Page health log

- **Added:** 2026-10-10
- **Lives in:** `crates/lucidos-app/src/utils/pageHealthLog.ts` (the
  counters), `pageHealthLog.report.ts` (the reporter), their test, and
  `pageHealthLog.install.ts`. `main.tsx` imports the install file second, and
  `shellStartup.ts` calls `startPageHealthLog`. Resource/crash diagnostics also
  live in `utils/crashMonitor.ts`, `pageResources.ts`, `crashBreadcrumbs.ts`, `crashStorage.ts`
  and their tests. `liveness.ts` calls `recoveredStartup`.
- **Impermanent because:** pure telemetry chasing a bug. On the iOS PWA, text
  editing degrades over a long session: the edit menu (Paste) mostly stops
  opening and caret moves lag, in the composer and in Search Everywhere alike. A
  relaunch fixes it, and Safari on other sites is fine. The emulator does not
  reproduce it, and a session-leak probe there found nothing piling up. So a
  touch device writes one `[Client/page-health]` line every 30 s while visible:
  main-thread lag, frame rate, animation-frame calls, DOM size, animations,
  live listeners, intervals and observers. The lines land in
  `~/.lucidos/gateway/gateway.log`; `docs/client-logs.md` covers reading them.
  The resource diagnostics investigate crash-reloads as well: bounded local
  samples survive a kill and attach to likely-crash startup reports.
  The heartbeat records the last hide without moving its last visible time.
  Records hold the document start, omit zero sample fields, and retain the
  latest hide state (hidden, pagehide, or persisted pagehide), with reads in flight.
  Worker marks record ping, pong, restart, controller change, update call,
  update found, and unregister. They add no ping or timer.
  Thread-open uses two-second sampling for twenty seconds.
  Wake uses 500 ms sampling for fifteen seconds while visible, then the existing cadence.
  Coalesced transcript/resource-mount samples cover early crash-reloads.

  Build stamps distinguish the writer from the reporting bundle.
  Immediate wake, stream, admission, iframe-load and transcript marks identify resume work.
  Samples add request count, oldest age and collection cost, without request paths.
  Widget SDK frames report bounded media and image counts on resource changes.
  The host sums mounted frames as `frameVideoLoaded`, `frameVideoPixels` and `frameImagePixels`.
  `uniqueImagePixels` deduplicates host images by URL; `imagePixels` counts every draw.
  Reports contain no resource paths. Removed frames stop contributing.
  This also lives in SDK `widgetResources.ts`, host `utils/frameResources.ts`
  and `store/actions/widget-frame-bridge.ts`.
  Samples are evicted before events within the existing byte caps.
  The latest wake, stream, admission, hide and worker marks survive mount churn.
  A shared capture guard preserves the prior document before either startup path writes.
- **Removal / resolution condition:** remove the death diagnostics when each
  death class has a cause or a fix, checked with phone logs.
  Verify through a per-workspace diagnostic audit.

  Resolve both the editing degradation and crash-reload investigations before removing their shared reporter. For editing,
  the trend across a degraded session
  names the cause and that cause is fixed in a recorded audit.
  Record the editing and crash-reload audit verdicts. Then delete both modules,
  the test, the install file, its import in `main.tsx`, and the call in
  `shellStartup.ts`. Remove the resource/crash utilities and tests, and
  unwrap `recoveredStartup` in `liveness.ts`, retaining its startup fields.
  Verify removal from the tree and a per-workspace diagnostic audit.
- **Status:** active
- **Investigation:** iOS PWA crash-reloads and editing degradation.

### App frame load probe

- **Added:** 2026-10-23
- **Lives in:** `crates/lucidos-app/src/components/apps/appFrameLoadProbe.ts`
  and its two tests, wired into `AppFrame.tsx`. It reads
  `utils/resumeClock.ts` (installed by `shellStartup.ts`),
  `api/client/requestsInFlight.ts` (fed by `api/client/_core.ts`) and
  `FetchLanes.snapshot` in `store/actions/bridgedFetchLanes.ts`.
- **Impermanent because:** pure telemetry chasing a bug. On the iPhone, both
  dashboard widget tiles sat on their load cover for 10 s or more after a
  resume. A phone-sized browser run could not reproduce it, and the gateway log
  points at the connection, not at widget code. So a frame still covered or
  unloaded 3 s after mount writes one `[Client/app-frame]` `slow load` line,
  then `slow load ended` or `slow load abandoned`. A fast frame writes nothing.
  `docs/client-logs.md` covers reading them.
- **Removal / resolution condition:** a logged phone episode names the cause and
  that cause is fixed, verified by a recorded phone resume/load audit. Then delete the
  probe. Delete the resume clock, requests-in-flight tracker and lanes snapshot only
  when caller searches prove they have no remaining consumers. Remove only
  retired helpers’ tests and wiring in `AppFrame.tsx`, `_core.ts`,
  `app-bridge.ts` and `shellStartup.ts`.
- **Evidence so far:** the historical sample recorded six desktop WebKit
  episodes. In four relayed episodes, shell reads spent most of their time
  outside the engine. Gateway arrivals suggest a queue shared with the
  frame's requests. The original 2362 ms gap remains unverified.
  The corrected probe limits timing to entries since the current attachment
  and samples only after that frame loads. See `docs/client-logs.md` for
  attribution limits.
- **Controlled check (2026-11-25):** on a disposable HTTP/1.1 origin, six
  open streams delayed a same-origin iframe request until the streams closed
  in macOS WebKit and Chromium. Each browser measured a fetch-to-send gap
  of at least 2 s in 100 of 100 saturated opens and 0 of 100 idle opens.
  All 400 opens had document timing. The fixture exercised one frame at a time
  on a warm page, without a service worker, Lucidos shell or gateway relay.
- **Missing evidence:** capture a slow document's browser send and connection
  timing alongside the sending gateway's request log. That can distinguish
  origin connection saturation from work inside the relay. Two adjacent
  24-hour queries returned zero frame records with no client coverage.
  Shipped direct and relayed paths and real iPhone Safari and installed PWA
  resume remain unmeasured.
- **Owner / review:** rank 16 investigator, 2026-12-02. Recheck for a matched
  browser and gateway trace and a recorded iPhone resume audit.
- **Status:** active
- **Investigation:** none.

### Failed lazy-chunk refetch

- **Added:** 2026-10-17. Registered 2026-11-24.
- **Lives in:** `probeFailedChunk` in `crates/lucidos-app/src/utils/lazyComponent.tsx`.
- **Impermanent because:** after a lazy import fails and stale-chunk recovery
  declines to reload, the probe refetches the identified top-level asset once.
  It logs the response status, type and byte count, or the fetch error. The
  result helps distinguish a failed asset fetch from an import failure with
  a reachable asset. It cannot test the module's static dependencies.
- **Removal / resolution condition:** record the cause and fix for the
  remaining lazy-import failures with a matching-build audit. Exercise the
  formerly failing iOS PWA import and the larger module graph, including its
  dependencies. Then remove `probeFailedChunk` and its call. Update the two
  refetch cases in `lazyComponent.test.ts` to keep coverage of the
  `load_failed` log and stale-chunk recovery. Keep the user toast.
- **Status:** active. The inline-small-chunks work covers selected imports.
  It does not establish a fix for remaining larger imports.
- **Investigation:** [Inline small lazy chunks](plans/2026-11-17-inline-small-lazy-chunks.md).

### Shell snap-back log

- **Added:** 2026-10-20
- **Lives in:** `crates/lucidos-app/src/utils/shellScrollProbe.ts`
  (`reportShellSnapBack`, one `postClientLog('shell-scroll', 'snap-back', …)` per
  snap-back, at most one a second), its test, and its call in
  `src/shellStartup.ts`. The guard it reports for,
  `utils/shellScrollGuard.ts`, is permanent and stays.
- **Impermanent because:** pure telemetry chasing a bug. On the packaged macOS
  app the whole desktop shell slid up its window, header first, until only the
  page background showed. Scrolling or a reopen put it back. The traffic lights
  followed the shrinking band, so the page itself saw the shift. Chromium and
  WebKit under Playwright never let the document or `.app-shell` take an
  offset, and no WebDriver reaches WKWebView (ADR 0016). The line names which
  box moved, by how much, and what held focus.
- **Removal / resolution condition:** a reported episode produces a
  `[Client/shell-scroll]` line that names the trigger, and that trigger is fixed
  at its source, verified by a recorded packaged-macOS audit. Then delete the module, its
  test, the `reportShellSnapBack` call in `shellStartup.ts`, and the
  `shell-scroll` entry in `docs/client-logs.md`.
- **Status:** active
- **Investigation:** none.

### Safe-area geometry log

- **Added:** 2026-10-22
- **Lives in:** `crates/lucidos-app/src/utils/safeAreaProbe.ts`
  (`postClientLog('safe-area', …)` on each change of the inset state, plus one
  `settled` line three seconds after launch), its test, and its two calls in
  `utils/safeAreaFloor.ts`.
- **Impermanent because:** pure telemetry chasing a bug. Its lines showed the
  status bar strip moving the page below an opaque bar, and the floor counting
  the inset twice (ADR 0551). It now confirms the header under the translucent
  bar: the raw `env()` insets, the floor, the viewport and where the header and
  its first button land. It also carries the written `--app-height` and the CSS
  viewport units, to tell a wrong write from a wrong WebKit reading (ADR 0610).
- **Removal / resolution condition:** the user confirms the always-on dynamic
  bars header on device (ADR 0553), and no iOS shell-height report is open
  (ADR 0610). Record the on-device header and shell-height audit with its verdict. Then delete the module, its
  test, both calls in `safeAreaFloor.ts`, and the `safe-area` entry in
  `docs/client-logs.md`.
- **Status:** active
- **Investigation:** none.

### Header blur clearance slider

- **Added:** 2026-10-22
- **Lives in:** removed. It was the "Header icon drop" row in
  `components/settings/DebuggingSection.tsx`, its `searchIndex.ts` entry and
  the stored per-device value in `utils/statusBarBlurClearance.ts`.
- **Impermanent because:** the clearance that keeps the installed iOS app's
  header controls clear of iOS 27's blur had no measured value yet (ADR 0551).
  The user tuned it on the device.
- **Removal / resolution condition:** the user says a value looks right. Make it
  the constant `CLEARANCE_PX` and delete the slider.
- **Status:** resolved 2026-10-23. The user settled on 24pt (ADR 0552), now the
  constant, and the slider is gone.
- **Investigation:** none.

### Toast press probe

- **Added:** 2026-09-23
- **Lives in:** `crates/lucidos-app/src/components/shared/toastPressProbe.ts`
  (one `postClientLog('toast-press', …)` per press on a toast control),
  installed from `src/shellStartup.ts`.
- **Impermanent because:** pure telemetry chasing a bug. On the iOS PWA a
  toast's Open sometimes does nothing on the first tap and works on the second.
  The failed tap left no trace in the log. Nothing could say whether iOS
  delivered the touch, whether a click followed, or what cancelled it. The line
  carries the verdict, whether an overlay was open, and how many page mutations
  landed while the finger was down. A lone neutral action is now a tap on the
  whole card (the *toast tap*), so the probe logs a card press as `toast body`.
- **Removal / resolution condition:** a reported episode produces a
  `[Client/toast-press]` line that names the cause, and that cause is fixed.
  A recorded iOS-PWA audit verifies the fix and closes the diagnosis. Then delete the module, its test and the install call.
- **Status:** active

### Dead-press probe on the composer's action row

- **Added:** 2026-08-26. **Widened:** 2026-08-27, twice; 2026-08-28; 2026-08-29.
- **Lives in:** `crates/lucidos-app/src/components/chat/deadPressProbe.ts`, its
  cover sample in `src/components/chat/pressCover.ts`, their install calls in
  `src/shellStartup.ts`, and
  `src/components/chat/__tests__/dead-press-probe.test.ts` and
  `src/components/chat/__tests__/dead-press-probe-ledger.test.ts`. The `PressOutcome`
  pair in `src/utils/tapGesture.ts` is part of it: the probe cannot tell a
  served press from a swallowed one, so each consumer says which it was.

  All of `src/components/layout/keyboardCloseRelayout.ts` is part of it since
  ADR 0262, with `src/components/layout/__tests__/keyboard-close-relayout.test.ts`.
  So are its callers in `MobileSwipeContainer.tsx` and the viewport poll gated
  there on the explicit device opt-in for **Perf instrumentation**. The relayout
  answered a stale-layout theory that ADR retired.
- **Impermanent because:** It chases one bug and produces no feature. On an iOS
  PWA the composer's buttons go dead now and then, wherever the finger presses,
  until the keyboard is dismissed. Six reports so far, each able to say only
  "nothing happened", and five fixes shipped against five different readings
  of that. No emulator reproduces it and the user cannot reproduce it on demand,
  so the app itself has to report the next episode.
- **What it watches, and why that changed.** It first named ONE selector,
  `.send-cancel-morph`. The fourth report was three other faces: Diff, the
  answer Submit, and the lone Cancel. In answer mode the morph is not rendered
  at all, so the probe returned at its first check on every tap. It now resolves
  whichever `.action-btn` in `.prompt-actions-row` the press landed on, and
  names it in the report.
- **The five families it tells apart.** The button left the document under the
  finger, which is Apple's documented cascade rule and settles it outright. The
  press never reached the button, so paint and hit-testing disagree. The system
  cancelled a stationary gesture. The face is not reachable at its own painted
  centre, which the fifth round added. Or the press arrived intact and no path
  took it. Every report carries the viewport numbers, the page scroll offset,
  the `pointer-events` at the point, and the `data-keyboard-active` flag.
- **What the fifth report changed.** The probe stayed silent through an episode.
  Its `touchend` arm read `defaultPrevented` as proof a path had worked, and the
  touch path cancels the default before running the action. The actions behind
  it were fixed instead, so a press that runs and does nothing now speaks for
  itself. One of the probe's own silences went with it: a click landing
  anywhere else no longer settles a press.

  It also claimed the reachability check had stopped needing the finger inside a
  painted rect. That was never true of the shipped code, and the eighth report
  below is what found the claim out.
- **What the sixth report changed: the log, not the toast.** It stayed silent
  again, and four of its own branches explain that. It returned on
  `document.activeElement`, which excluded a keyboard iOS held up after focus
  had moved. Its `touchend` arm still bubbled, so any capture-phase
  `stopPropagation` on `document` skipped it, and the overlay contract's paired
  swallow calls exactly that. A press landing in no face's painted rect returned
  with the coordinates unlogged.

  Its fourth silence was the channel itself: a toast reports only to a reader
  who catches it. All four are gone, and `recordPress` now writes every watched
  press to `engine.log` under `[Client/composer-press]`, carrying no draft text.
- **What the seventh report found, and it is the first that names a cause.** The
  probe logged `Cancel: dead` with the finger still, the node connected at the
  lift, the row unchanged and the keyboard up. So WebKit dispatched the touch to
  Cancel and dropped the click, and Cancel was click-only by decision. The fix
  gives a destructive face a touch path that RULES on the tap gate, in
  [`docs/plans/2026-08-28-cancel-survives-the-ios-keyboard.md`](plans/2026-08-28-cancel-survives-the-ios-keyboard.md).
- **What the eighth report found: nothing at all, and that is the finding.** The
  press left no line of any kind. The probe armed only from a `touchstart` it
  could attribute to the row, so a gesture the page never received was invisible
  by construction.

  Three holes made that possible, and all three are closed. The immune
  reachability check sat behind the gate a hit-test disagreement defeats. A
  second touch inside the 600ms grace window erased the first press's verdict
  outright. And no line carried the row's own box.

  Two verdicts were added with them, and both watch the touch pipeline rather
  than the geometry. `no-lift` is a press that arrived and never finished, and
  `click-no-touch` is a click with no gesture behind it at all. iOS standalone
  PWAs are reported to reach both states while `click` keeps working. The full
  reconstruction, and what the platform reports do and do not support, is in
  [`docs/plans/2026-08-29-the-composer-says-when-send-is-unreachable.md`](plans/2026-08-29-the-composer-says-when-send-is-unreachable.md).
- **Reading an episode.** Grep for `composer-press` in whichever log the
  engine's stdout goes to. Under `web-dev.sh -b` that is the workspace's
  `engine.log`, and for a gateway-launched engine it is
  `~/.lucidos/gateway/gateway.log`. **Check the gateway file first.** A
  workspace `engine.log` goes quiet rather than missing, and reading a stale
  one cost most of a session on the tenth report. `lsof -p $(cat
  <ws>/.lucidos/engine.pid)` names the file the live engine actually writes.

  Each line names the face and the verdict. The fifteen are `served`,
  `swallowed`, `clicked`, `canceled`, `missed`, `dead`, `multi-touch`,
  `long-hold`, `no-lift`, `click-no-touch`, `keyboard-touch`, `covered`,
  `stray-click`, `untouched` and `silent-since-keyboard`. It carries the travel,
  the row and face boxes, the viewport block and the `data-keyboard-active`
  flag.

  A press that ended also carries `heldMs`, touchdown to lift or cancel.
  A still press held past the app's long-press delay is `long-hold`, never
  `dead`, because iOS owes no click for a hold. Every pill in the row writes
  lines, but a thread action (Apply, Discard, Archive, marked
  `data-thread-action`) never raises the warning toast: none has been reported
  dead. The composer's own controls still warn.

  **Six verdicts are retired and no line can carry one again.** `activated`
  meant the probe had clicked the commit face itself, retired by
  [ADR 0225](adr/0225-composer-never-sends-by-itself.md) after it sent a draft
  on a tap 138 px from Send. `commit-withheld` and `rescue-stood-down` went with
  the machinery that decided it, and `unreachable`, `repaired` and
  `repair-failed` with the reachability repair
  ([ADR 0228](adr/0228-composer-recovers-on-the-keyboard-close.md)). An older
  ledger still reads: every surviving verdict and field keeps its meaning.

  **`silent-since-keyboard` is the wedge whose signature is silence.** One line
  per keyboard close, written by the scheduled check when the composer holds a
  live commit face and the page has taken nothing since. Read `sinceInputMs`
  against `sinceKeyboardMs`. A smaller one says an input arrived after the
  close and no other line named it, since the stray verdicts need the keyboard
  UP. `nudged` says whether that close's own relayout ran.

  Three readings joined in the tenth round. The morph's own mode, the quiet
  window before the line, and, on a `missed`, why no watchable face took the
  press.

  Two more joined in the twelfth. A `missed` line now carries the touch point
  and the distance from it to the nearest watchable face. Read `missedBy`
  first: a single-digit `px` is a near miss on a small target, and a large one
  is a press that was never aimed at a face.

  **Round 20 put `missedBy` on a `keyboard-touch` line too**, which is the only
  line a wedge can produce. It is absent there when no row was laid out, since
  a zero-measuring face would report a distance from the viewport origin.

  **Read `quiet.covered` before concluding anything from a silence.** It counts
  the scheduled checks in the preceding gap that asked nothing, because the app
  had a cover up. A run of them across a long `quiet.ms` says the composer was
  inert by our own design, not by WebKit's.

  **`nudgesSinceKeystroke` is the score for the typing-driven recovery.** It
  counts the relayouts spent since the user last typed. A press with nudges
  behind it and the keyboard still up says the relayout worked. One with nudges
  behind it and the keyboard down says the user recovered by hand anyway.

  **`quiet.nudges` is the same count over the preceding SILENCE, so a touch
  resets it.** Every earlier ledger is read against it, which is why both ride.
  Prefer the first: the fifteenth episode scored zero on this one while two
  relayouts had run, because a stray touch closed the window between them.

  **`quiet.closes` is the score for the transition-driven recovery.** It counts
  the keyboard closes in the preceding silence, each of which spent a relayout.
  Kept apart from `nudges` so that count keeps meaning what every earlier ledger
  reads it as. It counts MORE from round 19 on, which saw two closes the resize
  event never reported. Do not compare it across that change.

  **`closePath` on a `silent-since-keyboard` line names the close path**, one of
  `resize`, `wake` or `poll` ([ADR 0245](adr/0245-a-keyboard-close-is-seen-without-an-event.md)).
  `poll` is the reading worth hunting: it says the page was never told the keys
  went. Every other signal here arrives as an event, so nothing else can tell
  "the platform delivered nothing" from "nothing happened". The poll runs only
  with the explicit device opt-in. Automatic perf sampling on from-source
  installs leaves the poll off unless that opt-in is set.

  **`fingers` and `fingersAtLift` count the contacts on the glass.** The first
  is the running maximum while the press was armed, and the second is what was
  still down at the lift. Anything but one and zero is a gesture WebKit owes no
  click to, and it writes `multi-touch` rather than `dead`.
- **Removal / resolution condition:** A recorded phone audit verifies the fixes for
  autocorrect, cancelled taps and touch delivery across Send and Cancel,
  with the keyboard both up and down. Record each outcome and close the diagnosis.
  With Autocorrect off, any dead Send reopens it.
  With it on, a report counts when autocorrect had not just changed a word
  above Send.
  A report like that reopens the diagnosis instead. Then delete everything
  under **Lives in**: the module, its install
  call, its two tests, and the `PressOutcome` pair with its two callers.
  `keyboardCloseRelayout.ts` goes too, with its test, its callers and the poll.
  Flip this row to `removed`. Verify with a tree-wide search for
  `deadPressProbe`, `notePressOutcome`, `keyboardCloseState` and
  `relayoutShell`, which must return nothing.
- **Investigation:** none. It is narrow enough to stand alone. The three plans
  behind it are
  [`docs/plans/2026-08-27-the-composer-row-reports-which-face-died.md`](plans/2026-08-27-the-composer-row-reports-which-face-died.md),
  [`docs/plans/2026-08-27-the-composer-sends-the-draft-it-is-showing.md`](plans/2026-08-27-the-composer-sends-the-draft-it-is-showing.md)
  and
  [`docs/plans/2026-08-28-a-swallowed-tap-says-so.md`](plans/2026-08-28-a-swallowed-tap-says-so.md).
- **What the ninth report found: the other half of the composer.** The user
  typed and the characters never appeared, so no button was ever pressed. This
  probe was silent and correct, and the textarea had nothing watching it. The
  dead-keystroke probe below covers that half now.
- **What the tenth report found: the probe waits to be touched.** The Send face
  was visible and enabled, and the ledger holds no line for the episode. That
  combination is a proof rather than another silence.

  A visible, enabled face is watched, and a `touchstart` on it records
  unconditionally: through the grace timer, the lift deadline, or
  `touchcancel`. There is no fourth path. So no touch arrived, and the absent
  `click-no-touch` says no click did either.

  Every reading in the module was event-driven, which makes all of them blind
  to that state by construction. The reachability check is the one question
  answerable with no user input, and it only ever ran from inside the
  `touchstart` handler. It had never fired once in 101 lines.

  It now runs on an interval as well, gated on a laid-out row and a visible
  document. Three smaller silences went with it. A faceless row no longer
  returns without a line. A `missed` line says why no face took the press. And
  every line carries the quiet window before it. The plan is
  [`docs/plans/2026-09-05-the-probe-speaks-when-no-face-can-take-the-press.md`](plans/2026-09-05-the-probe-speaks-when-no-face-can-take-the-press.md).
- **What the eleventh report found: a false alarm through the app's own cover.**
  A client refresh raises `UiBlockingOverlay` over the whole page and holds it
  until the reload lands. The probe read that blocker at Cancel's own centre,
  called the face unreachable, and toasted the wedge report over the app's own
  "Refreshing" status. It then spent the episode's one repair nudging a layout
  about to be torn down.

  The stand-down knew only `data-overlay-open`. `coveredOnPurpose` now names
  both covers, and gates the landing report as well as the reachability check.
  A tap that lands on either cover writes no line, because a cover the app
  raised itself is not the fault being chased.
- **What the twelfth report found: the press never reached the button.** The
  line is `missed`, `under nothing`, `at div.prompt-actions-row`, with
  `morph=send` and the keyboard up. So the face was live, and the three
  scheduled checks in the previous ten seconds found it reachable at its own
  centre. The next tap, one second later, sent the message.

  **It is not where the finger lands. Read that again before proposing
  anything.** This round read the line as a near miss on a small target, shipped
  a wider touch box, and was corrected inside the hour: the composer is dead
  ANYWHERE while the keyboard is up, and it has always been. The touch-box
  change and its ADR were reverted. Every round that has treated this as aim has
  been wrong.

  Three things shipped instead. A row-missed press is ruled at its LIFT, with
  the travel it measured rather than an asserted zero. A stationary one that
  reached nothing RUNS SEND itself, then relayouts the shell a keyboard's span
  away and straight back
  ([ADR 0183](adr/0183-a-dead-composer-tap-runs-the-commit-face.md)). And every line
  carries `screenOff`, the touch's screen-to-client offset.

  The Send half is the one that needs no theory. The app knows a touch reached
  the document inside the composer row, that no button claimed it, and that the
  morph is live. That is enough to run the button rather than relayout and hope.

  That last one is the reading twelve episodes have lacked. Every other reading
  here comes from the layout side, so they agree with each other. The user is
  describing a page hit-testing away from the glass.

  A touch that reaches the page while the keyboard is up and misses the composer
  now writes a `keyboard-touch` line, throttled. That closes the blind spot the
  whole investigation has died in: a silent ledger has meant both "iOS delivered
  no touch" and "iOS delivered it somewhere else". The platform research behind
  that split, and the two candidates it retires, are in
  [ADR 0183](adr/0183-a-dead-composer-tap-runs-the-commit-face.md).
- **What the thirteenth report found: the recovery had no face to run.** The
  dead button was the ANSWER Submit, and the line written during the episode
  carries `morph=absent`. `computeMorphMode` answers `hidden` while a question
  is pending, so the morph node is not in the document at all. The previous
  round's rescue opens with `readMorphState() !== 'send'`, so it could never
  fire in the mode this episode was in. It now resolves the row's one live
  COMMIT face, the Send morph or the answer Submit, and never a destructive one
  or an Apply.

  The ledger's own answer to the episode was one line in two and three quarter
  minutes, plus one input that wrote nothing at all. Three paths write nothing,
  and two of them were ours. A press declined under the app's own cover was
  made silent by the round above. A touchless click that reached no composer
  face returned without a word.

  Both speak now, as `covered` and `stray-click`, and every line counts the
  checks a cover stood down. So the next silent stretch says which of three
  states it was: our own cover stuck up, a page taking clicks with no touch
  behind them, or WebKit delivering nothing. Only the third is the platform.
  The plan is
  [`docs/plans/2026-09-16-the-probe-says-which-silence-it-is.md`](plans/2026-09-16-the-probe-says-which-silence-it-is.md).
- **What the fourteenth report found: the recovery had never run.** The probe
  caught the press this time, in answer mode with a live Submit. It was
  stationary, inside the row, reached nothing, and sat 9 px above the face. No
  cover, and the 15 scheduled checks in the preceding 45 seconds all found that
  face reachable at its own centre.

  Those checks rule out an inert face and a cover. They cannot rule out the
  mechanism this whole investigation chases, because they read the same layout
  the rects read. A page hit-testing away from the glass passes all 15.

  The packaged app's ledger holds 245 press lines and **zero** `activated`,
  `repaired`, `repair-failed` and `unreachable` verdicts. So the round-12
  recovery has never executed once. Three bounds can each stop it, and two of
  them refused without writing a word. Only the first below is established for
  the caught press; the other two are defects read out of the code.

  `rescueCommit` wanted `data-keyboard-active`, which means a prompt textarea is
  focused; 150 of the 158 missed presses had no focus. The click handler stood
  the rescue down on ANY click. A tap the row drops dispatches a click on the
  row, so the dead press killed its own recovery inside the grace window. And a
  press whose finger travelled was dropped in silence, while its line asserted
  `movedPx: 0` at touchdown.

  The keyboard bound is gone and the click test now asks whether anything could
  have taken the click. Every bound is judged in one place, and a refusal writes
  a `rescue-stood-down` line where there was a face to run. **No bound on where
  the press landed was added**: the reporter refused one.

  Two readings were also lying by construction. A served line stored its rects
  at touchdown and read the viewport and the morph 600ms later, so it described
  two layouts at once. Those belong to the press now. `screenOff` reads `{0,0}`
  on every line carrying it, healthy and dead alike. So the one reading meant to
  come from outside layout decides nothing here.

  One reading was added in its place: the SIGNED vector from the finger to the
  nearest face. A displacement tends to repeat one vector across an episode,
  where aim scatters. It narrows the two readings this episode leaves open and
  does not settle them, because every coordinate the page can read comes from
  one layout. Settling it needs a screen recording lined up against the logged
  point. The plan is
  [`docs/plans/2026-09-17-the-rescue-answers-the-press-it-was-built-for.md`](plans/2026-09-17-the-rescue-answers-the-press-it-was-built-for.md).
- **What the fourteenth PWA report found: the page took nothing at all.** A
  second round-14 episode, on the standalone PWA rather than the packaged app.
  The user answered a question, typed a follow-up, and the draft sat unsent
  until they dismissed the keyboard through the iOS Done bar.

  Between those two presses the ledger is **empty**. No `missed`, no `dead`, no
  `keyboard-touch`, no `stray-click`. The press that ended it reads
  `quiet {ms 18489, checks 6, unreachable 0, covered 0}`. The page took no touch
  and no click for 18.5 seconds. Six checks found the row live and reachable,
  and none found a cover.

  That settles the partition. A touch landing away from the composer writes
  `keyboard-touch`, throttled only at 250ms, so taps seconds apart each write a
  line. iOS delivered nothing. Meanwhile the compose PUTs ran the whole time, so
  every keystroke reached the box.

  Both of the round-12 answers wait to be touched, so neither could fire here.
  The relayout therefore runs from the scheduled tick as well. The gate is the
  pre-send moment: a live commit face, the user typed it, and no touch since. It
  never commits, and `quiet.nudges` on every later line is what scores it. The
  plan is
  [`docs/plans/2026-09-17-the-composer-recovers-without-being-touched.md`](plans/2026-09-17-the-composer-recovers-without-being-touched.md).
- **What the fifteenth report found: the rescue met its press and refused it.**
  A stationary tap reached the row and no face, with a live Send morph 101 px to
  its right. Every bound says run it, and the line reads `standDown: claimed`.
  The morning holds 72 press lines, 16 `missed` and zero `activated`.

  Its own twin click refused it, which the ledger proves rather than suggests.
  The next line's `quiet.ms` puts the last input at the missed touch, and a
  click with a touch behind it does not reopen that window.

  Three defects sat behind that one word. The claim was a boolean set by ANY
  click in the grace window. The press path scopes its own to the gesture that
  earned it. "Outside `.prompt-actions-row`" counted as an answer, though the
  composer's own textarea is two pixels above that row and commits nothing. And
  the line named the bound without naming the target, so which arm fired had to
  be reconstructed by arithmetic.

  All three are closed. A click claims only where it landed on an activatable
  control with the miss's own touch behind it, and the line carries what it hit.

  **The untouched trigger disarmed on the wrong thing, the same way.** It asked
  whether a touch had reached the PAGE, and this ledger holds two that did while
  the composer stayed unsendable. It reads a touch or click on the composer now.
  Beside it, `nudgesSinceKeystroke` scores the relayout across a touch, which
  `quiet.nudges` cannot: the send that finally worked carried zero while two had
  run. The plan is
  [`docs/plans/2026-09-19-the-rescue-names-what-refused-it.md`](plans/2026-09-19-the-rescue-names-what-refused-it.md).
- **What the sixteenth report found: the rescue ran, and the message went.** A
  stationary tap died on the composer, the Send morph fired on its own, and the
  toast said so. The first `activated` verdict this investigation has seen in
  the field.

  The cost the reporter felt is the 600ms click grace window. The reporter
  weighed both halves and kept them. The toast is the only on-screen sign that
  the wedge is happening. The window is what tells a dead press apart from a
  slow one.
- **What the eighteenth report found: the keyboard close is the trigger.** The
  first episode where the ledger holds the wedge AND its recovery. The page took
  no touch for 36 seconds after the keys went. Thirteen checks found the row
  healthy throughout. The typing-driven relayout freed it at the last of them.

  Two things followed. The relayout now fires on the `visualViewport` resize
  that restores full height, which is the moment the wedge starts. It moved to
  `components/layout/keyboardCloseRelayout.ts` as a FIX, so deleting the probe
  cannot delete it. And a `silent-since-keyboard` line names the state the probe
  could never write.

  **The apparatus was cut in the same change.** The machinery that decided
  whether to press Send went with the commit ADR 0225 retired. The reachability
  repair went because it answered healthy through every episode it was built
  for. The probe lost 431 lines, and the whole complex fell from 5,113 to 4,257
  with the new module counted in. Both are named in
  [ADR 0228](adr/0228-composer-recovers-on-the-keyboard-close.md) and in
  [its plan](plans/2026-09-20-the-composer-recovers-when-the-keyboard-closes.md).
- **What the nineteenth report found: the close itself went unseen.** The user
  typed and tapped Submit, and nothing happened. The draft writes put the last
  keystroke four seconds before the press that finally served. That press reads
  `keyboardActive: false` at full height, so the keys went inside those four
  seconds, and it carries `quiet.closes: 0`.

  The round-18 relayout therefore never ran for the episode it was built for.
  `noteViewportResize` had ONE caller, the app's `visualViewport` resize
  handler. `onWake` and `onOrientationChange` both restore `--app-height`
  without folding a reading. `onWake`'s own comment already said iOS dismisses
  the keyboard on resume with no resize at all.

  **The ledger also proved a timer outlives the wedge.** A second episode that
  hour took nothing for 36.4 seconds while twelve scheduled checks ran through
  it. So a polled reading can see a transition no event delivers, which is the
  one channel this investigation has never used.

  Three things shipped. The wake path stamps a close on its own word, ungated. A
  poll reads the viewport beside the resize handler, behind the **Perf
  instrumentation** toggle, since a recovery must not cost every phone an
  interval. And every close records its *close path*, `resize`, `wake` or
  `poll`, which rides on the `silent-since-keyboard` line as `closePath`.

  All three observers sit with the height owner. A poll-seen close is one no
  resize settled the height for. A poll anywhere else would bounce off the
  keyboard-shrunk `--app-height` and put it straight back.

  **`closePath: poll` is the line to look for.** It says the page was never told
  the keys went, and no other reading in the app can establish that. The plan is
  [`docs/plans/2026-09-22-the-keyboard-close-is-seen-without-an-event.md`](plans/2026-09-22-the-keyboard-close-is-seen-without-an-event.md),
  and the decision is
  [ADR 0245](adr/0245-a-keyboard-close-is-seen-without-an-event.md).

  **One reporting defect went with it.** A `silent-since-keyboard` line carried
  `sinceKeyboardMs: 62915` with the keyboard UP, because nothing retired a
  close when the keys came back. A cover reading retires it now.
- **What the twentieth report found: the TOUCH pipeline is what dies.** The
  first episode read with round 19 running, hours after it shipped. The whole
  wedge is in the ledger, and the poll answered the question it was built for.

  Typing ran to 20:03:59. The composer then took nothing for 16.5 seconds,
  through five scheduled checks that all found the row healthy. The keyboard
  close WAS seen: the served line carries `closes: 1`, and the silence line
  names `closePath: resize`.

  **Perf instrumentation was on, so the poll was running, and it found no close
  the resize missed.** Viewport events were being delivered the whole time
  touches were not. That is far narrower than "WKWebView stops delivering to
  the page", which is the theory the poll was built to test. A negative answer
  is the finding here: the fault is in the touch pipeline, not in event
  delivery at large. Twenty rounds in, it is the first real narrowing.

  **The recovery cannot be credited with this one.** The single touch the page
  took landed on the transcript at 20:04:03, which is how this reporter
  dismisses the keyboard. The relayout came at 20:04:04, a second behind the
  manual fix, and the next press served at 20:04:06.

  Two things shipped. The recovery is armed from the keystroke rather than the
  scheduled phase, so it lands at its three-second bound. It had been arriving
  three to six seconds in. And a `keyboard-touch` line carries `missedBy`, the
  signed vector round 14 gave a `missed` line.

  **The bound itself was cut to a second and reverted.** ADR 0228 records
  loosening `shouldNudgeUntouched` as rejected outright by the user, and the
  round-20 diff cut it while citing that same ADR as its authority. The phase
  was the whole lateness: the keystroke timer removes it without touching the
  gate. Every `untouched` line now names its trigger, `tick` or `keystroke`.

  That verdict is the ONLY line this wedge can produce. So it is the one place
  a displacement can show, and it carried the point without the distance. The
  plan is
  [`docs/plans/2026-09-22-the-touch-pipeline-is-the-one-that-dies.md`](plans/2026-09-22-the-touch-pipeline-is-the-one-that-dies.md).
- **What the twenty-first report found: the cause is iOS autocorrect.** No
  touch reached the page while Send was dead, yet a tap near the top of the
  screen did. Four relayouts changed nothing. Three of four report screenshots
  show the autocorrect underline on the last word, right above the dead button.
  Apple tracks the bug as FB13418977. The fix and the full reading are in
  [ADR 0262](adr/0262-ios-autocorrect-eats-the-send-tap.md).

  **Three earlier readings were wrong, and every round above inherits them.**
  The long silences were mostly typing time. The keyboard close was the
  reporter's recovery, not the trigger. The one relayout "success" landed in the
  same second as a keyboard close.
- **What the twenty-second report found: iOS cancelled a near-still tap.** The
  first `canceled` line in the ledger: Send, keyboard down, 6px in 77ms. The
  button sat in the bottom 34pt home-indicator strip, since the phone composer
  carries no bottom safe-area padding. No click follows a `touchcancel`.

  A composer face now serves such a tap (`cancelledPressWasATap` in
  `utils/tapGesture.ts`). Cancel joined Send once the ledger showed two Cancel
  taps lost this way. That is a fix, not part of this probe, so the removal
  keeps it. The probe's cancel arm now rules a task later, so a served cancel
  logs `served` and raises no toast.
- **Status:** `active`; the recorded audit required above is not yet present.
- **Neither relayout survives the removal.** They answered a stale-layout theory
  ADR 0262 retires, so the typing-driven relayout is deleted rather than moved.
  That is `liveCommitFace`, `commitFace`, `shouldNudgeUntouched`,
  `runUntouchedNudge`, `armKeystrokeNudge`, `nudgeIsTooSoon`, `lastNudgeAt`, the
  keystroke stamp and the `input` listener that arms the timer. The transition
  relayout in `components/layout/keyboardCloseRelayout.ts` goes too, with its
  call sites and the gated viewport poll.
- **Still consumes no gesture, and presses nothing.** Every listener stays
  passive, and none calls `preventDefault` or `stopPropagation`. No path
  dispatches a click, a tap, a pointer event or a submit.

### Dead-keystroke probe on the composer's textarea

- **Added:** 2026-08-29
- **Lives in:** `crates/lucidos-app/src/components/chat/deadKeystrokeProbe.ts`,
  its install call in `src/shellStartup.ts`, and
  `src/components/chat/__tests__/dead-keystroke-probe.test.ts`.
  `src/components/chat/probeViewport.ts` is shared with the press probe above,
  so it goes with whichever of the two is removed last.
- **Impermanent because:** It is the sibling of the press probe and chases the
  same bug from the other side. Nine reports of a dead composer, and the ninth
  is the first to say the TEXTAREA died rather than the buttons: the box took
  focus, the keyboard came up, the user typed, and nothing appeared. No emulator
  reproduces it and the user cannot reproduce it on demand, so the app has to
  report the next episode itself.
- **The two verdicts, and what each settles.** `input-never-arrived` is a
  `beforeinput` with no `input` behind it, which puts the fault in WebKit rather
  than in our code. That is the question nine reports have not been able to
  answer. `keystroke-lost` is the edit reaching the box and not the store.
  A third, `draft-clobbered`, was removed with the second copy of the message
  it reported on: the textarea now shows the draft, and no report replaces a
  draft with an edit pending
  ([`docs/plans/2026-10-12-compose-draft-follows-a-server-revision.md`](plans/2026-10-12-compose-draft-follows-a-server-revision.md)).
- **Reading an episode.** Grep for `composer-typing` in whichever log the
  engine's stdout goes to, the same two candidates the press row names. Each
  line carries the verdict, the lengths involved, and the same viewport block a
  press line does, so the two read side by side.
- **Removal / resolution condition:** An episode arrives carrying a verdict, and
  the fix that verdict points at ships and passes a recorded on-device typing audit. Then
  delete the module, its install call, and the test. Verify with a tree-wide
  search for `deadKeystrokeProbe`, which must return nothing.
- **Investigation:** none, same as the press probe. The plan behind it is
  [`docs/plans/2026-08-29-the-composer-never-erases-what-you-typed.md`](plans/2026-08-29-the-composer-never-erases-what-you-typed.md).
- **Status:** `active`. The press probe's cause, iOS autocorrect
  ([ADR 0262](adr/0262-ios-autocorrect-eats-the-send-tap.md)), does not explain
  this half. Characters that never appeared are a different symptom, so its own
  removal condition stands.
- **Not a workaround.** Every listener is passive and consumes nothing.

### Composer relayout nudge, when the row stops being reachable

- **Added:** 2026-09-05
- **Lives in:** `nudgeLayout` and `attemptRepair` in
  `crates/lucidos-app/src/components/chat/deadPressProbe.ts`, with their cases
  in `src/components/chat/__tests__/dead-press-probe-ledger.test.ts`.
- **Impermanent because:** It works around a WebKit fault we cannot name yet.
  On an iOS PWA the composer stops taking taps, and the user recovers by
  closing and reopening the keyboard. That rewrites the visual viewport, so the
  app rewrites `--app-height` and the shell relayouts. The nudge reproduces
  that effect, and nothing about it is a design we would choose.
- **What it does, and what it refuses to do.** It runs only after the scheduled
  reachability check finds a face the page will not answer with at its own
  painted centre. It writes `--app-height` one pixel down and straight back in
  one task, so nothing is painted in between. It changes no focus, no caret and
  no draft. Blurring the textarea would dismiss the keyboard, and iOS refuses
  to reopen it outside a user gesture. One attempt per episode.
- **It is a diagnostic too, which is why it ships this early.** The re-check
  after the nudge records `repaired` or `repair-failed`. Those two split the
  last candidates apart: a stale layout, or a page simply not being delivered
  events. Ten reports have produced neither reading.
- **Removal / resolution condition:** A run of `repair-failed` with no
  `repaired`, which rules the relayout out and points elsewhere. Or a run of
  `repaired` long enough to justify a real fix at the layer that wedges, which
  then replaces this. Or WebKit fixes the delivery. Then delete both functions
  and their cases, and flip this row to `removed`.
- **Investigation:** none, same as the two probes above. It goes with the
  press probe if that is removed first, since it depends on that module's
  scheduled check.
- **Status:** `removed` 2026-09-20, in commit f84e592ba, because it answered
  healthy through every episode it was built for. This row stayed `active` by
  mistake until 2026-09-23. [ADR 0262](adr/0262-ios-autocorrect-eats-the-send-tap.md)
  names the cause, which no relayout could reach.

### Autocorrect starts off on iPhone and iPad

- **Added:** 2026-09-23
- **Lives in:** `defaultAutocorrect` in
  `packages/lucidos-sdk/src/textEntry.ts` and its cases in
  `textEntry.test.ts`. The host store and the SDK's app-frame stamp both read
  it. Also the `default` of the
  `autocorrect` entry in `crates/lucidos-core/src/core/preference_catalog.rs`,
  with its row in `system-knowhow/preferences.md`.
- **Scope note:** the switch itself is **permanent** and is NOT part of this
  measure: the `autocorrect` preference, its Debugging row, and the stamp's
  handling of it. This row covers only the iOS default.
- **Impermanent because:** It works around a UIKit bug, FB13418977. While
  autocorrect holds a pending or fresh correction, iOS takes a tap near the
  text and never delivers it to the page. The composer's Send and Submit sit
  under the last typed word, so they went dead until the keyboard closed.
  Apple's developer support found no workaround. ADR 0262 has the evidence.
- **Removal / resolution condition:** An iOS release fixes FB13418977. Verify
  on an iPhone with Predictive Text off and autocorrect switched on: type a
  message whose last word autocorrect changes, then tap Send at once. Repeat
  ten times, and every tap must send. Then delete `defaultAutocorrect` so an
  unset switch means on everywhere, and set the catalog default to `true`.
  Update the Debugging explainer and ADR 0262 to match. Update the knowhow too:
  `system-knowhow/preferences.md`, and in `system-knowhow/js-sdk/remote-workspace-client-contract.md` § Text
  fields and autocorrect and the `autocorrect` key row.
- **Status:** `removed` 2026-09-23, the day it landed, by a product call rather
  than the upstream fix. A heavy iPhone user never hit the bug, and no other
  user reported it. Typing without autocorrect cost every iPhone user their
  corrections. `defaultAutocorrect` now returns `true` on every client, and the
  catalog default is `true`. The switch stays, for a device that hits the bug.
  The amendment to
  [ADR 0262](adr/0262-ios-autocorrect-eats-the-send-tap.md) records why.
- **Investigation:** n/a (the cause is upstream in UIKit's keyboard, and
  nothing is being chased here)

### Recorded mirror-history exceptions

- **Added:** 2026-08-11
- **Lives in:** `RELEASE_MIRROR_HISTORY_EXCEPTIONS` in `scripts/lib/release_tree.sh`
  (itself in `RELEASE_TREE_EXCLUDE_PATHS`, so the list never reaches the mirror).
- **Impermanent because:** It carries one commit,
  `df6ef7ca7d748ae5e340993230315ebb096d8095`, the abandoned v0.26.3 Phase A that
  pushed its stripped commit to the mirror's `main` and then died in notarize
  (notarytool `abortedUpload`), so it was never tagged and never published. It is
  the parent of `76345548`, which carries `v0.26.3`, so it cannot be rewritten
  away without changing a published release's SHA. The list exists to record that
  one anomaly rather than tolerate it silently, and it is meant to stay at one
  entry: a second entry means Phase A dropped another commit on `main`, which is
  a bug to fix at the source, not a row to add here.
- **Removal / resolution condition:** Drop the whole array (and the
  `<exceptions>` argument threaded through
  `release_mirror_history_is_complete`) if the mirror is ever rebuilt from the
  published trees for an unrelated reason, since a rebuild re-derives a chain
  with no untagged commits in it. Until then the entry stays, because the
  anomaly it describes is permanent in the published history. Verify by running
  `scripts/lib/release_tree_test.sh` with the array emptied: every assertion
  outside the two exception blocks must still pass, which is what pins that the
  list narrows the guard by exactly its entries and nothing more.
- **Status:** `active`
- **Not a softening of the guard.** Every entry is re-verified on every run
  against the live remote (still an ancestor of `main`, still untagged), and an
  entry that fails either test fails the release by name. Any untagged commit
  that is *not* recorded still refuses the release exactly as before. The stale
  arm is exercised on real data by the test suite, which points the shipped list
  at a stand-in mirror and asserts it is refused.

### Recorded release-tag bases for v0.39.2 and v0.39.3

- **Added:** 2026-09-23
- **Lives in:** `RELEASE_TAG_CUT_OVERRIDES` in `scripts/lib/release_main_sync.sh`
  (in `RELEASE_TREE_EXCLUDE_PATHS`, so it never reaches the mirror). Read by
  `release_prev_release_base`, which Phase A and `--prep-preflight` share.
- **Impermanent because:** Both tags predate ADR 0250. Main moved before
  Phase B, so the bump was cherry-picked onto the moved main and the tag landed
  on that cherry-pick. Each tag's commit therefore covers work its release never
  shipped. The list records the commit each release was cut from, so the next
  release counts from there. It repairs two existing tags. Since ADR 0250 a
  moved main is merged, so no new entry should ever be needed.
- **Removal / resolution condition:** Drop the array, and the lookup in
  `release_prev_release_base`, once the newest local `v*` tag is newer than
  v0.39.3. Base selection only ever reads the newest tag, so neither entry can
  be read again. Verify with
  `git tag --list 'v*' --sort=-v:refname | head -1`. Keep
  `release_commits_since_release` itself: it is where every consumer counts new
  work.
- **Status:** `removed` 2026-09-27. The newest local tag is v0.40.1, so
  neither entry could be read again. `release_prev_release_base` now returns
  the tag's own commit, and the `prev-tag-cut` base kind and the Mode 2 refusal
  went with the list.
- **Not a softening of any check.** Every run re-verifies each entry: a full
  sha, and a strict ancestor of its tag's commit. A stale entry fails the
  release or the preflight by name. `release_main_sync_test.sh` verifies the
  shipped entries against the real local tags.

### One-time mirror history rebuild script

- **Added:** 2026-08-03 (re-armed and wired to a gate 2026-08-04)
- **Lives in:** `scripts/rebuild-mirror-history.sh`, listed in the `paths:`
  frontmatter of `.claude/rules/build-release.md` and in
  `RELEASE_TREE_EXCLUDE_PATHS`.
- **Impermanent because:** It exists to run once. It rebuilds the public
  mirror's `main` as a linear chain of the 36 published releases, replacing the
  parentless commits `release-to-lucidos.sh` published from v0.7 through v0.20.1.
  Its preconditions are pinned to that exact state (`EXPECTED_TAGS=36`,
  `FIRST_TAG=v0.7`, `main` == the newest tag's commit), so it refuses to run the
  moment a 37th release lands, which forces a human re-review rather than a
  silently longer chain. It remains a repair, not a facility: chaining FUTURE
  releases is now done by the pipeline itself (ADR 0039), which is a change this
  script still does not make.
- **The ordering is enforced, not remembered.** Chaining onto a one-commit `main`
  would only ever produce a two-commit `main`, so this has to land before the
  next release. `release.sh`'s Phase A refuses to release while the mirror's
  `main` carries fewer commits than it has `v*` tags
  (`release_mirror_history_is_complete`), and that refusal names this script.
- **Removal / resolution condition:** The rebuilt history is pushed and confirmed
  on the mirror (`git log --oneline lucidos/main | wc -l` reports the release
  count rather than 1). Then delete the script, its `paths:` entry and its
  `RELEASE_TREE_EXCLUDE_PATHS` entry. The Phase A precondition **stays**: it is
  not part of this measure. It is a permanent invariant that self-maintains once
  true, since every release adds exactly one commit and one tag.
- **Note (2026-08-04):** v0.20.0 and v0.20.1 both cut before the rebuild landed,
  so the mirror published this script at both tags with `release_tree.sh`
  withheld, exactly the case the previous removal condition warned about. Adding
  it to `RELEASE_TREE_EXCLUDE_PATHS` is done; the two published copies can do
  nothing but print their own "runs from the internal checkout" refusal.
- **Status:** `removed` 2026-09-27. The mirror's `main` carries 81 linear
  release commits, so the script, its `paths:` entry and its exclusion entry
  are gone. The Phase A refusal now points at ADR 0039.

### Legacy credential-cookie fallback

- **Added:** 2026-08-25
- **Lives in:** `gateway/auth.rs::LEGACY_COOKIE_DEVICE_CREDENTIAL` and the
  fallback arm of `::presented_credential`, plus the `migrating` branch of
  `auth_api.rs::enforce` that re-issues on sight. Paired with the migration
  bullet in ADR 0132 § Consequences.
- **Impermanent because:** ADR 0132 gave each gateway its own cookie name,
  because a cookie is scoped to the host and ignores the port. Every browser
  paired before that holds its credential under the old shared name, and
  refusing it would meet those devices with the pairing screen. The fallback
  reads it once and hands back this gateway's own name on the same response.
  It serves only browsers that predate the split.
- **Removal / resolution condition:** Every device in every gateway's store has
  made one authorized request since the split, so each browser has adopted the
  per-gateway name. `last_seen_at` in the store is the read: a row stamped at
  or after the upgrade has been through the migration. Then:
  - Delete the const and the fallback arm, so `presented_credential` reads one
    name and can drop `PresentedCredential` for a plain `Option<&str>`.
  - Delete the `migrating` branch in `enforce`, leaving the daily beat.
  - Delete the legacy-cookie tests in `auth.rs` and `auth_api.rs`.
  - Drop the fallback sentence from ADR 0132 § Decision.

  A device that never comes back was never going to authorize again anyway.
- **Resolved (2026-08-29):** ADR 0162 removed the special case rather than
  waiting it out. Authorization reads every name in the `lucidos_device*`
  family and takes the first that MATCHES a stored device. Whichever name
  carried the match, the response re-issues under this gateway's own.

  So the pre-split name is still read, as one ordinary candidate. There is no
  fallback arm, no `migrating` branch and no const to delete, and a data-dir
  rename is covered by the same rule. `LEGACY_COOKIE_DEVICE_CREDENTIAL` became
  `DEVICE_COOKIE_STEM`, which every name derives from and which is permanent.
- **Status:** resolved

### Legacy paired-device store seed

- **Added:** 2026-08-25
- **Lives in:** `gateway/auth.rs::legacy_paired_devices_path` and the
  `legacy` parameter of `gateway_event_log::open`, called once from
  `server.rs::run` before the state is built. Paired with the "read-only seed"
  bullet in ADR 0132 § Consequences.
- **Impermanent because:** ADR 0132 moved the paired-device store from the
  machine-global `~/.lucidos/paired-devices.json` to each gateway's own data
  dir. Moving the path alone would refuse every device paired before the
  upgrade, on every gateway at once. The seed copies the old file the first
  time a gateway finds no store of its own, so nobody is locked out. It exists
  only for installs that predate that move.
- **Removal / resolution condition:** Every supported install has booted a
  gateway at or past the release carrying ADR 0132, so each has written its own
  store. Check the oldest version the front door still offers: an install older
  than the seed is the only one needing it. Then:
  - Delete `legacy_paired_devices_path` and the `legacy` parameter of
    `gateway_event_log::open`.
  - Delete `the_legacy_store_seeds_and_is_never_written` in
    `gateway_event_log_tests.rs`.
  - Drop the seed bullet from ADR 0132 § Consequences.
  - Drop the boot log line in `server.rs`.

  Lucidos never deletes the old file itself, which stays the user's to remove.
- **Status:** open

### Pre-lock engine pidfile fallback

- **Added:** 2026-10-12
- **Lives in:** `crates/lucidos-owner-lock/src/lib.rs` `engine::live_pid`, the
  arm taken when `.lucidos/engine.lock` does not exist, and its shell twins:
  `engine_live_pid` in `scripts/lib/flock.sh` and `_service_engine_live_pid` in
  `scripts/lib/service.sh`. Also `stop_pre_lock_build_watch` in
  `scripts/lib/workspace.sh`, which stops a build-watch started before the
  watch lock existed. Paired with the upgrade bullet in ADR 0438 §
  Consequences.
- **Impermanent because:** ADR 0438 made readers trust `engine.pid` only while
  the engine's owner lock is held. An engine from an earlier release takes no
  lock, so without this arm every reader would treat it as dead. The desktop
  app's update would then leave it running on the old version, and a gateway
  that re-exec'd would never reclaim it. The arm serves only workspaces where
  no lock-aware engine has run yet: the first one creates the lock file.
- **Removal / resolution condition:** The oldest release the updater and the
  front door still upgrade from carries ADR 0438. Then no supported install
  can run an engine that takes no lock. Check the release that first shipped
  `lucidos-owner-lock` against that oldest version. Then:
  - Delete the `lock.exists()` arm, so `engine::live_pid` is `live_pid` alone.
  - Delete `a_workspace_no_lock_aware_engine_ran_in_keeps_its_pidfile`.
  - Delete the no-lock-file arm of both shell twins, and its cases in
    `flock_test.sh` and `service_test.sh`.
  - Delete `stop_pre_lock_build_watch`, its call and its test in
    `workspace_test.sh`.
  - Drop the upgrade bullet from ADR 0438 § Consequences.
- **Status:** active

### Legacy build-watch without a start token

- **Added:** 2026-12-17
- **Lives in:** the `legacy` arm of `build_watch_leader_state` in
  `scripts/lib/build_watch_identity.sh`, the `legacy` target in
  `scripts/build-watch-stop.sh`, the `"legacy"` arm of `build_watch_state_of`
  in `crates/lucidos-engine-boot/src/engine/frontend_refresh.rs`, and
  `test_a_legacy_watcher_reads_legacy_and_stops_on_sigusr2` in
  `scripts/lib/build_watch_signal_test.sh`. Plan:
  `docs/plans/2026-12-17-stray-sigterm-attribution.md`.
- **Impermanent because:** the stop and the tracker trust only processes
  recorded with a start token (`.build-watch/pid.start`). A watcher launched
  before that change wrote no token and records no children. Without this arm
  the tracker would read it as stopped, and a launch could start a second
  watcher beside it. The arm counts it as running, and the stop ends it with
  SIGUSR2 to its pid alone. Every launch since the change writes `pid.start`.
- **Removal / resolution condition:** a release tag exists past the commit
  that added `scripts/build-watch-stop.sh`
  (`git tag --contains <that commit> 'v*'` prints one). Then:
  - Delete the `legacy` arm and `_bw_runs_watcher`, so a held lock with no
    token reads `held_outside`.
  - Delete the `legacy` target in the stop and the `"legacy"` mapping arm.
  - Delete the legacy test.
- **Status:** removed 2026-12-28. v0.70.0 carries `scripts/build-watch-stop.sh`.
  A held lock with no start token now reads `held_outside`.

### Retired command post-image sweep

- **Added:** 2026-12-27
- **Lives in:** `RETIRED_POST_IMAGE_REFS` in
  `crates/lucidos-core/src/engine/git_ops/checkpoint.rs`, read by
  `prune_expired_checkpoints`.
- **Impermanent because:** An older engine wrote a second snapshot per command,
  for the Undo card. Nothing writes or reads those refs now. Without the sweep
  they stay in each workspace repository and keep old file content alive.
- **Removal / resolution condition:** the same upgrade floor as the loopback
  entry above: the oldest release a user can upgrade from carries ADR 0948.
  Lucidos records no upgrade floor today. Then delete the constant and its
  `for-each-ref` argument, and the retention test's two post-image rows.
- **Status:** active.

### Legacy attached-event-wait boot sweep

- **Added:** 2026-08-06
- **Lives in:** `engine/event_wait/mod.rs::settle_legacy_attached_event_waits`
  (the query) and `engine/event_wait/dispatcher.rs` (the emit), called once from
  `main.rs` before `refire_unresolved_event_wakes` / `rebuild_event_waits`.
  Paired with `ThreadStatus::parse`'s unknown-value fallback to `Idle`, which
  is what reads a stored `waiting_for_event` as what it now means, and the
  migration `20260806090527_event_wait_status_retired.sql`. That was a named
  match arm until 2026-08-07, when `parse` was reduced to
  `try_parse(s).unwrap_or(Idle)` for the `status` filter; the behavior is
  unchanged and the doc comment on `parse` still explains the value.
- **Impermanent because:** It exists for threads caught mid-wait by ADR 0049,
  which removed the attached shape. Such a thread has an `await_event`
  `ToolCalled` with no `ToolResult`, which is a provider 400 on its very next
  turn, and no code left would close that pair for it. Every wait registered
  after the upgrade pairs its own call at registration, so the query can only
  ever match rows written by an older engine.
- **Removal / resolution condition:** No unpaired `await_event` call remains on
  any non-discarded thread. Verify with the sweep's own query returning zero on
  a real workspace (it logs `Closed N legacy unpaired await_event call(s)`, so a
  boot that logs nothing for a while is the signal). Then delete the sweep, its
  `main.rs` call, `legacy_attached_settle_tool_result`, the `waiting_for_event`
  paragraph in `ThreadStatus::parse`'s doc comment, and the note about it on
  `AWAIT_EVENT` in `llm/tool_names.rs`. Nothing is deleted from `parse` itself:
  the fallback that handles the value is load-bearing for any unknown column
  value, not just this one. The migration stays: it is applied history.
- **Status:** resolved 2026-09-28. The sweep's own query returned zero on every
  workspace database in the shared cluster and in the packaged app's Postgres.
  The sweep, its dispatcher wrapper, its `main.rs` call, the settle result and
  the named doc comments are gone.

### Per-workspace model-cache seed and reclaim

- **Added:** 2026-08-11
- **Lives in:** `crates/lucidos-engine/src/memory/legacy_cache.rs`
  (`seed_shared_cache_from_legacy`, `reclaim_legacy_cache`), called from the two
  ends of the background load in
  `engine/memory/embedder_retry.rs::spawn_embedder_load`.
- **Impermanent because:** They exist only to migrate installs off the
  per-workspace embedding-model cache the gateway used to pin
  (`<workspace>/.lucidos/fastembed`, retired by ADR 0061). The seed moves one
  such copy into the shared cache so the upgrade costs no download; the reclaim
  deletes a copy once the model has demonstrably loaded from elsewhere. On a
  fresh install both are no-ops on the first boot and every boot after it, and
  no code writes that path any more, so the only thing they can ever find is a
  directory an older engine left behind.
- **Removal / resolution condition:** No supported upgrade path can still be
  carrying a per-workspace copy, which in practice means every install has booted
  at least once on a version at or after ADR 0061. The signal is the reclaim's
  log line (`Reclaimed N bytes: removed this workspace's leftover model cache`)
  having stopped appearing in the field. Then delete the module, its two call
  sites, and its `pub mod` line. `dir_bytes` moves to wherever it is still
  needed: the gated `test_downloaded_model_loads_without_a_second_fetch` uses it
  to measure the cache tree, and that test is permanent.
- **Status:** open

### Batch `data/` writes announce once for the caller, not per file

- **Added:** 2026-08-01
- **Lives in:** `ArtifactManager::write_batch_and_commit`
  (`crates/lucidos-core/src/core/artifacts.rs`), registered as an
  `ExemptWriter` on the `core/artifacts.rs` entry in
  `crates/lucidos-core/src/core/announced_surfaces.rs`.
- **Impermanent because:** Every other `data/` write takes a
  `WriteAnnouncement` and cannot skip its entity event. The batch writer is the
  one hole: it writes N files and announces nothing, relying on its single
  caller (`git_clone`) to emit one `RepositoryImported` for the whole import.
  That is the right behaviour for a bulk import (an entity event per file would
  flood the timeline and index each file separately), but it is expressed as an
  exemption rather than as a choice the caller states, so a second caller of
  `write_batch_and_commit` would write files that announce nothing at all. That
  is exactly the failure mode the surrounding change exists to remove.
- **Removal / resolution condition:** Give `write_batch_and_commit` a
  `WriteAnnouncement` parameter like `write_and_commit` has, with a batch-shaped
  `Entity` arm (one summary event, or per-file when the batch is small) so the
  caller has to state the choice. Then drop the `ExemptWriter` and confirm
  `core::announced_surfaces::tests::every_reachable_data_writer_announces` still
  passes with it gone.
- **Status:** open

### `commit_data_path` announces at the call site, not in the write path

- **Added:** 2026-08-01
- **Lives in:** `ArtifactManager::commit_data_path(s)`
  (`crates/lucidos-core/src/core/artifacts.rs`) and its callers in
  `crates/lucidos-agents-api/src/engine/tools/files.rs`.
- **Impermanent because:** These are commit-only helpers: the caller does its
  own `fs::write` and then asks the manager to stage and commit. The manager
  therefore cannot know whether the file pre-existed, so it cannot decide
  Created-vs-Updated, and the entity emit stays with the caller. That leaves the
  file tools on the old shape (write here, announce there) that every other
  `data/` writer has now left behind.
- **Removal / resolution condition:** Route the file tools' writes through
  `ArtifactManager::write_and_commit` instead of writing themselves and
  committing separately, then make `commit_data_path(s)` private. Verify by
  checking that `engine/tools/files.rs` contains no `SystemEvent::artifact_change`
  or `Artifact*` construction, and that the tripwire still passes.
- **Status:** open

### The e2e fixture cleanup watches for a deleted path coming back

- **Added:** 2026-10-01
- **Lives in:** `remove_data_fixtures` in
  `crates/lucidos-e2e/tests/api_support/mod.rs`: the settle-window loop after
  the `DELETE /api/v1/data` calls, which commits any dirt under the fixture
  path with `git commit -- <pathspec>`.
- **Impermanent because:** `ArtifactManager::commit_all_dirty`
  (`crates/lucidos-core/src/core/artifacts.rs`) stages `data/` on the HEAD it
  read first, but `commit_index` takes the parent from HEAD at commit time. A
  single-path commit landing in between (a data-API delete, say) is silently
  reverted: the deleted file goes back into HEAD while it stays gone from disk,
  so the tree reads dirty and the next apply refuses it. The loop papers over
  that lost update for the e2e suite only. It reaches users the same way,
  whenever a script or coding-agent auto-commit races a data write.
- **Removal / resolution condition:** Make every `commit_*` helper commit onto
  the HEAD its index was reset to, so a moved HEAD fails the compare-and-swap
  and `retry_while_repo_contended` re-stages. Add an engine test where a delete
  lands between `commit_all_dirty`'s staging and its commit, and asserts HEAD
  keeps the deletion. Then drop the loop and keep only the deletes.
- **Status:** removed 2026-10-10. `reset_index_to_head` now returns an
  `IndexBase`, and every `commit_*` helper takes it as the only parent, so a
  moved HEAD is refused and retried. `a_deletion_landing_mid_full_tree_commit_stays_deleted`
  in `core/mod_tests.rs` is the named test. The settle loop is gone and
  `remove_data_fixtures` keeps only the deletes.

### iOS-PWA liveness diagnostic

- **Added:** 2026-05-18
- **Lives in:** `crates/lucidos-app/src/utils/liveness.ts` (heartbeat +
  startup-classification + uncaught-error breadcrumbs, posted to the engine's
  `/api/v1/internal/client-log` endpoint).
- **Impermanent because:** Pure telemetry to chase a bug — it detects iOS WKWebView
  content-process crashes that don't fire `pagehide`/`beforeunload`, classifies each
  startup (`likely_crash` / `bg_resume` / `reload_clean` / …), and captures
  window-level errors so the next blackout leaves evidence. It compensates for
  nothing in the design; once the cause is found and fixed, the whole module is dead
  weight.
- **Removal / resolution condition:** When the **iOS-PWA blackout investigation**
  (`ios-pwa-blackout`) is closed — i.e. the root cause of the iOS PWA black-screen /
  silent content-process kill is identified and fixed and the engine.log
  `[Client/lifecycle]` / `[Client/error]` breadcrumbs are no longer needed to
  reproduce or confirm it. Verify by confirming no open work relies on the
  `kind:"likely_crash"` log line, then delete the module and its call sites
  (`startLivenessTracking` / `reportStartupKind`).
- **Resolved:** 2026-06-30 — investigation `ios-pwa-blackout` closed (paint-loss
  root cause found + fixed; crash half quiet — 0 `kind:"likely_crash"` across the
  live workspaces over their multi-week log spans). **Code retained, NOT deleted**
  — a deliberate deviation from the "delete the module" step above: the
  `postClientLog` breadcrumb channel is shared infrastructure (6+ non-blackout
  call sites — deeplink dispatch, native-tap drain, hash router, ghost-focus
  clear) and the startup-classification / uncaught-error breadcrumbs are reusable
  client-stability telemetry, so `liveness.ts` is kept as permanent debug tooling.
  No longer a temporary measure (now in the spirit of § Explicitly OUT → permanent).
- **Status:** resolved (2026-06-30)
- **Investigation:** `ios-pwa-blackout`

### Thread-render blank-body probe

- **Added:** 2026-06-28
- **Lives in:** `crates/lucidos-app/src/utils/threadRenderProbe.ts`
  (`reportThreadRenderProbe` / `classifyThreadRender`) + its call sites in
  `crates/lucidos-app/src/components/chat/ThreadView.tsx` (the settle-probe effect
  and the `rebuild_corrupted_thread` breadcrumb in the corruption watchdog). Posts
  to the engine's `/api/v1/internal/client-log` endpoint → engine.log
  `[Client/render]` lines.
- **Impermanent because:** Pure telemetry to chase the "thread summary renders but
  the conversation body is blank, recovers on scroll" report on the iOS PWA. The
  data is confirmed present in the DB for every instance, so the fault is downstream
  of the store, but a compositor PAINT loss is invisible to JS — the probe captures
  the discriminating facts (last-rendered vs. fresh-recomputed exchange counts,
  content-DOM child count + height, `animating`, channel) a fixed delay after a
  thread settles and folds them into a class (`missed-rerender` / `empty-render` /
  `dom-missing` / `content-present`) so the next repro distinguishes a stale render
  from a render gap from paint loss. Compensates for nothing in the design.
  **2026-06-29 finding:** every probe in a full afternoon of iOS-PWA use
  (~24 samples) classified `content-present` — zero render-side classes — so the
  blank is confirmed to be compositor **paint loss**, not a store/render fault.
  That drove the scroll-nudge repaint escalation below; the probe stays until the
  fix is confirmed to keep the blank from surfacing over a usage window.
- **Removal / resolution condition:** When the **iOS-PWA blackout investigation**
  (`ios-pwa-blackout`) is closed — i.e. the blank-body root cause is identified and
  fixed and the `[Client/render] thread_render_probe` breadcrumb is no longer needed
  to confirm it. Verify no open work relies on the `class` field, then delete
  `threadRenderProbe.ts` + its test and remove the settle-probe effect and the
  `rebuild_corrupted_thread` breadcrumb call from `ThreadView.tsx`. (The
  paired repaint hardening — the extended `OPEN_REPAINT_BURST_DELAYS_MS` tail, the
  settle re-burst, and the `forceIOSRepaint` scroll-nudge + forced layout-read
  escalation [`docs/plans/2026-06-29-ios-pwa-blank-thread-scroll-nudge-repaint.md`]
  — is a real fix, NOT telemetry, and stays.)
- **Resolved:** 2026-06-30 — investigation `ios-pwa-blackout` closed: the
  blank-body is confirmed compositor **paint loss** (the 2026-06-29 finding +
  zero render-side problem-class breadcrumbs since), fixed by the repaint
  hardening. **Code retained, NOT deleted** — `threadRenderProbe.ts` is the most
  symptom-specific of the three probes, but it is tiny and silent when idle, so it
  is kept available to confirm a future blank-render regression rather than
  deleted. No longer a temporary measure.
- **Status:** resolved (2026-06-30)
- **Investigation:** `ios-pwa-blackout`

### The render probe's WebKit surface

- **Added:** 2026-08-26
- **Lives in:** `crates/lucidos-app/src/utils/threadRenderProbe.ts`, at
  `reportThreadRenderProbe`'s `isWebKit()` gate. The probe module itself is
  retained tooling (see the row above); this row covers only how WIDE its
  reporting surface is set.
- **Impermanent because:** the gate was `isIOSPwa()`, which held the breadcrumb
  to the one surface the blank was reported on. The blank came back on the
  packaged Mac app, whose Tauri window is a WKWebView. So the surface widened to
  every WebKit client, to catch it there too. The price is one engine.log line
  per thread open on such a client, which buys a diagnosis and nothing else.
- **Removal / resolution condition:** when `webkit-desktop-blank-thread` closes,
  narrow the gate back to `isIOSPwa()`. Record a packaged macOS audit of
  the fix and verify the narrowed gate still covers the iOS PWA.
- **Status:** open
- **Investigation:** `webkit-desktop-blank-thread`

### The render probe's absent-target report

- **Added:** 2026-11-15
- **Lives in:** `reportAbsentThreadRender` in
  `crates/lucidos-app/src/utils/threadRenderProbe.ts`, called by the settle
  probe in `ThreadView.tsx` when the focused thread is not in the store.
- **Impermanent because:** a cold notification open can sit on its skeleton
  before its thread reaches the store, and the settle probe returned silently
  then. One stuck open was attributed to restore admission's device storage
  step and fixed. Another left no trace. This line names the admission phase
  and the count and age of in-flight requests, so the next one says which owner
  held it. It costs one line per such open on a WebKit client.
- **Removal / resolution condition:** when `notification-cold-open-loading`
  closes, delete `reportAbsentThreadRender` and its tests, and restore the
  settle probe's silent return. Record the fix and a passing iOS PWA audit
  of cold notification opens that wait for restore admission.
- **Status:** open
- **Investigation:** `notification-cold-open-loading`

### Device storage release log

- **Added:** 2026-11-15
- **Lives in:** the `released_on_hide` log in `releaseDeviceDatabases`,
  `crates/lucidos-app/src/store/deviceDatabase.ts`. The release itself is
  permanent; only the log is temporary.
- **Impermanent because:** the stall cause is not proven. On the iPhone the old
  page often woke just before the notification's new page. A transaction it
  left open would block the new page's device storage. Healthy taps show the
  same wake, so it is a race. The line names what the hiding page still held,
  so the next incident shows whether the old page was the holder.
- **Removal / resolution condition:** the next iPhone stall incident has a
  `[Client/device-database] released_on_hide` line from the old page, or shows
  that none was written. Record the verdict under
  `notification-cold-open-loading`, including whether the old page reached
  the release hook and whether it held a transaction that blocked admission.
  Then delete the `postClientLog` call and its test.
- **Status:** active
- **Investigation:** `notification-cold-open-loading`

### Click-lag main-thread blocker probe

- **Added:** 2026-06-24 (registered 2026-06-29 by the nightly harden sweep — the
  probe predated this row)
- **Lives in:** `crates/lucidos-app/src/utils/perfProbe.ts` (`startPerfProbe`) +
  its call site in `crates/lucidos-app/src/main.tsx` (`startPerfProbe()`, guarded
  by `!IS_PICKER`, with the `TEMP:` comment). Logs `[perf-probe]` lines to the
  browser console only (no engine post).
- **Impermanent because:** Pure diagnostic chasing the "button/drawer clicks slow
  to register" lag in the dev workspace. It wires three `PerformanceObserver`s
  (Event Timing, Long Animation Frames, long tasks) that stay quiet below their
  thresholds and, on a slow interaction, split the cost into input-delay / handler
  / render and name the script behind a long frame — the discriminating "JS
  re-render vs DOM layout vs paint" signal. Compensates for nothing in the design;
  its own header says "REMOVE once the cause is found."
- **Removal / resolution condition:** When the **click-lag investigation**
  (`click-lag`) is closed — the main-thread blocker behind the laggy clicks is
  identified and fixed and the `[perf-probe]` console lines are no longer needed to
  reproduce or confirm it. Verify no open work relies on the `[perf-probe]` output,
  then delete `perfProbe.ts` and remove the `startPerfProbe()` call + import +
  `TEMP:` comment from `main.tsx`.
- **Resolved:** 2026-06-30 — investigation `click-lag` retired: the lag is no
  longer perceived (root cause never pinned, but not actively chased). **Code
  retained, NOT deleted** — `perfProbe.ts` is fully general (Event Timing / Long
  Animation Frames / long tasks name the script behind *any* slow interaction,
  nothing click-lag-specific), so it is kept as permanent perf instrumentation —
  registered always but silent below its thresholds, so it surfaces a future
  interaction-lag regression without reactivation. No longer a temporary measure.
- **Status:** resolved (2026-06-30)
- **Investigation:** `click-lag`

### CC "No conversation found" error-string match (stale-resume detection)

- **Added:** 2026-07-01
- **Lives in:** `crates/lucidos-agents-api/src/engine/agent_session/lifecycle.rs`
  (`is_definitive_session_not_found` — substring match on `"No conversation found
  with session ID"`). Two consumers in
  `crates/lucidos-agents-api/src/engine/agent_session/run_session/run.rs`: the run
  loop's stale-resume branch, and `classify_startup_failure` for a refusal before
  the first prompt.
- **Impermanent because:** matches Claude Code's **human-readable** error prose to
  detect a definitively-gone resume session, because the `result` event we parse
  (see `runtime/claude_code_parse.rs`) exposes no structured "session not found"
  code/subtype — only free-text `errors`. A prose match is fragile across CC
  versions; we'd prefer a structured signal. (Distinct from the empty-echo
  heuristic `is_stale_resume_signal`, which needs no upstream change.)
- **Removal / resolution condition:** when Claude Code's `result` event surfaces a
  structured session-not-found signal (a stable `subtype`/error code), switch
  `is_definitive_session_not_found` to match on that field instead of the prose,
  and drop the substring test. Verify by confirming the new field appears on a real
  `--resume <bogus-id>` result event, then update the predicate + its unit tests in
  `lifecycle_tests/classify.rs`.
- **Status:** active
- **Investigation:** n/a (root cause is a known engine gap, fixed in
  `docs/plans/2026-07-01-cc-resume-config-dir-pin-and-session-not-found.md`; this row
  tracks only the string-match fragility)

### "not published yet" hedge on the front-door uninstall one-liner

- **Added:** 2026-07-30
- **Lives in:** the usage comment at the top of `uninstall.sh` (the
  `curl -fsSL https://lucidos.dev/uninstall.sh | sh` line, now annotated
  `NOT PUBLISHED YET` with the explanation under it), and the paragraph in
  `README.md` § "Manage / uninstall" that routes a one-liner installer to the
  repository copy instead of to a front-door one-liner.
- **Impermanent because:** the site publisher uploads `install.sh` and
  `scripts/lib/*.sh` beside it, but **not** `uninstall.sh`, so
  `https://lucidos.dev/uninstall.sh` returns the Cloudflare Pages landing page at
  status **200**. The one-liner is the intended, correct front door; the docs
  advertising it are right about the destination and wrong only about *today*. So
  the hedge annotates the line rather than replacing the URL with a raw
  `githubusercontent` one, which would undo commit b0421c862 and have to be
  reverted the moment the publisher catches up.
- **Removal / resolution condition:** when
  `curl -fsSL https://lucidos.dev/uninstall.sh | head -c 2` prints `#!` rather than
  `<!`. Then drop the annotation from `uninstall.sh` and give the README paragraph
  the front-door one-liner instead of the repository link. The shebang sniffs added alongside it
  in `install.sh` (`dispatch_uninstall`, the re-exec guard) and `uninstall.sh` are
  **permanent** defence in depth, and do NOT come out
  with this row.
- **Status:** `removed` 2026-09-27. The front door serves `uninstall.sh`, byte
  for byte, so the annotation is gone and the README gives the one-liner.
- **Investigation:** n/a (publisher gap, recorded in
  `docs/plans/2026-07-30-user-facing-docs-audit.md` and previously deferred in
  `docs/plans/2026-07-29-front-door-origin-and-rc-gate.md`)

### Cross-document notification-tap reload on iOS

- **Added:** 2026-07-31 (the cross-document navigate URL itself landed 2026-05-31,
  §4.5 seventh iteration; this row registers it and its new page-side cover)
- **Lives in:** `crates/lucidos-engine/src/scheduler/push.rs` (`navigate_url_ios`,
  the query-string URL put on `notification.navigate`) and, page-side, the
  **deep-link branch** of the quiet script in the `<head>` of
  `crates/lucidos-app/index.html` (the `?notification=` detection, NOT the cover
  it turns on).
- **Scope note (2026-07-31, same day):** the *quiet boot cover* itself is
  **permanent** and is NOT part of this measure. It has a second trigger with no
  end date: a user-requested refresh (`refreshClient` stamps
  `lucidos-splash-quiet`), which is a continuation of the session for exactly the
  same reason a tap is. So this row tracks only the notification-tap TRIGGER and
  the engine-side URL that forces it. The cover, its stylesheet rules, and the
  `data-boot-splash-quiet` arm of `bootSplashPlaysNoReveal()` all outlive it.
- **Impermanent because:** A push tap should hand the deep link to the PWA window
  that is already open. Instead the engine deliberately emits a **cross-document**
  query URL, so every tap tears the running document down and boots a new one.
  That is not a design preference: it is the only channel WebKit applies. Safari
  implements neither `launchQueue` nor `launch_handler: focus-existing`, and it
  will not apply a same-document (hash) navigate to an open window (it just
  focuses it, and the deep link silently no-ops, which is the bug the seventh
  iteration fixed). So the reload is a workaround for an upstream gap, and the
  page-side detection that recognizes such a load exists only to serve it: once a
  tap no longer reloads, there is no notification-tap document left to recognize.
  Measured cost of the gap on the reporting iPhone: a full document boot, 335-1132
  ms of bundle load before any app code runs, on every single notification the
  user opens.
- **Removal / resolution condition:** When WebKit ships a reload-free channel for
  a push tap into an open window, i.e. **either** `launch_handler:
  focus-existing` + `window.launchQueue` (feature-detect `'launchQueue' in
  window` on a real installed PWA, not in a desktop simulator) **or** a declarative
  `notification.navigate` that Safari applies same-document to an already-open
  window. Verify on-device that a tap routes the deep link with no new document
  (`[Client/lifecycle] startup` emits nothing for the tap, and
  `[Client/deeplink] handle_hash_location` still reports `found:true`). Then
  switch `navigate_url_ios` to the reload-free form and delete **only the
  deep-link trigger**: the `if (!quiet) { … }` URL-detection block in the inline
  script (leaving the `lucidos-splash-quiet` flag read that precedes it), the
  deep-link cases in the `notification tap (boot-splash-quiet)` suite in
  `bootSplash.test.ts`, and the §4.5 wording that documents the reload as
  unavoidable. **Keep everything else**, per the scope note above: the cover, its
  stylesheet rules (including the light-theme foreground and reduced-motion
  restatements), the refresh trigger, and `bootSplashPlaysNoReveal()` in both its
  arms. Deleting the cover with the trigger would silently restore the cold-launch
  animation on every refresh, which no upstream fix has anything to do with.
- **Status:** active
- **Investigation:** n/a (the cause is known and upstream; nothing is being
  chased here, only waited on)

### `x-safari-` scheme prefix to escape an iOS standalone PWA

- **Added:** 2026-08-02
- **Lives in:** `packages/lucidos-sdk/src/externalLinks.ts`
  (`SAFARI_SCHEME_PREFIX`, the one definition) and
  `crates/lucidos-app/src/utils/openExternalUrl.ts` (`handOffToSafari`, reached
  by the `safari` mode and as the fallback from `ask`). Every external-link
  surface outside an app frame arrives through `openUrl`
  (`store/actions/artifacts.ts`). An app frame in an iOS PWA set to `safari`
  hands off itself, inside the tap, with `openSafariNow`
  (`lucidos.ui.openExternal`), when the host pushes `frameOpens: 'safari'`
  (`store/actions/app-external-links.ts`). In `ask` mode it takes the host route.
- **Scope note (2026-08-02):** the `external_link_target` preference added the
  same day is **permanent** and is NOT part of this measure. `ask` (the OS share
  sheet) and `in-app` are ordinary platform behaviours that need no undocumented
  scheme; only the `safari` mode's `x-safari-` prefix is the workaround. If the
  prefix goes, the preference keeps its three modes and `safari` simply becomes
  a plain `window.open`.
- **Impermanent because:** Inside an installed iOS PWA (`display-mode:
  standalone`) WebKit refuses to hand a URL to the Safari app: both
  `window.open(url, '_blank')` and `<a target="_blank">` render in the PWA's own
  in-app web view, which has no address bar, no tabs, no shared Safari session,
  and no way back to a real browser. `x-safari-https://…` is an **undocumented
  Apple URL scheme**, not a web standard, and it is the only channel that
  works. So this is a workaround for an upstream gap, on the same footing as the
  cross-document notification-tap reload above: the day WebKit honours the
  standard affordance, the prefix is pure liability, and being undocumented it
  can be withdrawn without a deprecation.
- **Removal / resolution condition:** When an installed iOS PWA opens
  `window.open(url, '_blank', 'noopener')` in the **Safari app** rather than the
  in-app web view. Verify on a real device (not the desktop responsive simulator
  or Playwright's `mobile-webkit` project, where `isIOSPwa()` is false and the
  branch never runs): install the PWA to the home screen, tap an external link in
  a chat response, and confirm the address bar and tab bar are present and the
  page shares the Safari session. Then delete `SAFARI_SCHEME_PREFIX`,
  `openSafariNow`, the `safari` frame mode and `handOffToSafari`. Point the
  `safari` mode and the `ask` fallback at `window.open`. Drop the `x-safari-`
  cases from `openExternalUrl.test.ts`, `artifacts-open-url.test.ts` and the
  SDK's `openExternal.test.ts`, and the `safari` mode cases from
  `externalLinks.test.ts`, `appLinks.test.ts` and `app-external-links.test.ts`. **Keep everything else**, per the scope note
  above: the `external_link_target` preference and all three of its modes, the
  Settings row, `lucidos.ui.openExternal` plus its cache, and `openExternalUrl`
  itself even once it collapses to a lone `window.open`. It is the single choke
  point every external-link surface routes through, and the delegation guard in
  `startup.test.ts` is pinned to that funnel for reasons that outlive this
  measure.
- **Status:** active
- **Investigation:** n/a (the cause is known and upstream; nothing is being
  chased here, only waited on)

### Composer frost off under the keyboard

- **Added:** 2026-10-03
- **Lives in:** the `[data-keyboard-active]` composer rule in
  `crates/lucidos-app/src/styles/mobile.css`, just after the frosted composer.
- **Scope note:** the frosted composer itself is **permanent**. Only the opaque
  fallback while the keyboard is up is the workaround.
- **Impermanent because:** with the keyboard up, iOS Safari paints the
  composer's `backdrop-filter` layer about 8px above the box, with the desktop
  corner radius. A faint second outline then shows behind the focus ring. The
  likely trigger is the prompt area, a `will-change: translate` layer that
  snaps its slide back to zero as the keyboard opens. Seen on a device only,
  never reproduced in Playwright's WebKit.
- **Removal / resolution condition:** an iOS release paints the backdrop in
  place. Verify on an iPhone in Safari with Dynamic bars on. Delete the rule,
  scroll the transcript so the composer slides partway, then tap the composer.
  The blurred fill must sit exactly inside the focus ring, with no outline
  above it. Repeat in the installed PWA.
- **Status:** active
- **Investigation:** n/a (the cause is upstream in WebKit's compositor)

### Safe-area floor

- **Added:** 2026-10-01
- **Lives in:** `crates/lucidos-app/src/utils/safeAreaFloor.ts`, installed from
  `main.tsx`, plus the `max(…, var(--safe-area-floor-*))` arm of the four
  `--safe-area-*` tokens in `styles/global/base.css`.
- **Scope note:** the `--safe-area-*` tokens themselves are **permanent**. Every
  stylesheet reads the insets through them, and
  `styles/__tests__/safe-area-token-guard.test.ts` keeps it that way. Only the
  floor that feeds them is the workaround.
- **Impermanent because:** an installed iOS PWA can lose its insets after a
  full-screen interruption such as a phone call, when WebKit resolves
  `env(safe-area-inset-*)` to 0. The header sits under the clock and the prompt
  under the home indicator (reported on an iPhone PWA). It was seen again with a
  Maps Live Activity in the Dynamic Island, and the loss may outlast a
  relaunch. CSS cannot override `env()`, so the floor re-publishes the last
  real reading. It keeps that reading per viewport shape in the workspace's
  `lucidos-safe-area-insets` storage key, and it also covers a loss of the top
  alone. This is an upstream bug, and the floor has no purpose once WebKit
  keeps the insets.
- **Removal / resolution condition:** when an installed iOS PWA keeps its
  insets across a phone call and across a Live Activity on the oldest iOS we
  support. Verify on a real device, since no emulator reproduces it. Install the
  PWA, take a call, return, start Maps navigation, then force-quit and relaunch
  the PWA. With the floor disabled, the header must clear the status bar. Then
  delete `safeAreaFloor.ts`, its test and its install call, and reduce each
  token to its bare `env()`. Keep the tokens and the guard test. The stored key
  can stay behind, since nothing else reads it.
- **Status:** active
- **Investigation:** n/a (the cause is upstream; nothing is being chased)

### Blind visual viewport

- **Added:** 2026-11-09
- **Lives in:** `trackAppHeight` and the stored `keyboardBandMemory` in
  `crates/lucidos-app/src/components/layout/MobileSwipeContainer.tsx`, tested by
  `components/layout/__tests__/keyboard-blind-viewport.test.ts` and
  `keyboard-after-rotation-wake.test.ts` beside it.
- **Impermanent because:** an installed iOS PWA can launch with a dead visual
  viewport. It reads height 0, then the full screen, and never shrinks for the
  keyboard until a relaunch. The shell keeps the full height and the composer
  sits under the keys. This is an upstream bug.

  The gateway log showed it once in 121 iPhone launches, after a notification
  tap. That launch was the only one whose keyboard readings never shrank. A
  later launch read 874, then 812, then 0, and stayed blind with readings of
  0, 874 and -33554432. Another notification-tap launch (2026-12-04, Safari
  27.2 / iOS 18.7) latched at `vvHeight: -33554432` (`LayoutUnit::min()`) even
  across `location.reload()`. In that state WebKit blanked the composer on
  every keystroke while Lucidos stayed quiet. Only closing and reopening the
  PWA spawned a healthy `WKWebView`.

  A page that had measured its keyboard can go blind later (2026-12-25). It
  woke with a 402 by 402 layout viewport on a 402 by 874 screen: one side
  turned, the other not. Every reading after that was the full 874, with the
  keys up, until a relaunch. The same wake a day earlier left the keyboard
  readings healthy, so it is a warning and not proof.

  So a zero or negative reading marks the viewport blind, until it next
  measures a keyboard. On iOS a half-turned reading does too
  (`isHalfTurnedViewport`). Once the page has measured a keyboard, a zero is a
  wake's transient one and is ignored. A shrink counts as a keyboard only while
  a keyboard field has focus. The blind state belongs to the page's
  `visualViewport` object (`viewportTrusts`), so a layout switch that remounts
  the shell keeps it. While blind, a focused keyboard field
  shrinks the shell by the last measured keyboard. That band is kept per
  orientation in the `lucidos-keyboard-band` storage key. Because a reload
  cannot fix a broken `WKWebView`, `trackAppHeight` shows a persistent
  `ios-blind-viewport` info toast once per session. It fires on a negative
  reading, or after `KEYBOARD_RISE_GRACE_MS` when a blind viewport stays
  unshrunk while focused, and clears on recovery or teardown.

  The zero state blinks while typing too, so its toast must stay (2026-12-28,
  Safari 27.3.1). Two pages with healthy keyboard readings turned to landscape
  and back through a square reading. Each then read 0 with the keys up. The
  toast therefore names turning the device as a possible cause.

  Who it misses: a hardware keyboard never shrinks the viewport. The latch is
  not gated on platform. So any mobile-layout client used with one gets a
  needless band on each focus after a zero or negative reading, until a
  reload. Only the installed iOS PWA has been seen to report such a reading.
  A blind state that starts with no zero, negative or half-turned reading is
  not detected.
- **Removal / resolution condition:** a month of use on the oldest iOS we support,
  with none of these readings in any iPhone's `[Client/safe-area]` lines: a
  zero or negative `visualViewport`, or a square `viewport`. Then delete
  `viewportTrusts`, `isHalfTurnedViewport`, the
  `ios-blind-viewport` notice and timer, the `blindBandPx` field and their
  tests, and drop the storage argument from `keyboardBandMemory`.
  The stored key can stay behind, since nothing else reads it.
- **Status:** active
- **Investigation:** n/a (the cause is upstream; nothing is being chased)

### CC byte-idle deadline raised past the engine watchdog

- **Added:** 2026-08-02
- **Lives in:** `CC_BYTE_STREAM_IDLE_TIMEOUT_MS` and the
  `CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS` env write in `build_command`
  (`crates/lucidos-agent-claude-code/src/claude_code.rs`); the ordering invariant is
  asserted against `agent_session::lifecycle::WATCHDOG_INACTIVITY_LIMIT_MS` in
  `crates/lucidos-engine-bin/tests/runtime_integration_tests.rs`.
- **Impermanent because:** it works around an upstream client default. Claude Code
  aborts a turn after 300 000 ms of zero bytes on the SSE body and reports
  `API Error: Stream idle timeout - no chunks received`, terminally: no
  non-streaming fallback, and at most one retry that is unavailable once
  `message_start` has arrived. At the 200k+ token contexts a coding-agent session
  reaches, a cache-cold prompt is silent on the wire for longer than that
  (measured: two deaths at 303 s on one thread, 2026-08-02). We raise the deadline
  to CC's clamp maximum purely so the engine's own 10-minute inactivity watchdog,
  whose response is a non-destructive kill plus auto-resume, becomes the first
  responder. If CC either retried this error class itself or defaulted above our
  watchdog, we would set nothing.
- **Inert since at least `2.1.224` (found 2026-08-10):** CC has two idle tiers and
  the effective deadline is the lower of them. The env write moves the **byte**
  tier; the **event** tier is `max(CLAUDE_STREAM_IDLE_TIMEOUT_MS || 0, 300000)`,
  arms its own abort, and is the one that actually fires. So the real deadline is
  still 300 s and the intended ordering was never achieved (measured: a death at
  304.9 s with `CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS=1800000` confirmed on the live
  subprocess). The test in `build_command.rs` asserts the ordering against the
  *constant*, so it passes while the invariant is false. Left as-is deliberately,
  because `auto_resume_after_api_error` (shipped 2026-08-05) now catches this
  error class three seconds later and makes the ordering close to moot. Fixing it
  means also writing `CLAUDE_STREAM_IDLE_TIMEOUT_MS` and widening that test to
  both tiers.
- **Removal / resolution condition:** drop the env write when EITHER (a) Claude
  Code auto-resumes a stream-idle failure rather than ending the turn, verified by
  seeing a session recover from the error with no `ResponseFailed`, or (b) its
  default byte-idle deadline exceeds `WATCHDOG_INACTIVITY_LIMIT_MS`, verified by
  re-reading the resolver in the installed bundle. Note that neither is satisfied
  by the engine's own `auto_resume_after_api_error`: that recovers the thread but
  says nothing about CC's deadline, and it is a Lucidos behaviour rather than the
  upstream change both arms are waiting on. On removal, delete
  `CC_BYTE_STREAM_IDLE_TIMEOUT_MS`, both tests in
  `runtime/claude_code_tests/build_command.rs`, and the `pub(crate)` justification
  paragraph added to `WATCHDOG_INACTIVITY_LIMIT_MS`.
- **Status:** active
- **Investigation:** n/a (cause fully characterized in
  `docs/investigations/2026-08-02-cc-stream-idle-timeout.md`; the upstream reports
  are closed as duplicate / not planned, so there is nothing open to chase)

### "list_files returns the whole tree unfiltered" line in `[CURRENT FILES]`

- **Added:** 2026-08-07
- **Lives in:** `build_file_list_section`
  (`crates/lucidos-agents-api/src/engine/chat/process/workspace_prompt_footprint.rs`), the
  trailing advisory emitted whenever the workspace holds a vendored file. The
  block itself is never partial: it is an inventory or nothing (ADR 0086 as
  amended), and vendored paths are the one thing it names by count instead.
- **Impermanent because:** it warns the chat agent about a defect in a
  neighbouring surface rather than describing its own. The `list_files` tool
  (`engine/tools/files.rs`) returns `all_files.join("\n")` with no ignore filter
  and no cap, so on a workspace with a vendored tree one call returns every
  path, which is exactly what the prompt block was reshaped to stop paying for.
  Warning the model is a mitigation; filtering the tool is the fix.
- **Removal / resolution condition:** when `list_files` applies
  `core::artifacts::is_vendored_path` (or otherwise bounds its result), reword
  the line to drop the "returns the whole tree unfiltered" claim, which is
  otherwise a false statement the prompt makes on every turn. Keeping a shorter
  "use glob_files for a targeted lookup" pointer is fine. Verify by checking
  that the `list_files` arm in `engine/tools/files.rs` filters, and that
  `vendored_tree_is_excluded_and_real_files_survive` still asserts whatever the
  line becomes.
- **Status:** active

### macOS key codes inserted as text at a caret boundary

- **Added:** 2026-08-15
- **Widened:** 2026-09-24, after the square came back. The first guard refused
  only AppKit's function-key constants, and a harness showed the arrows
  actually insert C0 control codes.
- **Lives in:** `isKeyCodeTextInsertion` in
  `packages/lucidos-sdk/src/textEntry.ts` (the shared rule), and one listener
  per document: `crates/lucidos-app/src/utils/noKeyCodeText.ts` for the host,
  called from `crates/lucidos-app/src/main.tsx`, and
  `packages/lucidos-sdk/src/noKeyCodeText.ts` for app frames, called from
  `packages/lucidos-sdk/src/browser.ts`.
- **Scope note:** the native half, `install_app_menu`
  (`crates/lucidos-app/src/lib.rs`), is **permanent** and is NOT part of this
  measure. A complete app menu is what loads the standard text-editing key
  bindings. This row covers only the frontend guard.
- **Impermanent because:** an arrow key with nowhere to move the caret types a
  square in the desktop app. WebKit runs the key's editing command, which
  declines at the boundary, and WebKit then resends the unhandled key press.
  It climbs to tao's content view, whose `keyDown:` runs `interpretKeyEvents:`
  on it a second time. That path inserts the event's characters into the
  focused field. A macOS arrow key carries 0x1C to 0x1F (left, right, up,
  down), and the field draws the control code as a square. The guard cancels
  its `beforeinput`, which compensates for the embedded webview rather than
  our own design.
- **How it was proven:** a Swift harness with a plain `WKWebView` never
  inserts anything, with or without a menu. Parenting the web view in a view
  whose `keyDown:` calls `interpretKeyEvents:`, as tao's does, reproduces it
  with real system key events. The widened `beforeinput` guard then leaves the
  field untouched. The 0xF700 range stays in the rule, since a key that
  carries a function-key constant would take the same path.
- **What the rule refuses:** an insertion made entirely of key codes. Those
  are the C0 control codes except tab and the two line breaks, DEL, and
  AppKit function-key constants up to 0xF747. Apple reserves the block to 0xF8FF,
  but custom fonts put glyphs above 0xF747, so those stay typeable. A paste
  leaves `data` null and is never refused.
- **Removal / resolution condition:** when an arrow key at a text boundary
  inserts nothing in the packaged desktop app, with both listeners disabled.
  That needs tao to stop reinterpreting a key the web view handed back, or
  WebKit to stop resending it. Check all four arrows, in the prompt and in an
  app's text field. Then delete both `noKeyCodeText.ts` modules, their tests,
  their calls, and `isKeyCodeTextInsertion` with its tests. Drop the paragraph
  the guard added to `install_app_menu`'s docstring, and keep the menu itself.
- **Status:** active
- **Investigation:** n/a (the cause is upstream in tao and WebKit, and nothing
  is being chased here)

### Prompt-cache wire probe

- **Added:** 2026-08-17
- **Lives in:** `crates/lucidos-core/src/llm/cache_probe.rs` plus
  `cache_probe_tests.rs`, gated on `LUCIDOS_CACHE_PROBE`. Everything outside
  that module is thin, and all of it is in this list.
  - `pub(crate) mod cache_probe;` in `crates/lucidos-core/src/llm/mod.rs`.
  - `log_request` and `log_response` in
    `crates/lucidos-core/src/llm/anthropic_wire.rs`, at the end of
    `build_claude_request` and `parse_claude_stream`.
  - the `url` field on both `WireTarget` variants in the same file, plus the
    `'a` lifetime it forced onto the enum. With it go the `request_url`
    binding in `build_claude_request`'s target match and the two construction
    sites (`llm/vertex/claude.rs`, `llm/anthropic/chat.rs`). In
    `anthropic/chat.rs` the `messages_url` binding also moved above the
    builder call to feed it.
  - `VERTEX_TEST_URL` and `the_probe_url_argument_never_reaches_the_body` in
    `anthropic_wire.rs`'s test module. Three other tests there construct a
    `WireTarget` and need the field dropped, not deleting.
  - the `scope` wrapper around `provider.chat` in
    `crates/lucidos-agent-loop/src/engine/agentic_loop/run.rs`.

  Writes to engine.log only: no event, no DB row, no UI.
- **Impermanent because:** Pure telemetry for the **first-of-turn prompt-cache
  miss** investigation below. `ContextCaptured` records section composition, not
  the serialized bytes, which is why 578k rows could rule out every candidate
  and still not name the cause. The probe hashes each cache-prefix segment on the
  exact JSON that goes on the wire, so two consecutive calls diff mechanically.
  It compensates for nothing in the design and changes no behaviour.
- **Removal / resolution condition:** When the **first-of-turn prompt-cache
  miss** investigation (`prompt-cache-first-of-turn-miss`) is closed, that is,
  the cause is identified and either fixed or attributed upstream. Verify no open
  work still needs the `[CacheProbe]` lines. Then delete every site in the
  "Lives in" list above, which is written to be followed top to bottom. The env
  var then has no reader, so remove its bullet from the `lucidos-env-vars` skill
  in the same change. `grep -rE 'CacheProbe|LUCIDOS_CACHE_PROBE|cache_probe' .`
  must come back empty, and `make lint` must pass: the `WireTarget` lifetime is
  the one piece a partial removal leaves behind compiling.
- **Status:** active
- **Investigation:** `prompt-cache-first-of-turn-miss`

### Claude Code prompt-cache probe (retired Vertex relay)

- **Added:** 2026-10-18. Plan:
  `docs/plans/2026-10-18-claude-code-cache-probe.md`.
- **Lives in:** `crates/lucidos-engine/src/runtime/vertex_relay_probe.rs` plus
  `vertex_relay_probe_tests.rs`. Everything outside that module is thin, and
  all of it is in this list.
  - `mod vertex_relay_probe;` in `crates/lucidos-engine/src/runtime/mod.rs`.
  - In `vertex_relay.rs`: the `CallProbe::of` call after the body is
    rewritten, the `probe.watch` wrapper around `upstream.bytes_stream()`, the
    `StreamExt` and `vertex_relay_probe` imports, and one sentence in the
    module header.
  - The two tests at the end of `vertex_relay_tests.rs`, under the heading
    "The prompt-cache probe changes nothing the relay forwards". Their
    constants go too: `SSE_CHUNKS`, `ODD_BODY` and `UNREWRITTEN_PATH`.

  Always on while the relay runs, with no env gate. Writes one line per call to
  engine.log: no event, no DB row, no UI.
- **Impermanent because:** Pure telemetry for the **first-of-turn prompt-cache
  miss** investigation. About 45% of new Opus 5.5 Claude Code sessions read no
  cache on their first call, even with a neighbour session seconds earlier.
  `ContextCaptured` holds usage, not request bytes, so it cannot tell "we sent
  different bytes" from "Vertex served the call from a cache that lacked them".
  The probe hashes three things on their raw wire bytes: the `tools` array,
  each `system` block and the first message. It reads the usage and message id
  from `message_start`. It changes no byte the relay forwards.
- **Removal / resolution condition:** When the **first-of-turn prompt-cache
  miss** investigation (`prompt-cache-first-of-turn-miss`) is closed, that is,
  the cause is identified and either fixed or attributed upstream. Verify no
  open work still needs the `[VertexRelayProbe]` lines. Then delete every site
  in the "Lives in" list above. `grep -rE 'VertexRelayProbe|vertex_relay_probe|CallProbe'
  crates` must come back empty, and `make lint` must pass.
- **Status:** removed 2026-10-31. The retired Vertex relay it rode on is gone (ADR 0605).
  The probe logged no line on a `gateway` session, which bypassed the relay.
- **Investigation:** `prompt-cache-first-of-turn-miss`

### Movement distance in the discarded-tap toast

- **Added:** 2026-08-24
- **Lives in:** `crates/lucidos-app/src/components/chat/PromptInput.tsx`
  (`morphTapPassed`), which reads `tapRejection()` from
  `crates/lucidos-app/src/utils/tapGesture.ts` and puts the number in the
  toast. The toast is permanent; only the `moved Npx` half is not.
- **Impermanent because:** The scroll-vs-tap gate silently ate real taps on the
  composer's Submit with the iOS keyboard up. The cause was the gate measuring
  page-viewport coordinates instead of finger movement, so the fix switched it
  to screen coordinates. The bug is intermittent, so normal use is the only way
  to confirm the fix landed. A bare "Tap ignored" cannot tell a fixed gate from
  a still-broken one, and the number can. A rejection at 30px is a real swipe,
  where one at 9px is the gate still measuring something that is not the finger.
- **Removal / resolution condition:** When the user confirms the composer's
  Submit no longer misfires on an iOS PWA with the keyboard up. A reported
  rejection whose distance names a remaining cause closes it too. Then drop the
  distance from the message in `morphTapPassed`, keeping the plain sentence.
  Drop `tapRejection` from the gate and its tests in `tapGesture.test.ts` if
  nothing else reads it. The toast itself stays: a
  discarded press is user intent dropped, which the no-hidden-errors rule
  requires surfacing.
- **Status:** active

### Native cursor mirroring

- **Added:** 2026-08-25
- **Lives in:** nothing now. It occupied five sites, all under
  `crates/lucidos-app/`, and all five are deleted:
  - `src/cursor.rs`, the keyword table and the `set_window_cursor` command
  - that command's entries in `permissions/app-ipc.json` and `generate_handler!`
  - `src/utils/nativeCursor.ts`, the reconciler, and its two test files
  - the `installNativeCursor()` call in `src/main.tsx`
  - the `setWindowCursor` wrapper in `src/utils/tauri.ts`
- **Impermanent because (the claim at the time, since refuted):** ADR 0129 held
  that `tao` lays an arrow cursor rect over its whole content view. It held that
  AppKit re-asserts that rect as the mouse moves, against WebKit writing the
  cursor from CSS on the same moves. Two writers, one cursor. **None of that was
  true**, and ADR 0134 refutes each part.
- **Removal / resolution condition (as recorded, never reached):** when the
  `tao` we ship let WebKit own the cursor. It was moot from the start, because
  tao never took the cursor in the first place.
- **Removed:** 2026-08-25. The mechanism was inert, not merely unnecessary: wry
  evicts tao's content view, so the invalidate it triggers lands on a view
  AppKit holds no rects for. All five sites are deleted. ADR 0134 records the
  evidence, the real mechanism (WebKit declines under four native guards), and
  the open question.
- **Confirmed after removal:** a machine restart cleared the symptom in the
  v0.30.4 bundle, which still carried the mirroring. Docker Desktop showed the
  identical symptom over the same period. The cause is machine-wide, so do not
  restore this mechanism if the arrow returns. ADR 0134 lists the three checks
  to run instead.
- **Status:** removed (2026-08-25)

### The transcript rests on the live edge on desktop only

- **Added:** 2026-09-17
- **Lives in:** `crates/lucidos-app/src/styles/chat/input-messages.css`, the
  `@media (min-width: 769px)` wrapper around
  `.thread-content.visible.has-feed { align-content: safe end }`
- **Impermanent because:** the rule fixed a hole mobile had too. Mobile was
  excluded for a structural reason: its sticky `.mobile-thread-title-row` and
  its `::before` header spacer share the scroll container, and `align-content`
  carries every child of a box down together.
- **Removal condition:** give the spare space to the feed alone, or move the
  title row out of the scroller.
- **Removed:** 2026-09-17, the same day, on a second report from the phone. The
  first half of the condition was taken. The turns moved into a `.thread-feed`
  box, and the rest went onto that box. The chrome left the aligned box, so the
  media query is gone. `e2e/transcript-ends-where-its-content-ends-all.spec.ts`
  runs on every project now, pinning the title row's place beside the air.
  The rest itself was then reverted, hours later again, so no scope is left to
  widen. Below one page the turns flow from the top and hold still (ADR 0212).
- **Status:** removed (2026-09-17)

### The ride says when its own write landed short

- **Added:** 2026-09-19
- **Lives in:** `crates/lucidos-app/src/components/chat/scrollRide.ts`,
  `reportRideLandedShort` and the `_rideShortReported` flag beside it, plus the
  three assertions naming it in
  `components/chat/__tests__/scroll-follow-the-live-edge.test.ts`. It writes one
  `[Client/follow] short` line to engine.log per ride: no event, no DB row, no
  UI. The payload is three numbers (`short`, `edge`, `view`) and carries nothing
  of the reader's.
- **Impermanent because:** pure telemetry for the investigation below. The
  *standing follow* now corrects a write that came to rest short (ADR 0222), so
  the reader no longer sees the strand. That correction also hides the evidence.
  The line is what says the case is still happening, and by how much. It
  compensates for nothing in the design and changes no behaviour.
- **Removal / resolution condition:** when the **ride lands short**
  investigation (`follow-ride-lands-short`) is closed. That means the cause of
  the short landing is identified, and either fixed or attributed to WebKit.
  Record a device audit that exercises ride landings and verifies the fix,
  or a WebKit reproduction that establishes the attribution. Then delete
  `reportRideLandedShort`, its flag, its clear in `armFollowOn`, its call in
  `settleTheRide`, and the three tests. `grep -rn 'rideShortReported' crates/lucidos-app/src`
  must come back empty. The correction itself STAYS: it is the fix, not the
  diagnostic.
- **Status:** active
- **Investigation:** `follow-ride-lands-short`

### "Inline your own CSS and JS" advice to app authors

- **Added:** 2026-09-20
- **Lives in:** five doc passages.
  - `system-knowhow/js-sdk/remote-workspace-client-contract.md` § Setup, the "Inline your own CSS and JS"
    paragraph.
  - `system-knowhow/js-sdk/remote-workspace-client-contract.md` § Setup, the second paragraph under the
    `<a download>` note.
  - `system-knowhow/js-sdk/setup-2.md` § `url` and app-bundled assets, the note at the
    end.
  - `system-knowhow/building-an-app.md`, the "Inline `<script>` and `<style>`,
    at any size" bullet. It REPLACED two bullets of permanent advice, about
    splitting a script past 100 lines and about external CSS for shared design.
  - `system-knowhow/workspace-audit/apps.md`, the "The app's own files,
    loaded as a separate subresource" bullet, plus the exempt-asset sentence
    above it.
- **Impermanent because:** an app frame is opaque-origin (ADR 0227), so the
  browser sends no device credential with any subresource of the frame's
  document. Measured in Chromium: the frame's own document gets the cookie,
  every subresource of it does not. A gateway fronts every packaged install,
  and it answers a cookieless `/<slug>/app/<id>/style.css` or `/<slug>/data/…`
  with 401. The advice compensates for that, and nothing about inlining is
  better design. The `/api/v1` half of the same break is FIXED, in
  `auth_api::is_public_app_asset`. These paths carry workspace content, so
  exempting them is a security decision nobody has taken.
- **Removal / resolution condition:** when an app frame can load its own files
  behind a gateway again. Two routes were open, and each needed a decision
  rather than a patch:
  - Give the frame a real origin with its own credential, the port route ADR
    0227 priced and rejected.
  - Or carry a per-frame capability into the subresource URL.

  Verify with an app that ships a separate `style.css`, opened through a
  gateway URL, and confirm a 200. Then take out the five passages above and
  drop the audit check. Restore the two bullets `building-an-app.md` lost, and
  correct ADR 0227's § Consequences subresource bullets.
- **Resolved by:** the second route, in
  [ADR 0238](adr/0238-app-frame-carries-a-capability-to-its-own-files.md). The
  engine mints a *frame capability* when it serves a framed app document. It
  stamps the pass into the document's `<base href>`, so every relative ref the
  app writes resolves through it. The pass reaches `/<slug>/data/*` and
  `/<slug>/app/<id>/*` only, read-only, for an hour. The host re-mints at
  half-life.
- **Verification run:** `chain_tests::an_app_frames_own_files_load_through_a_gateway`
  (`crates/lucidos-gateway/src/chain_tests.rs`), which `./scripts/e2e-api.sh`
  runs. It puts the real gateway router in front of the live e2e engine. It
  writes an app shipping a separate `style.css`, then asks for that stylesheet
  with no cookie at all. It answers **200**. So does the artifact a preview
  iframe loads, and the relative link one hop down inside it. The same
  stylesheet with no capability still answers 401, and a capability aimed at
  `/api/v1` answers 401.
- **What stays refused, and is not part of this:**
  `lucidos.data.url('system-knowhow/…')` routes through `/api/v1/data/…`. A
  frame capability deliberately reaches no `/api/v1` route, so that one call
  still answers 401 behind a gateway. `system-knowhow/js-sdk/setup-2.md` § `lucidos.data`
  says so.
- **Status:** removed (2026-09-21)
- **Investigation:** n/a. The cause was understood and the fix needed a design
  decision, which
  `docs/plans/2026-09-20-the-gateway-half-of-the-app-asset-exemption.md` and
  `docs/plans/2026-09-21-an-app-frame-carries-a-capability-to-its-own-files.md`
  record. A sibling of `app-frame-escape-hatches` in § 4: the same opaque
  origin, a third capability it took away. Tracked apart because the answer was
  a routing decision rather than an SDK surface.

### `glib` held at 0.18 by the Tauri Linux stack

- **Added:** 2026-09-21
- **Lives in:** the `glib` `ignore` entry in
  [`.github/dependabot.yml`](../.github/dependabot.yml), plus the `not_used`
  dismissal on alert 12 of the public mirror
  (`repos/lucidos-dev/lucidos/dependabot/alerts/12`).
- **Impermanent because:** GHSA-wrw7-89jp-8q8g wants `glib >= 0.20`, and this
  tree cannot resolve it. Tauri reaches glib only on Linux, through tao, wry and
  webkit2gtk, and all three require the gtk-rs 0.18 generation, which pins glib
  to 0.18. gtk3-rs itself has moved on, and `gtk 0.19` takes `glib ^0.22`. But no
  wry or tao release accepts gtk 0.19, so that generation is out of range for us.
  Dependabot retried the impossible upgrade every other day and painted the run
  red, which is what the `ignore` entry stops.

  **Exact versions live in the config comment, on purpose.** They are third-party
  numbers that collide with our own release numbers, and
  `scripts/lib/version_sources_test.sh` excludes `.github/dependabot.yml` for
  exactly that reason. Restating them here would put a release-version literal in
  a scanned file, which blocks the release that happens to match it.

  The advisory is also unreachable in everything we publish, which is what makes
  the dismissal honest rather than convenient. `scripts/build-headless.sh` is
  Tauri-free and builds only `lucidos-engine`, `lucidos-gateway` and
  `lucidos-cli` for the four release triples. None of the three resolves `glib`
  on any target, Linux included. The only Tauri artifact is the macOS
  `.app`/`.dmg`, where Tauri uses WKWebView and `glib` is absent from the graph.
  There is no Linux desktop build. Nothing in the tree calls
  `glib::Variant::array_iter_str`, the one way to get a `VariantStrIter`.
- **Removal / resolution condition:** The Tauri Linux stack moves to the gtk-rs
  0.19+ generation, so `glib >= 0.20` becomes resolvable. Verify after a `tauri`
  bump with
  `cargo tree -i glib --target x86_64-unknown-linux-gnu -p lucidos-app`, which
  must report glib 0.20 or newer, or no glib at all. Do NOT check with
  `cargo update -p glib`. It reports 0 packages locked in both cases: when the
  bump is impossible, and when the `tauri` bump has already moved glib. Then
  delete the `ignore` entry and let the update run. Reopen mirror alert 12 rather
  than renewing the dismissal, because the fix is an ordinary bump by then.
- **Status:** active
- **Investigation:** n/a. An upstream version constraint, not an open question.

### Text before a tool call arrives as hidden reasoning

- **Added:** 2026-09-23. Plan for the real fix:
  `docs/plans/2026-09-23-coding-agent-notes-hidden-on-opus-5-5.md`.
- **Lives in:** three sites.
  - The closing sentence of `REASONING_NOT_VISIBLE_RULE` in
    `crates/lucidos-agents-api/src/engine/agent_session/prompts.rs`, pinned by
    `coding_agent_prompts_tell_agent_its_reasoning_is_not_visible`.
  - `CODING_AGENT_CARD_REFUSAL` in
    `crates/lucidos-agents-api/src/engine/question_card_gate.rs`, used by
    `api/internal.rs`. Pinned by
    `the_coding_agent_refusal_explains_hidden_text_and_names_the_card_question`.
  - The "hidden reasoning" clause of "When the user asks back" in
    `.claude/skills/grill/SKILL.md`.
- **Impermanent because (works around):** Opus 5.5 and Fable 5.x return their
  notes between tool calls as thinking blocks. The blocks are empty unless the
  request sets `thinking.display: "updates"`. Claude Code 2.1.280 sets it only
  on the first-party API, never on Vertex. So a coding agent's prose before a
  tool call reaches nobody, and most often right before a question card (34 of
  56 messages).

  The agent then believes it answered, the question card gate refuses, and the
  agent re-sends. The Lucidos Agent requests `updates` and is not affected.
- **Removal / resolution condition:** the repro in the plan prints a `text`
  block on the current Claude Code, with Opus 5.5 on Vertex. Or the engine relay
  the plan proposes ships. Then drop the prompt sentence and its test needles,
  point `api/internal.rs` back at `CARD_REFUSAL` and delete the coding-agent
  refusal, and drop the grill clause's reason.
- **Status:** removed 2026-09-23. The now retired Vertex relay below shipped, so the notes
  arrive as the agent's messages. All three sites were removed in that change.
- **Investigation:** `cc-reasoning-dormant`. Same upstream path: headless
  Claude Code returns thinking blocks empty.

### Claude Code's Vertex calls go through the Vertex relay (retired)

- **Added:** 2026-09-23. Plan:
  `docs/plans/2026-09-23-coding-agent-notes-hidden-on-opus-5-5.md`.
- **Lives in:** three sites.
  - `crates/lucidos-engine/src/runtime/vertex_relay.rs`, the relay itself,
    started in `main.rs`.
  - The `ANTHROPIC_VERTEX_BASE_URL` stamp in `build_command`,
    `runtime/claude_code.rs`.
  - The `notes_relayed` flag on `CcStreamState` in
    `runtime/claude_code_parse.rs`, which renders a note as a message. A spawn
    sets it from the provider verdict, not from the stamp (see the next entry).
- **Impermanent because (works around):** Claude Code 2.1.280 sets
  `thinking.display: "updates"` only when its provider is `firstParty`. On
  Vertex, Opus 5.5, Sonnet 5.5 and Fable 5.x then return every note before a
  tool call as an empty `thinking` block. The relay sets the display and the beta, so the
  notes come back as text.

  A note is short, whatever the agent drafted: 178 to 441 characters in one
  measured session, and 336 for the repro's 150-word ask. A draft the user
  must read never fits in one. See § "A question card with no answer before
  it" for the gate that catches a card pointing at one.

  The relay reaches Vertex only. Claude Code's `gateway`, Bedrock and Foundry
  routes ignore `ANTHROPIC_VERTEX_BASE_URL`, and the `gateway` route ignores
  `ANTHROPIC_BASE_URL` too, so no relay can reach them. § "Claude Code's
  progress notes start hidden" covers those sessions.
- **Removal / resolution condition:** run the repro in the plan WITHOUT the
  relay, on the current Claude Code with Opus 5.5 on Vertex. When the note
  block before the `Bash` call carries text, delete the relay, its spawn stamp,
  its start in `main.rs` and the parser flag.
- **Status:** removed 2026-10-31. Claude Code 2.1.311 asks for the notes on every
  provider. The relay, its spawn stamp, its start in `main.rs` and the cache
  probe were deleted (ADR 0605). The parser flag stays, now `notes_proven`.
- **Investigation:** n/a. An upstream gap with a checkable repro.

### Claude Code's progress notes start hidden

- **Added:** 2026-10-16, reworked 2026-10-31. Plans:
  `docs/plans/2026-10-16-tell-the-agent-when-its-notes-are-hidden.md` and
  `docs/plans/2026-10-31-claude-code-notes-hidden-until-one-arrives.md`.
- **Lives in:** four sites.
  - `crates/lucidos-agent-claude-code/src/notes.rs`: the spawn verdict
    from the spawn model.
  - `with_notes_visibility`, `NOTES_HIDDEN_SENTENCE` and the two reminders in
    `engine/agent_session/prompts.rs`, applied in
    `engine/agent_session/run_session/run.rs`.
  - `CcStreamState::notes_proven` in `crates/lucidos-agent-claude-code/src/parse.rs`.
  - `NotesReminderDue` in `crates/lucidos-agent-claude-code/src/notes.rs`, led by `lead_input` in
    `crates/lucidos-agent-claude-code/src/claude_code.rs`.
- **Impermanent because (works around):** an always-thinking model returns its
  notes before a tool call as an empty `thinking` block unless the request sets
  `thinking.display: "updates"`. Nothing at spawn says whether Claude Code did.
  An empty block is also the model's own reasoning, so the stream cannot prove
  the notes hidden (ADR 0608). The engine starts hidden and promotes on the
  first non-empty block. The agent's own context still holds the text. On a
  shown-wrongly session it once told the user a table was "in my message just
  before this card".

  Known gap: a typed `/model` slash command goes to Claude Code verbatim. If it
  switches a live process from a model that starts shown to an always-thinking
  one, the shown sentence stays. Lucidos itself never switches a live process:
  a picker change applies at the next spawn, and no `--fallback-model` is set.
- **Removal / resolution condition:** Claude Code exposes the display mode it
  sent, or always sends `updates` with no switch. Then read the mode, and delete
  the prompt swap, the reminders and the parser flag.
- **Status:** active
- **Investigation:** n/a. An upstream gap with a checkable repro.

### A progress note stands in for the text before a tool call

- **Added:** 2026-10-08. Plan:
  `docs/plans/2026-10-08-a-progress-note-never-stands-in-for-the-answer.md`.
- **Lives in:** four sites.
  - `LlmResponse::progress_notes`, filled by `parse_claude_stream` in
    `llm/anthropic_wire.rs`.
  - `instruction_after_round` in `engine/agentic_loop/helpers.rs`, called
    from `agentic_loop/run.rs`.
  - `Refusal::NoteShownAsSummary` in `engine/question_card_gate.rs`.
  - The `progress_note` flag on `CodingAgentTextStreamed`, written by
    `AgentEvent::ProgressNote` and `CodingAgentTextBuffer::flush_progress_note`.
- **Impermanent because (works around):** the always-thinking models are Opus
  5.5, Sonnet 5.5 and Fable 5.x. On them, longer text written before a tool
  call comes back only as a provider-written summary. The full text is billed
  but never returned. The agent reads its own text back in full, or reads the
  summary as its own words, and believes the user saw it.

  A chat agent on Opus 5.5 said
  "I've laid out the cancellation steps here" before a card. No steps ever
  reached the user. Public reports: claude-code issues #96288, #95764 and
  #74558.
- **Removal / resolution condition:** the provider returns text written before
  a tool call in full, as a `text` block or under some `display` value. That
  must hold for every model in the registry whose thinking mode is always-on. Verify with a
  stream on each: three paragraphs of prose, then a tool call. When the prose
  arrives whole, delete the four sites, their tests, the refusal text and this
  entry's glossary paragraph.
- **Status:** active
- **Investigation:** n/a. An upstream behaviour with a checkable repro.

### Lucidos-source skill skip-worktree repair

- **Added:** 2026-09-25. Plan:
  `docs/plans/2026-09-25-lucidos-cli-skill-never-blocks-merging-main.md`.
- **Lives in:** `unhide_tracked_skill` in `engine/git_ops/worktree.rs`, called
  from the `Lucidos` arm of `place_lucidos_cli_skill` in
  `runtime/lucidos_cli.rs`.
- **Impermanent because:** older engines wrote their embedded lucidos-cli skill
  over a Lucidos-source worktree's tracked copy and marked it skip-worktree.
  That hidden copy blocks every `git merge main` that changes the skill. The
  engine no longer does either, so only a worktree an older engine spawned can
  still carry the bit. The repair clears it at the next spawn.
- **Removal / resolution condition:** no Lucidos-source worktree carries the
  bit. Check per workspace: `git -C <worktree> ls-files -v --
  .claude/skills/lucidos-cli/SKILL.md` prints no `S` tag for any worktree under
  `<workspace>/.lucidos/worktrees/`. Then:
  - Make the `Lucidos` arm of `place_lucidos_cli_skill` a no-op.
  - Delete `unhide_tracked_skill`.
  - Delete the `lucidos_source_spawn_repair*` tests in
    `engine/git_ops_tests/recover_exclude.rs`.
- **Status:** removed 2026-09-29. The check ran over all 26 Lucidos-source
  worktrees under both gateways on the maintainer's machine, and none carried
  the bit. The `Lucidos` arm is a no-op, and the repair and its tests are gone.

### Drawn caret

- **Added:** 2026-09-28. Decision: [ADR 0317](adr/0317-drawn-caret.md).
- **Lives in:** `crates/lucidos-app/src/utils/drawnCaret.ts`, its effect in
  `components/chat/PromptInput.tsx`, and the `.drawn-caret` rules in
  `styles/global/host-components.css`. Tests: `utils/drawnCaret.test.ts` and
  `e2e/theme-caret-fallback-all.spec.ts`.
- **Impermanent because:** only Chromium draws `caret-shape`. WebKit and
  Firefox ignore it, so Lucidos draws the `composer-text` caret shape itself
  there. The native property is the right mechanism; the overlay stands in for
  it.
- **Removal / resolution condition:** every engine Lucidos ships on draws
  `caret-shape`: WebKit (the macOS app, Safari, iOS) and Firefox (the PWA).
  Verify in MDN browser-compat-data for `css.properties.caret-shape`, then
  check `CSS.supports('caret-shape', 'block')` is true in Safari and in the
  macOS app. Then delete the three sites and the two tests. The native-shape
  check in `e2e/theme-parts-retro-all.spec.ts` then holds on every engine.
- **Status:** active

### Gemini 3.8 Flash's introductory compactor price

- **Added:** 2026-10-06
- **Lives in:** `crates/lucidos-core/src/llm/model_prices.rs`, the
  `GEMINI_3_8_FLASH` row's `input` and `output`.
- **Impermanent because:** It records Google's introductory list price,
  $0.75 / $3.75 per million tokens. Google doubles it to $1.50 / $7.50 on
  1 January 2027. After that date the Tree backfill estimate prices this
  model at half its real cost.
- **Removal / resolution condition:** On or after 2027-01-01, set the row's
  `input` and `output` to `1.5` and `7.5` and drop the comment that points here. Confirm the
  new rate on Google's Vertex AI pricing page first. Then set this entry to
  `resolved`.
- **Status:** resolved 2026-10-19. The *price table* (`llm/model_prices.json`)
  carries the 2027 price as a card dated `2027-01-01`, which applies from that
  day by itself.

---

### Retired entry kind tags in verbatim nodes

- **Added:** 2026-10-08
- **Lives in:** `engine/summary_tree/compactor.rs`: `RETIRED_TAGS`,
  `carries_retired_tag`, `names_another_sender`, `with_ancestors`, and the
  leaf half of `rederive_verbatim`.
- **Impermanent because:** The entry kinds were renamed (ADR 0362, amendment
  "the compactor follows OptChat revision 3c190e06"). A node no model wrote
  holds its source verbatim. So a tree built before the rename stores `user:`,
  `talk:`, `tool:`, `echo:` and `work:` lines that a rebuild would not write. Each drain re-reads only those leaves, so the check stays
  cheap, and once they are rewritten nothing matches.
- **Removal / resolution condition:** On a workspace, no verbatim node carries
  a retired tag, except those too long to rewrite. The drain logs those as
  "no longer fit a node". Check with
  `SELECT count(*) FROM summary_tree_nodes WHERE model IS NULL AND text ~ '(^|\n)(user|talk|tool|echo|work): '`
  against the logged count. Then delete `RETIRED_TAGS`,
  `carries_retired_tag`, `names_another_sender` and `with_ancestors`. Keep the
  merge half of `rederive_verbatim`, which holds for any rename.
- **Status:** active.
- **Investigation:** none.

### Pane strip scroll reset

- **Added:** 2026-10-09
- **Lives in:** the `scroll` listener on the strip in
  `crates/lucidos-app/src/components/layout/MobileSwipeContainer.tsx`, and the
  `overflow: hidden` fallback before `overflow: clip` on
  `.mobile-swipe-container` in `crates/lucidos-app/src/styles/mobile.css`.
- **Impermanent because:** `overflow: clip` makes the strip no scroll
  container, so a focus() or a scroll into view cannot slide the panes off
  their transform. Two engines still treat it as one: WebKit before Safari 16
  drops `clip`, and the packaged macOS webview makes a `clip` box scrollable
  (see `.pane-header-brand` in `styles/panels/shell.css`). There the listener
  puts `scrollLeft` back, a frame late.
- **Removal / resolution condition:** Both halves hold:
  - The packaged macOS webview stops scrolling a `clip` box. Playwright cannot
    drive that webview (ADR 0016), so check by hand. Open the packaged app at
    a narrow window, open Settings → Appearance & Behavior, and run the spec's
    `scrollIntoView` snippet in Web Inspector. The strip's `scrollLeft` must
    read 0.
  - Every supported WebKit has `clip` (Safari 16). The tree declares a macOS
    floor only, `minimumSystemVersion` in `crates/lucidos-app/tauri.conf.json`,
    so record an iOS floor there or in `README.md` first.

  Then delete the listener and the `hidden` line. Drop the fallback clause
  from the clip guard in
  `components/layout/__tests__/mobile-swipe-container-clip.test.ts`.
- **Status:** removed 2026-10-10. Under `clip` iOS stopped opening the prompt
  box's edit menu, so the strip went back to `overflow: hidden` (ADR 0420).
  The listener stays as the permanent answer, and the e2e clip spec is gone.
- **Investigation:** none.

### Held-message delivery polls for the spawned session

- **Added:** 2026-10-12
- **Lives in:** `crates/lucidos-agents-api/src/engine/chat/held_messages.rs`
  (`AGENT_START_GRACE`, `AGENT_POLL`): the loop at the end of
  `deliver_held_message`, and `wait_until_agent_takes_messages`.
- **Impermanent because:** a session joins `agent_sessions` only once its
  subprocess registers, many seconds after the spawn starts. Nothing signals
  that moment, so a release sleeps in 500 ms steps until the session shows up,
  for at most 60 seconds. A race audit filed it as a sleep standing in for a
  readiness signal.
- **Removal / resolution condition:** the spawn inserts a "starting" placeholder
  into `agent_sessions` under the live-session check's lock, owning the message
  channel (the audit's "claim at entry" item). A released message can then go
  straight into that channel. Delete both constants and both loops, and check
  that `held_messages_tests.rs` still passes.
- **Status:** active
- **Investigation:** n/a (see ADR 0256, Consequences, and
  `docs/plans/2026-10-12-markers-commit-with-what-they-record.md`)

### Claude Code startup instructions ride the system prompt

- **Added:** 2026-10-17
- **Lives in:** `plan_startup` in `crates/lucidos-agent-claude-code/src/claude_code.rs`,
  and `crates/lucidos-agent-claude-code/src/startup_instructions/`.
- **Impermanent because:** Claude Code puts CLAUDE.md and the unscoped rules into
  its first user message, which names the worktree. Every fresh session rewrites
  about 26k tokens to the prompt cache. The mirror moves them into the shared
  system prompt until Claude Code stops doing that (anthropics/claude-code#93499).
- **Removal / resolution condition:** Claude Code serves CLAUDE.md from the cache
  across sessions itself. Check by rerunning the probe in
  `docs/plans/2026-10-17-claude-code-startup-instructions-ride-the-shared-prompt.md`
  without the move: a fresh session in a second worktree must write under 10k
  tokens. Then delete the module, the per-session settings file and the
  `plan_startup` branch, and revert the glossary and `agent-config.md` wording.
- **Status:** active
- **Investigation:** n/a (see ADR 0513)

### Static secret-key read rule in the command guard

- **Added:** 2026-10-18
- **Lives in:** `mentions_secret_path` and `SECRET_PATHS` in
  `crates/lucidos-engine/src/engine/command_guard.rs`, and the `SecretRead`
  category they feed.
- **Impermanent because:** a text rule cannot see a path built at run time,
  through `base64`, a `cd` then a relative path, or a glob. It stands in for the
  real boundary, an OS sandbox around subprocesses (ADR 0516).
- **Removal / resolution condition:** subprocesses run in a sandbox, or as a
  separate OS user, that cannot read `~/.lucidos/secret-keys` or the shared
  Postgres password file. Check by running `cat` on a key file from a chat
  `run_bash` with the rule disabled: the read must fail. Then decide whether the
  rule stays as an early, friendlier refusal, or goes along with its tests.
- **Status:** resolved 2026-11-11. Every agent-steered spawn runs in the OS
  sandbox, which hides the private subtree and each older private entry
  (ADR 0645). The rule stays, by decision 10: an early, clearer refusal, and
  the only line when the owner opts out. `SECRET_PATHS` now names the subtree
  plus the older names, from `lucidos_home::private`.
- **Investigation:** n/a (see ADR 0516)

### Voice reply diagnostics

- **Added:** 2026-12-12
- **Lives in:** `crates/lucidos-voice/src/voice/{call,provider,live,realtime}.rs` and `crates/lucidos-app/src/voice/ports.ts`.
- **Impermanent because:** we need to distinguish overlapping replies, deliberate cuts, transport loss and queued playback across both adapters and paired gateways.
- **Removal / resolution condition:** record matched direct and paired call timings for both transports in the voice plan.
  Reproduce each observed failure class in synthetic replay tests, then remove the trace calls and code formatter.
- **Status:** active
- **Investigation:** none.

### Live output timing log

- **Added:** 2026-11-11
- **Lives in:** `crates/lucidos-voice/src/voice/live_timing_log.rs`, and its
  `timing` field and two call sites in `voice/live.rs` (`TurnState`,
  `map_event`).
- **Impermanent because:** it answers one question for the live voice call
  review (`docs/plans/2026-11-11-live-voice-call-review.md`, F3). Do the
  `gpt-live-1` worded output deltas carry `end_ms`? Do their arrival holes sit
  over abutting timestamps? Does the talker's audio ever run dry?
- **Removal / resolution condition:** one Live call on a build with this log
  has its `[Voice] Timing:` lines read and recorded in the plan's F3 section.
  Then F3 is built or dropped on that evidence, and the module, field and call
  sites go.
- **Status:** removed 2026-12-12. W2-F3 in `docs/plans/2026-11-14-voice-conversation-regressions.md` records the clock fields. Live now uses them to group replies.
- **Investigation:** none.

### A sandboxed agent cannot list this machine's workspaces

- **Added:** 2026-11-10
- **Lives in:** the "Listing this machine's workspaces" section of
  `system-knowhow/best-practices.md`, and `system-knowhow/scripts/list-workspaces.sh`.
- **Impermanent because:** every listing route needs the machine-local token,
  which the agent sandbox hides (ADR 0645). The helper and
  `lucidos workspaces review` both fail there. The engine's
  `GET /api/v1/workspaces` runs `scripts/status.sh`, which only a source
  checkout has.
- **Removal / resolution condition:** an engine route projects the gateway's
  listing (names and health, nothing else) on every install shape, the way
  `GET /api/v1/workspace-label` already reads it. Check from a sandboxed chat
  `run_bash` on a packaged install: the documented call lists the workspaces.
  Then point the knowhow at it and drop its sandbox note.
- **Status:** resolved 2026-11-11. `GET /api/v1/workspaces` now projects the
  gateway's listing over loopback, and `lucidos workspaces list` prints it.
  The helper script is gone.
- **Investigation:** n/a (see ADR 0645)

### Local token proves nothing

- **Added:** 2026-11-10
- **Lives in:** `LOCAL_TOKEN_PROVES_OWNER` and `local_process_origin` in
  `crates/lucidos-agents-api/src/api/local_auth.rs`. `api::actor` reads the token's
  meaning only through `local_process_origin`.
- **Impermanent because:** every subprocess Lucidos starts runs as the owner
  with no OS sandbox, so any of them can read `~/.lucidos/local-token`. Until
  that changes, the token lets a process reach the engine but proves no owner.
  A caller holding only the token is an `UnattestedCaller`, and an owner-only
  act it attempts is refused. Use the Lucidos app, or use a trigger so the job
  runs as an agent.
- **Removal / resolution condition:** subprocesses run in a sandbox, or as a
  separate OS user, that cannot read `~/.lucidos/local-token`. The sandbox
  design lives in its own thread, "OS sandbox for agent subprocesses". Check by
  running `cat ~/.lucidos/local-token` from a chat `run_bash`: the read must
  fail. Then set the const to `true` and invert
  `the_local_token_does_not_prove_the_owner_today`. Drop the plain-terminal
  residual from the unattested-callers ADR.
- **Status:** active
- **Investigation:** n/a (see `docs/plans/2026-11-10-unattested-callers-and-gateway-stamps.md`)

### TODAY tests pin a late image pushing the line

- **Added:** 2026-11-21
- **Lives in:** the two tests titled `TODAY:` in
  `crates/lucidos-app/src/components/chat/__tests__/late-image-above-an-unarmed-reader.test.ts`.
- **Impermanent because:** they assert behaviour the product means to change.
  Content that grows above an unarmed reader pushes their line down today. The
  tests record that as a baseline, so the change shows up as a deliberate flip.
- **Removal / resolution condition:** phase 4 of
  `docs/plans/2026-11-21-transcript-position-one-owner.md` lands the standing
  content hold. Each test then asserts the line stays put, and its title drops
  `TODAY:`. Check with `grep -c "TODAY:"` on the file: it must print 0. If the
  owner drops phase 4, delete both tests and close this row.
- **Status:** `resolved` 2026-11-25. The tests now assert that late growth
  leaves the reader on the same line.
- **Investigation:** n/a (see the plan)

### Compactor seeds for gpt-6.2-sol carried over from gpt-6.1-sol

- **Added:** 2026-12-14
- **Lives in:** the `gpt-6.2-sol` entry of `COMPACTOR_MODELS` in
  `crates/lucidos-memory/src/engine/summary_tree/compactor_models.rs`.
- **Impermanent because:** the tree estimate needs a seed per priced model.
  Migration 20261212221050 retired `gpt-6.1-sol`, and nobody has measured
  token use and latency on its successor. The seed is the 6.1 measurement.
- **Removal / resolution condition:** a summary-tree backfill on `gpt-6.2-sol`
  records compaction captures. Replace the seed with their averages. Check with
  the `INVARIANT:` comment on the entry: it must be gone.
- **Status:** `active`
- **Investigation:** n/a

### Compactor seeds for gemini-4-hydrogen carried over from gemini-3.8-flash

- **Added:** 2026-12-17
- **Lives in:** the `gemini-4-hydrogen` entry of `COMPACTOR_MODELS` in
  `crates/lucidos-memory/src/engine/summary_tree/compactor_models.rs`.
- **Impermanent because:** a tree estimate needs seeds before the first
  Hydrogen backfill. Until then it uses Flash's token and timing measurements
  but applies Hydrogen's own prices.
- **Removal / resolution condition:** replace the low and medium seeds with
  averages from Hydrogen compaction captures at those efforts, and remove the
  `INVARIANT:` comment.
- **Status:** `active`
- **Investigation:** [ADR 0903](adr/0903-promote-gemini-4-hydrogen.md)

### Packaged journeys tolerate a refused read sighting

- **Added:** 2026-12-24
- **Lives in:** `tolerated` in `crates/lucidos-app/e2e/packaged/journeys.mjs`.
  The harness still records each case in `seenConflicts` in its report.
- **Impermanent because:** a read request can fail to clear by sighting.
  `ThreadReplySeen` needs the client's `seen_version` to equal the row's
  `summary_version` exactly. A trigger moves that version on any write to the
  row. A write the client never sees as an aggregate then refuses the
  sighting with 409. The journeys hit it once per run.
- **Removal / resolution condition:** a sighting of the current reply always
  clears its read request, with a test for a summary write between request and
  sighting. Then delete the tolerance line and check that a journeys run
  reports no `seenConflicts`.
- **Status:** `removed` 2026-12-24. ADR 0933 lets a sighting name its request
  through `read_request_generation`, so a summary write no longer refuses it.
  The harness now counts a 409 on a sighting as a refused response, and the
  client no longer holds back a refused sighting (`refusedSightings`). The
  `seenConflicts` diagnostic went with the tolerance.
- **Investigation:** [ADR 0933](adr/0933-read-sighting-names-its-request.md)

## 2. Model-tolerance measures

A **model-tolerance measure** is a crutch added *only* to compensate for current
LLMs making a predictable, recurring mistake — forgiving where we'd otherwise be
strict, so a weak model's wrong-but-intuitive guess still works. The honest reason
it exists is "the model keeps getting this wrong," not "the design needs it." As
models improve and stop making the mistake, each becomes dead weight to remove.
(This is *not* for genuine ergonomics, backward-compat, or external-robustness —
those stay. The test: *would we still want this if the model were perfect?* No →
it's a tolerance measure.) For these entries, **Impermanent because** names the
exact model mistake the measure tolerates.

### "The model" means every model in the registry, not the newest one

Every removal condition below is phrased as "when **the model** reliably stops
doing X." That singular was written when one Anthropic family served every
request. It no longer holds: the *model registry* routes chat across Anthropic
(Vertex + direct), OpenAI, OpenRouter (Kimi K3, GLM 5.2), and a configurable
local OpenAI-compatible endpoint, and any enabled model can be a user's
`chat_model`.

So read every "the model" below as **the weakest model the registry routes to**,
not the newest one. A crutch is dead weight only once every routed model has
stopped needing it. Two consequences:

- **A new flagship is not evidence of removability.** Adding a stronger default
  doesn't retire a crutch that a weaker routed model still trips over. Sample
  across the models actually in use, not just the current default.
- **Enabling a model can make a measure MORE load-bearing.** A tolerance keyed
  to one family's failure shape (e.g. the Anthropic `<invoke name=…>` tool-call
  serialization) doesn't cover the shapes other families leak, so adding a
  non-Anthropic model widens what the crutch has to survive rather than
  narrowing it.

**Sample honestly.** A grep that returns zero is only evidence if the sampled
population actually exercised the choice the measure tolerates. Count the
denominator — occurrences where the model *made* the decision — not the raw file
or turn count, and say what the denominator was. A removal condition that can be
satisfied by a population that never made the choice is a badly-written
condition; fix the condition rather than acting on it.

### One question-card nudge for a prose handoff

- **Added:** 2026-12-12
- **Lives in:** `question_reask_at_turn_end` in `crates/lucidos-agent-loop/src/engine/agentic_loop/helpers.rs` and `crates/lucidos-chat/src/engine/turn_end/prose_handoff.rs`.
- **Impermanent because (tolerates):** A chat model can ask for an answer or a step to report back without calling `ask_user_question`. Prompt guidance alone has not stopped this. The engine gives the model one more chance to raise a card.
- **Removal / resolution condition:** With the nudge off, replay synthetic choices, confirmations and staged-command walkthroughs ten times per scenario and routed chat model. Include turns that write a reply beside `request_read` and standalone answers that need no card. Remove the nudge and its judgment site only if every trial raises a card exactly when the scenario requires a reply.
- **Status:** active

### CC `is_error: true` + `subtype: "success"` contradiction (no fabricated failure)

- **Added:** 2026-07-02
- **Lives in:** `crates/lucidos-agent-claude-code/src/parse.rs` (the
  `"result"` arm's error derivation), covered by
  `parse_result_is_error_with_success_subtype_yields_no_error`,
  `parse_result_is_error_with_success_subtype_and_text_yields_no_error`,
  `parse_result_is_error_success_subtype_preserves_api_error_result_text`,
  `parse_result_is_error_success_subtype_ignores_incidental_api_error_mention`,
  and `parse_result_is_error_with_no_subtype_and_no_errors_yields_no_error` in
  `crates/lucidos-agent-claude-code/src/tests/parsing.rs`.
- **Impermanent because (tolerates):** Claude Code sometimes stamps its final
  `result` event with `is_error: true` while *also* labelling the turn
  structurally successful (`subtype: "success"`, or an absent subtype) and
  omitting `errors[]` — a self-contradictory terminal signal. Treating that as a
  failure fabricated a generic `"Unknown error"` `ResponseFailed` on turns that
  had streamed a full response and committed work (the red "Event stream error /
  Unknown error" on the OPUS Brand Title Badge Updates thread, and a second thread
  in the same log window; it also tripped `ResponseFailed`-subscribed triggers).
  The parser now returns `error: None` when `is_error: true` carries no actionable
  detail (no `errors[]` and a subtype that is empty or `"success"`), deferring the
  terminal decision to `classify_result` — EXCEPT when the result text is CC's own
  `API Error: …` message (a genuine upstream drop CC still labelled successful),
  which is preserved as the real failure reason (matched on a leading `API Error`
  prefix, never a loose substring, so an incidental mid-sentence mention isn't
  mis-flagged). We would not need this if CC never emitted `is_error: true` on a
  turn it declared successful.
  The prefix is not the only failure signal. A turn whose last top-level
  assistant message carries `is_api_error_message: true` fails with that
  banner's text, whatever the `result` says. A gateway's own body (a spend cap)
  has no prefix to match. That flag is structured, so it is not part of this
  measure (`turn_ending_on_api_error_banner_fails_with_its_text`).
- **Removal / resolution condition:** When Claude Code stops emitting
  `is_error: true` alongside `subtype: "success"`/absent with an empty `errors[]`
  (its terminal signal becomes self-consistent) — sample a batch of recent CC
  `result` events; if none pair `is_error: true` with the success/empty subtype
  and no `errors[]`, drop the `None` branch + the `API Error` prefix carve-out
  (restore the plain subtype fallback) and its tests. Informative subtypes
  (`error_max_turns`,
  `error_during_execution`, …) and `errors[]`-bearing results are unaffected by
  this measure and stay classified as `Failed`.
- **Status:** active

### CC `API Error` prefix as the transient-vs-permanent failure signal (auto-resume)

- **Added:** 2026-08-05
- **Lives in:** `crates/lucidos-agents-api/src/engine/agent_session/lifecycle.rs`
  (`is_transient_api_failure`, read by `auto_resume_after_api_error` and by
  `transient_api_failure_error`), covered by
  `transient_api_failures_are_recognized_by_the_api_error_prefix` and
  `deterministic_failures_are_not_transient` in
  `crates/lucidos-agents-api/src/engine/agent_session/lifecycle_tests/watchdog.rs`.
  The prefix now also gates the parent-notification path. It decides the
  *auto-resume hold* that withholds a child's completion card. The error it
  carries becomes that card's summary if the resume never happens (ADR 0199).
  Those readers go through the one predicate. The landing lane reads the same
  prefix through its own classifier, `model_is_unreachable` in
  `crates/lucidos-engine/src/engine/model_reachability.rs` (ADR 0953). It
  prefers a typed status or code, and falls back to the text. It stays separate
  because its retry has no limit, so it needs a narrower class.
- **Impermanent because (tolerates):** Claude Code's `result` event exposes no
  structured code for "the upstream connection died mid-response" as distinct
  from "this turn is over and would fail the same way again". The only signal is
  the human-readable text CC streams as the turn's final message, whose one
  stable feature is a leading `API Error` (`API Error: Connection closed
  mid-response.`, `API Error: Stream idle timeout - no chunks received`, `API
  Error: 529 overloaded`). The engine keys the bounded auto-resume on that
  prefix, so a wording change upstream would silently stop recovering the exact
  failure this exists for. Same string contract as the `is_error: true` +
  `subtype: "success"` row above, which is why both match the PREFIX rather than
  a loose substring: they must agree on what the string means.
- **Removal / resolution condition:** When Claude Code's `result` event carries a
  structured transient/retryable signal (an error code, a `retryable` flag, a
  stable `subtype` for a stream drop), switch `is_transient_api_failure` to read
  it and keep the prefix only as a fallback for old CC versions, then drop the
  fallback once the minimum supported CC version emits the structured field.
  Drop the Claude Code text fallback of `model_is_unreachable` with it.
  Verify by sampling recent CC `result` events with `is_error: true` and checking
  every one carries the structured signal.
- **Status:** active

### CSS font-variable aliases (`--font-family`, `--font` → `--font-ui`)

- **Added:** 2026-06-25
- **Lives in:** `crates/lucidos-agents-api/src/api/sdk_iframe.css` (`:root` token block,
  served to every app iframe at `/api/v1/sdk-iframe.css`).
- **Impermanent because (tolerates):** Coding agents building apps reach for
  `var(--font-family)` (it mirrors the CSS *property* name) or the `--font`
  shorthand instead of the canonical `--font-ui`. An undefined `var()` silently
  falls back to the app's hardcoded stack, so the app shipped the system font
  instead of the user's chosen font — with no error. `building-an-app.md` already
  named `--font-family` as a mistake to avoid and it kept recurring, so guidance
  alone was insufficient.
- **Removal / resolution condition:** When app coding-agent threads reliably emit
  `--font-ui`. Sample only apps **created after 2026-06-25** (this measure's Added
  date — an older app can't evidence a post-measure habit) and classify each as
  *token-choosing* if any of its `index.html` / `*.css` references `--font-ui`
  **or** an alias (`--font-family` / `--font`). **The denominator is the
  token-choosing apps only.** Apps that name no UI-font token are silent for a
  reason that says nothing about naming: `sdk-iframe.css` already sets
  `body { font-family: var(--font-ui) }`, so an app never has to name the token to
  get the user's font, and most don't. Counting those apps makes a clean grep look
  like a cured habit when it is really an empty sample. A `--font-mono`-only app is
  likewise not token-choosing — `--font-mono` is a separate token with no
  competing mis-guess. Drop the aliases when **at least 10 token-choosing apps**
  created after 2026-06-25 use `--font-ui` and **none** use an alias. Fewer than 10
  is an insufficient sample, **not** a pass — in particular a sweep that finds
  *zero* token-choosing apps is no evidence at all; leave the measure active and
  re-sweep later. On removal, also drop the "tolerated aliases" notes in
  `system-knowhow/js-sdk/setup.md` § Theme variables and
  `system-knowhow/building-an-app.md`, and restore the stricter "don't invent
  `--font-family`" wording.
- **Status:** active — last swept 2026-07-25 across two workspaces: of the apps
  created after 2026-06-25, only 3 were token-choosing (all `--font-ui`, no
  aliases). Below the 10-app threshold, so the measure stays. The one alias use in
  the sampled period predates the measure and is not a post-measure regression.

### Gemini's plan narration is kept off the screen

- **Added:** 2026-08-20
- **Lives in:** `crates/lucidos-core/src/llm/vertex/gemini.rs`
  (`build_gemini_llm_response`, the `narration` branch).
- **Impermanent because (tolerates):** Gemini writes its reasoning into
  ordinary, non-`thought` text parts beside a `functionCall`, even with
  `includeThoughts: true` asking for it in `thought` parts instead. Printing it
  would show the user a monologue rather than an answer. Measured on
  `gemini-3.5-flash`, 10 of 15 samples on one round emitted such a part;
  `gemini-3.1-pro-preview` emitted one in 16. So `content` is held at `None` for
  that turn, and the text rides back to the model as *model-only text*.
- **Removal / resolution condition:** When every Gemini model in the *model
  registry* confines its reasoning to `thought` parts. Verify by sampling a
  multi-round tool-using turn per enabled Gemini model. Count the responses
  whose parts include a non-`thought` `text` part alongside a `functionCall`.
  The bar is the weakest routed Gemini, not the newest, so a new flagship is not
  on its own evidence. At zero across at least 15 samples per model, drop the
  branch and let `content` carry the text like the other two providers. That
  also retires the `model_only_text` field, if no other provider has claimed it
  by then.
- **Status:** active. The suppression predates this entry. It is registered now
  because the fix that split its two halves made both of them explicit. The
  half that was never intended (erasing the text from the model's own history)
  is a defect and has been fixed, not tolerated.

### `generate_image` vision-misuse guard

- **Added:** 2026-06-30 (registered by the temporary-measures survey — the guard
  predated this row)
- **Lives in:** `crates/lucidos-agents-api/src/engine/tools/image.rs`
  (`looks_like_description_prompt` + the early-return block in
  `execute_generate_image`, plus the colocated tests
  `looks_like_description_prompt_blocks_describe_variants` and
  `generate_image_tool_description_warns_against_vision_misuse`), paired with the
  anti-misuse warning baked into the `generate_image` tool description
  (`crates/lucidos-core/src/llm/tools/images.rs`, `get_image_generation_tool`).
- **Impermanent because (tolerates):** The model sometimes calls `generate_image`
  with a description/analysis prompt ("describe this image in detail") expecting
  back text, mistaking the image-*synthesis* tool for a vision tool. The provider
  would then synthesise a useless derivative image of nothing. The guard detects
  description-shaped prompts and returns an error pointing the model at its native
  vision / `view_image` instead. The tool-description warning came first and the
  misuse kept recurring (real prompts "observed in the wild" — see
  `looks_like_description_prompt_blocks_describe_variants`), so guidance alone was
  insufficient. We would not want the guard if the model were perfect.
- **Removal / resolution condition:** When the model reliably stops calling
  `generate_image` with description/analysis prompts — sample a batch of recent
  `generate_image` calls; if none are description requests over a representative
  window, drop the `looks_like_description_prompt` guard + its tests and restore
  the plain "prompt is required" path, and relax the anti-vision-misuse note in the
  tool description.
- **Status:** active

### "Did it again" anti-hallucination rule (repeat action without a fresh tool call)

- **Added:** 2026-06-30
- **Lives in:** `crates/lucidos-agents-api/src/engine/chat/process/system_prompt.rs`
  (`REPEATED_ACTION_RULE` const + the generalized CRITICAL RULE #1 it sits
  beside, spliced via the `__REPEATED_ACTION_RULE__` placeholder; the separate
  VERIFICATION line folded into that rule on 2026-08-07),
  with the colocated test `chat_prompt_forbids_faking_repeated_actions` in
  `crates/lucidos-agents-api/src/engine/chat/process_tests.rs`.
- **Impermanent because (tolerates):** On a repeat request — the user says
  "again" / "once more" / "send another" — the chat model pattern-matches on an
  identical earlier `ToolUse` (e.g. `send_notification`, `send_email`, `events
  emit`) sitting in its context and writes the confirmation ("Sent another") for
  the new turn WITHOUT actually calling the tool, so the action never happens but
  the user is told it did. Observed in the testing-notifications thread
  (`a09253af`, 2026-06-30): four "again"s, but `send_notification` fired only on
  the first two — the 3rd and 4th turns streamed "Sent another …" with no
  `ToolCalled`. The CRITICAL RULES block already warned against claiming an
  un-done action, but only for `write_file`/`edit_file`, so the model didn't
  apply it to other action tools. Pure model-tolerance: a perfect model would
  re-invoke the tool whenever it claims a fresh action.
- **Removal / resolution condition:** When the model reliably re-invokes the
  action tool on repeat requests — sample a batch of threads where the user asked
  to repeat a `send_notification` / `send_email` / `events emit` action; if every
  confirmation is backed by a matching `ToolCalled` in the SAME turn over a
  representative window, drop `REPEATED_ACTION_RULE` + its placeholder + the test,
  and narrow CRITICAL RULE #1 back to file writes.
- **Status:** active

### "Narrating it does not do it" on an event-wait re-arm

- **Added:** 2026-08-06
- **Lives in:** `crates/lucidos-event-wait/src/engine/event_wait/mod.rs` (the final
  sentence of the `WAIT_SPENT_NOTICE` const, "Narrating it does not do it: a turn
  that ends with no new call leaves nothing watching for this, whatever the
  sentence said") and `crates/lucidos-core/src/llm/tools/misc.rs` (the
  `await_event` description's "Saying you will re-subscribe is not
  re-subscribing", shortened from the fuller sentence by the 2026-08-07
  schema-budget trim; the wake notice still carries the long form).
  Pinned by `the_delivery_wake_says_the_subscription_is_spent_and_re_arming_is_a_call`
  in `engine/event_wait/mod_tests.rs` and
  `await_event_description_says_a_wake_spends_the_subscription`
  in `llm/tools/tests.rs`.
- **Impermanent because (tolerates):** The same "wrote the confirmation instead
  of calling the tool" mistake as the entry above, in the one place it is most
  invited. A re-arm is the LAST thing a delivery turn does, so the habit of writing
  the closing paragraph after the last tool call puts prose exactly where the
  call had to go. (Until 2026-08-06 there was a second reason, since
  `await_event` was a TERMINAL tool that ended the turn outright; ADR 0049 made
  every wait detached, so it now returns like any other tool and the turn
  carries on. The mistake outlived the shape that invited it.) Observed
  2026-08-06 in the *Notification of Agent Code Edits* thread: the thread was
  re-opened by a delivery, reported the edit, closed with "Re-arming the watch now, so
  I'll keep reporting each edit as it happens" and ended the turn with no second
  `await_event` call, leaving an idle thread that had just promised to keep
  watching. Pure model-tolerance: a perfect model told the subscription is spent
  and to call again before the turn ends does not additionally need to be told
  that saying so is not doing so.
  **It recurred on 2026-08-13**, in *Comment Sweep and Engine Restart*, the same
  way. A delivery turn closed with "I am watching for the sweep to land, and I
  will apply build-slot the moment it does", and armed nothing. The user caught
  it ("ur not actually watching tho?") against a `live_event_wait_count` of 0.
  Two occurrences is what moved the answer from a fourth sentence to a
  deterministic gate.
- **Now backed by the wake check (ADR 0071).** The agentic loop refuses to end a
  turn that leaves open *todo items* with no live wait and no background task,
  and asks once instead. That closes the case where the thread had written the
  work down. The prose still carries the case it cannot see, a claim made with
  no todo list behind it, which is why these sentences stay.
- **Removal / resolution condition:** When a delivery reliably produces
  either a re-arm call or an honest "I have stopped watching" in the same turn.
  Sample threads that took an `EventWaitDelivered` and whose reply claims to
  keep watching; if every such claim is backed by an `EventWaitStarted` in the
  SAME turn over a representative window, drop the two sentences and the
  assertions that pin them. **Sample only threads with no todo list**, or the
  wake check answers for the prose and the measure reads as removable when it is
  not. The rest of `WAIT_SPENT_NOTICE` stays either way: "this subscription is
  now spent, call `await_event` again before this turn ends" is a system fact a
  perfect model still needs, not a crutch.
- **Investigation:** none (the mistake is understood, not under investigation).
- **Status:** active

### Empty-echo stale-resume: output-shape inference for an unconfirmed attach

- **Added:** 2026-07-02
- **Narrowed:** 2026-07-29 — a confirmed attach now vetoes the whole heuristic
  (see below); what remains is the unconfirmed-attach fallback.
- **Lives in:** `crates/lucidos-agents-api/src/engine/agent_session/lifecycle.rs`
  (`is_stale_resume_signal` / `StaleResumeInputs` — the output-shape fields
  `result_text_empty`, `buffered_text_empty`, `no_prior_results_this_turn`,
  `no_tool_calls_this_turn`) + its feeder `tool_calls_seen` counter in
  `crates/lucidos-agents-api/src/engine/agent_session/run_session/run.rs`, with the
  regression tests `empty_result_on_resume_but_made_tool_calls_is_not_stale_resume`
  and `unconfirmed_attach_still_falls_back_to_the_empty_echo_heuristic` in
  `agent_session/lifecycle_tests/classify.rs`.
- **Impermanent because (tolerates):** The heuristic infers "the resumed session is
  dead" from empty assistant output on the first Result, which no model output can
  actually prove. Two false positives so far, from opposite directions: a terse
  model (Fable-5) that emits no text and jumps straight to a tool call
  (2026-07-02 demo-director — cancelled + re-spawned → duplicate CC process on the
  shared worktree, 2× quota), and a resumed transcript ending on an interrupted
  tool_use, where `claude --print --resume` emits a Result for its OWN synthetic
  `Continue from where you left off.` / `No response requested.` turn before
  reading our stdin (2026-07-29 thread `cb503361`, Opus-5 — killed 10 ms after
  Init, thread wedged at `running`). The `no_tool_calls_this_turn` condition
  covers the first; nothing about output shape covers the second.
- **Partially resolved (2026-07-29):** the structured signal this row asked for is
  now implemented as `StaleResumeInputs::resume_attach_confirmed` — both backends
  report at `Init` the session id they actually attached to, and a FAILED resume
  yields a different one (CC opens a fresh conversation; Codex falls back to
  `thread/start`). A match is structural proof of life and vetoes every
  output-shape field. That removes the entire false-positive surface for resumes
  the backend confirms.
- **Removal / resolution condition:** What remains is the **unconfirmed-attach**
  case — the backend reported a different session id, or reported none before the
  first Result — where output shape is still the only signal. Drop the remaining
  heuristic (`is_stale_resume_signal`'s four shape fields + `tool_calls_seen`) once
  a *reported-and-different* sid is treated as definitive on its own, i.e. once
  `Init` is guaranteed to precede the first `Result` on every backend so
  `init_sid != resume_sid` can decide alone without an output fallback. Verify by
  confirming Init-before-Result ordering holds for CC and the Codex app-server
  across a representative window, then key the fresh-spawn retry on the sid
  comparison plus `is_definitive_session_not_found` alone.
- **Status:** active (narrowed)

### Bare `app` href recovery (LLM link with no id)

- **Added:** 2026-06-30 (registered by the temporary-measures survey — the recovery
  predated this row)
- **Lives in:** `crates/lucidos-app/src/utils/linkifyPaths.ts` (`BARE_APP_HREF` +
  the last-resort `rewriteBareAppAnchorByText` rewriter).
- **Impermanent because (tolerates):** The LLM emits bare "open the app" hrefs —
  `[Site Publisher](app)`, `(app/)`, `(app:)` — when it knows the app name should
  be a link but supplies no id. These carry no id, so the strict `app:<id>` /
  `apps/<id>` rewriters decline and the link would otherwise render as a dead
  relative `<a href="app">` resolving against the gateway base to `/<slug>/app`.
  The recovery resolves the app from the anchor's visible TEXT instead, and runs
  only after the strict href rewriters decline so a real link is never hijacked.
  Pure model-tolerance: a perfect model would emit `app:<id>`.
- **Removal / resolution condition:** When the agent reliably emits `app:<id>` /
  `apps/<id>` links carrying an id — sample recent app-link emissions; if none use
  the bare `app` shape over a representative window, drop `BARE_APP_HREF` +
  `rewriteBareAppAnchorByText` and its last-resort call site.
- **Note (2026-07-03):** the driver — the chat system prompt line telling the agent
  to "mention the app name" so it auto-links (bare-text app-name linkification) — was
  removed (`docs/plans/2026-07-03-remove-app-name-autolink.md`). The agent is now told
  app names are plain text, so it should emit far fewer bare `app` links; this advances
  (does not yet satisfy) the removal condition above. The recovery stays as a safety net.
- **Status:** active

### Bare app-id/name href recovery (LLM link with the id AS the href)

- **Added:** 2026-07-03
- **Lives in:** `crates/lucidos-app/src/utils/linkifyPaths.ts` (`extractBareAppRef`
  + the `rewriteAppAnchorByBareRef` rewriter) and the mirror fallback in
  `crates/lucidos-app/src/components/chat/ChatExchange.tsx` (`handleLinkClick`).
- **Impermanent because (tolerates):** The LLM writes `[Habit Tracker](habit-tracker)`
  — the app id (or name) as a bare relative href, by analogy to
  `[Notifications](notifications)`. It carries no `apps/` prefix and no `app:`
  scheme, so the strict `apps/<id>` / `app:<id>` rewriters decline and it isn't a
  nav panel; left alone the browser resolves the relative href against the base
  href to a non-existent route and the engine's SPA fallback reloads the whole
  workspace (the "Opening workspace" splash on an iOS PWA). The recovery resolves
  the token from the HREF against the known app ids/names and routes the click
  through `openApp`; it runs only after the strict `apps/<id>`, nav, and artifact
  rewriters decline so a real link / reserved panel is never hijacked. Pure
  model-tolerance: a perfect model would emit `app:<id>` / `apps/<id>/index.html`.
- **Removal / resolution condition:** Shares the removal signal with "Bare `app`
  href recovery" above — when the agent reliably emits `app:<id>` / `apps/<id>`
  links carrying an id (sample recent app-link emissions; if none use the bare
  id/name-as-href shape over a representative window), drop `extractBareAppRef` +
  `rewriteAppAnchorByBareRef`, its call site in `applyCompiled`, and the
  `handleLinkClick` fallback branch.
- **Note (2026-07-03):** the chat system prompt no longer tells the agent to make an
  app name a clickable link (bare-text app-name linkification was removed —
  `docs/plans/2026-07-03-remove-app-name-autolink.md`); app names are plain text now.
  This should reduce all deliberate app-link emissions, advancing (not yet satisfying)
  the shared removal signal. The recovery stays as a safety net against the
  relative-href → whole-workspace-reload regression.
- **Status:** active

### Duplicate-key tolerant memory-extraction parse

- **Added:** 2026-06-30 (registered by the temporary-measures survey — the parse
  predated this row)
- **Lives in:** `crates/lucidos-engine/src/memory/extractor.rs` (the two-step
  `serde_json::from_str` → `serde_json::Value` → `from_value::<Vec<ExtractedFact>>`
  parse of the extraction response).
- **Impermanent because (tolerates):** LLMs sometimes emit duplicate JSON keys
  (e.g. `"topic"` twice) in extraction output. serde's derived `Deserialize`
  rejects duplicate struct fields, but `serde_json::Value` accepts them with
  last-wins semantics — so parsing to `Value` first and then `from_value` survives
  the model's duplicate-key habit. A perfect model would emit each key once and we
  would deserialize the struct directly from the string.
- **Removal / resolution condition:** When extraction responses reliably contain no
  duplicate keys — sample a batch of recent memory-extraction outputs; if none
  repeat a key over a representative window, drop the intermediate `Value` step and
  deserialize `Vec<ExtractedFact>` directly with `serde_json::from_str`.
- **Status:** active

### Inline tool-call XML repair (`<invoke name="...">` as text)

- **Added:** 2026-06-30
- **Lives in:** `crates/lucidos-llm/src/engine/inline_tool_call_repair.rs` +
  its wiring in `crates/lucidos-agent-loop/src/engine/agentic_loop/run.rs`
  (mid-stream suppression in the token callback + the post-response
  `tool_call_repair` block).
- **Impermanent because (tolerates):** The chat model sometimes emits a tool call
  as inline `<invoke name="TOOL"><parameter name="K">V</parameter>...</invoke>`
  XML *text* (its training-time tool-call serialization) instead of a structured
  `tool_use` block. The agentic loop then sees `tool_calls` empty and persists the
  raw XML as the turn's `ResponseGenerated` (observed in a release-polling thread:
  a `bash_output` poll written as text, terminating the turn with the XML — incl.
  a stray task-id UUID — as the visible answer). Verified NOT an engine bug: the
  Vertex SSE parser strictly separates `text_delta` → content from
  `input_json_delta` → tool_calls, history reconstruction uses structured
  `ContentBlock::ToolUse`, and neither the prompt nor loaded context primes the
  format (see `docs/plans/2026-06-30-inline-tool-call-leak-repair.md`).
- **Headless shape:** widened on 2026-10-23. The model closed a `<copy>` block
  with `</parameter>`, then typed an `ask_user_question` call's
  `<parameter name="questions">` and `</invoke>` with no opener. The user read
  raw JSON and got no card. A block with no opener now resolves to the one
  offered tool whose schema fits its parameter names, and a dangling `<copy>`
  is closed.
- **Text arguments:** the tool's schema decides how an argument is read. One
  that takes only text stays exactly as the model wrote it. A bare `null` is
  null only where the schema allows null. Every other argument parses as JSON.
- **Removal / resolution condition:** When the model reliably stops leaking tool
  calls as text. Disable the repair and confirm a sampled batch of chat turns
  shows no `<invoke name=`, `<parameter name=` or `</invoke>` substrings in any
  persisted `TextStreamed` / `ResponseGenerated`. On removal, drop the module +
  its `run.rs` wiring + the suppression branch.
- **Status:** active
- **Investigation:** `model-tool-call-as-text`

### Inline `ask_user_question` XML repair (`<ask_user_question>` as text)

- **Added:** when `inline_question_repair` shipped (backfilled to the registry
  2026-06-30 — it predates this rule and was never logged).
- **Widened:** 2026-08-15, after two fresh leaks got through. See
  `docs/plans/2026-08-15-inline-question-leak-object-body-and-degenerate-tag.md`.
- **Lives in:** `crates/lucidos-llm/src/engine/inline_question_repair.rs`,
  with its tests in the sibling `inline_question_repair_tests.rs`. Wired in
  `crates/lucidos-agent-loop/src/engine/agentic_loop/run.rs`: mid-stream
  suppression, the post-response `inline_repair` block, and the
  `QuestionReaskCause::LeakedAsText` arm of the re-ask guard.
- **Impermanent because (tolerates):** The same leak class as the entry above, for
  one specific tool: the model emits `<ask_user_question>[...]</ask_user_question>`
  as inline text instead of a structured `ask_user_question` tool call —
  collapsing a clickable question card into raw XML. Observed even after the
  `ASK_USER_QUESTION_RULE` prompt explicitly told the model not to type the tag,
  so prompt guidance alone was insufficient.
- **Body shapes tolerated:** three, all normalised to the questions array. A JSON
  array is the shape that shipped. A single-key `{"questions": [...]}` object and
  an unfenced payload of that object, alone at the end with no tag, were added
  when the measure widened. The detector shipped requiring an array, which is
  why both 2026-08-15 leaks got through: one carried the object form, the other
  bare prose. A tag whose body is not dispatchable is stripped, its prose kept,
  and a bounded re-ask forced.
- **Removal / resolution condition:** Same as above — when the model stops leaking
  the tag (sample chat turns for `<ask_user_question` in persisted text with the
  repair disabled). On removal, drop the module + its `run.rs` wiring + the
  suppression branch + the `LeakedAsText` re-ask cause.
- **Status:** active
- **Investigation:** `model-tool-call-as-text`

### A question card with no answer before it

- **Added:** 2026-09-23, widened the same day to coding agents. Plan:
  `docs/plans/2026-09-23-a-card-never-replaces-the-answer.md`. Widened on
  2026-09-24 to a card that points "above" at nothing. Plan:
  `docs/plans/2026-09-24-a-card-that-points-above-at-nothing.md`. Widened on
  2026-09-25 to a card after a saved picture the user cannot see. Plan:
  `docs/plans/2026-09-25-a-card-after-a-picture-nobody-saw.md`. Widened the
  same day to a typed reply answered only by a progress note. Plan:
  `docs/plans/2026-09-25-a-typed-reply-answered-by-a-note.md`. Changed on
  2026-10-06: a card question that carries the report covers tool work, and
  a retry that drops a picture gets one more refusal. Also on 2026-10-06 the
  chat card gained `message`, the primary path. The gate stays as the
  backstop for a model that skips it. Plan:
  `docs/plans/2026-10-06-chat-card-message-field.md`. Later that day the
  chat prompt began routing pictures into `message`. Plan:
  `docs/plans/2026-10-06-chat-pictures-go-in-the-card-message.md`. Widened
  on 2026-10-07 from pictures to every saved artifact: any other file needs
  its link in the words or on the card. No plan: the incident is under
  "after a saved page" below. Narrowed later on 2026-10-07: text typed into
  a card counts as a message, so both typed-answer refusals are gone. See
  "A typed answer is a message" below. Narrowed on 2026-11-22: a permission
  request card always passes. `lucidos ask-permission` tells the agent to ask
  at once, and the engine writes that card, so the gate refused an ask the CLI
  had just ordered.
- **Lives in:** `crates/lucidos-agents-api/src/engine/question_card_gate.rs`
  (rule, query, refusal text, tests in the sibling `_tests.rs`). The chat
  loop calls it in `agentic_loop/run.rs`. Coding agents reach it through
  `POST /api/v1/internal/ask-user-question`, which returns `refusal`. The CLI
  hook turns that into a denied tool call (`ask_user_question_hook.rs`), and
  the Codex MCP tool into an error result (`mcp_permission_server.rs`). A
  coding agent's refusal takes a second look once its session loop has
  persisted the text before the card (`QuestionFlushes`, signalled from
  `run_session/run.rs`). A hook waits for its own tool use id. The session's
  n-th MCP ask waits for its n-th MCP question tool use.
- **Impermanent because (tolerates):** an agent raises a question card with
  no prose, so the user gets a menu instead of an answer. These shapes were
  observed:
  - **Chat, after tool work.** Asked what the next patch would contain, the
    agent ran `git log`, then asked "How do you want to continue?". The answer
    lived only in option text.
  - **Claude Code, after a typed answer.** The user typed a question into a
    plan card and got "With that answered: approve the plan?", with no answer
    and no tool call in between. No longer refused: see "A typed answer is a
    message" below.
  - **Claude Code on Opus 5.5, pointing above.** The card asked about "the
    card copy above". The agent had drafted it in its reasoning, and only a
    224-character progress note reached the user. A chat card offered "the
    message above" after no words at all.
  - **Claude Code on Opus 5.5, after a saved picture.** Twice, an agent saved
    a mockup and pasted its `![...]` line into the reply just before the
    card. That reply arrived as a one-line summary without the picture.
  - **Claude Code on Opus 5.5, after a saved page.** Asked for an HTML
    explainer, the agent saved it and wrote its link just before a glossary
    card. The user got "I've put together a one-page overview" and no link.
    The gate stayed silent: it counted only pictures.
  - **Chat on Opus 5.5, a typed reply answered by a note.** Asked for a
    refund message, the agent said "here it is now" four times. The message
    stayed in its reasoning, and each card followed a note under 400
    characters. The agent reads its own reasoning back, so it believed it
    had sent it. No longer refused: see "A typed answer is a message"
    below.
  - **Chat on Opus 5.5, after a picture it looked at.** Twice, the agent
    rendered tee mockups with `run_python`, opened them with `read_file`, and
    asked which layout. Each card followed a one-line summary with no
    picture. The chat prompt said "draw it in your reply", which is the
    summarized text. The gate stayed silent: a chat tool's save carries no
    thread, so its picture rule never sees it.

  `ASK_USER_QUESTION_RULE` already said "answer first", and
  `REASONING_NOT_VISIBLE_RULE` said the reasoning is not shown, so guidance
  alone failed. The gate refuses a card in the remaining shapes once per user
  input, plus once more for an unseen artifact. A card that says "above" counts when every word
  since the input is note-sized, under 600 characters. An artifact counts when
  this thread saved it under `artifacts/` through the data API since the
  input. It must then appear as a markdown target in the words or on the
  card: the image form for a picture, a link for any other file. An option
  renders a link as plain text, so only the question or the words can carry
  one. `SHOWING_AN_IMAGE_RULE` and the `lucidos data write` reminder now name
  the card first, so the gate is the backstop.

  The chat card's `message` is the root fix for the shapes above that carry
  prose. A tool input is never summarized, so the engine shows it in full as
  the agent's text just above the card. The gate counts it as a reply, so a
  card carrying one passes every rule but the artifact rule. The trigger was
  a chat thread where steps with links, written before a card, reached the
  user twice as a one-line note.

  An unseen artifact outranks every other reason. A third
  session spent the one refusal on unreported work, the render that made the
  picture, and its retry passed without the picture.

  The `message` did not hold on its own. On 2026-10-08 a chat agent on Opus
  5.5 wrote cancellation steps before a card with no `message`. The user got
  only the provider's one-line summary, which beat the length rule.

  So a card raised right after a *progress note* with no
  `message` is now refused, quoting the summary. The stream marks the note, so
  nothing is guessed. Claude Code cards follow the same rule through the
  `progress_note` flag. See § "A progress note stands in for the text before a
  tool call".

  The gate itself caused the next loss. A Claude Code agent put its findings
  and both pictures in a card question 1,300 characters long. The gate refused
  it for unreported work, since it read only prose. The agent wrote a note and
  re-sent the card without the pictures, and that retry passed.

  So a card question of at least 600 characters now reports the tool work
  before it.
  Option text never counts, since the first chat case hid its answer there.
  The artifact check also runs after a refusal of any other kind, at most once
  per input. So one input can draw two refusals, and never more.

  A refusal that owes words quotes the input it means, and says nothing new
  has arrived. On 2026-09-27 a chat agent read "The user typed you a reply" as
  a new message. It then asked the user to resend a reply it had already
  acted on.

  **A typed answer is a message.** Users often type a counter-question, a
  correction or something unrelated into a card instead of answering it. The
  gate once refused a card after a typed answer in two cases: no words back,
  or only a progress note back. Both read the typed text as an answer owed a
  reply. On 2026-10-07 a chat agent re-asked after a typed correction and drew
  a visible "Failed" step, so both cases were removed. The note that follows
  a typed answer (`TYPED_REPLY_NOTE` in `agent_question.rs`) now routes the
  agent's response into the card's `message` field instead.

  Before 2026-09-23 a refusal could also mean the agent did answer, invisibly.
  See § "Text before a tool call arrives as hidden reasoning", now removed.
  Refusals from Claude Code sessions before that date overstate model mistakes.
- **Removal / resolution condition:** in a per-workspace audit, count question
  cards raised after tool work since the last input. Add cards that say
  "above" after note-sized words, and cards after a saved artifact. That is
  the denominator.
  Count refusals among them: tool-result rows
  (`ToolResult` or `CodingAgentToolResult`) with "Question card not shown." in
  their first 200 chars, the gate's own window (`REFUSAL_WINDOW_CHARS`). A
  whole coding-agent output can quote it deeper. When no routed model draws a
  refusal, drop the module, its two call
  sites and the `refusal` field.
- **Superseded:** `SilentWork`, the first chat-only version, lived in
  `agentic_loop/helpers.rs` for one day. Its refusals are failed `ToolResult`
  rows starting "Not shown to the user", so an audit covering that window
  counts those too.
- **Status:** active

### HTML entities in tool-argument text (`Machine &amp; Tooling Health`)

- **Added:** 2026-08-09
- **Lives in:** `crates/lucidos-llm/src/engine/tool_arg_entity_repair.rs`
  (+ its tests in the sibling `tool_arg_entity_repair_tests.rs`) and its wiring
  in `crates/lucidos-agent-loop/src/engine/agentic_loop/run.rs`, the third
  post-response repair block. The two guards that pin the bisection are
  `tool_argument_special_characters_survive_the_sse_accumulator`
  (`llm/anthropic_wire.rs`) and
  `tool_called_args_persist_special_characters_verbatim`
  (`engine/event_bus_tests/serialization_persistence.rs`).
- **Impermanent because (tolerates):** The chat model sometimes HTML-entity-
  escapes the text it puts in a tool argument, so a trigger group the user
  asked to call `Machine & Tooling Health` was created, persisted and re-served
  as `Machine &amp; Tooling Health`. Affects `& < > " '` alike, and the
  corruption reaches the domain event, so it is permanent in the user's data.
  Verified NOT an engine bug, from both ends: no site on the write path
  escapes (the four entity-encoding sites in the tree all build standalone HTML
  pages, and the frontend's are render-time), and the model's context for the
  canonical turn held bare `&` with zero entities in both preceding tool
  results. Two shapes rule out a transport escape outright: one
  `run_coding_agent` call carries `"title": "Nightly: build &amp; test"` beside
  a clean `"prompt": "Build & test the engine…"` in the SAME arguments object,
  and human `MessageReceived` text is clean at scale (21 bare-`&` messages
  against 1 entity, which was the user quoting the bug). See
  `docs/plans/2026-08-09-tool-arg-html-entity-repair.md`.
- **Removal / resolution condition:** When the routed models reliably stop
  escaping tool-argument text. Sample with the repair disabled, and count the
  right denominator: tool calls whose allow-listed plain-text arguments
  actually CONTAIN one of `& < > " '`, not raw turn count. A population that
  never passed one of those characters proves nothing. On removal, drop the
  module, its tests and the `run.rs` block; keep the two transport/persistence
  guards, which assert a property of our own code rather than the model's.
- **Status:** active
- **Investigation:** `model-escapes-tool-arg-text`

### code-review findings array leaking into chat (`[]` after "no findings")

- **Added:** 2026-07-01
- **Lives in:** `.claude/skills/code-review/SKILL.md` (Output section — the
  `ReportFindings`-tool / in-band-array handoff contract and its "never print the
  findings array as prose" rule) and `.claude/commands/harden.md` (Phase 1 "report
  in prose, the findings are structured data" directive).
- **Impermanent because (tolerates):** `/harden` Phase 1 runs `code-review`
  inline, so the skill's findings handoff shares the coding-agent transcript. When
  a review surfaces nothing, the model tends to **echo the empty findings array as
  prose** — a stray `` `[]` `` after "no actionable findings" (observed
  2026-07-01, thread `79813abc`). Same class as the two inline-XML-repair entries
  above: the model prints structured/handoff data as text. The fix routes findings
  through a structured channel — `ReportFindings` on Claude Code (renders
  structurally, never as text), and a `No findings.` prose sentinel instead of a
  bare `[]` on backends without the tool — so the array never enters the
  transcript at the source. A prior attempt (2026-06-10, `aad297dd5`) deleted a
  brittle frontend strip (`stripCodeReviewEmptyFence`) and bet on a prose-only
  "never paste the array" directive in `harden.md`; the model ignored it three
  weeks later, so the source-level structured handoff replaced the
  directive-alone approach. Pure model-tolerance: a perfect model would discharge
  the findings via the structured channel and never re-print them. (We
  deliberately did NOT restore a downstream content-filter — separating the
  machine-readable findings path from the chat path IS the fix; a text filter was
  the anti-pattern.)
- **Removal / resolution condition:** When the coding agents reliably stop echoing
  the findings array as text — sample a batch of recent `/harden` Phase 1
  transcripts (grep persisted `CodingAgentTextStreamed` for a standalone
  `` `[]` `` / `[]` / `{}` block); if none leak over a representative window, the
  anti-echo steering in both files is dead weight and the Output / Phase-1 wording
  can relax to a plain "report findings via the structured channel." If the leak
  proves intractable at the source, the escalation is a deterministic downstream
  strip (frontend or engine) — explicitly rejected here in favor of the source
  fix, and only reconsidered if the source fix demonstrably fails.
- **Status:** active

---

## 3. Feature flags & sunset deprecations

Feature flags / kill-switches awaiting cleanup, and back-compat shims/aliases that
carry a **concrete** removal condition (NOT permanent back-compat — that's OUT). A
flag belongs here the moment it lands; a shim belongs here only if you can name the
event that retires it.

### Diagnostic export rollout hold

- **Added:** 2026-12-09
- **Lives in:** `BROWSER_AND_AGENT_EXPORT_HOLD` in
  `crates/lucidos-diagnostic-log/src/bundle.rs`. The gateway and engine use it
  before collecting a report or preparing an agent grant.
- **What it is:** The release build refuses browser Send, Save to file and
  agent sends. The native crash-loop confirmation is separate.
- **Impermanent because:** Served sandbox headers do not revoke a page already
  running on the workspace origin. The service worker update does not replace
  every open app document.
- **Removal condition:** Verify that a pre-upgrade app document cannot reach
  owner-only actions on the upgraded install, even if the document stays
  open. Verify browser and agent consent on the supported upgrade paths.
- **Status:** removed 2026-12-11. Gateway diagnostic exports now require ADR 0883 owner-approval signatures bound to the serialized request body, and agent sends run behind `require_owner_approval` permission cards.
- **Investigation:** The diagnostic bundles phase 10 plan owns the gate.

### CodingAgent enum-to-AgentRegistry migration bridge

- **Added:** 2026-11-29
- **Lives in:** `CodingAgent::agent_id`, `CodingAgent::from_agent_id`, and
  `Default`/`FromStr`/`From`/`TryFrom` impls in
  `crates/lucidos-core/src/core/coding_agent.rs`;
  `CodingSelectionValidator::parse_stored_backend` and `parse_backend` in
  `crates/lucidos-core/src/core/draft_submission/coding_settings.rs`;
  `LegacyCodingAgentDriver` in `crates/lucidos-engine/src/runtime/agent_driver.rs`;
  `AgentRegistry::from_backend`, `get_legacy`, `parse_stored_legacy`,
  `parse_legacy`, `registered_coding_agents`, and `legacy_default_coding_agent`
  in `crates/lucidos-engine/src/runtime/agent_registry.rs`;
  registry-less wrappers `derive_allow_pattern` and `input_touches_protected_path` in
  `crates/lucidos-engine/src/engine/coding_command_grants.rs`.
- **What it is:** A Step 1 adapter that wraps the existing `CodingAgent` enum
  and `AgentBackend` runtimes behind `CodingAgentDriver` and `AgentRegistry`.
- **Impermanent because:** The engine isolation plan retires `CodingAgent` in
  engine tiers once each coding agent lives in its own tier-7 leaf crate.
- **Removal condition:** Steps 6 to 9 of
  `docs/plans/2026-11-29-engine-coding-agent-interface.md` land on `main`.
  Verify that `rg -n 'LegacyCodingAgentDriver|get_legacy|from_agent_id' crates/`
  returns zero matches and `scripts/check-crate-tiers.sh` passes. Then delete
  the bridge types, methods, and tests.
- **Status:** `removed 2026-12-01`. Deleted `LegacyCodingAgentDriver`,
  `AgentRegistry::from_backend`, `AgentBackend` coding-agent bridge methods,
  `agent_profile.rs`, and registry-less grant wrappers. Kept the closed
  `CodingAgent` enum per ADR 0845 with the variant-branch guard in
  `scripts/check-crate-tiers.sh`.
- **Investigation:** n/a. The engine coding-agent interface plan owns it.

### Engine tailnet and gateway-bind reads for workspace-client contract 1

- **Added:** 2026-11-26
- **Lives in:** `crates/lucidos-agents-api/src/api/settings.rs`
  (`get_tailnet_status` and its probes, plus the `inherit` and `gateway_bind`
  fields of `get_network_config`), and the shim entry in
  `only_engine_shims_read_network_toml` (`crates/lucidos-core/src/net_config.rs`).
- **What it is:** Settings → Gateway → Access now reads tailnet status and the
  gateway bind from the gateway (`/~/api/v1/control/tailnet-status` and
  `/network-config`). The engine still serves its old copies, because ADR 0723
  makes removing a route or field a workspace-client contract bump. A paired
  gateway on an older build would otherwise lose remote workspaces.
- **Impermanent because:** no client in this tree calls them. They exist only
  for a peer-served client on contract 1.
- **Removal condition:** the next workspace-client contract bump (`VERSION` in
  `crates/lucidos-gateway-stamp/src/workspace_client.rs`), batched with phase 4
  or 5 of the gateway and workspace settings split plan. Verify with
  `grep -rn "tailnet-status\|getNetworkConfig" crates/lucidos-app/src`: only
  the engine-bind section may remain. Then delete the route, the two fields,
  their tests and the shim entry, and run
  `./scripts/check-workspace-client-contract.sh --accept`.
- **Status:** removed 2026-11-27. Phase 4 of the gateway and workspace settings
  split bumped the workspace-client contract to 2 and deleted the engine
  `/api/v1/network-config` and `/api/v1/tailnet-status` routes (ADR 0826).

### The retired-compressor-cap notice in the e2e memory guard (ADR 0175)

- **Added:** 2026-09-07
- **Lives in:** `scripts/lib/host_memory_guard.sh`, the last block of
  `report_host_memory_start`, plus
  `test_a_retired_cap_knob_is_named_rather_than_ignored` in
  `host_memory_guard_test.sh`.
- **What it is:** ADR 0175 deleted `LUCIDOS_E2E_COMPRESSOR_CAP_GB` and
  `LUCIDOS_E2E_COMPRESSOR_CAP_PCT` outright. A caller still exporting one would
  otherwise get no signal at all, and keep believing the run is capped. So the
  start report names the variable and says nothing reads it.
- **Impermanent because:** it exists only for callers written against the old
  knob. Once none set it, the block is telling nobody anything. It is not input
  validation: no value is accepted, rejected, or defaulted.
- **Removal condition:** after one full nightly cycle on the new guard, confirm
  no caller sets either variable. `grep -rn COMPRESSOR_CAP` should return only
  this row and the ADR, and the nightly Step 5 spawn intent in the
  `lucidos-ops/nightly-pipeline` knowhow should name neither. Then delete the
  block and its test.
- **Status:** removed 2026-09-28. Three weeks of nightly cycles ran on the new
  guard. No caller sets either variable, and the Step 5 intent names neither.
  The block, its header note and its test are gone.

### The retired-settle notice in the pre-flight engine reclaim

- **Added:** 2026-09-10
- **Lives in:** `scripts/lib/preflight_reclaim.sh`
  (`_reclaim_warn_retired_settle`, called first in `preflight_reclaim_main`),
  plus the `the retired settle knob is named and not honoured` case in
  `preflight_reclaim_test.sh`.
- **What it is:** the single settle delay became a poll, so
  `LUCIDOS_RECLAIM_SETTLE_S` no longer exists. Its old default of 10s is
  shorter than the respawn the watch exists to catch, so honouring a caller's
  value would put the bug back. Ignoring it in silence would leave that caller
  believing it had set the window. The run names the variable instead, and the
  two that replaced it.
- **Impermanent because:** it exists only for callers written against the old
  knob. Once none set it, the notice is telling nobody anything. It validates
  nothing: no value is accepted, rejected or defaulted.
- **Removal condition:** after one full nightly cycle on the watch, confirm no
  caller sets it. `grep -rn LUCIDOS_RECLAIM_SETTLE_S` should return only this
  row, the function and its test, and the nightly's own step intent in the
  `lucidos-ops/nightly-pipeline` knowhow should not name it. Then delete the
  function, its call and its test.
- **Status:** removed 2026-09-28. Nightly cycles ran on the watch, no caller
  sets the variable, and the nightly knowhow never names it. The function, its
  call, its test and the doc mentions are gone.

### `LUCIDOS_SUMMARY_TREES` opt-in for the compactor (ADR 0362)

- **Added:** 2026-10-04
- **Lives in:** `crates/lucidos-engine/src/engine/summary_tree/consumer.rs`
  (`ENABLE_ENV`, `spawn_if_enabled`), called from `main.rs` beside the other
  bus consumers.
- **Impermanent because:** Phase 2 of
  `docs/plans/2026-10-04-tree-memory-module-and-the-home-thread.md` ships the
  compactor before anything reads its trees. Running it everywhere would spend
  a backfill of model calls on output nobody uses. The owner chose a dormant
  compactor that a developer can switch on to measure it.
- **Removal / resolution condition:** Phase 3 lands the `memory_module`
  preference, and the compactor starts for exactly the workspaces set to
  `tree`. Then delete `ENABLE_ENV` and the env check, and start the compactor
  from that preference instead. Verify with the Phase 3 test that a Classic
  workspace makes no compactor call.
- **Status:** removed 2026-10-04. `summary_tree::spawn` starts the compactor
  while `memory_module` is `tree` and stops it on a switch back
  (`the_compactor_runs_only_while_the_module_is_tree`). `ENABLE_ENV` and the
  env check are gone.

### `home_thread_enabled` experimental switch (ADR 0362)

- **Added:** 2026-10-04
- **Lives in:**
  - `crates/lucidos-core/src/core/preference_catalog.rs`: the
    `HOME_THREAD_ENABLED` handle and `PrefSideEffect::HomeThread`.
  - `engine/home_thread.rs`: the gate.
  - `core/store/threads/mod.rs`: `home_visible_sql`.
  - `api/voice.rs`: the refusal.
  - `SettingsView.tsx`: the Experimental section.
- **Impermanent because:** the owner shipped the home thread off while it
  proves itself. Plan:
  `docs/plans/2026-10-04-home-thread-behind-an-experimental-toggle.md`.
- **Removal / resolution condition:** an ADR graduates the home thread and
  flips the default to on. One release after that, delete the key, the gate
  and the filter, so every workspace has its home thread again. Verify from
  the tree: no `home_thread_enabled` outside this row and the ADRs.
- **Status:** removed 2026-10-10. ADR 0411 graduated the home thread and
  removed the switch outright, with no release in between: every workspace
  has Home. The catalog entry, the gate, `home_visible_sql`, the voice refusal
  and the Experimental section are gone. A migration deletes stored rows, and
  a write of the key is refused (`RETIRED_KEYS`).

### Auto-compact trial

- **Added:** 2026-10-14
- **Lives in:**
  - `crates/lucidos-core/src/core/preference_catalog.rs`: the
    `CODING_AGENT_AUTO_COMPACT_TRIAL` handle.
  - `crates/lucidos-agent-claude-code/src/auto_compact_trial.rs`: the arm and
    the window.
  - `crates/lucidos-agent-claude-code/src/claude_code.rs` (`build_command_with_settings`): the env var.
  - `engine/agent_session/run_session/run.rs`: where each Claude Code spawn
    resolves its setting.
  - `crates/lucidos-engine/src/runtime/agent_driver.rs` and
    `agent_registry.rs`: the `supports_auto_compact` driver hook.
  - `SessionStarted.auto_compact_window` and `auto_compact_arm`: the record.
- **Impermanent because:** the trial decides whether Claude Code sessions
  default to a 400k auto-compact window. Plan and decision rule:
  `docs/plans/2026-10-13-auto-compact-trial-and-successor-threads.md`.
- **Removal / resolution condition:** the default is decided and shipped. The
  follow-up change then sets the window unconditionally or not at all, and
  deletes the preference, the arm function and the two `SessionStarted`
  fields' writer. The fields stay readable for old rows. Verify from the tree:
  no `coding_agent_auto_compact_trial` outside this row and the plan.
- **Status:** active.

### `self_curated_context_mode` flag (ADR 0085)

- **Added:** 2026-08-19
- **Lives in:** `crates/lucidos-core/src/core/preference_catalog.rs` (the
  three handles), `core/preferences.rs` (`self_curated_context_schedule`), and
  `engine/chat/process/context_mode.rs`, which owns the whole mode. Also the `todo_write` gate in `llm/tools/misc.rs`.

  The rest is spread thin on purpose. `context_panel.rs` renders the panel,
  `working_understanding.rs` parses and renders the document and holds
  `ThreadEvent::WorkingUnderstandingWritten` and `ContextKeptOpen`. The agentic
  loop takes a `CuratedTurn`, runs the sweep and appends the tail.
  `engine/context.rs` carries `ProtectedAddresses`, `TrimGuards` and the
  mode-aware recovery clause. `llm/anthropic_wire.rs` anchors its cache marker
  in front of a `ContentBlock::EngineTail`, and `SummaryPlan::refresh_boundary`
  holds the summariser gate.
- **Impermanent because:** it is one arm of an experiment, not a setting anyone
  is meant to live with. The mode ships dark so the benchmark can measure it
  against a baseline. Until that measurement is read, "on" is a claim nobody has
  evidence for, and the flag exists only to make the two comparable.
- **The default inverted, and the flag did not move.** ADR 0085's second
  amendment made a body leave at the end of the round it arrived on, unless the
  model kept it. That is a treatment change under ADR 0087's decision 14,
  distinguished by the `guidance_hash`. So the flag is still one arm of one
  experiment, and the bar it has to clear is unchanged.
- **The first run at the ceiling did not answer it.** Run
  `07e4aa2ef0bc4317952150e4e363f433` recorded zero `ContextKept` and zero
  `ContextDismissed` in 206 rounds. ADR 0103 found the blind trimmer had
  destroyed the lean arm's context on the hardest task. So the run cannot
  separate a wrong default from a sabotaged arm. It fixes the trimmer and leaves
  the flag where it is, for one more run.
- **The bar it was measured against is gone, and the condition is rewritten.**
  ADR 0110 supersedes ADR 0087 and retires the graduation and kill conditions.
  Nothing computes a verdict now, so "the eval reports against the bar" is a
  condition nothing can satisfy. A condition nobody can meet is how a temporary
  measure becomes permanent quietly, which is what this registry exists to stop.
- **What the flag gates was rebuilt, and the flag itself did not move.** The
  one-round rule became the *swept window*, the scratchpad became the *working
  understanding*, and the keep verb became a `[KEEP OPEN]` line. The key was
  renamed from `context_mode_experimental` in the same change, because no
  workspace had ever set it. The record is
  `docs/plans/2026-08-24-the-working-understanding-and-the-ten-round-window.md`.
  The flag stays one arm of one experiment throughout.
- **Removal / resolution condition:** a benchmark run at the full window and at
  the budgets below it, in both arms, read by a human who then decides. Kept:
  delete the flag, the catalog row, the branches and the baseline paths, leaving
  the mode unconditional. Dropped: delete the flag, the mode, the keep verb, the
  working understanding, the context panel and the gate row, leaving today's
  behaviour. `dismiss_from_context` went with ADR 0109 and is not coming back
  either way.
- **The benchmark does NOT go with it.** ADR 0087 promised
  `crates/lucidos-eval` and `eval/context-mode/` would be deleted alongside the
  flag, because they existed to decide it. Under ADR 0110 they measure how any
  configuration handles its context, which outlives this decision. What goes
  with the flag is `Arm`, its preference rows, and the paired path.
  **Anything else leaves the mode experimental and this row open.** Verify with
  a grep for the three keys across `crates/**`, `system-knowhow/**` and
  `eval/**`, which must return nothing but this row and `Arm::preference_rows`.
- **Status:** active

### `lucidos spawn-thread --parent` deprecated alias

- **Added:** 2026-06-30 (registered by the temporary-measures survey; the alias
  predated this row).
- **Removed:** 2026-09-18.
- **Was:** a deprecated alias for `--relation child` on `lucidos spawn-thread`,
  kept one release with a stderr warning while callers migrated. It carried an
  explicit sunset, so it was never permanent back-compat. (The `sub` alias for
  `child` IS permanent back-compat and stays untracked.)
- **How removed:** deleted the `parent` clap arg, the relation-resolution arm and
  its warning, and the `parent_flag_still_works_with_deprecation_warning` test.
  Relation now resolves from `--relation` alone. A straggler passing `--parent`
  gets a non-zero clap "unexpected argument" error. Use `--relation child`.
- **Why safe to remove:** the sunset had elapsed and the tree plus
  `system-knowhow/**` grep was clean. A fleet-wide "no recipe passes it" is
  unverifiable, so it was NOT part of the condition. Instead the removal ships a
  release notice whose action runs a workspace audit. The audit flags
  `spawn-thread --parent` (`system-knowhow/workspace-audit/cross-cutting.md`), so each install
  catches its own stragglers.
- **Status:** removed

### `email:`-prefixed credential fallback in `get_email_password`

- **Added:** 2026-08-05. **Widened:** 2026-09-17, to the four other sites that go
  with the same removal.
- **Lives in:** six live sites, plus the tests that pin them.
  - `crates/lucidos-store/src/core/credentials.rs`
    (`EMAIL_PASSWORD_ROWS_SQL`: the
    `service_name = $1 OR service_name = 'email:' || $1` disjunction. In
    `CredentialStore::get_email_password`, the `ORDER BY (service_name = $1) DESC`
    preference for the unprefixed row), pinned by
    `migration_strands_an_email_row_whose_bare_name_is_taken`.
  - `CredentialStore::another_email_password_exists` in the same file. The
    destination check in `update_credential` calls it, so a new password on one row
    cannot redirect the password held by the other. Pinned by the two
    `agent_cannot_redirect_a_mail_password_*` tests and
    `owner_may_redirect_a_mail_account_through_an_alias_credential` in
    `crates/lucidos-engine-bin/tests/tools_integration.rs`.
  - `EmailStore::account_name_for_credential`
    (`crates/lucidos-content/src/core/email.rs`), the `strip_prefix("email:")` that
    resolves a stranded row back to its `email_accounts` name.
  - its production caller in `crates/lucidos-api/src/api/settings.rs`,
    `update_credential`, which writes the mailbox's server settings to its
    `email_accounts` row.
  - `move_mailbox_passwords` in
    `crates/lucidos-content/src/core/secret_store/one_home.rs`, the boot step
    that drops `email_accounts.password`. It files a password as
    `email:<account>` when another credential holds the bare name, and logs it.
  - `emailAccountName` in
    `crates/lucidos-app/src/components/credentials/CredentialModal.tsx`, the
    frontend mirror. Without it the edit form's settings fetch 404s on a stranded
    row.
  - three `account_name_*` cases in `crates/lucidos-content/src/core/email_tests.rs`,
    of which `account_name_strips_a_prefix_the_migration_had_to_leave` is the one
    that asserts the strip.
- **Impermanent because:** `20260805134838_drop_credential_name_prefixes_use_auth_type.sql`
  strips the `email:` prefix so `auth_type = 'email_password'` is the only thing
  marking a mailbox password. It cannot strip EVERY row: `email_password` lives
  under the globally-unique arm of the new constraints, so a workspace holding both
  an `email:work` mailbox password and a separate `work` API key would have the two
  collide on one name. The migration leaves that row prefixed rather than aborting
  and blocking engine startup, and this fallback is what keeps the stranded row's
  mailbox working until the user resolves the duplicate. It is NOT permanent
  back-compat: the migration names every skipped row in a `RAISE NOTICE`, so the
  set is finite, known, and shrinking.
- **Removal / resolution condition:** Once no workspace has an `email_password` row
  whose `service_name` still starts with `email:`. Verify with
  `SELECT service_name FROM credentials WHERE auth_type = 'email_password' AND service_name LIKE 'email:%'`
  against each live workspace database, expecting zero rows, then drop the `OR` and
  the `ORDER BY` from the query, and drop the stranded-row half of
  `migration_strands_an_email_row_whose_bare_name_is_taken` (keep the half asserting
  the migration does not clobber the same-named API key). Then take the other five
  sites in the same change:
  - delete `CredentialStore::another_email_password_exists`, its call in
    `update_credential` and the three tests that pin it. One row per account
    leaves no second password to protect.
  - delete `EmailStore::account_name_for_credential` and its three
    `account_name_*` cases.
  - have `update_credential` pass `service_name` straight to
    `EmailStore::upsert`.
  - drop the `email:<account>` fallback name from `move_mailbox_passwords`.
  - delete `emailAccountName` and pass `existingCred.service_name` to
    `getEmailAccount`.

  Verify with a tree-wide search for `account_name_for_credential`,
  `another_email_password_exists` and `emailAccountName`. It must return nothing
  but this row.
- **Status:** active

### `oauth:` prefix stripped from a caller-supplied credential name

- **Added:** 2026-08-05
- **Lives in:** `crates/lucidos-core/src/core/oauth.rs`
  (`client_provider_name`, the `strip_prefix("oauth:")`), reached from two
  sites: the `request_credential` LLM tool
  (`engine/tools/credentials.rs::requested_service_name`) and
  `POST /api/v1/credentials` (`api/settings.rs::create_credential`). Pinned by
  `client_provider_name_strips_a_legacy_prefix`.
- **Impermanent because:** an `oauth_client` credential is named for the provider
  alone now. The strip exists only because `oauth:<provider>` is still in
  circulation as the spelling agents and workspace knowhow learned: the chat system
  prompt advertised it for as long as the tool existed. A caller passing either
  spelling has to land on ONE row, because the failure mode is the 2026-08-05
  incident, where a mismatch left the user holding two credentials for one provider
  and instructions to delete one by hand. This is a model-and-recipe tolerance
  measure, not a naming rule: we would not want it if every caller read the current
  docs.
- **Removal / resolution condition:** Two independent halves, removable
  separately. For the proxy fallback: once no live workspace's
  `data/config/apis.json` names a credential `oauth:<provider>` (grep each
  workspace's `data/config/`), drop the second attempt in
  `fetch_required_credential` and its two tests, keeping the first attempt's
  `get_oauth_client` leg, which is a real capability rather than a tolerance.
  For the write-path strip: once no shipped prompt, `system-knowhow/**` file, or
  workspace recipe still says `oauth:<provider>` (grep the tree and the live
  workspaces' `data/knowhow/`), AND a sampling of the weakest models in the
  *model registry* passes a bare provider name to `request_credential` unprompted
  (see § 2's sampling rule), drop the `strip_prefix` and the
  `client_provider_name_strips_a_legacy_prefix` test, keeping the lowercase/trim
  normalization, which is a real rule rather than a tolerance.
- **Status:** active, for the write-path strip only. The proxy half was removed
  2026-10-05: no `data/config/apis.json` on the maintainer's machine names a
  credential `oauth:<provider>`. `fetch_required_credential` no longer rewrites
  an `oauth:` name before its typed `oauth_client` lookup, which stays, and
  `fetch_required_credential_tolerates_a_legacy_oauth_prefixed_name` and
  `fetch_required_credential_still_reports_a_genuinely_missing_one` are gone.

### `script_handshake` workspace-root script fallback

- **Added:** 2026-07-01
- **Lives in:** `crates/lucidos-agents-api/src/api/proxy_script_runner.rs`
  (`run_handshake_script` — the `data_abs` → `root_abs` resolution: try
  `<workspace>/data/<script>` first, then fall back to `<workspace>/<script>`),
  pinned by `data_relative_script_is_found` + `data_relative_preferred_over_workspace_root`.
- **Impermanent because:** A `script_handshake` `script` path is now resolved
  relative to `data/` (the git-tracked, documented location — the fix for
  doc-following scripts 404'ing). The workspace-root fallback exists ONLY so a
  handshake script placed at `<workspace>/<script>` before this fix — the location
  the engine used to look, which is outside version control — keeps working through
  the transition. It carries a sunset (scripts should live under `data/`), so it is
  NOT permanent back-compat.
- **Removal / resolution condition:** Once handshake scripts are confirmed to live
  under `data/` across deployments — verify no live workspace has a
  `script_handshake` `script` resolving via the root fallback (i.e. present at
  `<ws>/<script>` but absent at `<ws>/data/<script>`) — drop the `root_abs`
  fallback branch so resolution is `data/`-only, keep `data_relative_script_is_found`,
  and remove `data_relative_preferred_over_workspace_root` (the root leg of the
  precedence test). This is a deliberate breaking change; schedule it with a release
  note.
- **Removed:** 2026-08-27. This removal discharged the condition first, across
  every workspace on the release machine. One carried `script_handshake` entries,
  and both of its scripts sat under `data/`, so nothing live depended on the fallback.
  `run_handshake_script` now joins `data/` alone, and reports `NotFound` on that
  path when the file is absent. `a_script_at_the_workspace_root_is_not_run` replaces
  the precedence test, and the runner's two test helpers collapsed into one. The
  release note is in `CHANGELOG.md`, and `system-knowhow/building-an-auth-handshake.md`
  no longer names the root as a place a script may sit.
- **The audit above answered a different question, and the removal broke a live
  workspace.** The condition asks for a script "present at `<ws>/<script>` but
  absent at `<ws>/data/<script>`". The audit asked whether the scripts lived
  under `data/`. For a config spelling its value `data/scripts/auth/x.py`, both
  are true at once: the file is under `data/`, and `<ws>/data/<script>` resolves
  to `data/data/...`, which is absent.

  That workspace shipped in 0.32.0 with every handshake proxy dead. Superseded
  by `config_path_under_data`, which strips one redundant `data/` so both
  spellings resolve, with the `data/`-only property intact. See
  `docs/plans/2026-08-29-handshake-path-spelling-and-injected-secret-binding.md`.
- **Status:** removed (2026-08-27), superseded by a normalizer (2026-08-29)

### Scheduler one-time startup migrations (`migrate_db_triggers_to_events`, `migrate_stale_trigger_prompts`)

- **Added:** 2026-07-02 (registered by the /harden-project sweep — both migrations
  predate this row)
- **Lives in:** `crates/lucidos-engine/src/scheduler/mod.rs` —
  `migrate_db_triggers_to_events` (landed 2026-04-06, commit 02515f4d9) and
  `migrate_stale_trigger_prompts` (landed 2026-04-07, commit d32b2a518), both
  called once from `start()`; both carry `DEPRECATED` doc comments naming their
  own removal plan.
- **Impermanent because:** One-time startup migrations — the first migrates legacy
  `trigger_crons` rows into events, the second rewrites stale placeholder trigger
  prompts. Dead-on-arrival for any install created after they landed; they run as
  no-ops on every subsequent boot.
- **Removal / resolution condition:** Confirm every live install has started up at
  least once since 2026-04-07 (or wait for the next release that requires a fresh
  install / telemetry confirming zero workspaces retain the legacy table or
  placeholder prompts). Then drop both functions and their call sites in
  `start()`. Keep the `ScheduledTrigger*` arms in `triggers/replay.rs`: they
  replay immutable historical events, which is permanent old-data tolerance, and
  dropping them makes an old workspace's triggers vanish at boot.
- **Status:** active

### Retired drawer keys cleared at load

- **Added:** 2026-10-08
- **Lives in:** `crates/lucidos-app/src/store/effects.ts`, the
  `localStorage.removeItem` calls for `lucidos-alt-view` and
  `lucidos-drawer-open-status-group`.
- **Impermanent because:** A one-shot purge of keys nothing writes any more.
  The drawer grouping (ADR 0393) replaced the status filter that wrote the
  first. The Ongoing rename (ADR 0394) retired the second, the Status
  grouping's open group. Without the purge, a stale value would sit in every
  browser that used them. It is a no-op on every load after the first.
- **Removal / resolution condition:** Drop the call once a release boundary has
  passed after which no browser can still hold the key: every device that ran a
  build before the grouping landed has loaded one since. Verify by checking
  that no shipped build older than that boundary is still supported.
- **Status:** active

### Superseded turn-control localStorage keys cleared at load

- **Added:** 2026-08-11
- **Lives in:** `crates/lucidos-app/src/store/store.ts`, the two
  `localStorage.removeItem('lucidos-steps-expanded' / 'lucidos-details-expanded')`
  calls immediately below the `stepsExpanded` / `detailsExpanded` seeds.
- **Impermanent because:** A one-shot purge of two keys nothing writes any more.
  The *turn controls* flipped to defaulting ON, and the old keys could not be
  reused: the previous persisting effect wrote its value on every load, clicked
  or not, so every browser that had opened the app held a `false` recording the
  old default rather than a reader's choice. The seeds moved to `-v2` names and
  these two calls clear the dead pair so nobody reads a stale `false` as the
  state of a control that is on. Dead on arrival for any browser profile created
  after 2026-08-11, and a no-op on every load after the first.
- **Removal / resolution condition:** Drop the two calls once every device that
  opened this workspace before 2026-08-11 has loaded the app at least once since
  (in practice: a release boundary past which the pre-`-v2` keys cannot exist).
  Nothing else goes with them. The `-v2` key names are permanent, and
  `persistTurnControl`'s deviation-only write is the design that keeps a stored
  value meaning "the reader turned this off", not a crutch: neither is part of
  this measure.
- **Status:** active

### `repo` → `folder` deprecated alias on `run_coding_agent`

- **Added:** 2026-07-02 (registered by the /harden-project sweep; the alias
  landed 2026-05-25/27, commits 713e33b1d/976a4a516).
- **Removed:** 2026-09-18.
- **Was:** a deprecated alias for `folder` on the `run_coding_agent` LLM tool.
  It was kept one release so existing knowhow/recipes passing `repo` kept
  working, while the schema steered models to `folder`. It carried a sunset, so
  it was never permanent back-compat. Sibling of the `spawn-thread --parent` alias.
- **How removed:** dropped the `repo` schema param, the two alias-resolution
  sites (now `removed_repo_alias_error`), and the `CrossWorkspaceSpawn.repo`
  field with its `repo_id` body mapping. A cross-workspace repo spawn now travels
  as `folder`; the receiver resolves a repo name from `folder` (`api/chat.rs`).
- **A permanent guard replaces it, not a new temporary measure.** A call still
  passing `repo` is rejected with "renamed to `folder`". This stays because a
  bare drop would read a `repo`-only call as "folder omitted", which on a source
  checkout silently edits Lucidos itself. Fail loud, forever.
- **Why safe to remove:** the sunset had elapsed and the tree plus
  `system-knowhow/**` grep was clean. A fleet-wide "no recipe passes it" is
  unverifiable, so it was NOT part of the condition. Instead the removal ships a
  release notice whose action runs a workspace audit. The audit flags `repo` on
  `run_coding_agent` (`system-knowhow/workspace-audit/cross-cutting.md`), so each install
  catches its own stragglers.
- **Status:** removed

### `--cc-model` alias on `lucidos spawn-thread`

- **Added:** 2026-09-21, with the rename to `--coding-agent-model`.
- **Lives in:** one `#[arg(long = "coding-agent-model", alias = "cc-model")]` in
  `crates/lucidos-cli/src/main.rs`, pinned by
  `both_model_flag_spellings_send_cc_model`.
- **Why:** the flag was never Claude-Code-specific. The same value reaches Codex
  through the same parameter, so the `cc-` prefix named the wrong thing. The
  alias keeps a recipe or trigger that already types `--cc-model` working, since
  a workspace's own scripts are outside this repo. It is a hidden clap alias:
  `--help` teaches the new name only.
- **Removal condition:** one release has shipped with `--coding-agent-model`
  documented. Plus a tree grep for `cc-model` over `crates/**`,
  `system-knowhow/**`, `.claude/**` and `scripts/**` returns nothing but this row
  and the alias itself. A fleet-wide "no recipe passes it" is unverifiable, so it
  is deliberately NOT part of the condition. Follow the two siblings below and
  ship the removal with a release notice whose action runs a workspace audit.
- **Sibling rows:** `lucidos spawn-thread --parent` and the `repo` alias on
  `run_coding_agent`, both registered on the same reasoning and retired together.
  The `sub` alias for `--relation child` is the contrast: permanent back-compat,
  deliberately untracked.
- **Status:** `removed` 2026-09-27. Four releases shipped after v0.39.2
  documented the rename. The removal carries the
  `spawn-thread-cc-model-removed` release notice and a `removed-flags` audit
  entry.

### `tailscale serve` pre-1.52 positional-syntax fallback

- **Added:** 2026-08-02
- **Lives in:** `crates/lucidos-app/src/mobile.rs` (`serve_arg_forms` returns
  `(current, legacy)`, `serve_run` runs the legacy form only on a
  `ServeAttemptError::FlagRejected` from the current one, and
  `both_serve_forms_failed` merges the two errors), pinned by
  `the_legacy_serve_form_is_the_pre_rework_syntax_without_bg`,
  `a_double_failure_keeps_the_legacy_reason_too`,
  `an_identical_double_failure_is_not_said_twice`,
  `a_syntax_rejection_is_told_apart_from_every_other_failure` and
  `a_rejected_flag_is_the_only_failure_that_asks_for_the_older_syntax`.
  `SERVE_CONFIGURE_TIMEOUT` / `supervise_serve` exist partly for it (the legacy
  form runs foreground on a CLI that still parses it), but the deadline is a
  general stall guard and stays behind. Why the flag asymmetry is correct:
  `docs/code-review-priors.md`.
- **Narrowed 2026-08-02:** the retry originally fired on ANY failure of the
  current form. On a modern CLI that made every unrelated failure collect the
  legacy attempt's "the CLI for serve and funnel has changed" and lead with it,
  which is how a run that was really waiting for a tailnet approval got reported
  as a syntax problem. It is now gated on `is_flag_rejection`, so a deadline, a
  cancel, or a daemon that is down never reaches it. That gate is part of the
  measure and is deleted with it.
- **Impermanent because:** The Expose button's real invocation is the flag form
  `serve --bg --https=443 <target>`, which every Tailscale CLI from the 1.52
  rework onward accepts. The positional `serve https / <target>` second attempt
  is there only for a Mac still on a pre-1.52 CLI. Unlike a persisted wire shape
  or an old event payload, an installed CLI gets upgraded, so the population
  this serves shrinks to zero on its own. It landed because the reverse
  hardcoding (positional only) is exactly what broke Expose once upstream
  removed that syntax, so a single hardcoded form is what we are avoiding.
- **Removal / resolution condition:** Once a pre-1.52 CLI is no longer worth
  supporting (1.52 is already the floor the README and
  `system-knowhow/remote-access.md` teach), drop the second tuple element so
  `serve_arg_forms` returns one `Vec<String>`, collapse the fallback branch in
  `serve_run` to a single `run_serve_attempt(...)?`, delete
  `both_serve_forms_failed`, `is_flag_rejection` and the
  `ServeAttemptError::FlagRejected` variant, and delete all five pinning tests.
  Verify on the oldest CLI still in scope: `tailscale serve --help` lists
  `--https` and `--bg`. Also drop the two-form table in `remote-access.md`
  § Route B, the paragraph on reporting both errors, the paragraph on the
  flag-parse gate, and the Expose troubleshooting row that points at it.
- **Status:** active

### The legacy `Error:`-prefix lift on a tool result

- **Added:** 2026-09-17 (registered by the project harden sweep; the lift itself
  predates this row)
- **Lives in:** `lift_legacy_string` and the `Ok` arm of `to_outcome`, both in
  `crates/lucidos-agents-api/src/engine/tools/mod.rs`. Six live call sites route
  through it:
  - the four plugin-tool arms in `engine/tools/plugins/mod.rs`: install, check
    updates, update, uninstall.
  - `handle_special_tool`'s result in `engine/agentic_loop_special_tool.rs`.
  - the same call in `engine/agentic_loop/run.rs`.
- **Impermanent because:** the typed `ToolOutcome` is the contract now. A failure
  is an `Err`, and the agentic loop persists that as `ToolResult.success`. These
  sites still return `Ok(String)` and let a prefix decide. The lift's own doc
  comment says it is one function so the convention can be retired in one place.
  That intention had no owner and no tracked trigger until this row.
- **It is still spreading, not shrinking.** Two sites now DEPEND on the prefix
  rather than merely tolerate it, and each says so at the site. The `glob_files`
  arm in `engine/tools/files.rs` returns `Ok("Error: …")` on purpose. So does
  `mcp_permission::denial_refusal`, whose refusal counts as a tool failure only
  because of the prefix. Both have to return a typed `Err` before the lift can go.
- **Removal / resolution condition:** No tool arm returns an `Ok(String)` whose
  value starts with `Error:`, and every failure path returns a typed `Err`.
  Verify by deleting `lift_legacy_string` and making `to_outcome` map `Ok(s)` to
  `Ok(s)` unconditionally. The engine suite must then pass with no tool reporting
  success on a failure. The two dependent sites move to a typed `Err` in the same
  change, and their prefix notes go with them.
- **Status:** removed 2026-12-28. An earlier change deleted the lift. `to_outcome`
  in `crates/lucidos-tools/src/engine/tools/mod.rs` maps `Ok` to `Ok`, and
  `scripts/lib/tool_outcome_guard.py` guards against its return.

### Legacy `data-theme` in app frames

- **Added:** 2026-09-28
- **Lives in:** `LEGACY_THEME_MODE_ATTRIBUTE` in
  `packages/lucidos-sdk/src/appearance.ts`, the `legacyThemeModeAttribute`
  boot option (`boot/appearanceBoot.ts`, set in `boot/iframe.ts`), and the
  second `setAttribute` in `ui.applyPreferences` (`ui.ts`). Tests: the
  "legacy data-theme attribute" cases in `boot/appearanceBoot.test.ts` and the
  `data-theme` asserts in `e2e/sdk-iframe-theme-all.spec.ts`, and the bundle asserts
  and module doc in `crates/lucidos-agents-api/src/api/sdk_prefs.rs`. App-facing
  sentence: `system-knowhow/js-sdk/setup.md` § Theme variables.
- **What it is:** the light/dark attribute became `data-theme-mode` when
  *look* became *theme* (`docs/plans/2026-09-27-look-becomes-theme.md`). App
  styles written before that select on `[data-theme="light"]`. An app frame
  therefore carries both attributes, so those apps keep their light styling.
  The shell carries only the new one.
- **Impermanent because:** it serves only app code written before the rename.
  The workspace audit flags `data-theme` in an app, so each workspace can move
  its apps across.
- **Removal condition:** three releases have shipped since the one carrying
  the audit check. Then delete the constant, the option, the second
  `setAttribute`, their tests and the js-sdk sentence. Keep the audit check.
- **Status:** `removed` 2026-10-01. v0.41.0 carried the audit check, and six
  releases followed it (v0.41.1 to v0.44.1). The constant, the boot option, the
  second `setAttribute`, their tests, the e2e and `sdk_prefs.rs` asserts and the
  js-sdk sentence are gone. The audit now reports `data-theme` as broken.

### Renamed appearance storage keys

- **Added:** 2026-09-28
- **Lives in:** `RENAMED_STORAGE_KEYS` in
  `packages/lucidos-sdk/src/appearance.ts` and `adoptRenamedStorageKeys` in
  `boot/appearanceBoot.ts` (shell only). Tests: the "storage keys renamed with
  the theme rename" cases in `boot/appearanceBoot.test.ts`. The seed comment on
  `'lucidos-theme'` in `crates/lucidos-app/src/utils/workspaceStorage.ts` points
  here too.
- **What it is:** the shell's first paint reads localStorage alone, before any
  preference arrives. The theme rename gave three keys new names. The shell's
  boot script moves each old value to its new name once. So the first launch
  after the upgrade paints the user's choice, not a default frame.
- **Impermanent because:** only a device that has not launched since the
  rename still holds an old key, and one launch moves it.
- **Removal condition:** three releases have shipped since the rename. Then
  delete the list, the function, its boot option and its tests, and drop the
  seed comment in `workspaceStorage.ts` (the seed itself stays). A device that
  skipped all three paints one default frame, then its preferences load.
- **Status:** `removed` 2026-10-01. v0.41.0 carried the rename, and six
  releases followed it (v0.41.1 to v0.44.1). The list, the function, its boot
  option, its tests and the seed comment are gone; the seed stays.

### Legacy `data/looks/` folder

- **Added:** 2026-09-28
- **Lives in:** `current_data_path` in `engine/tools/plugins/registry.rs`,
  which reads `LEGACY_THEMES_DIR` from
  `crates/lucidos-core/src/core/themes/mod.rs`. The plugin refusal hint for a
  `looks/` folder (`core/plugins.rs`, `UnexpectedTopLevelEntry`) reads the same
  constant and stays for good.
- **What it is:** workspace themes lived in `data/looks/` before *look* became
  *theme*, and a startup move carried each file into `data/themes/`. A plugin
  installed before the rename still records `looks/<id>.json`, so
  `current_data_path` maps that record to `themes/`, and uninstall and update
  find the file.
- **Impermanent because:** only a plugin install record written before the
  rename carries a `looks/` path.
- **Removal condition:** no workspace holds a `PluginInstalled` record with a
  `looks/` path, which the workspace audit can check per workspace. Then delete
  `current_data_path` and its call. Keep the plugin hint, which costs one match
  arm and tells a plugin author what to rename.
- **History:** the startup move itself (`adopt_legacy_themes_dir`, its halves,
  `commit_data_paths_moved`, the startup call and five tests) was removed
  2026-10-01. Its condition was three releases since the rename: v0.41.0
  carried it, and v0.41.1 to v0.44.1 followed.
- **Status:** removed 2026-10-05. The workspace audit found no
  `PluginInstalled` record with a `looks/` path in any workspace database on the
  maintainer's machine. `current_data_path`, its call and its test are gone. The
  plugin hint stays.

### Defensive double-write of tables into `init_schema`

- **Added:** 2026-09-29 (registered by the /harden-project sweep; the measure
  landed 2026-05-17)
- **Lives in:** the `CREATE TABLE` / `CREATE INDEX` bodies of the `init_schema`
  functions in `core/store/mod.rs` (`EventStore::init_schema`),
  `core/credentials.rs`, `core/devices.rs`, `core/pinned_apps.rs`,
  `core/preferences.rs`, `runtime/browser/mod.rs`, `scheduler/notifications.rs`
  and `scheduler/push.rs`. Each carries a "defensive double-write" comment.
- **Impermanent because:** the same DDL moved to
  `migrations/20260517160627_consolidate_init_schema_tables.sql`, the canonical
  home. The bodies stayed so an install booting a pre-migration build still came
  up.
- **Removal / resolution condition:** one release cycle after the migration
  shipped. It first shipped in v0.26.4, and more than thirty releases have
  followed, so the condition is met. Then:
  - Delete the duplicated DDL from each site.
  - Keep any non-DDL work an `init_schema` does.
  - **Never edit the migration file**, its header included. sqlx checksums the
    whole file, comments too, so an edit stops every workspace that applied it
    from booting. A fresh database cannot catch that.
  - Verify with `make test` and a fresh-database boot (`./scripts/e2e-api.sh`),
    since migrations must then create every table on their own.
- **Status:** removed 2026-09-30. Every body was DDL the migration already runs,
  so each function and its call went. `populate_memory` now runs the migrations
  itself. The migration header still names the bodies, and stays unedited.

### `lucidos successor spawn` as an alias of `start`

- **Added:** 2026-10-23
- **Lives in:** `crates/lucidos-cli/src/main.rs`, the `#[command(alias = "spawn")]`
  on `SuccessorCmd::Start`.
- **Impermanent because:** a handoff now starts a *successor session* in the
  same thread, so the subcommand is `start`. Repository flows, skills and
  running sessions written before the rename still call `spawn`, and a removed
  subcommand fails them with an unknown-command error.
- **Removal / resolution condition:** two releases have shipped since the
  rename, and `rg -n 'successor spawn'` over this tree finds no instruction
  outside `docs/plans/`, `docs/adr/` and `CHANGELOG.md`. Then delete the alias,
  and the sentence naming it in `system-knowhow/lucidos-cli.md`.
- **Status:** removed 2026-10-27. v0.51.0, v0.52.0 and v0.52.1 all carry the
  rename, and the search found only this row. The alias and its sentence went,
  and `docs/generated/agent-surface.json` was regenerated without it.

### Older homes keep their private entries in place

- **Added:** 2026-11-10
- **Lives in:** `lucidos_home::private::entry_in` and `legacy_entries`
  (`crates/lucidos-home/src/private.rs`), `lucidos_private_entry_in` in
  `scripts/lib/storage_root.sh`, and its byte-identical copy in
  `scripts/lib/service.sh`.
- **What it is:** a home an older release used keeps its secrets and control
  files directly in `~/.lucidos`, and new binaries resolve each one there.
  Only a fresh home uses `~/.lucidos/private` (ADR 0645). The agent sandbox
  denies the old names one by one, from `legacy_entries`.
- **Impermanent because:** a shipped binary opens the old paths and cannot be
  patched. An engine re-adopted across an upgrade (ADR 0461), a CLI it
  spawned, or a dev worktree built from an older branch all do. A move with
  links broke them: the engine socket guard refuses a linked `run`, and the
  `network.toml` writer renames a file over its link. So nothing moves until
  no such binary can run.
- **Removal / resolution condition:** two releases have shipped carrying
  `entry_in`, so every binary a switch can re-adopt resolves both places. Then
  add a move without links: each old entry renames into the subtree under its
  lock, and `entry_in` finds it there by rule 2. Keep `legacy_entries` in the
  sandbox's deny list until the move has run on the machine.
- **Status:** active

### Peer auth kept while adopted engines run

- **Added:** 2026-11-10
- **Lives in:** `SuperuserAuth::PeerForAdoptedEngines` and `pg_ident_conf` /
  `os_user_name` in `crates/lucidos-gateway-storage/src/postgres.rs`, chosen by
  `GatewayState::superuser_auth` in `server.rs`.
- **What it is:** the bundled cluster's superuser signs in by password
  (ADR 0645). While another workspace runs an engine the gateway adopted, the
  cluster keeps the previous release's peer rule for the superuser instead.
- **Impermanent because:** an adopted engine got its database URL from an
  older gateway image, which handed it no password. Dropping peer auth under
  it would fail each new connection, and sqlx recycles its pool within about
  30 minutes. The rule exists only for engines of a release before this one.
- **Removal / resolution condition:** two releases have shipped carrying the
  password. Then delete the variant, the ident helpers and
  `superuser_auth`, and pass `Password` alone. An engine that outlived two
  switches loses new connections once, until its next restart.
- **Status:** removed (2026-11-16). ADR 0720 removes the peer variant, ident
  helpers and adoption tracking because a later peer downgrade would expose the
  superuser to already-running agents. Bundled authentication remains password-only;
  older passwordless engines need the owner's Switch action for new connections.
### Old relay user header

- **Added:** 2026-11-11
- **Lives in:** `LEGACY_HEADER_RELAY_OPERATOR`, its signature header and
  `LEGACY_OPERATOR_BINDING` in `crates/lucidos-gateway/src/relay.rs`, read by
  `signed_user` and sent by `signed_claim_headers`; the strip list
  `RELAY_USER_HEADERS`.
- **Impermanent because:** the user rename (ADR 0655) renamed the relay header
  to `x-lucidos-relay-user`. A gateway older than that sends and reads only the
  old pair, and two machines never update at once.
- **Removal / resolution condition:** two releases have shipped since the
  rename, so every supported gateway sends and reads the new pair. Then delete
  the legacy constants, the second entry in `signed_user`, the legacy pair in
  `signed_claim_headers`, and the tests
  `an_older_a_with_the_operator_header_still_names_its_user` and
  `a_new_a_also_signs_the_operator_header_for_an_older_b`.
- **Status:** removed 2026-12-28. The rename shipped in v0.59.1, and many
  releases followed. A gateway on v0.58.0 or older is still served, but its
  user is no longer recorded.
- **Investigation:** none.

### Raw browser origin

- **Added:** 2026-12-26
- **Lives in:** `raw_same_origin` in
  `crates/lucidos-content/src/core/oauth_callback.rs`, read by
  `BrowserContext::of_request`.
- **Impermanent because:** the *browser origin* now reaches the engine under a
  gateway stamp (ADR 0941). A gateway older than that sends only the raw
  `Origin`, and an engine with no stamp key cannot verify the stamp. Without the
  fallback, both would lose the direct https path that works today.
- **Removal / resolution condition:** both of these hold.
  - Two releases have shipped since ADR 0941, so every supported gateway stamps
    the origin.
  - No engine runs without a stamp key: `Hop::stamp_key` in
    `crates/lucidos-gateway/src/proxy.rs` is no longer an `Option`.

  Then delete `raw_same_origin` and the test
  `a_raw_origin_counts_only_from_one_same_origin_browser_request`.
- **Status:** `active`.
- **Investigation:** none.

### SDK threadPeople alias

- **Added:** 2026-11-11
- **Lives in:** `people` in `packages/lucidos-sdk/src/threadUsers.ts`, which also names
  the caller `person`, and its entry in `packages/lucidos-sdk/src/threads.ts`.
- **Impermanent because:** the user rename (ADR 0655) made
  `lucidos.threads.users` the name. Apps users wrote call
  `lucidos.threads.people`, and they are not ours to migrate.
- **Removal / resolution condition:** two releases have shipped with the
  deprecation in `system-knowhow/js-sdk.md`, and `rg -n 'threads\.people'`
  over `system-knowhow/` and the shipped apps finds only the deprecation line. Then delete the
  alias and its sentence in `system-knowhow/js-sdk.md`.
- **Status:** removed 2026-12-28. The deprecation shipped in v0.59.1, and many
  releases followed. The workspace audit finds apps that still call it.
- **Investigation:** none.

### User rename wire aliases

- **Added:** 2026-11-11
- **Lives in:** the legacy user HTTP routes in gateway `users_api.rs`,
  engine `api/users.rs` and `api/gateway_signals.rs`.
  The gateway signal constant `ENGINE_USERS_CHANGED_PATH` lives in `users_api.rs`.
  Snapshot fallback lives in `gateway_users.rs`; gateway device and pairing
  adapters live in `auth_api.rs`.
  Browser adapters live in `api/client/control.ts`, `api/client/gatewayUsersCompat.ts` and `api/client/pairing.ts`.
- **Impermanent because:** gateways, engines and remote workspace frontends
  update independently. The rename must preserve identity and pairing choices
  while either endpoint speaks the preceding wire contract (ADR 0655).
- **Removal / resolution condition:** two releases have shipped after the
  rename, and every supported gateway and engine uses the new contract.
  Switch `ENGINE_USERS_CHANGED_PATH` to `/api/v1/users/changed` before removing engine aliases.
  Remove the legacy HTTP routes, snapshot and browser fallbacks, old response
  fields and query names together with their compatibility tests.
- **Status:** `active`.
- **Investigation:** none.

---

### `lucidos ask-owner-approval`, the retired spelling of `ask-permission`

- **Added:** 2026-11-14
- **Lives in:** the `alias` on `Command::AskPermission` in
  `crates/lucidos-cli/src/main.rs` and its test
  `the_retired_ask_spelling_still_parses_and_is_hidden`. Also the
  `crates/lucidos-cli/src/main.rs` and `docs/generated/agent-surface.json`
  rows of `docs/retired-term-exceptions.tsv`. Two sentences name the alias:
  the end of § "`lucidos ask-permission`" in `system-knowhow/lucidos-cli.md`,
  and the end of the retired term's entry in `docs/glossary.md`.
- **What it is:** ADR 0688 renamed the command. A Claude Code or Codex session
  resumed across the switch keeps the system prompt it started with, so it
  still runs the old name. The hidden alias runs `ask-permission` for it.
- **Impermanent because:** only a session started before the rename knows the
  old name. No shipped prompt or help text teaches it. The two sentences above
  only name it as retired.
- **Removal condition:** the next tagged release after the one that ships ADR
  0688. Then delete the alias, its test, both exceptions rows and the two
  sentences. Run `./scripts/codegen.sh`, and confirm
  `./scripts/check-retired-terms.sh` still passes.
- **Status:** removed 2026-12-28. The rename shipped in v0.59.1, and many releases
  followed.

### The retired automation-pause aliases for Hold

- **Added:** 2026-11-23
- **Lives in:** the retired `/api/v1/threads/:thread_id/automation-pause` route in
  `crates/lucidos-agents-api/src/api/threads/mod.rs` and its rows in
  `app_reach_policy.rs` and `mutating_gate_tests.rs`, plus the
  `pause-automation` alias on `lucidos threads hold` in
  `crates/lucidos-cli/src/main.rs`.
- **What it is:** Hold replaced the retired automation pause. The old route and CLI
  name still reach Hold, so a session prompt or script written before the
  rename keeps working.
- **Impermanent because:** only callers written against the old names use
  them. The engine's own prompts already say `lucidos threads hold`.
- **Removal condition:** the first release after the one that shipped Hold.
  Then a grep for the two retired names over `crates` and `system-knowhow`
  should return only these alias sites. Delete them and flip this row.
- **Status:** removed 2026-12-28. Hold shipped in v0.59.1, and many releases
  followed.

### The retired `lucidos ask-user-question` command

- **Added:** 2026-12-15
- **Lives in:** `Command::RetiredAskUserQuestion` and its test in
  `crates/lucidos-cli/src/main.rs`, with the CLI surface generated by codegen.
- **What it is:** A hidden command that refuses with the new usage. It refuses
  `--help` too, so an older producer's capability probe fails before it
  records a proposal it cannot ask about.
- **Impermanent because:** Scripts and agent sessions written before
  [ADR 0902](adr/0902-prepared-question-cards.md) may still name it. New
  instructions teach only `lucidos prepare-question` and the native tool.
- **Removal condition:** The next tagged release after the one that ships
  ADR 0902. Delete the command, its test and its retired-term exceptions,
  then run `./scripts/codegen.sh` and `./scripts/check-retired-terms.sh`.
  The native hook and HTTP route keep their names.
- **Status:** removed 2026-12-28. ADR 0902 shipped in v0.69.0, and v0.70.0
  followed.

## 4. Open investigations (parents)

An investigation is the *reason* a measure exists, not a measure itself — so it has
no "Lives in" site of its own. Measures in the sections above reference an
investigation by its id. The payoff: **closing an investigation surfaces every
measure now eligible for removal** — search this file for the id to find them all.

### `ios-pwa-blackout` — iOS PWA black-screen / silent content-process kill

- **Opened:** 2026-05-18
- **Lives in:** n/a (investigation)
- **Impermanent because:** An investigation closes once its question is answered.
  iOS Safari/WKWebView in standalone PWA mode intermittently kills the content
  process (or resumes to a black screen) without firing `pagehide`/`beforeunload`,
  so the failure is invisible to ordinary lifecycle hooks. The diagnostics built to
  chase it (see measures below) exist only until the cause is understood and fixed.
- **Removal / resolution condition:** Root cause identified and fixed, confirmed by
  the absence of fresh `kind:"likely_crash"` breadcrumbs (and no new black-screen
  reports) over a representative iOS-PWA usage window. On close, flip every measure
  tagged `Investigation: ios-pwa-blackout` to `removed` per its own removal steps.
- **Resolved:** 2026-06-30 — two distinct symptoms, both answered. (1) The
  blank-body half is compositor **paint loss** (DB has the data; JS renders fine;
  only the WKWebView layer texture is stale), root-caused by the render probe
  (24/24 `content-present`) and fixed by the repaint-escalation campaign
  (`forceIOSRepaint` scroll-nudge + forced layout read, extended burst tail,
  settle re-burst, deep-link-claim deferral — 2026-06-27→06-30). (2) The
  black-screen / content-process-kill half is quiet: **0** `kind:"likely_crash"`
  in both live workspaces across their full multi-week log spans; the only one
  anywhere is a single `dev` hit dated 2026-06-15, predating the fixes. **The
  diagnostics are RETAINED, not removed** (see the two measures above) — judged
  reusable client-stability tooling rather than blackout-only dead weight, so this
  close deviates from the original "delete the modules" step.
- **Status:** resolved (2026-06-30)
- **Recurrence:** the same paint loss surfaced on the packaged Mac app, which is
  WKWebView. The root cause here stands; what was missing was coverage, because
  every recovery lever was gated on iOS. See `webkit-desktop-blank-thread` below.
- **Measures referencing this investigation:** iOS-PWA liveness diagnostic (§1),
  Thread-render blank-body probe (§1) — both resolved 2026-06-30, code retained.

### `ios-keyboard-reveal-placement`: the focused field lands somewhere different each time

- **Opened:** 2026-09-19
- **Lives in:** n/a (investigation)
- **Impermanent because:** an investigation closes once its question is
  answered. Tapping a field on a mobile form scrolls it clear of the keyboard
  on some opens. On others it leaves the field under the accessory bar, or
  parks it too high. Research named the mechanism: iOS reveals a focused field
  by scrolling its nearest scrollable ancestor, and offsets the whole viewport
  when that ancestor cannot scroll far enough.

  Two further facts make our own arithmetic unreliable. The layout viewport
  slides with the visual one on WebKit, and iOS 26 reports
  `visualViewport.height` and `offsetTop` wrongly after a keyboard open.
  Sources and the reasoning:
  `docs/plans/2026-09-19-the-keyboard-reveal-stops-fighting-ios.md`.
- **Removal / resolution condition:** the reveal places the field clear of the
  keyboard and its accessory bar on every open. Confirmed across a
  representative run of mobile forms on a real device. The probe's own lines
  are the evidence: a
  settled episode reports `want: null`, and reports `vvOffsetTop: 0` with
  `pageScrollY: 0`, which says iOS scrolled the container rather than the
  viewport.
- **Status:** open
- **Measures referencing this investigation:** Focused-field reveal probe (§1).

### `webkit-desktop-blank-thread`: a thread opens blank in the packaged Mac app

- **Opened:** 2026-08-26
- **Lives in:** n/a (investigation)
- **Impermanent because:** an investigation closes once its question is
  answered. A thread opens with an empty transcript in the packaged macOS app,
  around three opens in ten, and the content appears on the first scroll. The
  title, the up chevron and the composer all draw, so the transcript is in the
  DOM and scrollable. That is the signature `ios-pwa-blackout` closed on, which
  is WebKit serving a stale layer texture. The fix widened every repaint gate
  from iOS to the engine
  (`docs/plans/2026-08-26-the-repaint-recovery-covers-every-webkit-client.md`).
- **Removal / resolution condition:** no blank open over a representative usage
  window, on a packaged build carrying the widened gate. If one DOES survive,
  the widened probe's class decides the next move. A `content-present` line
  means the nudge needs escalating on this surface. Any render-side class moves
  the hunt back into the store.
- **Status:** open
- **Measures referencing this investigation:** The render probe's WebKit
  surface (§1).

### `notification-cold-open-loading`: a notification opens on a skeleton

- **Opened:** 2026-11-15
- **Lives in:** n/a (investigation)
- **Impermanent because:** an investigation closes once its question is
  answered. An iOS PWA notification open can stay on the transcript skeleton
  until the user reloads. One case was restore admission's device storage
  step, fixed by retiring a stalled connection
  (`docs/plans/2026-11-15-phone-notification-recovery-and-thread-cost.md`).
  Another case left no admission or request trace.
- **Removal / resolution condition:** every stuck open over a representative
  iOS-PWA usage window is attributed by a `class=target-absent` line, and each
  named owner is fixed. Record build, device, cold-notification opens, admission completion and
  observed outcomes in an audit before closing; an empty log does not suffice.
- **Status:** open
- **Measures referencing this investigation:** The render probe's absent-target
  report (§1); Device storage release log (§1).

### `cc-reasoning-dormant` — CC coding-agent "Thinking" step shows nothing

- **Opened:** 2026-06-30 (root cause corrected 2026-07-02 — it is NOT
  Vertex-specific; the entry was formerly `cc-reasoning-dormant-on-vertex`).
  Scope narrowed 2026-07-07: **Claude Code only.** The Codex half of the same
  feature is live — codex's default `model_reasoning_summary` emits no
  reasoning notifications, so both Codex drivers now request `detailed`
  (`CODEX_REASONING_SUMMARY`, `crates/lucidos-agent-codex/src/codex.rs`) and Codex threads stream
  reasoning summaries into `CodingAgentThoughtStreamed`.
- **Lives in:** n/a (investigation). The feature code is correct and stays — the
  `CodingAgentThoughtStreamed` capture in
  `crates/lucidos-agent-claude-code/src/parse.rs` (`stream_event` arm) and
  the timeline render. Nothing here is a removable crutch; the paired parser
  field-name correction (`delta.text` → `delta.thinking`) is a permanent fix.
- **Impermanent because:** The `CodingAgentThoughtStreamed` feature (surface the
  model's reasoning as a live "Thinking" step instead of a frozen "Working", per
  `docs/plans/2026-06-25-surface-coding-agent-reasoning-in-timeline.md`) is wired
  end-to-end but produces **zero events** for the current models. Anthropic's
  `thinking.display` defaults to `"omitted"` on every current model: Fable 5.1
  and 5, Opus 4.7 through 5.5, Sonnet 5 and 5.5. Opus 5.5 and Sonnet 5.5 are
  the family default rather than a fresh measurement. So thinking blocks stream with
  EMPTY text (encrypted signature only) and no `thinking_delta` arrives. **Opus 5 does not
  resolve it** — re-checked 2026-07-25 against Opus 5 specifically, not CC in
  aggregate: the dev workspace has 15 CC threads whose selected model is
  `claude-opus-5*`, carrying 955 `CodingAgentTextStreamed` events and **zero**
  `CodingAgentThoughtStreamed`. That is the expected result, because the block is
  upstream Claude Code's headless `stream-json` path and is model-independent — so
  no future model is expected to resolve it either. (Every thought event on record
  in that workspace is Codex.) **This is NOT Vertex-specific** — the original heading
  and premise were wrong. Verified empirically 2026-07-02 by driving the `claude`
  CLI on the **first-party Anthropic API** (`CLAUDE_CONFIG_DIR=~/.claude-personal`,
  Claude Max subscription): the headless `--output-format stream-json` stream
  carried one `signature_delta` and **zero** `thinking_delta`, identical to Vertex,
  both WITH and WITHOUT `--thinking-display summarized`. Two compounding reasons it
  stays empty: (1) the raw chain of thought is never returned for these models — a
  `"summarized"` display yields a summary at most, never the real reasoning; and
  (2) even that summary does not come through Claude Code's headless `stream-json`
  path (upstream CC limitation — GitHub anthropics/claude-code#7840, #56356,
  #49708). Orchestrators that call the Anthropic API *directly* can set
  `thinking.display: "summarized"` and get the summary; Lucidos drives the CC CLI,
  which drops it — so **switching CC's provider does NOT fix this**. A
  hoped-temporary limitation, not a permanent design choice — hence an
  investigation, not an "accepted non-bug" (which would be OUT).
- **Companion fix (2026-07-02):** because the reasoning text can't be surfaced, a
  backend-independent `REASONING_NOT_VISIBLE_RULE` was added to the coding-agent
  system prompt (`engine/agent_session/prompts.rs`, injected at the shared
  `append_backend_rules` chokepoint) telling the agent its reasoning is not shown,
  so it must put user-facing content (draft copy, the options behind a question) in
  a visible message rather than referencing invisible reasoning. This does not
  surface the reasoning; it stops the agent from *relying* on the invisible channel
  for must-see content — the real "Caption copy: do the six lines above work?" card
  whose six lines never appeared.
- **Removal / resolution condition:** When a CC turn actually lands non-empty
  `CodingAgentThoughtStreamed` events in the events table — i.e. Claude Code starts
  forwarding summarized thinking through the headless `stream-json` path (re-test:
  run a CC turn with a heavy-reasoning prompt and confirm non-empty events). On
  resolution, drop this investigation and the "dormant" notes in
  `system-knowhow/coding-agent-events.md` and the `claude_code_parse.rs` comment.
  The `REASONING_NOT_VISIBLE_RULE` companion is a permanent behavioral guard and
  stays regardless. The deferred alternative — an engine-driven elapsed
  "Thinking… (Ns)" indicator that needs no reasoning text — remains the fallback if
  CC never surfaces it.
- **Progress notes are a separate channel.** On a session that shows notes (§ 1),
  an always-thinking model's notes arrive as `thinking` text. They render as the
  agent's messages, not as `CodingAgentThoughtStreamed`. They are notes, never
  reasoning.
- **Status:** resolved 2026-10-31 as notes only. Claude Code 2.1.311 asks for
  `thinking.display: "updates"` on every provider, so an always-thinking model's
  notes arrive and render as messages (ADR 0605). The real reasoning never comes
  back, and the engine-driven elapsed "Thinking" indicator stays the fallback if
  wanted.
- **Measures referencing this investigation:** none (both the parser field-name
  correction and the `REASONING_NOT_VISIBLE_RULE` companion are permanent fixes,
  not removable measures).

### `click-lag` — button/drawer clicks slow to register (dev workspace)

- **Opened:** 2026-06-24 (registered 2026-06-29 by the nightly harden sweep)
- **Lives in:** n/a (investigation)
- **Impermanent because:** An investigation closes once its question is answered.
  Button and drawer clicks intermittently feel slow to register in the dev
  workspace; the cause — a main-thread blocker (long JS re-render, forced layout,
  or paint loss) — is not yet pinned. The probe built to chase it (see measure
  below) exists only until the cause is understood and fixed.
- **Removal / resolution condition:** Root cause identified and fixed, confirmed by
  the absence of fresh threshold-crossing `[perf-probe]` lines during normal
  dev-workspace interaction. On close, flip every measure tagged
  `Investigation: click-lag` to `removed` per its own removal steps.
- **Resolved:** 2026-06-30 — retired without a pinned root cause: the lag is no
  longer perceived in normal use. The `[perf-probe]` is console-only (never posted
  to the engine), so there is no server-side signal to confirm against — the close
  rests on the absence of the symptom. **The probe is RETAINED, not removed** (see
  the measure above): it is fully general perf instrumentation, kept permanently
  registered (silent below its thresholds) as debug tooling, so this close
  deviates from the original "delete the module" step.
- **Status:** resolved (2026-06-30)
- **Measures referencing this investigation:** Click-lag main-thread blocker probe
  (§1) — resolved 2026-06-30, code retained as permanent debug tooling.

### `model-tool-call-as-text` — model emits tool calls as inline XML text

- **Opened:** 2026-06-30
- **Lives in:** n/a (investigation)
- **Impermanent because:** An investigation closes once its question is answered.
  The chat model intermittently emits a tool call as its training-time XML
  serialization — `<invoke name="...">...</invoke>` or the
  `<ask_user_question>...</ask_user_question>` special case — as plain *text* in
  the content channel instead of as a structured `tool_use` block. Confirmed to be
  a model-side leak, not an engine parse/priming bug (the Vertex SSE parser keeps
  text and tool_use strictly separate; history reconstruction is structured). The
  repairs that tolerate it (see measures) exist only until the model stops doing
  it.
- **Removal / resolution condition:** When a sampled batch of chat turns shows no
  `<invoke name=` / `<ask_user_question` substrings in persisted `TextStreamed` /
  `ResponseGenerated` with the repairs disabled. On close, flip every measure
  tagged `Investigation: model-tool-call-as-text` to `removed` per its own removal
  steps.
- **Status:** open
- **Measures referencing this investigation:** Inline tool-call XML repair (§2),
  Inline `ask_user_question` XML repair (§2).

### `model-escapes-tool-arg-text`: model HTML-entity-escapes tool-argument text

- **Opened:** 2026-08-09
- **Lives in:** n/a (investigation)
- **Impermanent because:** An investigation closes once its question is
  answered. The chat model intermittently HTML-entity-escapes text it places in
  a tool argument (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&#39;`), per-field and
  per-turn rather than consistently: one turn created seven trigger groups with
  `&amp;` in their names while a later turn renamed the same groups cleanly.
  Confirmed model-side, not an engine escape (see the measure for the full
  bisection). Sibling in spirit to `model-tool-call-as-text`, but a distinct
  question: that one is the model choosing the wrong *channel* for a tool call,
  this one is the model corrupting the *payload* of a correctly-structured one,
  so closing either says nothing about the other.
- **Open question this still owes an answer to:** whether the same escaping
  reaches tools we do not own. The Claude Code path shows the identical shape in
  `CodingAgentToolCalled` args going back to 2026-03-18, including mangled Rust
  generics (`impl.*From&lt;&amp;str&gt;` as a Grep pattern). Those calls execute
  inside CC's own process against CC's Grep/Edit, so Lucidos cannot intercept
  them and must not rewrite the record (it would make our event disagree with
  what CC actually ran). If the escaping is one model behavior, closing this
  investigation should be able to cite clean CC tool calls too.
- **Removal / resolution condition:** When a sampled batch of chat tool calls,
  taken with the repair disabled and counted over calls whose plain-text
  arguments actually contain one of `& < > " '`, shows no entity forms. On
  close, flip every measure tagged
  `Investigation: model-escapes-tool-arg-text` to `removed` per its own removal
  steps.
- **Status:** open
- **Measures referencing this investigation:** HTML entities in tool-argument
  text (§2).

### `prompt-cache-first-of-turn-miss`: the first Claude call of a turn reads no cache

- **Opened:** 2026-08-17
- **Lives in:** n/a (investigation)
- **Impermanent because:** An investigation closes once its question is
  answered. Across 578k `ContextCaptured` rows in the `dev` workspace, mid-turn
  Claude calls read cache 99.3-99.4% of the time and write ~2.1k tokens. The
  FIRST call of a turn reads NOTHING in ~47% of cases and writes ~67.5k. It
  holds even when the previous call was seconds earlier on the same thread: at a
  matched sub-30s gap, first-of-turn misses 28.6% against mid-turn 0.6%.
- **What the data already ruled out** (do not re-investigate): tool count, model
  id, elapsed time, concurrent-thread eviction, and `frontend_origin`. Section
  composition too: in 1,029 zero-read cases both cached blocks were
  byte-identical in declared size to the previous call. The 30s
  `pool_idle_timeout` is a second-order effect and cannot be the mechanism, per
  the matched-gap number.
- **The CURRENT TIME stamp is NO LONGER ruled out, and is now fixed.** The
  size evidence above was the reason it was cleared, and equal counts
  are not equal content: the wire probe caught a boundary where `system_bytes`
  held constant while `system_hash` moved, which is a fixed-width field
  changing. That is a PARTIAL read (tools survived, system did not), so it is a
  different failure from the all-or-nothing zero this entry tracks. Fixed by ADR
  0084. Re-measure before attributing any remaining zero-read case.
- **The 30-day measurement split the boundary write into three causes.**
  `data/artifacts/context-economics-investigation.md` in the `dev` workspace,
  over 19,254 `ContextCaptured` rows and 94 paired probe lines. The clock takes
  about a third and is fixed. The messages[0] rotation takes about a half,
  measured changing at 94.3% of 1,115 boundaries, and ADR 0085 removes it.
- **The ~9,200 unmatched tools tokens are RETIRED, and were never real.** ADR
  0088 and
  `docs/investigations/2026-08-18-tools-array-and-system-prompt-economics.md`
  show two arithmetic artifacts behind them. The 22,659 they came from is a
  bucket mean over 36.7% zeros. The non-zero reads in that same bucket average
  35,581, which is ABOVE the tier. The $0.058 came from a three-way residual of
  the boundary write. Do not re-derive it.
- **Reads are all-or-nothing**, now measured rather than asserted. Over 30 days
  and 1,423 boundaries, ZERO reads landed between nothing and the full tools
  tier. Each engine build reads one exact value, low equal to high. So this is
  a lookup that never matched, not a prefix that diverged partway.
- **The live question is the size of the zero-read population.** It is 56.8%
  over 30 days and 58.6% over 7, against the ~47% recorded above over all 578k
  rows. Name the window whenever you quote it. Whichever window, the tools
  array those boundaries failed to match is byte-identical on every thread and
  every workspace of that build.
- **The structural fact that shapes the search:** the tools array and the system
  prompt are built once per turn in `engine::chat::process::run` and handed to
  `run_agentic_loop` frozen. So the cached prefix cannot move mid-turn, and is
  rebuilt from scratch between turns, which is exactly where the miss lives.
- **The retired Vertex relay is RULED OUT** (probes on 2026-10-23, in
  `data/artifacts/token-cost/vertex-relay-cache-miss-probes.md` in the `dev`
  workspace). Byte-identical bodies hit every time, through the relay and
  direct, on `eu` and `global`. The keep-alive side finding that suggested the
  relay compared bodies that were not identical: each changed `max_tokens`.
- **Vertex keys its cache pools on `max_tokens`.** Change only `max_tokens` and
  a call misses a prefix written seconds earlier: 9 of 33 on `global`, 2 of 11
  on `eu`, for Opus 5.5 and Sonnet 5.5, thinking on or off. Whitespace, metadata,
  message text, beta set, effort and the session header moved nothing. This is
  upstream behaviour. It does not explain Claude Code or the Lucidos Agent:
  both send one fixed `max_tokens` on every call.
- **The `eu` endpoint drops identical prefixes in bursts; `global` did not.**
  Identical bodies missed 15 of 174 calls on `eu` and 0 of 148 on `global`. One
  run missed 11 of 11, and its rerun was clean. A Vertex session reaches the
  region its own environment names, which need not match the engine's
  `vertex_region`.
- **The Claude gateway did not fix it.** Claude Code in `dev` now runs on the
  gateway, whose call ids still start `msg_vrtx_`, so Vertex serves it. Opus
  first-of-turn calls read zero in 22.6% of 292 turns before the gateway
  landed, and in 17.4% of 850 after (10 days to 2026-10-23). Mid-turn stays
  near 1.3%.
- **Removal / resolution condition:** The cause is identified, and either fixed
  or attributed to Anthropic with evidence. The discriminator is two consecutive
  calls on one thread whose `[CacheProbe]` prefix hashes are identical while the
  second reads zero. That puts the miss upstream. Differing hashes name the
  segment we changed, and the bug is ours. On close, flip every measure tagged
  `Investigation: prompt-cache-first-of-turn-miss` to `removed` per its own
  removal steps.
- **Claude Code's probe is gone (2026-10-31).** It rode on the retired Vertex relay,
  which Claude Code 2.1.311 made unneeded, and logged nothing on the `gateway`
  route. A new probe would sit at a layer every route passes through.
- **Status:** open
- **Measures referencing this investigation:** Prompt-cache wire probe (§1).
  Claude Code prompt-cache probe (retired Vertex relay) (§1) was removed.

### `follow-ride-lands-short`: the ride's own write comes to rest short of the edge

- **Opened:** 2026-09-19
- **Lives in:** n/a (investigation)
- **Impermanent because:** an investigation closes once its question is
  answered. The *standing follow* writes `scrollTop = liveEdgeTop` from its
  growth round, measured inside the ResizeObserver callback after layout. On
  the iOS PWA the container is sometimes found short of that edge a frame
  later, with nothing having moved it.

  WebKit is the suspect rather than the conclusion. This transcript already
  carries a permanent compositor layer and a repaint burst for the same engine
  deferring updates (`utils/webkitRepaint.ts`). None of the three reports
  reproduced on desktop.

  Three candidates are open, and the numbers below tell them apart. The extent
  settles after the callback. The write is clamped against a stale extent.
  Something else moves the container with no event behind it. Reasoning and
  the event history the third report came with:
  `docs/plans/2026-09-19-a-carrying-ride-verifies-its-own-landing.md`.
- **Removal / resolution condition:** the cause is identified, and either fixed
  or attributed to WebKit with evidence. The discriminator is the
  `[Client/follow] short` line's own numbers across a representative iOS-PWA
  window. A `short` that tracks a turn's growth points at the extent settling
  late. A constant one points at a fixed band, which names a layout. A recorded audit may instead verify ADR 0222 by exercising growing turns
  and recording successful landings, build, device and sample count. Silence alone
  does not close this investigation. On close, flip every measure tagged
  `Investigation: follow-ride-lands-short` to `removed` per its own removal
  steps.
- **Status:** open
- **Measures referencing this investigation:** The ride says when its own write
  landed short (§1).

### `app-frame-escape-hatches`: an isolated app reaches neither an uncovered endpoint nor its own storage

- **Opened:** 2026-09-20
- **Lives in:** n/a (investigation)
- **Impermanent because:** an investigation closes once its question is
  answered. ADR 0227 gave an app frame an opaque origin, which took two things
  away and put nothing in their place.

  An app that needs an endpoint no SDK method covers had one answer,
  `fetch(lucidos.apiUrl('/<suffix>'))`, and CORS now refuses it. That is not a
  hypothetical: an app in this workspace reads `/trigger-groups`, for which
  there is no SDK namespace, and another reads `/models`.

  An app that wants to remember a setting had `localStorage`, which now throws.
  `lucidos.data` replaces it for app state, but is workspace-wide and
  asynchronous. So a per-device value has no home at all: a sound toggle, a
  display currency.

  Two shapes were measured as viable and neither was chosen at first: a bridged
  `lucidos.request(suffix, init)`, and an SDK-installed `localStorage` shim over
  the storage the bridge already mirrors. Both widen a surface the isolation
  deliberately narrowed, so each is a decision rather than a fix. The
  behaviour behind both was measured in Chromium and WebKit, against the
  shipped sandbox string: storage throws `SecurityError`, the frame's own fetch
  is refused at `Origin: null`, and `defineProperty` over `window.localStorage`
  installs.

  **The endpoint half is now decided and shipped.** [ADR 0231](adr/0231-app-frame-bridged-request-default-deny.md)
  takes the first shape, with a default-deny route classification behind it:
  `lucidos.request` travels the bridge, and every `/api/v1` route declares
  whether an app may reach it. The storage half stays open.

  **Storage is worse than `localStorage` alone.** Measured in both engines while
  deciding the above, against the shipped sandbox string: `indexedDB.open` and
  `caches` throw `SecurityError` with it, and `document.cookie` throws on
  Chromium and is silently dropped on WebKit. So an app caching in IndexedDB
  breaks the same way, and it is not covered by the key-value mirror the bridge
  already carries.

  **One more loss has no storage in it at all.** `history.pushState` and
  `replaceState` throw `SecurityError` on **WebKit** at an opaque origin, which
  is the iOS PWA and the packaged desktop client. Chromium allows both.
  `location.hash` works everywhere, and is what the SDK's own app-fragment
  delivery uses, so an app that routes on the hash is unaffected.
- **Removal / resolution condition:** the SDK carries a documented route for
  the storage half, or the decision is recorded that it will not. Verify from
  the tree: `system-knowhow/js-sdk.md` covers it, and
  `system-knowhow/workspace-audit/apps.md` recommends that route instead of
  reporting the finding with none. Until then the audit names the break and
  stops there, which is the honest answer rather than a remedy that cannot run.
  The endpoint half is already verifiable that way: § `lucidos.request` and the
  audit's remediation both name it.

  **The storage half is now decided and shipped.** [ADR 0372](adr/0372-app-storage-lives-in-the-shell.md)
  adds `lucidos.storage.local` and `.session`, kept in the shell's browser
  storage and scoped per app by the host. It rejects the `localStorage` shim.
  IndexedDB, `caches` and cookies get no replacement, by decision: large or
  shared state goes in `lucidos.data`. Verifiable as the condition asks:
  § `lucidos.storage` in `js-sdk.md`, and the audit's remediation table names it.
- **Status:** resolved 2026-10-06
- **Measures referencing this investigation:** none yet.
- **Related, and now closed:** the same opaque origin took a third thing, behind
  a gateway. An app frame could not load its own files as subresources, because
  it sends no device credential. [ADR 0238](adr/0238-app-frame-carries-a-capability-to-its-own-files.md)
  carries a frame capability in the URL instead. See "Inline your own CSS and
  JS" advice to app authors (§1), now `removed`.
