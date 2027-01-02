# 0974: Linux protected builds verify private HTTPS origins with workspace Git credentials.

- **Status**: Superseded in part by [0983](0983-private-origin-loopback-bridge.md): the channel and the Linux limit
- **Date**: 2026-12-30

## Context

A checkout can follow a private origin while the protected source store cannot. The checkout may use helpers that an agent can replace. The store ignores them, so even a successful Apply can leave a remote landing waiting for **Trust and build** ([ADR 0969](0969-source-builds-run-from-a-protected-store.md)).

## Decision

On Linux, after an anonymous fetch fails, let the store retry the confirmed HTTPS address with the verifying workspace's most specific matching Git credential. Give only the fetch process tree an unnamed socket for one credential request.

## Rationale

The independent fetch supplies evidence, not permission to build. Keep the existing object checks, queue snapshot comparison and exclusions for this host's pushes. A later successful fetch cannot tell us what origin held before an unobserved push.

Scope the workspace to the operation, not the checkout. Two workspaces can use the same checkout. Match the Git helper request against the exact host, port and path, refuse redirects, and discard output that could repeat either half of the credential.

## Consequences

Periodic checks back off after failed authentication. Editing a credential lets the next check retry. Queue proof and pre-push observation each need a fresh read even during that delay. Launch without a workspace stays anonymous. macOS keeps its old behavior until descriptor isolation has been verified there.

## Alternatives considered

- A tracking ref or a successful sync is writable checkout state, not independent evidence.
- A credential cache with a named socket exposes a connection target. Linux Landlock does not protect pathname socket connects.
- Command arguments, environment variables and temporary credential files would give the secret a wider audience or a longer lifetime.
