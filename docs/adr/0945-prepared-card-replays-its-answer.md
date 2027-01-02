# 0945: Retry a prepared question by id to read the answer without asking twice

- **Status**: Accepted
- **Date**: 2026-12-26

## Context

The owner can answer a prepared card before the native tool reports a failure.
Claude Code validates the hook's rewritten input and can reject the full card
where it accepted a short id. Asking again with a new id repeats the decision.

## Decision

This amends [ADR 0902](0902-prepared-question-cards.md). One call owns the
card, but another call on the same thread can read its recorded owner answer
by card id. The Claude Code hook echoes the native questions unchanged and
keys the answer by the exact question text the tool supplied.

## Rationale

The engine already committed the answer and any bound event together.
A retry reads that decision. It need not validate widgets or require new
introductory words because it shows nothing.

## Consequences

An open or queued card keeps its original waiter. A competing call gets a
refusal, not a second card. A canceled or superseded card has no decision to
replay. Admission still checks the claim under lock if two calls race.

Claude Code sees the id with the answer. The owner still sees the full card.
Late delivery and a retry may both report a pick, but neither repeats its event.

## Alternatives considered

- Cap the question length. That changes the input and assumes a native limit
  that can vary between clients.
- Match by text, digest, version or proposal. Different cards can share these
  values. A new id must always require a new decision.
