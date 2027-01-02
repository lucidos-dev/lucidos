---
name: Workspace audit: cross-cutting, Scan
description: Part of Workspace audit: cross-cutting. Its index lists the sections it covers.
---

One part of the `system-knowhow/workspace-audit/cross-cutting` audit section. Load every part of the section to run it; the section file lists them.

## Scan

Append these lines to the root's scan preamble, before its receipts tail:

```bash
scan removed-flags "spawn-thread[^|]*--(parent|cc-model)|run_coding_agent\([^)]*repo[[:space:]]*=|threads[\\\"',[:space:]]+(list|count)[^|]*--has-diff" $all
scan removed-fields "coding_agent_(applying|has_diff|proposed|incomplete|requires_restart)" $all
scan cred-env "CRED_[A-Z0-9_]+" --exclude-dir=auth $all
scan auth-header "Authorization|X-API-Key" $inc apps
scan retired-tools "execute_intent" $all
scan retired-work-items "lucidos\.workItems|/api/v1/work-items" $all
scan retired-thread-people "threads\??\.people([^A-Za-z0-9_]|$)" $all
```

## Checks

- **Approval promised for shared temporary writes.** Flag coding-agent instructions that tell users to approve these writes as **stale**.
  See `system-knowhow/lucidos-cli/subcommands-6.md` § `lucidos background-task run`.

- **Display language used as a call preference.** Flag as **stale** when a script treats the UI locale as the call's language pin. See `system-knowhow/js-sdk/lucidos-preferences-user-settings.md` § Common keys.

- **Pi spawn recipes that check the caller's setup.** Pi needs a usable binary and a provider that serves the selected model on the destination workspace.
  Flag a recipe that uses the caller's setup as proof the destination can run Pi as **stale**.
  See `system-knowhow/lucidos-cli/subcommands-4.md` § `lucidos spawn-thread`.
- **The lander inferred from pairing direction.** Read `lucidos landing setting` in the workspace whose behavior you are auditing.
- **Fix evidence counted as an owner decision.** Check the kind and origin of `PlanApproved`.

- **Standing denies edited through their mirror.** The permissions store
  controls these rules. Flag recipes editing the mirror file as **broken**.
  See the *standing deny* entry in `system-knowhow/glossary.md`.

- **A guard verification failure mistaken for a standing deny.** The hook
  reports unverified policy (denies, review rules, or `pi-gate` blocking
  `submit_review_verdict` outside reviews).
  Check listener readiness and attested thread identity first.

- **Apply mistaken for a live version.** Check version claims against `system-knowhow/glossary/core-terms-15.md` § Build deferral.
  Flag recipes claiming a held version is running as **stale**.


- **Pairing mistaken for agent return authority.** An outgoing pairing alone never grants the peer access through its caller.
  Check routed recipes against `system-knowhow/lucidos-cli/waiting-through-an-engine-restart.md` § `lucidos workspaces targets` and `system-knowhow/remote-access/settings-access-2.md` § Agent return access.
  Flag credential copying, inferred return grants or remote child callbacks as **broken**.

- **Pairing mistaken for workspace control.** A paired gateway acts on this gateway's workspaces only while its control or admin grant is on.
  Check recipes against `system-knowhow/remote-access/settings-access-2.md` § Control a remote gateway's workspaces.
  Flag recipes that pass `lucidos pair --gateway --control` or `--admin` unasked, or expect a remote delete or rename, as **broken**.

- **Direct spawns assumed to verify the calling workspace.** Check recipes against `system-knowhow/lucidos-cli/subcommands-4.md` § `lucidos spawn-thread`.
  Pair gateways to check future calls; retrying the same direct spawn does not establish its identity.
  Use the returned thread link. The destination workspace ID identifies the thread and says nothing about the caller’s verification.
  Flag a recipe that spawns into a paired gateway's workspace by absolute path, not `--to <workspace>@<pairing>`, as **stale**.

- **Standing Apply assumed to widen authority.** Flag scripts that expect
  `lucidos changes arm-standing-apply` to bypass Apply authority as **broken**.
  Check the command in `system-knowhow/lucidos-cli/subcommands-10.md`.

- **Host-log transfers with simulated consent or blind retries.** Flag agent-authored approvals and retries of uncertain operations as **broken**.
  Check `system-knowhow/lucidos-cli/subcommands-2.md` § `lucidos diagnostic-log prepare-host-transfer` and § `lucidos diagnostic-log host-transfer-status`.

- **Gateway control requests bypassing consent.** Check agent channel recipes against `system-knowhow/lucidos-cli/subcommands-14.md` § `lucidos update-channel`.
  Flag token reads, caller-selected ports or approval reuse for a different request as **broken**.

