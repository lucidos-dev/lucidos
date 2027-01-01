---
name: Workspace audit: cross-cutting, Remediation
description: Part of Workspace audit: cross-cutting. Its index lists the sections it covers.
---

One part of the `system-knowhow/workspace-audit/cross-cutting` audit section. Load every part of the section to run it; the section file lists them.

## Remediation

Fixes run only on request, as the root's § Remediation says. A fix gets the
table for its finding, and the root's § Inline or a coding agent picks its
route.

### Rewriting a retired tool call

**Route: inline.** Each row rewrites prose or one call, and changes no control
flow.

| Old | New |
|---|---|
| An instruction to call the retired `execute_intent(intent_id: "<id>")` | `load_knowhow(id: "<id>")`, then do its steps in this turn |
| An instruction to run the work in a separate thread through the retired `execute_intent` | `run_thread`, only where the work truly needs its own thread |
| A passing mention of the retired `execute_intent` | the same sentence about `load_knowhow`, or delete it when it only described the old tool |

**A hit in `data/triggers/<slug>/trigger.toml` is not a file edit.** That file
is a copy of the trigger's `run`, written from its events. Rewrite the
`run.intent` with one `triggers(action="update")` call per trigger, per
`system-knowhow/triggers.md`. The engine then rewrites the file.

Verify by re-running the `retired-tools` scan. It should fall to zero.

User-only message delivery intents and transport receipts are internal bookkeeping. Thread deletion removes intents and cascades receipts with notifications, serialized with recovery.

Thread deletion also rebuilds the affected turn state and open tool call
projections from surviving events in the same transaction.

Thread deletion removes each record the thread owns, and each trigger's copy of its
events. `ThreadsDeleted` commits with that removal. A record that only mentions the
thread is no leftover: ADR 0192 lists what stays.

## Diagnostic evidence

Run `lucidos diagnostic-log query` for runtime evidence and check the reported status of each requested source.
See [Agent Sandbox](../../agent-sandbox.md) for the access rules.
A maintainer bundle omits legacy log text; its absence does not establish an audit finding.

- **Frontend previews through remote gateways.** Check instructions against `system-knowhow/lucidos-cli/subcommands-12.md` § `lucidos frontend-preview`.
  Flag instructions bypassing trusted pairing or copying device credentials as **broken**.
  The preview uses the opening gateway origin and requires no extra exposed port.
