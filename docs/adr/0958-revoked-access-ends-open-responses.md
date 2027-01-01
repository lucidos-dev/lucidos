# 0958: Losing access ends every response still open under it

- **Status**: Accepted
- **Date**: 2026-12-28
- **Plan**: [`docs/plans/2026-12-28-revoked-access-ends-live-streams.md`](../plans/2026-12-28-revoked-access-ends-live-streams.md)
- **Amends**: [0356](0356-coding-agent-threads-get-a-built-in-terminal.md) decision 8, [0591](0591-the-relay-is-the-one-proxied-hop.md)

## Context

The gateway checks a caller's access once, when a request starts. ADR 0356
made a revoke close the device's open sockets, and ADR 0591 did the same for
relayed sockets. An ordinary response body was never tracked. A revoked device
therefore kept receiving live thread events until its connection dropped. So
did a device relayed through a gateway pairing that had ended.

## Decision

The gateway tracks every open response and socket by the access it was opened
under: a device, an incoming gateway pairing, or this gateway's own pairing
with a remote gateway. Ending that access ends the connection.

- **A cut body fails. It never finishes cleanly.** Its source is dropped too,
  so the connection behind it closes.
- **Large downloads are cut as well**, not only event streams.
- **A body of known size up to 64 KiB is left alone.** This keeps the answer to
  a device that revokes itself whole.
- **Each boundary that checks access also holds the response to it.** A relayed
  response is therefore tracked under the device and under the pairing.

## Rationale

Revoking means "this device sees nothing more from now on". A stream that
outlives the revoke breaks that promise without any sign on the screen.

One registry for bodies and sockets gives both the same order: register, then
re-check. A revoke removes the access, then ends what is registered. A revoke
that lands between the check and the registration still ends the connection.

## Consequences

- A download in progress on a revoked device fails, and the browser says so.
- A device whose credential is renewed by pairing again loses its open streams
  for a moment and reconnects. Its sockets already behaved this way.
- Content already delivered, or already handed to the network, is not recalled.
- A frame capability link names no device, so a revoke does not end a response
  opened with one. It reaches read-only app files and expires within an hour.
- A serving gateway that receives a relayed device's revocation ends nothing by
  itself. The device's home gateway closes its end, which closes the other.

## Alternatives considered

- **End event streams only.** Large downloads would still deliver a revoked
  device's data for as long as they last.
- **Let downloads of known size finish.** The owner chose against it: the size
  is known, but the data is still being handed to a revoked device.
- **Re-check access on every chunk.** An idle stream has no chunk to check, so
  its connection would stay open, and every chunk would take a shared lock.
- **Have the engine end its own streams.** The engine does not know the
  gateway's devices, and previews and badge streams never reach an engine.
