---
name: Workspace audit: artifacts
description: The artifacts audit section: structural rules only, never the user content itself.
sources: ["system-knowhow/best-practices.md", "system-knowhow/best-practices/*.md", "system-knowhow/lucidos-cli.md", "system-knowhow/lucidos-cli/*.md"]
---

# Workspace audit section: artifacts

One *audit section* of `system-knowhow/workspace-audit`. The root says how to
run it alone or in a full pass, how to merge its receipts, and how to write
the report. This file carries its scan, its checks and its fixes.

## Scan

No grep decides this section. Its checks read files and events directly,
so it adds no row to the receipts.

## Checks

- **Reports linked from temporary storage.** Flag an artifact that relies on files in a coding agent's private temporary directory as **broken**.
  See `system-knowhow/lucidos-cli/subcommands-6.md` § `lucidos background-task run`.

- **Raw credentials saved as evidence.** Check generated reports against `system-knowhow/best-practices/workspace-layout.md` § Credentials in subprocesses.
  An app/provider token approval never permits publishing the token in an artifact. Report a stored value as **broken**.
  Report only its location. OAuth history repair does not rewrite artifacts.

Verify routed exports in the target workspace. Version-build status describes
the source version. Use the artifact checks below to verify delivery.
See `system-knowhow/lucidos-cli/subcommands-10.md` § `lucidos changes apply <change-id>` for the separate Apply outcome.

- **An artifact identified by its card relay.** Follow the relay to the source
  thread before checking any artifact named by a card. The relay only identifies
  the opening.
- **A handed-off snapshot counted as a landed change.** Use the source thread’s `ChangeApplied` as evidence of landing.
- **Fix markers mistaken for plan files.** A simple or bounded security fix can record `PlanApproved` without a plan path.
  Verify delivery using the artifact path itself.

- **CLI metadata mistaken for workspace artifacts.** The hidden `lucidos cli-surface` command writes codegen metadata to the caller's output directory.
  Check for a separate workspace write before reporting that this file was delivered as an artifact.

- **Review sub-threads writing workspace artifacts.** Review sub-threads are read-only and refuse file writes and approval cards.
  Flag review recipes that write reports under `data/artifacts/` instead of returning a JSON verdict (or calling `submit_review_verdict` on Pi) as **broken**.
  Validated verdicts emit `ReviewVerdictRecorded` with finding `severity`; invalid verdicts produce no event.

- **An artifact write timeout reported as delivered or refused.** Read the artifact and verify its contents before reporting delivery.
  Check `system-knowhow/lucidos-cli/subcommands.md` § `lucidos data write`.
  For a boot response, use `system-knowhow/lucidos-cli/waiting-through-an-engine-restart.md` § Waiting through an engine restart.

- **Routed exports losing their target.** Keep the selected routing gateway, target workspace and thread alongside exported diagnostic metadata.
  Check `system-knowhow/lucidos-cli/waiting-through-an-engine-restart.md` § `lucidos workspaces targets`; a thread link identifies a target without granting access.
  Flag reports treating source-workspace summaries as remote full messages as **stale**.
  Use the returned spawn link when identifying the exported target. The CLI request may use a directory alias.

- **Spawn diagnostics mistaken for verified attribution.** A CLI fallback note explains why a spawn arrived directly.
  Check exported attribution against `system-knowhow/lucidos-cli/subcommands-4.md` § `lucidos spawn-thread`; the note does not verify its claimed source.

- **A thread's backend taken from its spawn command.** `--coding-agent` asks for a backend. A successor session can switch it.
  Check a backend that an exported report names against the target thread's newest `SessionStarted.coding_agent`. Flag a mismatch as **stale**.
  See `system-knowhow/lucidos-cli/subcommands-12.md` § The backend may change.

- **Routed spawn exports assumed started.** A saved routed spawn result carries `remote_start`, which can say the thread waits for the target owner.
  Flag reports treating a saved `thread_id` as a started thread as **stale** unless `remote_start` says `Started.`.

