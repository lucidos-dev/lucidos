# 0698: General scripts use credential brokers; app tokens and engine handshakes require owner approval

- **Status**: Accepted
- **Date**: 2026-11-15
- **Amends**: ADR 0516, ADR 0645 and ADR 0144. Naming a credential no longer injects it, and an agent's file write no longer approves a handshake script.

## Context

ADR 0516 injects a credential's plain value as `CRED_*` or `OAUTH_*` into any
chat or script subprocess whose text names it. Masking then hides the value in
output, but the subprocess holds it. An agent steered by outside input can send
it anywhere, because the network stays open (ADR 0645).

The engine proxy already does the other thing. It injects auth into a request
to a host the credential's scope covers, and the subprocess never sees the
value. It masks an injected value that the upstream echoes back.
`http_request` does the same for the Lucidos Agent.

ADR 0645's sandbox hides Lucidos's own keys. It assumed scripts still get
tokens, so it does not close the injection route. A comparison with Hermes and
OpenClaw found Hermes has the same gap. OpenClaw's optional egress proxy closes
it with sealed placeholders and a TLS-intercepting proxy.

Three routes would let an agent get around a proxy default:

- `PUT /api/v1/credential-base-urls` widened a credential's scope with no owner
  check, so an agent could point a credential at its own host.
- An agent's own file write recorded a handshake script as approved. That
  script receives raw secrets and has open network.
- `GET /api/v1/oauth/:provider/access-token` returned a live access token, and
  nothing refused an agent caller.

Plans: `docs/plans/2026-12-01-proxy-first-credentials-on-main.md` (carrying
`docs/plans/2026-11-15-proxy-first-credentials.md` and
`docs/plans/2026-11-15-proxy-only-scripts-and-brokered-mail.md` onto main).

## Decision

1. **The proxy is the default path to an external API** for chat tools,
   scheduled and trigger scripts, plugins, coding agents and apps. Every
   injectable credential with a scope, and every connected OAuth account, is
   reachable through it by URL as well as by `apis.json` name.
2. **General scripts and chat commands never receive stored secrets.**
   File and command-once grants are removed. HTTP calls use the proxy; mailbox
   operations use engine-owned account configuration through the mail broker.
   App/provider token grants and approved engine proxy handshakes retain their
   separate owner boundaries.
3. **Only the owner can widen what a credential reaches.** Scope edits,
   handshake script approval and raw grants pass an owner door. No agent write,
   header comment or plugin declaration can grant itself raw access.
4. **No agent-reachable route returns a stored secret or a live token**, except
   an app's owner-granted OAuth token. A stamped app asks on the existing
   permission card. An unstamped attested caller keeps owner access, including
   a standalone same-origin app tab (ADR 0231).
5. **A raw lookup fails loudly.** A script or command looking up a stored
   credential fails with guidance to use the proxy or mail broker. No card
   can grant general script access.
6. **No automatic grants.** An upgrade grants nothing. The release notice
   surfaces existing raw uses and offers a targeted credentials audit.
   The audit recommends moving HTTP calls to the proxy.

## Rationale

**Use without disclosure is the boundary that matters.** Masking hides a value
after the subprocess already holds it. The proxy never hands it over, so there
is nothing to exfiltrate and nothing to rotate when a transcript leaks.

**The proxy already exists, explicit and destination-bound.** Lucidos does not
need transparent interception to get the property. A script calls
`lucidos proxy` or an HTTP base URL that holds no secret.

**Destination binding is only as strong as its writers.** A proxy that sends
the credential to any host an agent names is raw access with extra steps. So
the scope writers move behind the owner door before the default flips.

**An agent write no longer approves a handshake script.** ADR 0144 let it,
because the agent already reached raw secrets through `run_python`. Once
general scripts no longer receive secrets, a script the agent wrote would be
the open door left.

**Proxy use needs no card; raw access does.** ADR 0516 recorded the owner's
choice: no approval per credential use. Brokered use keeps that. Disclosure is
the narrow exception, and an exception is what a card is for.

