# 0916: Settings → Devices uses the serving gateway directory for access, approval and revocation.

- **Status**: Accepted
- **Date**: 2026-12-21
- **Amends**: ADR 0825

## Context

The client joined workspace records to pairings by exact id. Relayed ids carry a prefix, so the same device appeared twice. Desktop re-pairing created another pairing. Owners could not see which devices could approve. Revocation left push subscriptions behind.

## Decision

The engine joins workspace records with the serving gateway's directory. The home gateway supplies approval facts and checks staleness before bulk revocation. Desktop renewal keeps the id and rotates credentials. Revocation leaves durable evidence that engines use to purge subscriptions and check each push.

## Rationale

Each fact has one authority. The client sends intent, not guesses about routing. An absent pairing alone proves nothing about agent browsers, device sessions or engines without gateways.

## Consequences

- One row shows access even before first use. Older peers can omit approval and older engines can omit access.
- Idle devices fold. Only the owner initiates revocation.
- The home gateway refuses a revoked device immediately. A disconnected peer stops push when it receives the replayed revocation.
- Relayed approval changes reach each serving gateway on the next request there.
- Engines configured with a gateway skip push if it cannot answer. Notifications remain in the panel. A fresh names-only answer from a legacy gateway preserves push until the gateway upgrades.

## Alternatives considered

- Stripping prefixes in the client only resolves the viewer's home gateway. It supplies no approval facts.
- Automatic expiry would revoke access without a decision from the owner.
- Purging every unknown id would also remove agent browsers and device sessions.
- Minting a new id and handing over records still grows the list and splits approval facts.
