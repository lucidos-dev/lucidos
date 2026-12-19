# 0892: Voice replies require caller words or an engine request

- **Status**: Accepted
- **Date**: 2026-12-12

## Context

An onset can be noise, even after a successful turn. A transcription can arrive
after another one. The device can still be playing an earlier reply.

## Decision

Amend ADRs 0200, 0211 and 0893. An onset can hold output until caller words
arrive. Realtime uses semantic detection with both automatic actions disabled.
Only a nonblank final earns a caller reply. Match items in commit order and
keep the cards present at each onset. Give failed or missing items a visible retry.

Wait for the call loop to accept the final before requesting a Realtime reply.
When the caller needs to repeat an ambiguous choice, omit that input from the
provider reply and ask for a fresh answer.

Send references to accepted input and prior context. Later commits wait outside
that response's input even when they already exist in the provider conversation.

A cut reports rendered milliseconds separately for each queued reply.
Realtime maps the played offset across audio items, including finished replies.
It waits for the matching completion before truncating a reply still generating.
Only the current generation can be cancelled.

A reopened microphone gate keeps the first card snapshot within an utterance.
During a cut, Live accepts a delegation whose own offset finalizes newly timed caller words.
Keep a sentence that crosses the reply start whole. If its placement is ambiguous
during a cut, save it in the transcript and ask the caller to repeat it.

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
