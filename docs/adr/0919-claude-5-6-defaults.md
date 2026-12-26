# 0919: Claude 5.6 defaults keep 5.5 pins and step down on unavailable routes

- **Status**: Accepted
- **Date**: 2026-12-21

## Context

Opus and Sonnet 5.6 match their predecessors' list prices, including cache rates and long contexts.
Both improve general capability and reduce cost per task at every measured effort.

## Decision

Use Opus 5.6 medium for new chats and Claude Code, and Sonnet 5.6 for triggers.
Keep 5.5 available and preserve every saved selection.

## Rationale

Automatic chat and trigger choices can step down to 5.5 when a provider lacks 5.6.
GitHub does not list 5.6. Adding speculative Copilot routes would block fallback on errors (ADR 0836).

## Consequences

Copilot alone keeps 5.5. A configured metered Claude route can now win over Copilot for automatic defaults.
OpenRouter alone moves from Sol to the stronger, more expensive Opus.
Vertex alone still prefers Gemini for chat. A refusal affects fresh selections, not recorded threads.

## Alternatives considered

Keep Pi on Neon pending measured coding results. The 5.6 coding bands still use general scores.
Codex cannot route Claude. Copilot keeps Fusion. Keep measured evaluation rosters and the 5.5 calibration reference unchanged.
