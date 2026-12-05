---
name: Workspace audit: cross-cutting
description: The cross-cutting audit section: credentials in workspace code, broken references, duplicates, removed CLI flags, removed thread-summary fields, retired LLM tools and the retired work-item names.
sources: ["system-knowhow/js-sdk.md", "system-knowhow/js-sdk/*.md", "system-knowhow/lucidos-cli.md", "system-knowhow/lucidos-cli/*.md", "system-knowhow/coding-agent-flows.md", "system-knowhow/intent-registry.md", "system-knowhow/triggers.md", "system-knowhow/triggers/*.md", "crates/lucidos-cli/src/*", "crates/lucidos-core/src/llm/tools/*", "crates/lucidos-agents-api/src/engine/tools/*", "crates/lucidos-agents-api/src/api/threads*", "crates/lucidos-core/src/core/store/threads/*"]
---

# Workspace audit section: cross-cutting

One *audit section* of `system-knowhow/workspace-audit`. The root says how to
run it alone or in a full pass, how to merge its receipts, and how to write
the report. This file carries its scan, its checks and its fixes.

## Parts

This section is split into parts so each one fits a coding agent's tool output. To run the section, load every part below, in order.

| Part | Covers |
|---|---|
| `system-knowhow/workspace-audit/cross-cutting/scan` | Scan; Checks |
| `system-knowhow/workspace-audit/cross-cutting/checks` | Checks (continued) |
| `system-knowhow/workspace-audit/cross-cutting/remediation` | Remediation (Rewriting a retired tool call); Diagnostic evidence |
