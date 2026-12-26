# 0855: Tall widget size and local size suggestions

- **Status**: Accepted. Amends [ADR 0633](0633-xl-widget-size.md). [ADR 0936](0936-tall-video-first-render.md) changes Tall's dimensions, rank and initial sizing for video.

## Context

The built-in video player showed portrait clips in a wide or square box.
The clip kept its shape, but it occupied little of the box.
A portrait preview needs a taller box without making a separate grid for video.

## Decision

Add `tall`, an opt-in widget size one cell wide and two high.
At full cell size it is 10 by 20.75rem, on a dashboard or in a thread.
The fallback order is small, medium, tall, large, then XL.
Undeclared widgets still take medium, small and large, in that order.

A widget can call `lucidos.ui.preferSize(size)` to suggest a declared size to its inline card.
A user pick always wins, even if a later manifest no longer offers that size.
The host remembers the suggestion on that device for the widget instance, with no event or server write.
Dashboard tiles, question options and Canvas ignore the suggestion.

The video player suggests Tall for a portrait poster and Medium otherwise.
A portrait clip in a Tall box fills the box, with the controls over its lower edge.
A non-portrait clip in Tall still fits without cropping.
Other sizes and fullscreen keep their existing layout.

## Rationale

- **One box contract.** A named grid size keeps cards and tiles consistent.
- **The user keeps control.** The player learns the shape, but not how big the user wants it.
- **No new shared state.** A suggestion is a display hint, not a user action to sync.

## Consequences

- An existing widget offers Tall only if its manifest adds it.
- A portrait card may resize on its first view on a device.
- A tile already on a dashboard stays where it is. A user can choose Tall in its size picker.
