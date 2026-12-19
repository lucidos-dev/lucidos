# 0842: Prove a gateway return address before saving it

- **Status**: Accepted
- **Date**: 2026-11-29

## Context

[ADR 0725](0725-gateway-pairing-return-access.md) lets a gateway register a callback with its paired peer.
Registration could succeed even when the peer could not reach the callback.
For example, a browser's loopback origin reaches a different machine when the peer dials it.

## Decision

The enabling gateway offers the External address, HTTPS origins from Access, and the page origin, in that order.
It sends its current process identity in the registration request header.
The peer reads the public health endpoint over verified transport and saves the route only when the process identity matches.
The enabling gateway saves its grant after the peer accepts a candidate.

## Rationale

The peer observes reachability from its own network.
Its probe uses the credential-free transport already used when issuing a return receipt.
The process identity provides a routing check, and the authenticated pairing continues to govern registration.

## Consequences

New receivers require the process header for registration.
Existing registrations and revocation continue to work.
Older receivers accept the original request body and may save a route without checking it.
Health advertises proof support so senders can preserve the legacy address choice for these receivers.
The proof leaves receipt lifetimes, grant generations, and the remote start setting intact.

## Alternatives considered

Rejecting loopback would break same-machine pairings.
Address ranges and hostnames cannot establish what a peer can reach.
A durable identity in public health would break [ADR 0719](0719-durable-gateway-pairing-identity.md)'s pairing boundary.
