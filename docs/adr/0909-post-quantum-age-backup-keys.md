# 0909: Mint hybrid post-quantum age keys by default; keep classic X25519 compatible

- **Status**: Accepted
- **Date**: 2026-12-18
- **Amends**: [0520](0520-backups-seal-to-an-age-recipient.md)
  (decision 1: X25519 recipient default)

## Context

Current `age-keygen` outputs hybrid post-quantum keys (`age1pq1...` and
`AGE-SECRET-KEY-PQ-1...`, ML-KEM-768 + X25519) by default.
`age 0.13` adds native `age::pq` support and deprecates minting new classic
X25519 keys.
Users pasting default `age-keygen` output into Lucidos backups or diagnostic
drops hit parse errors on `age 0.12`.

Plan: `docs/plans/2026-12-18-post-quantum-age-keys.md`.

## Decision

1. **New Lucidos backup keys are hybrid post-quantum age keys**
   (`AGE-SECRET-KEY-PQ-1...` / `age1pq1...`), minted via
   `age::pq::Identity::generate()`.
2. **Existing classic X25519 keys remain supported** across backups, restores,
   own-recipient setup, and diagnostic drops.
3. **Diagnostic bundle encryption refuses mixed PQ and classic recipient lists**,
   matching `age`'s specification.

## Rationale

Backups are long-lived archives that adversaries can store today and decrypt
later.
Hybrid ML-KEM-768 + X25519 protects new archives against harvest-now,
decrypt-later attacks while retaining X25519 security.
Matching `age-keygen`'s default also keeps Lucidos aligned with the `age`
ecosystem.

Keeping classic X25519 parsing and opening avoids breaking existing workspaces,
archived `.age` files, or users bringing classic keys.
Refusing mixed PQ and classic recipients preserves the post-quantum guarantee
of every PQ-sealed diagnostic bundle.

## Consequences

- **We keep** full compatibility with classic X25519 `.age` archives, own
  X25519 recipients, and legacy `.enc` backups.
- **We keep** one-step backup key creation with no key-type selector in
  Settings.
- **External CLI requirement:** opening a newly minted PQ `.age` archive
  outside Lucidos requires `age` v1.3.0 or newer (or a compatible `rage`
  release). Lucidos restore opens both PQ and classic archives directly.
- **Longer public keys:** `age1pq1...` recipients are ~1,959 characters long.
  Settings displays the public key in a bounded, scrollable box with Copy.

## Alternatives considered

**Keep minting classic X25519 keys by default.** Rejected. It diverges from
`age-keygen` and `age 0.13`, and leaves newly created long-lived backups
unprotected against future quantum decryption.

**Add a key-type selector to Backup settings.** Rejected. Most users should not
have to choose a cipher suite; users who need X25519 can still paste their own
`age1...` public key.