- **Raw host logs stored as artifacts.** Flag recipes copying raw host captures into workspace artifacts as **broken**.
  Use the owner-approved transfer flow in `system-knowhow/lucidos-cli/subcommands-2.md` § `lucidos diagnostic-log prepare-host-transfer`; keep only metadata and integrity status.
  For local troubleshooting, run `lucidos diagnostic-log query` before asking for a transfer.

- **Diagnostic bundles copied into artifact storage.** Flag recipes copying Diagnostic inbox contents into tracked artifacts as **broken**.
  Inspect receipt metadata through `system-knowhow/lucidos-cli/subcommands-2.md` § `lucidos diagnostic-bundle`, without moving the bundle.

- **Saved update status treated as live channel availability.** A gateway status export is a snapshot.
  Check current availability with `lucidos update-channel list`; see `system-knowhow/lucidos-cli/subcommands-14.md` § `lucidos update-channel`.
  Flag a saved Local directory treated as proof of a usable feed as **stale**.
  A saved permission request id also proves neither approval nor a completed channel write.
  The same holds for a ladder edit's request id; see `system-knowhow/lucidos-cli/subcommands-4.md` § Editing a ladder.
  A routed edit's request id names one workspace, and proves nothing about another.

- **Ceiling handoff exports assumed to wait.** Check exported `SessionHandedOff.starts` against `system-knowhow/lucidos-cli/subcommands-12.md` § `lucidos successor start`.
  Flag reports inferring next-input start from the ceiling cause alone as **stale**.

- **Stop inferred from a session export.** Read durable Stop state through the events described in `system-knowhow/glossary/core-terms-9.md` § Stopped thread.
  A later session alone does not prove the owner resumed the thread.

- **Plan approval confused with implementation.** A committed plan may have approval for later only.
  Check marker scope and lifecycle events before treating an applied plan artifact as implemented code.
  Reused approval grants permission to implement. Use a code landing as evidence of implementation.
  For an integrated sub-thread's plan, the original approval can be on its parent.
  A prepared card id is not evidence of a pick. Check the option's bound event
  before treating a proposal artifact as approved.

- **A waking trigger grant card treated as a completed trigger run.** Setting `wake_on_grant_answer: true` only wakes the calling thread with the owner's choice.
  For intent runs, check `TriggerStarted` and artifact writes. For a script retry, check `ScriptTriggerRetryFinished.outcome` for its queue entry and verify the artifact itself. The retry result does not settle a foreground turn.

- For scripts generating artifacts from the workspace database, apply `system-knowhow/workspace-audit/scripts`' table-policy check without enumerating exported content.

- **Device sessions saved as evidence.** Check rig output against `system-knowhow/lucidos-cli/waiting-through-an-engine-restart.md` § `lucidos workspaces device-session`.
  Flag a session copied into a report or tracked artifact as **broken**; keep only the private runtime file.
  Lasting consent never makes the credential safe to include in evidence.
  Check recorded mint procedures with `system-knowhow/workspace-audit/cross-cutting`'s direct-port device-authority check.

- **Event exports mixed with live metadata.** Thread-scoped CLI event reads print current liveness on stderr; stdout remains historical JSON.
  Apply timing updates by wait ID when an export reconstructs active waits.
  Keep the streams separate when exporting event artifacts; see `system-knowhow/lucidos-cli/subcommands.md` § `lucidos events query`.
  Keep sealed event projections in trigger runtime storage. Their engine key expires on restart.

