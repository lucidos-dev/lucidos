---
name: Workspace audit: intents
description: The intents audit section: frontmatter, knowhow ids that resolve, intents shadowed by a same-id knowhow doc, and user-facing tone.
sources: ["system-knowhow/intent-registry.md", "crates/lucidos-chat/src/engine/chat/process/system_prompt.rs"]
---

# Workspace audit section: intents

One *audit section* of `system-knowhow/workspace-audit`. The root says how to
run it alone or in a full pass, how to merge its receipts, and how to write
the report. This file carries its scan, its checks and its fixes.

## Scan

No grep decides this section. Its checks read files and events directly,
so it adds no row to the receipts.

The registry implementation lives in `crates/lucidos-content/src/core/intents.rs`.

## Checks

- **Raw credentials in general scripts.** An intent directing a script or chat command to read stored `CRED_*`, `OAUTH_*` or credential aliases is **broken**. Use the HTTP proxy or engine mailbox broker. App/provider token approvals and approved engine proxy handshakes are separate boundaries; neither enables general raw execution. See `system-knowhow/best-practices/workspace-layout.md` § Credentials in subprocesses.

- **Recommendations that depend on an unverified lookup.** Check how an intent uses partial or failed results. Require it to name the missing evidence before recommending, rather than treating a failed read as proof of absence.

Version-build readings in the turn tail describe runtime state, not available intents.
Use `system-knowhow/glossary/core-terms-15.md` § Build deferral when checking an intent that promises a new version.

- **Thread assessments from old replies.** An intent asking about thread progress must read current liveness before a verdict.
  See `system-knowhow/glossary/core-terms-10.md` § Thread liveness; earlier replies are history.
  A child waiting on an event hook card needs an owner answer in Blocked.
  See [Event hooks](../event-hooks.md) for how the child resumes and reports back.

Check intents that promise an external file read against the private paths rule in [Agent sandbox](../agent-sandbox.md).
Only a device in the Lucidos shell can change those lists.

An intent that reads unattended trigger output must name a file read rather than rely on workspace memory.
See `docs/system-events.md` § Artifact provenance and provider holds.

Trigger grant cards raised during create or update save quietly by default. Only `wake_on_grant_answer: true` opens a follow-up turn after the owner answers.

For each finding, capture: **location**, **what's wrong**, **which reference owns the rule** (link, don't quote), **suggested fix**.

Scope is **every `.md` file the registry reads** (per `system-knowhow/intent-registry.md`): `apps/<id>/intents/`, `apps/<id>/triggers/`, and `triggers/<slug>/`. Trigger `.md` files are intents too. If an ID in the engine's "Available Intents" list has no file under `intents/`, look in the sibling `triggers/` directory before calling it a phantom.

- `name` present.
- `knowhow:` IDs in the frontmatter (if any) resolve to existing files. Severity **broken**. An ID is the path under `data/knowhow/` (or `system-knowhow/`) without `.md`, INCLUDING any subdirectory. The usual drift is a bare basename for a file in a subdirectory: `'nightly-pipeline-trigger'` for `data/knowhow/lucidos-ops/nightly-pipeline-trigger.md` (correct id: `lucidos-ops/nightly-pipeline-trigger`). Resolve each id against the full relative path under `data/knowhow/` (and `system-knowhow/` for prefixed ids).
- **An intent shadowed by a same-id knowhow doc.** Severity **broken**.
  `load_knowhow(<id>)` runs an intent, but it resolves the id as knowhow
  first. So a doc with the same id wins, and the intent is never reached. Owns
  the rule: `system-knowhow/intent-registry.md`. For each intent id, look for
  a doc that loads under it:
  - `data/knowhow/<id>.md`, for any intent;
  - `data/apps/<app>/knowhow/<name>.md`, for an app intent `<app>/<name>`.

  Suggested fix: rename the doc or the intent, then update every reference to
  the renamed id.
- Reads in user terms, not engineer terms (same test as triggers).
- **Do not flag** a missing `data/triggers/<slug>/<slug>.md` for a *standalone scheduled trigger*. Its `run.intent` (in the `TriggerCreated` payload) is enough for scheduled firing. An on-disk procedure file is warranted only for dual use: scheduled firing **and** an on-demand run through `load_knowhow`. A pure scheduled orchestrator nothing calls manually is correct as-is.

## Diagnostic evidence

Run `lucidos diagnostic-log query` yourself when debugging an intent.
See [Agent Sandbox](../agent-sandbox.md) for the access rules.
A maintainer bundle omits legacy log text; its absence does not establish an audit finding.
Check intents that promise a diagnostic export against `system-knowhow/lucidos-cli/subcommands-2.md` § `lucidos diagnostic-bundle`.
