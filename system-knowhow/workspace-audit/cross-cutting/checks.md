---
name: Workspace audit: cross-cutting, Checks
description: Part of Workspace audit: cross-cutting. Its index lists the sections it covers.
---

One part of the `system-knowhow/workspace-audit/cross-cutting` audit section. Load every part of the section to run it; the section file lists them.

## Checks (continued)

For each finding, capture: **location**, **what's wrong**, **which reference owns the rule** (link, don't quote), **suggested fix**.

- **Credentials: a credential written into workspace code.** One rule over four surfaces, so it lives here, not in the `apps`, `knowhow` and `scripts` sections. Where the workspace calls an external API the engine holds a credential for, use its builtin proxy or configure a credential-backed entry in `data/config/apis.json`.
  Builtin sign-ins stay inside the engine; see `system-knowhow/js-sdk/lucidos-media.md` § `lucidos.proxy`. Flag:

  - An inline auth header. `curl -H "Authorization: Bearer $CRED_<NAME>"`, a pasted literal token, an `Authorization` / `X-API-Key` / `Bearer` header built in JS, or `requests.get(url, headers={"Authorization": ...})` and its equivalents.
  - Prose telling a future session to "set `$CRED_X`", or to read the credential out of the environment.

  Walk `data/apps/**`, `data/scripts/**`, every `scripts/` under a trigger, and the fenced `bash` / `sh` / `python` / `js` / `ts` blocks in `data/knowhow/**/*.md`.

  Compare `cred-env` hits with `lucidos credentials raw-uses`; report unsupported script lookups as **broken**.
  Reference `system-knowhow/best-practices/workspace-layout.md` § Credentials in subprocesses for proxy and mailbox broker migration.

  Also walk app HTML and JavaScript for `getAccessToken` calls. Compare each
  app and provider with `GET /api/v1/raw-credential-grants`; an ungranted app
  gets 403 and a permission card. Report that use as **broken**.

  Recommend rewriting it to `lucidos.proxy(name).fetch(...)`, and a script to
  `lucidos proxy`. Name a raw grant only for a browser library that needs the
  token in the page. Other protocols require an engine broker. Never grant during the audit.
  Owns the rule: `system-knowhow/lucidos-cli/subcommands-13.md` § `lucidos credentials raw-uses`
  and `system-knowhow/js-sdk/lucidos-apiurl.md` § `lucidos.oauth`.

  The fix differs only by caller: `lucidos.proxy(name).fetch(...)` in an app, `lucidos proxy <name>` in a script, `proxy_request` for the LLM. Severity: **drift**, since the call still works. Give a pasted literal token its own line in the report: the file is git-tracked, so the credential needs rotating, not just rerouting. Owns the rule: `system-knowhow/js-sdk/lucidos-media.md` § `lucidos.proxy` and `system-knowhow/lucidos-cli/subcommands-13.md` § `lucidos proxy`.

- **Proxy paths encoded twice.** Look for `%252F`, `%253F` or a nested `encodeURIComponent` in a path passed to `lucidos.proxy`, `lucidos proxy` or `proxy_request`. The upstream gets the doubled form. Check the original value first: an id that itself holds `%2F` is correct as `%252F`. Otherwise flag it as **broken** and recommend encoding once. See `system-knowhow/js-sdk/lucidos-media.md` § `lucidos.proxy` and `system-knowhow/lucidos-cli/subcommands-13.md` § `lucidos proxy`.

- **Results classified from output text.** Flag a recipe that treats text starting with `Error:` as proof a tool failed. Check its recorded `outcome` and `failure_kind`, or the legacy `success` bit. See `system-knowhow/thread-events/concrete-payload-shapes-selected-3.md` § `ToolResult`.

- **Program or folder grant writes assumed to wake the thread.** These grant requests save quietly by default. Pass `wake_on_grant_answer: true` or `--wake-on-grant-answer true` only when the calling thread must follow up after an answer. Coding-agent start cards settle the pending start as part of answering. See `system-knowhow/triggers/grouping-triggers.md`.

- Broken references: missing `knowhow:` ID, missing script path, manifest pointing at a deleted asset.

- **Build slot grants reused across jobs.** A launch build owns its grant until the build shell releases it or dies.
  Flag recipes that persist the grant's environment for reuse by other jobs as **broken**.
  A queued background build has yet to receive a grant.
  See `system-knowhow/lucidos-cli/subcommands-6.md` § `lucidos build-slot --lease`.
- Model request recipes use `lucidos.modelRequest` and `lucidos.proxy` without
  reading credentials. See `system-knowhow/js-sdk.md` for the selection contract.