- **Browser media helpers used in unattended scripts.** `lucidos.media.poster` needs a mounted app frame and its host bridge.
  Flag scripts or recipes expecting it to work without a browser as **broken**.
  Reference: `system-knowhow/js-sdk/lucidos-media.md` § `lucidos.media`.

- **Widget size hints assumed to resize tiles or emit events.** `lucidos.ui.preferSize` only hints a mounted inline card without a user pick.
  The same scope applies to video dimensions from a `media` param.
  Flag recipes expecting either hint to resize dashboard tiles, options or Canvas, or emit events, as **stale**.
  Reference: `system-knowhow/js-sdk/lucidos-ui-ui-control.md` § Sizing a widget.

- **Cache warmth.** Request `generic_keep_alive_reason=true` for `unsupported_agent`.
  Across releases, accept legacy `codex`, `copilot` and `pi` too.

- **Ceiling handoffs assumed to need Continue.** Check recipes against `system-knowhow/lucidos-cli/subcommands-12.md` § `lucidos successor start`.
  Interrupted work continues after the agent's narrative turn; natural turn ends and engine briefs wait for input.
  Flag unconditional Continue instructions as **stale**. Also flag recipes that count a next-input start as a child still working.

- **Ordinary owner questions from integrated sub-threads.** Flag recipes that
  rely on an integrated sub-thread opening an ordinary owner card as **broken**.
  Check `system-knowhow/lucidos-cli/subcommands-7.md` § `lucidos wake-parent yes|no` and `system-knowhow/lucidos-cli/subcommands-11.md` § `lucidos planned mark`.

- **Prepared batches mistaken for visible cards.** Check batch, workspace classify and workspace delete recipes against `system-knowhow/lucidos-cli/subcommands-9.md` § `lucidos permissions batch`.
  Flag ending after preparation without asking the question tool with the printed id alone as **broken**.
  Lucidos runs the approved batch. Flag repeating it after Run all or Allow once as **broken**.

- **Home hold reach confused with resume authority.** Check recipes against `system-knowhow/lucidos-cli/subcommands-3.md` § `lucidos threads resume [--thread <uuid>]`.
  Home may hold any thread in its workspace. Only the owner resumes, or the thread's own agent inside a turn the owner's message started.
  Flag a recipe that has Home, a parent or a trigger run `lucidos threads resume` as **broken**.
  Flag a recipe that still runs the removed `pause-automation` name as **broken**: the command is `lucidos threads hold`.

- **Ladder edits assumed open to agents.** Check ladder recipes against `system-knowhow/lucidos-cli/subcommands-4.md` § Editing a ladder.
  Include resets, individual rung switches and copies from the Lucidos Agent in this check.
  Flag a recipe that writes a ladder preference directly, or skips the printed request id, as **broken**.
  An edit routed with `--to <workspace>` needs a grant that names that workspace.
  Flag a recipe that expects a local grant to pay for a routed edit as **broken**.
  Flag an edit that passes `--via` or `--to <workspace>@<remote>` as **broken**: both are refused.

- **Hardening recipes that skip mechanical changes.** Flag instructions to skip independent review for nonempty deltas as **stale**.
  See `system-knowhow/lucidos-cli/subcommands-15.md` § `lucidos review spawn`.

- **Disabled Codex review family requested in recipes.** Flag recipes that pass `--families codex` or `--slot codex:...` to `lucidos review spawn` as **broken**.
  Codex reviews are disabled; use an OpenAI model with Pi instead.
  See `system-knowhow/lucidos-cli/subcommands-15.md` § `lucidos review spawn`.

- **Reviews started for another thread.** `lucidos review spawn` works only for the calling thread.
  A thread that a trigger started also needs that trigger's coding-agent grant.
  Flag a trigger or script that calls it without either as **broken**.

- **GitHub Copilot sign-in from a recipe.** Only the owner signs in, in Settings → Providers.
  Flag a recipe or script that runs `lucidos github-copilot sign-in`, or posts to its device start route, as **broken**.
  See `system-knowhow/lucidos-cli/subcommands-14.md` § `lucidos github-copilot status`.

- **Private paths treated as workspace privacy.** Private paths cover external files and folders.
  Workspace data and registered repository history remain available through Lucidos.
  Check the enforcement level in Settings → Permissions before claiming a process is confined.
- **Recipes that reach a repository the engine refuses.** Check clones and registrations against `system-knowhow/agent-sandbox.md` § Private paths.
  Flag a recipe that uses a repository that section refuses as **broken**.
  Flag one that edits a `.git` folder with a file tool as **broken** too. Its fix is a git command.
