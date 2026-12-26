# 0912. Bootstrap shell state with a conditional snapshot read

- **Status**: Accepted
- **Date**: 2026-12-19

## Context

Cold start, resume and stream repair each read overlapping shell state from
many narrow routes. A document can join a shared event stream that is already
open. Transient frames have no sequence, and the shell reads from multiple
sources rather than one atomic projection.

## Decision

1. Read `GET /api/v1/bootstrap` alongside the stream. The client can request it
   again without reopening the stream.
2. Order on the client. Hold global frames while the snapshot applies, then
   replay them. Track overlapping reads per slice so stale results do not
   overwrite newer applied data.
3. Include shell-wide state only. Keep thread data outside the 25 slices.
4. Use the same read for cold start, resume and gap repair. Keep narrow reads
   for events that invalidate one slice and for panel refresh.
5. Return data or an HTTP-shaped error per slice. Share the narrow route's
   read function and the loader's `Loadable` transitions. Preserve data on
   failed rereads; one slice failure does not fail the others.
6. Scope the response to the device header. Use a weak body-hash ETag and
   answer a matching conditional request with a bodyless 304. Keep snapshot
   state and validators in memory only. Events remain authoritative.
7. Use existing slice limits, bounded engine read concurrency and a 512 KB
   raw response budget test.

The lightweight `store/bootstrap.ts` facade preloads the lazy handler table
with the App shell. Mount waits for handler code, not the HTTP response. The
snapshot claims its slices before passive views can start duplicate reads.
Engine version applies synchronously once the handlers are ready.

Startup and first stream open may each request a snapshot; overlapping callers
join the same in-flight request. The first stream open always asks again, even
after a completed startup read. Frames are dropped until restore admission, so
only a read after it closes that gap. A matching ETag keeps the second read a
bodyless 304. Resume, lag and reconnect retain separate
thread, form, artifact and client-build repairs. They add no timers or
listeners.

A bootstrap 404 uses the narrow loaders for older engines. A missing slice
uses only its own loader. Other request failures do not rebuild the burst.

## Rejected alternatives

- **First stream frame:** a document that joins an existing shared stream
  misses it, and resume would have to reopen the stream to ask again.
- **Server cursor:** a cursor cannot order unsequenced transient frames or
  describe cuts across the independent slice sources.
- **Persisted snapshot:** creates another copy to scope, invalidate and
  reconcile, without replacing the event stream as the source of truth.
- **Split response body:** adds request coordination and weakens the request
  budget. Per-slice results and size limits address isolation and size without
  that split.

## Consequences

The client keeps one set of slice transitions and can repair shell state with
one joined read per gap. The first-paint JS ceilings remain 1950 kB for the
set and 600 kB for entry. The [original plan](../plans/2026-11-19-bootstrap-snapshot.md#phase-5-measure-and-record)
records the measured request windows and production bundle sizes.
