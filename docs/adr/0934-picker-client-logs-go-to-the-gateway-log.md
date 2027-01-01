# 0934: Picker client logs go to the gateway's diagnostic log, for paired callers only

- **Status**: Accepted
- **Date**: 2026-12-24
- **Amends**: [0931](0931-disposable-resume-and-scope-local-routes.md)

## Context

The picker page at `/~/` posts its client diagnostics like any workspace
page. Its `API` base is `/~/api/v1`, so the posts went to
`/~/api/v1/internal/client-log` and `/client-logs`. The gateway served
neither route, in persistent or disposable mode. So every picker breadcrumb
was lost silently, on every install. The packaged journeys harness found the
refusal and listed it as intended (ADR 0931).

The engine route has no pairing boundary of its own. ADR 0169 exempts it from
the caller-identity gate, because a service worker holds no device id. The
gateway has a different door: `auth_api::enforce` refuses any caller that is
not paired.

## Decision

The gateway serves `POST /~/api/v1/internal/client-log` and
`POST /~/api/v1/internal/client-logs` behind `auth_api::enforce`. It writes
each line to its own diagnostic log under the record label `Client`. The
request shape, caps and maintainer-safe vocabulary live once, in
`lucidos_diagnostic_log::client`, and the engine route uses the same module.

The picker holds its log lines until `PairingGate` knows the session. It sends
them when paired and drops them when unpaired or unreachable. The disposable
boundary admits both POST routes, since they write only inside the scope.

## Rationale

The gateway runs when no workspace does, which is when the picker matters.
Its diagnostic log is capped and rotated, and `lucidos diagnostic-log query`
and diagnostic bundles already read it (ADRs 0716, 0806). So the picker gains
a durable log with no new storage.

The existing auth layer is the pairing boundary. An unpaired caller gets 401
and writes nothing, so a stranger cannot fill the gateway log. Unpaired posts
would only produce refusals, so the picker does not send them.

## Consequences

- Picker lines appear in the gateway source of the diagnostic query, under
  the label `Client`.
- A preference-keyed category stays with the crate that owns the key. The
  engine passes `theme-mode` in as an extra shareable category. The gateway
  cannot name it, so a picker `theme-mode` category renders as a private value
  in a maintainer bundle. The owner still sees it.
- There is no rate limit per paired device, as on the engine route. A paired
  device can push older gateway lines out of retention sooner. The writer's
  cap still bounds disk use.
- A picker revoked while it sits in the back/forward cache still holds its
  paired state when restored, so it sends one more post. That post gets 401
  and writes nothing. The 401 marks the picker session unpaired, which closes
  the logger until the next load.

## Alternatives considered

- **The picker stops posting.** Nothing would be lost silently any more, but
  picker diagnostics would be gone for good, on every install.
- **Forward picker logs to a running engine.** It fails exactly when no
  workspace runs, which is often when the picker is on screen.
- **A public route with its own rate limit.** It would let an unpaired caller
  write to an owner-visible log. Pairing already answers who may write.
