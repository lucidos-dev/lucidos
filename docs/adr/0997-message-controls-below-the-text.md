# 0997: A message's reaction and copy controls take a row of their own below the text, replacing the last-line placement of 0986

- **Status**: Accepted
- **Date**: 2027-01-01

## Context

ADR 0986 put each message's reaction and copy buttons on the message's last line. On a phone they are always visible, and they sat tight under the line above. The maintainer found them crammed into the text and slightly small.

## Decision

The controls take a row of their own below the message text, with 16px icons. This replaces point 7 of ADR 0986. Its other points stand.

## Rationale

The row sits in normal flow, so text and controls cannot overlap at any width, text size or number of reactions. The app no longer measures the controls or reserves room in the text.

## Consequences

- Every agent message is one row taller, on desktop too. There the row stays empty until hover or focus.
- A message followed by steps keeps a small gap below its controls.

## Alternatives considered

- **Keep the last line and nudge the controls down.** They still crowd the line beside them.
- **Hang the controls in the empty space under a reply.** It adds no height, but the maintainer wanted more room. A wrapped row of reactions would also reach the next turn.
