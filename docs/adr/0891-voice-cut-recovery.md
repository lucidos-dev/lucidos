# 0891: Cut queued playback locally and recover a wordless interruption once

- **Status**: Accepted
- **Date**: 2026-12-12

## Context

[ADR 0200](0200-a-breath-is-not-a-turn.md) protects continuous speech.
Playback can start before text or continue after a reply ends.
A delayed cut can arrive during the following reply.

## Decision

Keep the speech gate across transcript boundaries. Measure quiet between caller utterances.
The first utterance has no previous sentence to continue.
Compare microphone frames with recent speaker output before buffering any onset.

Stop local playback before sending the onset. Count replies from one on each socket,
advancing on each talker turn end. Only a cut naming the current reply cancels it.
Accept older clients' unnumbered cuts. A finished reply needs only a local stop.

After a cut, wait for that reply to end and for the client to report quiet.
Give the caller the normal answer window. Recover once with a speech-only request
if no words or newer reply intervened. Refuse tool calls from recovery.

## Rationale

The worklet sees the rendered signal even when the network delivers audio in bursts.
The ordered socket gives both ends the same reply boundaries across paired gateways.
Only the device sees the local gate close. A timer alone can expire during speech.

## Consequences

Recovery needs a client that reports quiet. Acoustic matching remains approximate.
A device can distort speaker output or delay it beyond the reference window.
No audio leaves the device for matching.

## Alternatives considered

Matching text comes too late to prevent an interruption. Muting the microphone
during playback would discard the caller's independent speech.