- **Home writes mistaken for sandbox probes.** Review probes against `system-knowhow/agent-sandbox.md` § Is this process sandboxed?
  Flag a successful home write treated as proof of an unsandboxed process as **broken**.
  An inherited sandbox protects the outer engine's workspace, so a probe must target that workspace.

- **Recipes that change start-up machinery.** Check against `system-knowhow/agent-sandbox.md` § Start-up machinery.
  Flag a script, trigger or knowhow file that has an agent edit a shell startup file or a user service as **broken**.
  The fix is a terminal suggestion that the owner runs.

- **Changed plans treated as missing approvals.** For a `plan_changed` hold, check whether the agent can restore the approved text.
  Flag a routine re-approval request as **broken** when restoring that text would clear the hold.

- **Successor backend choices contradict the flow.** Check questions against `system-knowhow/coding-agent-flows` § Backend policy belongs to the flow.
  When a new plan approval is required, flag a missing fresh-session choice for any readable backend as **broken** when handoff is available.
  At other checkpoints, flag mandatory alternatives based only on installed backends as **broken**.

  Check intelligence fit before backend preference and keep backend, model and effort flags together.
  Compare estimates only against equal, present references.
  Handoff estimates read sample history cached for up to a minute, so a sample that just finished may not move them yet.
  Check generated model fallbacks against `system-knowhow/js-sdk/lucidos-preferences-user-settings.md` § Common keys before proposing changes to stored model pins.

- **Landing checks that run the lander's copy.** Review a registered repository's `scripts/landing-check.sh` against `system-knowhow/coding-agent-flows` § Adding a landing check.
  Flag a check that runs a helper from the working tree instead of the candidate commit as **broken**.

- **Event query boundaries treated as inclusive.** CLI `events query` and `events count` use exclusive `since` and `until` bounds.
  Audit inventory windows against that contract before asserting event parity.

- **Deferred labs counted as measurements.** Check `status` before comparing lab results.
  Match host fingerprints and scenario settings using `system-knowhow/lucidos-cli/scoreboard-lab-results`.

- **Restored billing matched across process boundaries.** Check against `system-knowhow/coding-agent-events/billing-evidence.md` § Billing evidence.
  Codex restored usage needs the latest prior main-session capture, an exact token vector and that process's persisted backend-session binding.
  Missing evidence stays unknown; a broader history search cannot supply it.

- **Direct-port device authority.** Check rig recipes against `system-knowhow/lucidos-cli/waiting-through-an-engine-restart.md` § `lucidos workspaces device-session`.
  Flag registration alone or paired device ids in sessions as **broken**.
  Lasting mint consent must bind device, exact TTL and gateway-recorded creator
  workspace; missing/foreign provenance stays once-only. Flag reuse across any
  other device, lifetime or creator, or a mint without current provenance validation, as **broken**.
  Flag prechecks treated as mints or sessions reused after re-keying as **broken**.

- **Trigger runs in Review.** Check for `ThreadReadRequested` before counting a run as requiring a read. Placement in Current and a trigger's call to `request_read` can precede the judge's decision. See [Triggers](../../triggers.md).

- **Integrated reports counted as owner work.** Use the thread summary to check whether a read request stands.
  An integrated child's `ThreadReadRequested` with `parent_report` records a decision without adding a request.
  A hardening hold alone routes to the parent. See the glossary entries for *Read decision* and *Blocked*.

- **Thread verdicts from history.** Read current `liveness` before calling a thread stalled, failed or done.
  Use the thread-scoped events header, a thread list/search row or `lucidos threads liveness --ids <list>`; see `system-knowhow/glossary/core-terms-10.md` § Thread liveness.
  Local and routed `events query` put the `# thread:` status and a verdict hint on stderr, not in the JSON rows.
  Flag recipes that count a held thread as waiting on the owner because its turn status still shows an open question.

- **Red main mistaken for a check stop.** Checks continue while red; continued failures retain one repair owner.
  Check automation against the main repair contract in `system-knowhow/glossary.md`.
  Flag recipes that start a separate repair for every failed or flaky finding as **broken**.

- **Confusing acceptance with message recording.** Ordinary HTTP sends acknowledge durable acceptance, not execution.
  Check retries against `system-knowhow/thread-queue.md`; preserve the original wire intent after an unknown outcome.
  Flag recipes clearing a newer compose draft after replay as **broken**.

