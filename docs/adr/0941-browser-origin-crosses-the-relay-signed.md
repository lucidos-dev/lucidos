# 0941: The browser's origin crosses the relay as a signed value

- **Status**: Accepted
- **Date**: 2026-12-26
- **Amends**: [0622](0622-gateway-owns-oauth-callback.md)

Plan: `docs/plans/2026-12-26-browser-origin-crosses-the-gateway-relay.md`.

## Context

ADR 0622 gives a browser on another machine a web redirect URI on its own
origin. It read that origin from the raw `Origin` header, and assumed the
gateway passes it through. Two hops do not:

- the relay consumes `Origin` on every request (ADR 0591);
- the proxy consumes an `Origin` it vouches for (ADR 0587).

So a phone on a remote workspace was refused, although its page was https. An
agent-started flow had a second gap. After an engine restart the engine took any
device it had not heard from for a local browser, and sent it to loopback.

## Decision

1. **The gateway facing the browser validates the origin, and only that gateway.**
   It accepts one http or https `Origin` from a same-origin request.
   `Sec-Fetch-Site: same-origin` proves that. Without the header, the origin must
   match the request authority.
2. **The origin travels as a signed value, never as `Origin`.** Between gateways it
   is an HMAC under the pairing credential, bound to the relay claim. From a
   gateway to its engine it is a gateway stamp, bound to workspace, device and
   origin. Every hop strips a client's copy, and an unverified value reaches no
   reader.
3. **The engine records why an origin is missing.** Each cause has its own refusal,
   and only "not seen yet" advises a retry.
4. **A named device the engine has not heard from is not local.** Only a flow with
   no device at all keeps the loopback fallback.

## Rationale

**Forwarding raw `Origin` over the relay would weaken the cross-origin gates.** They
compare `Origin` with the host the engine sees, and B's host is not the browser's.
A separate value leaves every gate exactly as it was.

**The browser's own origin is the only authority.** The gateway cannot derive it from
its configuration. A reverse proxy, a custom certificate or a self-hosted control
server can give the page any name and port.

**A retry that cannot work is worse than a plain refusal.** An old gateway or a
missing key does not heal on a second attempt, so those sentences name the update
or the restart instead.

**Loopback on a phone is the worse mistake.** The provider would send the code to a
port nobody serves. A desktop refused once recovers on its next request, because
its gateway stamps it local each time.

## Consequences

- A browser on any https hostname and port can connect an account, on a local or a
  remote workspace, from Settings or from an agent.
- A remote workspace needs both gateways and the engine on this release. With an
  older part, Connect refuses as before.
- An engine with no stamp key cannot verify the origin. Over the relay it refuses.
  Reached directly over https it still reads raw `Origin`, which is a registered
  temporary measure.
- After an engine restart, an agent's first Connect can ask for a message from the
  device before it works.
- The registered URI list, the https rule, the client secret rule and the `state`
  check are unchanged.

## Alternatives considered

**Forward raw `Origin` over the relay.** Breaks the cross-origin gates, as Rationale
explains.

**Let the engine trust an unsigned header.** Any client could then name the origin.

**Put the origin in a version 2 relay claim.** An older B rejects unknown claim
versions, so every relayed request would fail (ADR 0622).

**Persist the browser context.** It would remove the first refusal after a restart,
at the cost of a stored address that goes stale when the device moves.
