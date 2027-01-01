# 0939: Reactions are events; a human reaction on the latest reply wakes the agent

- **Status**: Accepted
- **Date**: 2026-12-25

## Context

People and agents sometimes need only an emoji to acknowledge a message. A reaction to history should not interrupt the current conversation.

## Decision

Record reactions as thread events. Only a human addition to the latest visible reply can wake the agent, and an open card takes precedence.

## Rationale

A reaction belongs to a person across devices. Resolve ownership from the stored identity and current gateway aliases, not the number of users. Record retries and joins so removing a reaction cannot make a delayed retry wake the agent again.

## Consequences

Accept a wake with its reaction and deliver it in input order without consuming a draft. Fold it into passive context if a card opens first. An agent can finish with a reaction alone, without creating an empty reply or unread notification.

## Alternatives considered

A client-only fold cannot resolve ownership after a gateway merge. Sending a synthetic follow-up from the client risks losing the wake after a disconnect or answering a question by mistake.
