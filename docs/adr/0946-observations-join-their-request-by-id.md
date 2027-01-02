# 0946: Observations name their written request event, never a time window

- **Status**: Accepted
- **Date**: 2026-12-26

## Context

Three refused Apply requests in the dev workspace could not be explained from
`EventHookObserved` alone. The row had no request identity, so investigators
matched each observation to its Apply request by time, within 9 ms. Every Apply
request is attempt 1, so `(change_id, attempt)` did not tell two attempts
apart either. The Software Factory hook also mapped every exception to one
"could not read or verify" reason, so a database timeout looked like bad
evidence.

## Decision

An observation of a written asking event carries that row's `event_id` as
`request_event_id`. Every observation carries a validated `subject` from the
asked payload, `built_in_refused`, and an optional typed `trace` from the hook.

## Rationale

- **The join must be exact.** Observers now start after the asking row is
  written, from the `Asked` token that `emit_asked` spends. The ID is the row
  itself, so two concurrent requests on one thread never swap observations.
- **Observing stays off the critical path.** The request never waits on an
  observer. The observers start after the append instead of before it, which
  delays the observation by one write and never the request.
- **No observation is lost.** A failed write, an append that writes no row and
  a dropped token each start the observers once, without a request ID. The
  token's `Drop` covers the last case.
- **A trace is typed, never free text.** A hook may name evidence event IDs by
  role and one failure category. Unknown keys, roles or categories make the
  answer invalid. So no libpq or Git detail, and no secret, can reach a row.

## Consequences

- An observation of an unwritten event (a deferred Apply refusal, a held
  proposal, a lane landing) has no request ID. Two such observations with the
  same subject are not told apart. Binding each to its outcome row needs a
  change at every such site, and stays deferred work.
- New fields are optional, so old rows replay unchanged and old hooks still
  parse.
- An engine older than this change reads a hook answer with `trace` as invalid.
  A hook that sends `trace` states the engine it needs.
- Enforcing hooks and `EventHookRefused` are unchanged.

## Alternatives considered

- **Join by time window.** What investigators did by hand. It breaks as soon
  as two requests land close together, and it gives a plausible wrong answer
  rather than none.
- **Join by `(change_id, attempt)`.** Not unique: Apply retries reuse attempt 1.
- **Write a request row on every observed path.** It would change Apply and
  lane semantics on refusal paths that write nothing today. An outcome row is
  also not the request.
- **Let a hook return free-text diagnostics.** Rejected: the plugin's rule is
  that libpq and Git output never leaves the script, and free text cannot be
  checked for secrets.
