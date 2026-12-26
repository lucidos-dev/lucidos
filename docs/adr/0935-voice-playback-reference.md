# 0935: Test media stream playback as the browser echo reference before changing the call default

- **Status**: Accepted
- **Date**: 2026-12-24

## Context

On iPhone loudspeaker calls, the assistant's own echo can interrupt the first reply. Microphone echo cancellation is already on.

## Decision

Test a hidden audio element that plays the speaker gain node through a media stream. Keep direct Web Audio playback as the default and fallback until device measurements justify a change.

## Rationale

WebKit may lack a playback reference for direct Web Audio output. [Erato's measurements](https://github.com/EratoLab/erato/pull/1725) suggest media stream playback can reduce that echo. Measure residual loudness before tuning the interruption rules.

## Consequences

Keep the same speaker reference for the classifier. Allow one media stream destination in the audio port for playback only. Continue to forbid recording and storage.

The extra hop can delay playback or change its volume or route. A fallback can lose buffered speech, so notify the caller without ending the call.

## Alternatives considered

The third adaptive canceller probe still failed 29 of 484 overlap trials at its best setting. Its filter could learn the caller's voice. Reject a second canceller in the client.
