# 0940: Emoji reactions default off and attach to the next turn instead of waking

- **Status**: Accepted (partially supersedes [ADR 0939](0939-emoji-reactions.md))
- **Date**: 2026-12-26

## Context

ADR 0939 woke the agent whenever a person reacted to the latest visible reply. In practice, waking on an ordinary acknowledgement spends a whole agent turn on a thumbs-up. Lucidos already has `ask_user_question` cards for blocking approvals and decisions.

## Decision

1. Gate emoji reactions behind the global `reactions_enabled` preference, off by default, matching `voice_enabled`. When off, the UI renders no reaction controls, reaction HTTP endpoints return 403, and the `react` tool is closed by `Gate::Reactions`.
2. Human reactions never wake the agent by default. `Change::prepare` records `wakes: false` and emits no `OrdinarySubmissionAccepted` wake; `with_reaction_context` attaches passive human reactions to the next turn's context instead.

## Rationale

A reaction is lightweight feedback. Attaching it to the next turn lets the agent calibrate without spending a turn acknowledging an acknowledgement. Existing `ReactionAdded` events and replay paths for earlier queued wakes stay intact so no workspace history breaks.

## Consequences

- Opted-in workspaces see reaction controls and agent `react` acknowledgements, while human reactions ride into the next user turn's context.
- Blocking approval flows continue to use `ask_user_question` cards rather than reaction wakes.
- Existing `deliver_reaction_wake` and `ReactionWakeFolded` replay paths remain supported for pre-upgrade queued wakes.

## Alternatives considered

Keeping wake-on-latest-reply or adding a separate per-reaction subscription API. Both add complexity without a clear win over passive context plus existing question cards.
