# 0911: A secret redemption of a signed pairing QR lets the new device enroll its first passkey with no out-of-band code.

- **Status**: Accepted
- **Date**: 2026-12-19
- **Amends**: [0883](0883-owner-permission-approval-boundary.md)

## Context

ADR 0883 made a first passkey wait for one out-of-band (OOB) code. Someone
confirms the code on another device, or on the host with
`lucidos approvals confirm`. Phone users away from that device hit a dead end:
both buttons of the "Confirm approval session" dialog needed the code.

The OOB code proves one thing: the owner holds both devices. A pairing can
prove the same thing. The owner shows a QR on a device that already approves,
and the new device redeems its 130-bit secret (ADR 0615).

## Decision

A pairing grants first-passkey enrollment when two things hold:

1. The minting device signed `POST /auth/pairing-code` with a live attested
   approval key, as a `pairing-mint` owner-approval card.
2. The new device redeemed the pairing by its secret: a QR, a link or a
   pasted secret. It sent its session approval key with the redemption.

The grant is single-use and lasts 15 minutes in gateway memory. It binds to
the new device id and that session key. Grant-backed enrollment must carry the
session key's signature over the enrollment challenge and the new credential
id. It keeps every WebAuthn check. Anything less falls back to 0883's OOB
staging and leaves the grant unspent.

## Rationale

- **A signature, not a cookie, proves the minter.** ADR 0647 holds that only
  a signed claim proves the owner. A device cookie or the local token is a
  door credential, so an unsigned, local-process or remote-gateway mint pairs
  but grants nothing.
- **A secret, not a short code, proves the redeemer saw the screen.** ADR 0615
  accepts that someone can read a typed 8-digit code over a shoulder, so that
  redemption grants nothing.
- **The bound key proves the shell.** ADR 0883 holds that a paired cookie does
  not prove the shell. The grant therefore spends only on a proof from the
  private key the redeeming shell sent.
- **Losing the grant fails closed.** A restart or a revoke drops it, and the
  device falls back to OOB.
- **A stale key is refused, never downgraded.** A signed mint whose key the
  gateway no longer knows gets `approval_attestation_required`. The client
  renews its key and retries once. A silent unsigned mint would hand the user
  a QR that grants nothing.

## Consequences

- A phone paired from the desktop app, or from a browser that attests first,
  sets up approvals on its pairing screen with one passkey prompt.
- The OOB code stays as a fallback, behind **Use a code** in the "This device
  can't approve yet" dialog. It covers a headless install's first browser, a
  lost passkey, and plain-HTTP LAN origins.
- Devices paired before this change with no passkey must revoke and pair
  again, or use the code. A release notice says so.
- Cancelling a passkey or attestation prompt shows no error toast.

## Alternatives considered

- **A pop-up on the Mac for each waiting phone.** It still needs the Mac at
  hand, and adds a second surface to answer. The maintainer chose pairing.
- **Trust any pairing.** A cookie-only or local-token mint would let any
  local subprocess mint a QR that enrolls a passkey, which 0647 forbids.
- **Grant on a typed short code.** It can be read over a shoulder (0615).
- **Persist the grant.** A restart would keep a capability alive that no
  shell holds a key for. Memory only fails closed.
