---
name: Workspace audit: cross-cutting
description: The cross-cutting audit section: credentials in workspace code, broken references, duplicates, removed CLI flags, removed thread-summary fields, retired LLM tools and the retired work-item names.
sources: ["system-knowhow/js-sdk.md", "system-knowhow/js-sdk/*.md", "system-knowhow/lucidos-cli.md", "system-knowhow/lucidos-cli/*.md", "system-knowhow/coding-agent-flows.md", "system-knowhow/intent-registry.md", "system-knowhow/triggers.md", "system-knowhow/triggers/*.md", "crates/lucidos-cli/src/*", "crates/lucidos-llm/src/llm/tools/*", "crates/lucidos-tools/src/engine/tools/*", "crates/lucidos-api-threads/src/api/threads*", "crates/lucidos-store/src/core/store/threads/*"]
---

# Workspace audit section: cross-cutting

One *audit section* of `system-knowhow/workspace-audit`. The root says how to
run it alone or in a full pass, how to merge its receipts, and how to write
the report. This file carries its scan, its checks and its fixes.

Permission-card routes require a verified approval key from the Lucidos shell.
Standalone app tabs run sandboxed without shell permission authority.
Use `lucidos approvals confirm` when a browser needs out-of-band confirmation.
Prepared question cards also require agent attestation, but grant no permission.
A standalone script or app cannot prepare a card for another thread.
Flag instructions that prepare a replacement card after a delivery failure.
Check the retry rule in [the CLI reference](../lucidos-cli.md#lucidos-prepare-question).
OAuth history repair needs a separate verified-device permission for each mode.
Do not treat a dry-run result as proof that the history is clear of retired values.

`run_coding_agent` accepts `reasoning_effort: "persistent"` only for Codex with `gpt-6.3-astra`. Other backends, models, and `run_thread` reject it.

`ThreadSummary.proposal_hook_refusal` is an additive optional summary field and removes no existing fields.

Flag decision scripts that use plain `lucidos wake-parent yes` to bypass a batch as **broken**. Check caller and wake-mode constraints in [the wake-parent reference](../lucidos-cli/subcommands-7.md).

For still-active scripts, flag calls to retired built-in check commands or
routes as **broken**. Read live status with the [Factory status reader](../lucidos-cli/subcommands-10.md#reading-the-software-factory-main-check).

Only a local trigger can seal or open its event projection. Check that tools treat a refused checkpoint as a signal to replay events.

## Parts

This section is split into parts so each one fits a coding agent's tool output. To run the section, load every part below, in order.

| Part | Covers |
|---|---|
| `system-knowhow/workspace-audit/cross-cutting/scan` | Scan; Checks |
| `system-knowhow/workspace-audit/cross-cutting/checks` | Checks (continued) |
| `system-knowhow/workspace-audit/cross-cutting/remediation` | Remediation (Rewriting a retired tool call); Diagnostic evidence |
