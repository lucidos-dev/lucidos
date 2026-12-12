# 0864: An upward wheel that leaves the live edge retires the follow at the wheel event, since WebKit can drop its scroll

- **Status**: Accepted
- **Date**: 2026-12-05
- **Related**: [0768](0768-transcript-scroll-state.md)

## Context

The follow used to retire only on a scroll event: off the live edge, not on
our held position, and inside the reader's gesture window. Two earlier rounds
of a desktop-webkit flake taught the ride to wait for an upward wheel's scroll
event. It now waits up to 1 s, so our next carry write cannot cancel the wheel.

A third round showed the opposite order. In 1 of 30 repeated runs, our carry
write came 6 ms before the wheel event. That write's own scroll event arrived
4 ms after the wheel. The wheel's 200 px never applied, and no scroll event
ever left the edge. WebKit had not yet committed our write to its scrolling
tree, and the commit overwrote the wheel's delta. JavaScript cannot see or
prevent that.

## Decision

A wheel up that is sure to leave the live edge retires the follow when the
wheel event arrives. It takes the same transition a leaving scroll takes: it
disarms while the reply streams and parks once the reply is done.
`wheelLeavesTheLiveEdge` (`readerInput.ts`) defines "sure to leave": a
vertical upward delta with room above, more than the 2 px resting slack in
pixel mode, and no Ctrl (a pinch zoom). No inner scroller under the pointer
may take it, such as an expanded step output with room above.

## Rationale

The wheel is the reader's request; the scroll event is only the platform's
report of it. ADR 0768 says every move should trace to what the reader asked
for. Waiting for the report lets a dropped delta silently keep a reader on a
ride they tried to leave.

## Consequences

- When WebKit drops the delta, the toggle still turns off. The reader stays
  where they were and the reply grows below them; their next notch scrolls.
- The scroll-event path still retires the follow for every other input
  (scrollbar drag, touch, keys), and the owed-scroll wait still protects them.

## Alternatives considered

- **A longer owed window.** It protects only writes made after the wheel. The
  dropped delta came from a write made before it.
- **Re-apply the wheel's delta ourselves when no scroll arrives.** A late but
  real scroll would then land twice, and the app would move the reader by a
  guess.
- **Retry the wheel in the e2e test.** That hides a real reader-facing drop
  behind the test's single synthetic notch.
