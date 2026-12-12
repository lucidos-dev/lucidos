# 0880: Diagnostic bundles can include an owner note and a destination-rendered thread timeline

- **Status**: Accepted
- **Date**: 2026-12-09
- **Amends**: [ADR 0716](0716-diagnostic-bundles.md).

## Context

The same failure can have different causes. The logs show what ran, but not
what the owner expected or which thread exposed the problem.

## Decision

Let the owner attach an optional note of up to 4,000 characters. Send it as
written to every destination, except that registered secrets are masked. The
consent sentence explicitly says the note is sent as written.

Owners can report from the thread menu or a failed reply. The report names
its context in the dialog. The bundle manifest records the thread ID and,
for a failed reply, the event ID.

## Rationale

A note lets the owner explain what happened without opening up the rest of
its conversation. IDs link the report to the operation the owner picked.
Stripped steps give the maintainer enough evidence to follow that operation.

## Consequences

- A thread report includes its last 500 events. The maintainer sees type,
  time, ID, status, duration, error code and built-in tool names. Free text
  renders as `<text N chars>`. Custom and MCP tool names render as `<tool>`.
- An owner workspace keeps the steps and their text with secrets masked.
  The consent sentence distinguishes the two renderings.
- Saving a bundle follows the selected destination. A maintainer file is
  encrypted for the pinned recipient list. A workspace file uses the owner
  rendering.
- The maintainer destination stays disabled in builds without pinned keys.

## Diagnostic drop contract

The release pins the origin and path to `https://lucidos.dev/api/diagnostic-drop`.
No request follows redirects. Require HTTPS and return `Cache-Control: no-store`.
The drop never receives a private key or attempts decryption.

| Request | Authentication | Success |
| --- | --- | --- |
| `POST /api/diagnostic-drop` | None | `201` with `{"report_code":"ABCD-1234"}` |
| `GET /api/diagnostic-drop?after=0&limit=20` | Bearer drop token | `200` with `{"reports":[{"cursor":1,"report_code":"ABCD-1234"}]}` |
| `GET /api/diagnostic-drop/ABCD-1234` | Bearer drop token | `200` with the original age ciphertext |

Accept binary age ciphertext up to 32 MiB. Count bytes even if the request
has no `Content-Length`. Reject oversized uploads with `413` and return `429`
after ten uploads per address per hour. Do not include any submitted bytes
or a bearer token in logs or responses.

Use R2 for the ciphertext. Keep reports for 30 days and return `404` for an
expired or unknown code. The short code uses four uppercase letters or digits,
a hyphen, and four more. Mint a new code on collision, never replace a report.

List only committed reports with a cursor strictly greater than `after`.
Return up to `limit` rows (at most 20) in ascending cursor order. A cursor is
a positive integer allocated when the report becomes visible. Once a cursor
is visible, no report may subsequently appear before it. Expiry and concurrent
uploads do not invalidate a cursor. Refuse unauthorized reads with `401`.

The receiver advances its workspace cursor only after the inbox accepts
the bundle. Fetch and import share an identity derived from the decoded
bundle. This makes a retry safe even if the process died before saving its
cursor. Receiver credentials are `diagnostic-drop-token` and
`diagnostic-drop-identity` in the workspace secret store.

## Alternatives considered

- Send raw conversation text to the maintainer. This exposes information the
  owner did not choose to disclose.
- Require a failed reply before reporting from a thread. This loses evidence
  for visible problems that do not cause an explicit error.