**No raw-script exceptions.** File mentions leaked credentials to enclosing
commands, sibling grants could authorize an ungranted entry point, and writable
scripts could change after a hash check. Removing injection closes all three
mechanisms. A last-moment hash check cannot close that execution race.

**This is internal construction, not a surface.** The philosophy lens does not
apply. Rule 3 holds: the proxy is plain HTTP, and the client stays one build.

## Consequences

- Non-HTTP use needs an engine broker. Mail uses configured email accounts;
  arbitrary TCP forwarding and general raw-script exceptions are out of scope.
- The `secret` auth type remains usable inside approved engine handshakes.
- Coding agents still get no `CRED_*`, and they keep their inherited provider
  keys (ADR 0516).
- MCP servers keep their owner-approved launch, which maps a credential into
  their environment. That approval is the grant.
- Handshake scripts still receive raw secrets inside the engine-run sandbox.
  Only the owner can approve one.
- The guarantee is a boundary only while the ADR 0645 sandbox is `Enforced`.
  With the owner's opt-out, an agent can read the secret keys and decrypt the
  store. Proxy-first then still keeps values out of env dumps and transcripts.
- A loopback engine asks no credential on its TCP port (ADR 0445). Another
  local OS user can use the proxy, as they can use the rest of the API. Locking
  that door is a separate design.
- An allowed upstream can still reflect a credential the proxy does not
  recognise, and an agent can still misuse an API it may call. Operation-level
  scope is not part of this decision.

## Alternatives considered

**Keep ADR 0516: name to inject, mask the output.** Masking is not prevention.
A subprocess that holds the value can send it before any mask runs.

**Remove raw access from engine handshakes, MCP servers and browser libraries too.**
Those consumers retain separate owner approval boundaries.
General scripts instead use credential brokers, including mail for the
supported non-HTTP operations.

**Sealed placeholders and a TLS-intercepting egress proxy.** Scripts would keep
reading `CRED_X` and get a placeholder that the proxy swaps. It needs no script
migration. It also needs a local CA in every child's trust store, and that CA
key becomes a new secret. Node ignores `HTTPS_PROXY` by default, pinned clients
fail, and a child can open a direct socket. Deferred as a later compatibility
layer for clients that genuinely need it.

**A grant card for every proxy use.** The owner already declined a card per
credential use (ADR 0516). Brokered use discloses nothing, so the card buys
little.

**Automatic grants for existing scripts.** This would keep old scripts running,
but no owner act would stand behind their access. Nothing has shipped, so
there is no compatibility contract requiring automatic grants.

**A credential field in the trigger or plugin manifest.** ADR 0516 rejected it
as a second declaration that drifts. It would also let a plugin author declare
raw access for the recipient, which is the self-grant this decision forbids.

**A separate OS user, or a network sandbox that blocks direct egress.** Needs
privileges a one-click install does not have (ADR 0645).

## Amendment, 2026-12-29: an app's grant ends with the app

Plan: `docs/plans/2026-12-29-app-token-grants-and-secret-by-url.md`.

A grant matched on provider and app id alone. A later app with the same id
read the token without asking.

1. **A grant is for the app that existed when the owner allowed it.** Deleting,
   restoring or replacing the app ends the grant, and the next app asks again.
   A plugin update keeps the grant only while that plugin owns the app.
2. **The check at use decides, from stored events.** It refuses a grant older
   than the app's last stored removal. A late cleanup cannot leak a token.
3. **A cleanup task revokes and closes cards.** It also covers a folder removed
   by hand, which stores no event. An unreadable apps folder revokes nothing.
4. **A revert ends the grant when its change touched the manifest.** The stored
   rows do not say whether the revert removed the app, so asking again is safe.
5. **A URL lookup sends only header types.** A `secret` with a base URL was sent
   as a header, though Settings showed it as not sent. Base URLs on a `secret`
   still limit where a signer may use it (ADR 0161).

**Rejected: a grant bound to the app's content.** Every edit would ask again,
and ADR 0144 already accepts that an agent may edit an app's files.

**Known limit.** A script that swaps an app folder while the engine runs leaves
no event, so the grant survives. That is the same power as editing the files.
