# 0960: Only the owner starts a GitHub Copilot sign-in, in Settings, and only on a host GitHub owns

- **Status**: Accepted
- **Date**: 2026-12-29

## Context

A GitHub Copilot sign-in took any hostname as the *GitHub Enterprise domain*.
It also took a request from an agent.
So an agent could sign the workspace in on a server it chose, and later prompts went there.

## Decision

Only the attested owner starts a sign-in, in Settings → Providers.
Copilot accepts `github.com` or a subdomain of `ghe.com`, and nothing else.
A saved account with another address counts as signed out, and Settings says why.

## Rationale

- The sign-in decides where every later Copilot prompt goes, so it is the owner's choice.
- GitHub owns `ghe.com` and hands out its subdomains. The suffix is an authority, not a guess.
- GitHub Enterprise Server has no Copilot endpoint of its own, so the limit excludes no working setup (ADR 0836).
- An address check without the owner check still lets an agent pick the paying account.
- An owner check without the address check leaves an owner open to a page that suggests a hostname.

## Consequences

- `lucidos github-copilot sign-in` fails and points to Settings. `status` and `sign-out` still work.
- The device poll stays open to agents. It can only finish a sign-in that the owner started.
- The saved row is kept, so Settings can name the address it refused.
- Claude gateway and ChatGPT plan sign-ins are unchanged, because their caller cannot pick a server.

## Alternatives considered

- **Keep the CLI sign-in and ask the owner to confirm in the app.** It needs a new confirmation step.
  The Settings page already does the whole job.
- **Delete a saved row with a foreign address.** The owner would see a sign-in vanish with no reason.