- Duplicated content: same knowhow text in two files, same script copied between apps.
- Patterns the source-of-truth files explicitly mark deprecated. Grep for the old form and point at the doc that flags it.
- **Removed CLI flags and tool args still passed by workspace code.** These were
  removed after a deprecation window, and a recipe passing one now fails with a
  rename error. Grep each form across `data/knowhow/**/*.md` fenced code blocks,
  `data/scripts/**`, each trigger's `scripts/`, and `data/apps/**`, and recommend
  the replacement. Severity: **broken** (the call errors on next use). Currently
  removed:
  - Removed `lucidos update-address` → `lucidos update-channel`; use `add <name> <url> --use`, `set stable`, or `show`.
  - Removed `lucidos spawn-thread --parent` → `--relation child` (a same-workspace
    parent-with-callback spawn). Do NOT flag `threads list --parent <uuid>` or
    `threads count --parent <uuid>`, which are current, unrelated filters.
  - Removed `lucidos spawn-thread --cc-model` → `--coding-agent-model` (same value).
  - `repo` passed to the `run_coding_agent` tool → `folder` (which also accepts a
    registered repo name). Do NOT flag the current `lucidos spawn-thread --repo`
    flag, which is a different, live argument.
  - Removed `lucidos threads list --has-diff` and `threads count --has-diff`, and the
    `threads` tool's `has_diff` arg → `--change-state` / `change_state`. The
    tool and the HTTP route refuse a stale `has_diff` by name.
    `--has-diff false` becomes `--change-state none`. `--has-diff` covered both
    `unproposed` and `proposed`, so ask which one the code means. The scan
    finds only the CLI form: read knowhow `threads` calls for `has_diff` by
    hand. Do NOT flag `has_diff` on `CodingAgentDiffChanged`, which is current.
- **Relay openings counted as a thread's own card history.** `SubThreadCardOpened`
  carries routing metadata in the `sub_thread_card` aggregate. Read the source
  thread's events to audit the original card and its resolution.
- **Review workflows parsing legacy prose verdicts.** Query `ReviewVerdictRecorded`
  by type and match the returned review thread IDs, cycle label, round and range.
  Each validated finding carries `category` and `severity`.
  See `system-knowhow/lucidos-cli/subcommands-15.md`.
- **Hardening flows assuming `main` or bare SHAs.** Parent-forked integrated sub-threads resolve their review base through `lucidos hardened base`. `lucidos hardened reviewed-heads` also emits `<fork_sha>..<head_sha>` ranges alongside bare SHAs. Flag scripts assuming `main` or bare SHAs as **stale**.
- **Coding-agent sources.** SQL accepts `coding_agent` and legacy
  `claude_code`. The API channel stays `claude_code`.
- **Historical path compared with a current thread summary.** A workspace move
  rebases `coding_agent_folder` in the summary, not immutable events. A mismatch
  by itself does not establish that a repository binding is broken.
- **Thread existence inferred from the drawer's first page.** Flag callers that treat a missing row as proof of deletion. The first page includes only a bounded Archive window.
  Verify the specific thread before reporting it missing. For callers walking the Archive, also flag pagination that omits `before_id` and can skip rows with equal timestamps.
- **Removed thread-summary fields.** Check callers of `lucidos.threads.list`,
  `lucidos threads list` and `threads(action="list")` across the same four surfaces.
  Flag reads as **stale** in JS, where missing fields are falsy. Flag Python
  `row["field"]` reads as **broken**, since they raise. Removed fields:
  - `coding_agent_applying`. There is no replacement: it never tracked a live
    merge reliably. Delete the read and whatever branches on it.
  - `coding_agent_has_diff`, `coding_agent_proposed`, `coding_agent_incomplete`
    and `coding_agent_requires_restart` → the one `coding_agent_change_state`
    object. Read its `kind`: `has_diff` is `kind != "none"`, and `proposed` is
    `kind == "proposed"`. `requires_restart` now lives on the `proposed`
    object. Unfinished work is `unproposed` with `reason: "turn_incomplete"`.
    Do NOT flag SQL that reads `thread_summaries.coding_agent_requires_restart`:
    that column still exists.
  - `waiting_children_count` → `awaited_children_count` (ADR 0672). The new
    count is wider: it also counts running children, and children that wait on
    a child of their own. Code that meant only idle children holding an event
    wait lists the children and reads each one's `live_event_wait_count`.
- **Diagnostic export from a trigger or app.** Flag instructions expecting an app or trigger to send or save a diagnostic bundle as **broken**.
  Only an interactive thread with a once-only `send-diagnostic-bundle` permission, or the shell UI, can export bundles. See `system-knowhow/lucidos-cli/subcommands-2.md` § `lucidos diagnostic-bundle`.
- **Retired LLM tools still named by workspace code.** The `retired-tools`
  scan finds every mention across `data/apps/**`, `data/triggers/**`,
  `data/knowhow/**` and `data/scripts/**`. Fix every hit, so none survives the
  run. Currently retired:
  - The retired `execute_intent` tool. An intent now runs in the thread that asks for it: load
    it with `load_knowhow(<intent id>)` and do its steps in the same turn.
    Owns the rule: `system-knowhow/intent-registry.md`.
    - **broken**: an instruction to call the retired tool, such as "use `execute_intent` to
      run the digest". The call now fails with a hint.
    - **stale**: a passing mention of the retired tool that tells nobody to call it,
      such as "runs through `execute_intent`" (the retired tool).
- **The retired work-item names.** The `retired-work-items` scan finds the
  retired `lucidos.workItems` namespace and `/api/v1/work-items` routes (ADR
  0649). Both are gone, with no alias, so a hit is **broken**. Recommend
  `lucidos.threads.users` and `/api/v1/threads/users`, per
  `system-knowhow/js-sdk/lucidos-threads-thread-management.md` § "lucidos.threads.users". A hit in the Factory
  app means the team copied it before the rename: copy its three files again
  (`system-knowhow/team-workspace.md` § 5).
- **The retired `people` namespace.** The `retired-thread-people` scan finds
  `lucidos.threads.people`. It is gone, with no alias (ADR 0655), so a call is
  **broken**. The fix is two edits:
  - Call `lucidos.threads.users` instead.
  - Read `user` where the code reads `person` from the `list()` result. An
    unchanged `person` is `undefined`, with no error to point at it.
