# 0952: A tap on a reaction toggles your own, and one short sound marks a live change

- **Status**: Accepted
- **Date**: 2026-12-28

## Context

A tap on a reaction pill opened the "Reactions" details. Joining a reaction somebody else had added took the picker and a search. The user also asked for motion and a subtle sound when a person or an agent reacts.

## Decision

1. A tap on a pill adds the viewer's own reaction, or takes it back. Press and hold, right-click and Shift+F10 open the details.
2. A reply that takes no reaction opens the details when the viewer taps somebody else's pill.
3. A sound plays for the viewer's own tap, and for a live `ReactionAdded` from somebody else in the thread on screen. One frame plays at most one sound.
4. A first load, a gap repair and a user mapping refresh are silent. An arrival that lands off screen stays silent on return.
5. The global `reaction_sounds` preference turns the sound off. It is on by default, and a voice call mutes it.

## Rationale

Toggling is what people expect from a reaction pill, and joining is far more common than reading the list. On desktop, hovering a pill names who reacted.

The event's own id decides what is an arrival, not a comparison of two reads. A comparison cannot tell a new reaction from one the viewer missed while disconnected, so a reconnect would play a chorus.

The store publishes a cue and knows nothing about audio. The thread view plays it. The sound code never sets an audio session type, so an iPhone on silent stays silent.

## Consequences

- The details need a second gesture on touch, with no visible hint.
- A browser that blocks audio plays nothing before the first tap or key press. A blocked cue is dropped, never queued.
- Sounds are synthesized, so no audio file ships.

## Alternatives considered

- **Keep the tap on the details, and toggle inside them.** Two steps for the common action.
- **Flying emoji, a spin or a bounce.** The user found them too much. The pulse is one faint ring and a small swell.
- **Sound for every thread.** Notifications already cover threads that are not on screen.
