# 0933: A read sighting names its read request by a generation the summary carries, not by the moving summary version. Amends 0409

- **Status**: Accepted
- **Date**: 2026-12-24
- **Amends**: [0409](0409-review-lists-read-requests.md)

## Context

ADR 0409 clears a read request once the end of the reply has been on screen
for the seen dwell. The page reported the sighting with the thread's
`summary_version`, and the engine recorded `ThreadReplySeen` only when the row
still held exactly that version. A sighting older than a newer request was
refused that way.

But a trigger bumps `summary_version` on every change to the row, from any
writer (ADR 0329). Some writers never broadcast a thread aggregate. A composer
draft save returns its version in a compose report, which the page keeps as the
draft's revision only. So the page fell one version behind, and its sighting got
409. The request stayed in Review until an unrelated aggregate arrived.

On a team gateway (ADR 0623) the same check refused a second person. The first
person's `personal` sighting appended a device, which moved the version under
everyone else.

## Decision

The summary carries `read_request_generation`. Only the `ThreadReadRequested`
projection arm moves it, one step per request set. List rows and aggregates
carry it, the page sends it, and the engine checks it instead of the version.

## Rationale

The generation names exactly the request the page saw, and nothing else moves
it. A silent write, a draft save or another person's sighting leaves it alone,
while a newer request changes it. So a sighting of the current reply always
clears, and a stale one is still refused.

A per-thread counter is local to the projection arm. The request's event
sequence would also name it, but the arm does not receive the sequence, and
`EventMeta::event_id` is optional.

## Consequences

- **The wire only grows, within workspace-client contract 5** (ADR 0723 §3). A
  peer gateway can serve its own client build for this workspace (ADR 0807).
  - The route keeps `summary_version` required and adds an optional
    `read_request_generation`. Without the generation it keeps the version
    check, so an older client behaves as before.
  - The page sends both. An older engine ignores the unknown field.
  - `ThreadReplySeen` keeps its required `seen_version` and adds an optional
    `read_request_generation`.
  - The version check is a temporary measure, "Read sightings without a read
    request generation" in `docs/temporary-measures.md`.
- **One person's devices count once, under the thread lock.** A `personal`
  `ThreadReplySeen` carries `reader_devices`, the devices of the person who
  read. The EventBus refuses it when any of them already saw the request. The
  moving version used to give this refusal as a side effect.
- `summary_version` stays trigger-owned and keeps ordering every summary the
  client receives.

## Alternatives considered

- **Broadcast an aggregate from every summary write.** Rejected: a sighting
  still races any write between the last aggregate and the post, and every
  draft save would fan an aggregate to every device.
- **Make the compose report advance `meta.summaryVersion`.** Rejected: it fixes
  one writer, and the next silent writer brings the bug back.
- **Accept any version at or above the client's.** Rejected: it would let a
  sighting of an older reply clear a newer request.
- **Resolve the person's devices inside the EventBus from the gateway user
  snapshot.** Rejected: that global can change between the route and the
  check, and the route already resolved the reader.