- **Saved main-check status treated as live repair authority.** A status export is a point-in-time report.
  Check its repair owner and findings against the [live Factory status reader](../lucidos-cli/subcommands-10.md#reading-the-software-factory-main-check).
  Flag reports claiming a waiting repair already has a running thread as **stale**.

- **Draft exports remain user content.** A single-draft CLI read includes its exact compose snapshot; list rows contain previews without that snapshot.
  Check exported report structure against `system-knowhow/lucidos-cli/subcommands-2.md` § `lucidos threads drafts`, without enumerating saved text or attachments.
  Flag reports claiming a list preview is the complete saved draft as **stale**. Reading or exporting a draft never authorizes submission or deletion.
  A draft whose `drafted_by` names a thread is still the owner's to send, edit or discard.
  An agent sends one only with the owner's authority (§ `lucidos threads submit-draft`).
  Flag a report treating a refused image batch as a saved draft as **stale**; see `system-knowhow/lucidos-cli/subcommands-3.md` § `lucidos threads create-draft`.

- **Filesystem removal used to delete a workspace.** Use the workspace picker to delete registered workspaces and restore from Trash.
  Flag filesystem removal as **broken** because it leaves the workspace registration and database behind.

- **Snapshot archives treated as artifacts.** Check snapshot procedures against `system-knowhow/backups/workspace-snapshots.md`.
  Flag instructions to move archives into `data/artifacts/` as **broken**; the external snapshot store owns them.

- **Hand-up evidence counted as review or landing.** Check saved reports against the [integration CLI reference](../lucidos-cli/subcommands-10.md). Flag reports that count readiness as a hardening certificate or infer landing from it as **stale**.
- **Review reports claiming coverage of later edits.** Flag reports that extend a verdict to unreviewed changes as **stale**.
  Check the reported commit against `system-knowhow/lucidos-cli/subcommands-10.md` § `lucidos hardened coverage`.
- **Hardening reports assuming `main` for integrated sub-threads.** When checking a legacy fast-tier report, flag exported diffs that ignore its recorded fork base as **stale**.

**Frontend preview links are live routes, not exported artifacts.** Check saved instructions against `system-knowhow/lucidos-cli/subcommands-12.md` § `lucidos frontend-preview`.
Flag second-port or preview-certificate instructions as **stale**.

For each finding, capture: **location**, **what's wrong**, **which reference owns the rule** (link, don't quote), **suggested fix**.

Don't enumerate user content. Per `system-knowhow/best-practices.md`:

- No `data/artifacts/artifacts/`.
- No `data/artifacts/themes/` (or `data/artifacts/looks/`, its name before the rename), `data/artifacts/config/`, `data/artifacts/auth-modules/` or `data/artifacts/scripts/`. `lucidos data write` once filed those trees under `artifacts/`, as the agent's file tools did for themes. Nothing reads them there: a theme never shows, and an `apis.json` never loads. Severity: **broken**. Owns the rule: `system-knowhow/lucidos-cli/subcommands.md` § `lucidos data path`.
  - Flag a file only when its content fits the tree: a theme JSON, `apis.json`, a signer `.wasm`, or a handshake script. An artifact project that shares the name is not a finding.
  - Recommend writing each file again at its real path with `lucidos data write`, without the `artifacts/` segment, which also runs the engine's checks. Then delete the copy under `artifacts/`.
- No HTML artifact that expects the shell's authority. A previewed or served HTML file runs sandboxed at an opaque origin. Its engine calls, its `fetch()` of sibling files and its browser storage all fail. Grep the artifact's own inline `<script>` blocks in `data/artifacts/**/*.html` for `/api/v1`, `new EventSource(`, `fetch(`, `localStorage`, `sessionStorage` and `parent.document`. Skip a vendored library file.
  - An unguarded storage access throws and stops the script. Severity: **broken**. A `fetch` inside a `catch` that falls back leaves an empty or stale report. Severity: **stale**.
  - Recommend writing the data into the file when it is written, or making it an app.
  - Owns the rule: `system-knowhow/best-practices/workspace-layout.md` § What a standalone HTML document can do.
- No bulk imports under `data/artifacts/imported/<service>/` that match the "dumped repo / archive" anti-pattern (file count + size are the tell). Suggest moving bulk to `.lucidos/tmp/` or `~/.lucidos/data/`.
- No orphaned `imported/<service>/` directories. Flag for review (don't auto-delete).
- App data sits under `data/artifacts/<app-id>/`, not at the artifacts root.
