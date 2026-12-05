# 0840: A thread link resolves through an outgoing gateway pairing first, and a peer-install jump needs a tap

- **Status**: Accepted
- **Date**: 2026-11-29
- **Amends**: [0196: A cross-gateway thread link navigates to the peer gateway's own origin](0196-cross-gateway-link-navigates-to-the-peer-origin.md)

## Context

An agent on the packaged gateway spawned a thread into `dev` with
`lucidos spawn-thread --to dev@dev-local`. The routed spawn printed JSON with no
link, so the agent wrote `thread:dev/<id>` by hand. The owner tapped it on a
phone paired only with the packaged gateway.

The page's gateway serves no `dev`, so the client asked for a peer install
(ADR 0196) and navigated to the dev gateway's own port. That gateway had never
met the phone and showed its full-page pairing screen. To the owner it looked
like a logout.

The owner had already paired the two gateways. The remote route
`/dev@dev-local/` on the page's own origin would have opened the thread with no
new device pairing.

## Decision

1. A routed spawn returns `link: "thread:<workspace>@<remote>/<id>"`, the form
   the page's gateway can resolve.
2. A bare workspace name the page's gateway does not serve resolves next
   against its outgoing gateway pairings, by the remote gateway's own listing.
   Exactly one carrying remote opens through the remote route. Several are
   named, and none opens.
3. Only then does the client ask for a peer install. It no longer navigates on
   its own: a toast names the install and port, says the device must be paired
   there, and offers **Open anyway**.

## Rationale

**The pairing route widens no authority.** ADR 0196 refused a proxy because it
would widen a device pairing into authority over another install. A gateway
pairing is the owner's explicit grant of exactly that reach, and the remote
route already carries it for qualified links. Using it for a bare name the
pairing's own listing carries adds no new trust.

**A pairing screen the user did not ask for reads as a failure.** ADR 0196
called the peer's pairing screen the honest answer to an unauthenticated
navigation. It is honest only when the user chose to go there. A link tap does
not say "leave this gateway", so the toast says it and lets the user choose.

## Consequences

- A phone paired with one gateway reaches threads on any gateway that gateway
  has paired with, through links agents now write in the right form.
- Two installs on one machine with no gateway pairing cost one extra tap.
- ADR 0196's composition rules (probed scheme, port check, tab key) still hold
  for the jump behind **Open anyway**.

## Alternatives considered

- **Keep the silent jump and fix only the CLI link.** Old bare links and
  hand-written ones would still hit the wall. Rejected.
- **Probe whether the device is paired with the peer before jumping.** The peer
  sends no CORS headers for that. Pairing cookies are per host, not per port,
  so the page cannot read the answer. Rejected.
- **A new read-only proxy endpoint.** The remote route already serves the full
  thread through the pairing. Rejected as duplicate surface.
