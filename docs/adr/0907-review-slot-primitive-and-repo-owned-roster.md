# 0907: Repositories choose review slots and stop rework loops; the engine exposes runnable capabilities

- **Status**: Accepted
- **Date**: 2026-12-18
- **Amends**: [0854](0854-adaptive-hardening-and-build-throughput.md), [0898](0898-repository-review-budgets.md)

## Context

Plan and hardening reviews sometimes ran for hours. Rewrites retained evidence from before the rewrite, so a new finding could send the same region back to a full panel. Each panel used distinct coding agents, even when Pi could serve several model families. Changing that policy required rebuilding the engine.

## Decision

The engine exposes runnable review capabilities and accepts explicit coding agent, model, and effort slots. It validates each slot and reports unavailable slots. The capabilities endpoint is Host-only because it exposes host configuration. Review rounds count once even if several slots use the same coding agent.

Lucidos's repository owns the roster and prompts. It favors distinct model families on Pi, preserves eligible Claude Code subscription billing, and uses Copilot when a family cannot run on Pi. The roster prefers Astra to Sol for OpenAI and avoids the two highest efforts.

The first panel discovers problems across the full range. A rewrite resets only churn detection and gets a one-reviewer delta. The cap and earlier dispositions stay intact. Authors may downgrade a narrow but real finding to `edge` with a reason. A later verdict can reopen it.

## Rationale

A model family gives a review a different perspective even when it shares a coding agent with another reviewer. Provider availability and billing determine which slots can actually run. The split lets each repository change its policy without an engine build, as in [ADR 0746](0746-event-hooks-can-stop-progress.md).

A rewrite addresses the evidence that triggered it. Reviewing the rewrite keeps attention on new risk instead of reopening settled regions. Reserving `blocking` for supported-path, data-integrity, or security defects keeps the decision focused on what warrants another round.

## Consequences

Callers that omit explicit slots keep the engine's default roster. Lucidos falls back to a reviewer count when the installed CLI or engine lacks capabilities. Other probe errors stay visible. Codex remains unavailable for review. The repository reports downgrades alongside fixes and rejections.

## Alternatives considered

- **Lower the caps.** This turns repeat work into more escalation cards without removing its cause.
- **Keep one slot per coding agent.** This makes a slower harness necessary even when Pi can serve the same model family.
- **Review the full range after a rewrite.** This repeats discovery and lets findings from before the rewrite trigger another one.
