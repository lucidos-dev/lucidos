# 0986: Reactions and copy belong to one agent message

- **Status**: Accepted, point 7 superseded by 0997
- **Date**: 2026-12-31

## Context

A reply reaction was grouped by its turn, and the app drew one row under the newest text. An emoji therefore moved to each new message. Earlier messages in a turn took no reaction at all.

`ReactionAdded` already stored `reply_event_id`, the text the person reacted to. The projection dropped it.

## Decision

1. The reaction projection returns `reply_event_id`, and an add or a retry that names a reply matches only that reply.
2. The app draws a reaction row and a copy button on every drawn agent message. An *agent message* is the text between two steps, cards or markers.
3. The app matches a reaction to a message by the ids of all its text events. It sends the newest visible one.
4. The projection numbers the reactors within one response, so the app can count one person once when their devices named different texts.
5. A reaction that names no text, or a text the app does not draw, shows under the last message of the reply.
6. Two messages once drawn apart never merge, also when the Thinking step between them moves away.
7. The controls sit on the last line of the message, and take a new line only when that line has no room.

## Rationale

The engine compares ids only. Which text events form one message depends on steps and cards the app draws, so a copy of that grouping in the engine would drift.

The reactor number is meaningless outside its response. It answers "is this the same person" without a user id or a device id.

## Consequences

- The same emoji on two messages of a turn is two reactions.
- Hiding the earlier messages of a turn hides their emojis too.
- A request without `reply_event_id` behaves as before: it joins the caller's first matching reaction on that turn.

## Alternatives considered

- **Group messages in the engine.** It would copy the app's drawing rules, and break when a new card type splits text.
- **Return a user id for each reaction.** The projection exposes only a label, and one number is enough.
- **A row of its own under each message.** It added a blank line to every message, which the user turned down.
