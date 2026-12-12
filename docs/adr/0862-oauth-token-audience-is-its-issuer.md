# 0862: An OAuth token's audience is its issuer, read from the token endpoint, and a URL never picks between connections

- **Status**: Accepted
- **Date**: 2026-12-04

## Context

The engine proxy sent a connected account's token only when the request host's
provider family equalled the account's NAME. Host families are fixed names
(every `googleapis.com` host is `google`). So a *derived provider*, such as a
dedicated `gyoutube` connection on Google's endpoints, could never send its
token. A name could also claim a family: a custom-endpoint connection named
`google` would have been allowed onto Google's hosts.

URL calls picked the account named after the host's family. That covers
`lucidos proxy --url`, `/api/v1/proxy-url` and the `http_request` tool. So a
second account on the same provider was unreachable, and the pick was silent.
ADR 0698 had already removed raw `OAUTH_*` tokens from scripts, so these users
had no other path.

Plan: `docs/plans/2026-12-04-oauth-proxy-binds-by-issuer-not-name.md`.

## Decision

1. A connection's issuer is the provider family of its OAuth client's
   `token_url` (`oauth::connection_issuer`). Its token goes only to hosts whose
   API family is that issuer (`oauth::token_destination_refusal`).
2. A URL call never picks between two connections with the same issuer. It
   refuses with 400 and lists them, and the caller names one with
   `oauth_provider` (`--oauth-provider` on the CLI).

## Rationale

- The token is minted at `token_url`, so that host is the authority on whose
  token it is. The name is a label the user chose.
- It adds no trust. Whoever can edit `token_url` already receives the refresh
  token there on the next refresh, which is a stronger secret than the access
  token.
- `token_url` is non-secret, so reading it needs no 1Password round trip.
- A silent pick sends the wrong account's token to a real API: a write lands in
  the wrong account, or a read shows the wrong data, and nothing says so. A
  refusal that lists the names is loud and fixed in one retry.

## Consequences

- Every derived provider on Google, Microsoft, GitHub, Dropbox or Spotify works
  through a named `oauth` entry and through a named URL call.
- A connection whose OAuth client is missing or has an unknown `token_url`
  sends nothing through the proxy. Refresh already failed for it.
- Callers that relied on the silent pick, including the agent's `http_request`,
  get a 400 until they name an account.
- Token endpoints have their own classifier (`oauth::token_issuer_for_url`),
  which adds exactly `github.com`. The API host families do not widen.
- Providers outside the five families still cannot use the `oauth` layer. No
  authoritative host list exists for an arbitrary issuer.

## Alternatives considered

- **Store the issuer on the account at connect time.** It needs a migration and
  backfill, and it trusts nothing the live `token_url` does not already hold.
  Rejected as cost without safety.
- **Classify by the registry row matching `auth_url`.** The authorize endpoint
  does not mint the token, and a derived provider's `auth_url` could disagree
  with its `token_url`. The token endpoint is the direct authority.
- **Default to the account named after the family when ambiguous.** That is the
  silent pick again, under a rule nobody can see. Rejected.
- **Widen `provider_for_url` with `github.com`.** It would let a GitHub token
  reach the web host and its subdomains. Token endpoint and API host
  classification stay separate.