- **Fit-only credentials mistaken for owner authority.** Check renderer recipes against `docs/widget-fit-renderer.md`.
  Flag credentials in shell state, frame messages, URLs, saved evidence or general request headers as **broken**.
  Only the selected main-frame fit-report request may carry the credential; it grants no Device or owner authority.

- **Stop restoration mistaken for a response-only draft.** Stop restores unread chat inputs into durable compose with each removal (ADR 0710).
  Reports, reload and replay retain exact restoration additions until the next submission consumes the journal.
  Compose PUTs preserve that journal; pending devices reconcile additions once without replacing local edits.
  Flag recipes that append the Stop response again, or clear the journal on a compose PUT, as **broken**.

- **Saved-draft snapshots mistaken for authority.** Review draft recipes against `system-knowhow/lucidos-cli/subcommands-2.md` § `lucidos threads drafts`.
  A snapshot's revision and epoch identify saved content; neither grants permission to submit it.
  Flag direct compose clearing or arbitrary Human-mode POSTs offered as submission shortcuts as **broken**.
  Submission goes through `lucidos threads submit-draft` (§ `lucidos threads submit-draft`), with a standing instruction or a permission.
  Flag a recipe that submits a draft on reach alone, even over its own child, as **broken**.

- **Draft image refusal mistaken for a partial write.** Check recipes against the refusal contract in `system-knowhow/lucidos-cli/subcommands-3.md` § `lucidos threads create-draft`.
  Flag recipes that retry HTTP 415 with unchanged attachments or try to clean up earlier attachments from the refused batch as **broken**.

- **A created workspace changed behind its owning agent's back.** Check recipes against `system-knowhow/lucidos-cli/waiting-through-an-engine-restart.md` § Acting in a workspace you created.
  An agent changes a workspace it created through `--workspace` verbs and `lucidos db`, which record each act there.
  Flag a recipe that edits such a workspace's files by absolute path, or its database by URL, as **stale**.

- **Agent text standing in for the owner's answer.** Check recipes against `system-knowhow/lucidos-cli/subcommands-8.md` § `lucidos permissions list` and `system-knowhow/lucidos-cli/subcommands-3.md` § `lucidos threads resume [--thread <uuid>]`.
  Only the owner's pick on a permission request or a batch grants, and only the owner resumes a thread on hold.
  A trigger's program or folder grant needs the owner's answer to the engine's permission request.
  The transcript shows a first message or trigger fire while an event hook waits for an answer.

  Flag recipes that retry the same start in response to that card as **broken**.
  A trigger intent run that raises a program grant request waits for an answer. Its Allow once covers that run only.
  Flag recipes that promise a card regardless of the refusal. The guard needs a program grant that covers the whole command.
  Only the owner lifts a *trigger deny*, so a recipe that revokes one through the trigger update API is **broken**.

  The owner starts the review of earlier runs with **Check my workspace** in the release notice.
  The review still asks the owner for each trigger's program grants.
  A recipe may tell an agent to grant itself a permission, resume a thread on hold, or send a draft.
  Flag it as **broken** when it lacks the owner's authority.

- **Assuming every announced artifact becomes memory.** Check recipes against `docs/system-events.md` § Artifact provenance and provider holds.
  Unattended trigger writes stay readable but do not create workspace memory leaves.
  Flag a recipe relying on automatic recall of those files as **drift**; have it read the file explicitly.

- **Pairing links in recipes.** Generate fresh device links with `lucidos pair`; never copy credentials into query URLs or workspace files.

- **Mutation retried after an ambiguous result.** Flag retries after an ordinary 503 or ambiguous transport failure as **broken**.
  Check boot rejections against `system-knowhow/lucidos-cli/waiting-through-an-engine-restart.md`.
  Check `workspace_repo_busy` against `system-knowhow/lucidos-cli/subcommands.md` § `lucidos data write`.
- **A replaced file assumed to be in history.** A successful data write, edit or delete can still answer `"previous_version_kept": false`: Git ignores that file.
  Flag code that promises an undo or an older version without reading that field as **broken**.

- **Cleanup authority.** Workspace review is read-only. Refuse recipes that use local tokens for manual deletion or infer ownership from workspace names.
  Keep the gate’s reason when reporting a delete or bulk archive refusal. A device lookup failure calls for a retry.

  For agent archive, check the caller's subtree, the owner's standing instruction, or a permission for the target.
  Flag recipes that treat archive authority as permission to bypass lifecycle or pinned-thread checks as **broken**.

- **Restore authority inferred from a caller-provided workspace.** Review snapshot recipes against `system-knowhow/backups/workspace-snapshots.md` and `system-knowhow/lucidos-cli.md`.
  Flag self-restore instructions or retries after unknown delivery as **broken**.

