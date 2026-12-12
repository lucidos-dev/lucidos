# 0892: Voice replies require caller words or an engine request

- **Status**: Accepted
- **Date**: 2026-12-12

## Context

An onset can be noise, even after a successful turn. A transcription can arrive
after another one. The device can still be playing an earlier reply.

## Decision

Amend ADRs 0200, 0211 and 0891. An onset can hold output until caller words
arrive. Realtime uses semantic detection with both automatic actions disabled.
Only a nonblank final earns a caller reply. Match items in commit order and
keep the cards present at each onset. Give failed or missing items a visible retry.

A cut reports rendered milliseconds separately for each queued reply.
Realtime truncates the matching audio item, including a finished reply.
Only the current generation can be cancelled.

## Rationale

The ordered voice socket preserves the same boundaries through paired gateways.
Playback gaps consume wall time without playing samples. Live keeps its own
spoken boundaries because it streams audio even in silence.

## Consequences

Waiting for transcription adds latency. The playback clock measures scheduled
output and cannot establish audibility. Older devices can still cut locally.
A silent delegation earns one brief acknowledgement while work remains active.
A result, caller follow-up or spoken acknowledgement supersedes that request.

## Alternatives considered

Automatic creation can answer a blank item before the caller says anything.
Changing the six-second watchdog cannot explain or prevent a reply at five seconds.
A new ask after a blank final must earn fresh words.
