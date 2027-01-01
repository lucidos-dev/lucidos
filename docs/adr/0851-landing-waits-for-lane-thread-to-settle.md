# 0851: A lane batch lands only when its thread settles

- **Status**: Accepted
- **Date**: 2026-12-02
- **Amends**: [0463](0463-landing-lane.md)

## Context

A clean lane turn can end while reviewers or test suites are still working.
Treating that turn as the end of the batch sent repeated "Landing paused:
hardening needed" notices while hardening was still in progress.
Lane turns also failed to arm the wake for background tasks left running.

## Decision

Attempt landing only when the lane thread settles. It has settled when
it is not running, has no open question or live event wait, and awaits no
child thread. If the projection is unavailable, log the failure and attempt
landing as before.

For a settled batch, send the hardening notice at most once per head.
Remember those heads in the driver for the lifetime of the batch, not across
engine restarts. A failed notice write does not consume the notice.

Arm background-task wakes when a lane turn ends cleanly, as for ordinary
turns. Merge-fix sessions keep their existing exclusion.

## Rationale

A clean turn end says nothing about work that will wake the lane again.
The existing thread projection distinguishes a pause from a settled thread.
If the projection fails, a notice is preferable to silently stranding a batch.

## Consequences

A batch that settles without hardening still tells the user what to do.
A new head can prompt another notice, and an engine restart clears the notice
history. Certification and the catch-up turn that runs hardening again do
not change.

## Alternatives considered

Deduplication alone still sends the first notice too early and leaves the
background-task wake unarmed. Durable deduplication would add storage just
to suppress a repeat after an engine restart.
