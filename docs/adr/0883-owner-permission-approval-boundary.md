# 0883: Standalone app tabs run in an opaque iframe wrapper, and permission-card approvals require a session-bound key attested via WebAuthn or Tauri IPC.

- **Status**: Accepted
- **Date**: 2026-12-09
- **Amends**: [0882](0882-app-popouts-use-isolated-workspace-frames.md)
- **Amended by**: [0911](0911-pairing-grants-first-passkey.md): a secret redemption of a signed pairing QR replaces the first passkey's out-of-band code.

## Context

Embedded apps run in opaque iframes (ADR 0227) and call workspace APIs through `app_reach_policy.rs` (ADR 0231), where permission-card answers are `Host`-only.
Standalone app tabs at `/<slug>/app/<id>/` still loaded as same-origin top-level documents without an enforcing CSP `sandbox`.
Those tabs inherited the paired-device cookie and gateway stamp (ADR 0647), allowing an app document to share the workspace shell's origin.

In addition, only `answer-question` checked `Referer`, while `/command-permission/consent`, `/mcp-permission/consent`, and `/mcp/consent` checked only device attestation.
Relying on `Referer` or paired cookies alone cannot separate the trusted workspace shell from other same-origin documents.

## Decision

1. Serve a minimal, chromeless, trusted Lucidos host wrapper on top-level navigations to `/<slug>/app/<id>/` and `/app/<id>/`.
   The wrapper mounts the app inside an opaque `<iframe>` (no `allow-same-origin`) backed by the existing app bridge and ADR 0238 frame capabilities.
2. Attach enforcing CSP `sandbox allow-scripts allow-forms allow-downloads allow-modals allow-popups allow-popups-to-escape-sandbox; object-src 'none'`, `X-Content-Type-Options: nosniff`, and `Referrer-Policy: no-referrer` to all direct app HTML/SVG responses on `200` and `304`.
   The popup escape keeps ADR 0882's external links working. It grants no origin.
   Refuse Service Worker requests under `/app/*`.
3. Require a request-bound owner-approval claim inside `x-lucidos-gateway-stamp` across all four permission-card answer routes through one unified `require_owner_approval` gate.
4. Generate a non-extractable ECDSA P-256 keypair in workspace-shell JS memory and register its public key on the gateway once per shell session.
   Registration requires WebAuthn (`userVerification: 'required'`) on browsers, silent Tauri IPC in the macOS `.app`, or out-of-band confirmation on plain-HTTP LAN.
   Enrolling the first passkey also needs one out-of-band confirmation. Later sessions need only the passkey.

## Rationale

Opaque-wrapping standalone app tabs removes app-authored code from the shell origin while keeping `/<slug>/app/<id>/` URLs intact.
No second browser origin, port, or DNS record is needed across `localhost`, Tailscale HTTPS, desktop, phone, or headless installs.

Enforcing CSP `sandbox` on direct app document responses guarantees defense in depth even when a document is opened directly or revalidated via `304`.
Refusing Service Worker requests under `/app/*` prevents an app path from claiming origin-scoped worker control.

Binding permission-card approvals to a non-extractable in-memory key attested by WebAuthn or Tauri IPC gives cryptographic proof of shell ownership.
Every permission tap after initial session attestation stays single-click without reloading the shell or losing unsent input.
Ordinary `UserQuestionAsked` cards (`!is_engine_card`) remain distinct and outside the owner-approval gate.

## Consequences

- Standalone app tabs execute with `window.origin === 'null'` and keep working `lucidos.*` `App`-reach capabilities while `Host`-only routes are refused.
- All four permission-card routes enforce one unified owner-approval contract; cookie-only stamps, replayed nonces, and mutated payloads are refused.
- Revoking a paired device immediately clears all registered ephemeral approval keys for that device.
- Browser and phone users see one biometric or passkey prompt per shell session. The first passkey enrollment adds one out-of-band code. Tauri desktop approvals stay silent and single-click.
- Plain-HTTP non-localhost LAN and authenticator-less browsers use one-time out-of-band confirmation (`lucidos approvals confirm <code>` or a paired device).

## Alternatives considered

- **Second origin per app or dedicated app subdomain**: requires extra ports, TLS certificates, or wildcard DNS that break single-host Tailscale (`*.ts.net`) and zero-config installs.
- **`Referer` or custom header checks alone**: a same-origin document can forge custom headers and does not establish an authentic user-verified boundary.
- **Per-approval WebAuthn prompt on every card**: causes excessive biometric friction during active coding-agent sessions.
  The signed payload leaves room to add optional step-up on standing grants (`Always allow`) later.
- **Storing the approval key in `IndexedDB` or `localStorage`**: exposes the key handle to any script that ever ran in the origin, defeating session-memory isolation.
