# 0858: Require a tool-free native sign-in runner for Codex reviews

- **Status**: Accepted
- **Date**: 2026-12-03

- **Amends**: [0852](0852-kernel-confined-review-sub-threads.md) for Codex review admission.

## Context

Codex review sub-threads used a separate profile to keep writes out of the
user's profile. The launcher then injected an OpenAI API key through a custom
provider. That could charge a different account from ordinary Codex sessions
and left captures without a verified billing provider.

## Decision

Remove the review API-key path. Mark Codex unavailable in the review roster
and refuse direct starts. Enable a Codex reviewer only when the native runner
can meet all of these conditions:

- Codex selects the same native account as the ordinary launcher. Neither
  Lucidos nor review tools read or copy credentials, and the shared profile
  stays outside the review write scope.
- The OS enforces the exact review write boundary from ADR 0852. Codex loads
  no user or repository config, hooks, or MCP servers and offers no tools.
- Lucidos supplies the frozen patch and bounded context from the selected Git
  objects. Proof of read covers the exact changed-file set. A truncated or
  unsupported patch cannot yield a valid verdict.
- Evidence from this run verifies both the native account kind and its
  effective endpoint before billing attribution. Model names, launch flags,
  and separate auth probes do not count as evidence.

## Rationale

The write sandbox does not prevent reads by a process running as the same
user. A key placed in review scratch with mode `0600` would still be readable
from a review shell. Copying native OAuth tokens would also put refresh-token
rotation at risk (ADR 0636).

An offline macOS probe of Codex 0.173.0 reached a loopback mock using a
synthetic profile with `exec --ephemeral --ignore-user-config --ignore-rules`.
Disabling `shell_tool` still left user-input, image viewing, multi-agent, and
goal tools in the request. The probe did not establish a completed review,
OAuth refresh behavior, same-run billing evidence, or Linux confinement.
The same version of `app-server` rejected `--ignore-user-config` and loaded
an intentionally invalid profile config during startup. Neither transport
has a verified path that meets the conditions above.

## Consequences

- Default review rosters omit Codex instead of calling it or reporting it as
  unavailable on every run. Explicit `--families codex` requests and direct
  Codex review starts still refuse and instruct using an OpenAI model with Pi
  instead. Claude Code, Pi, and Copilot remain eligible under their existing
  review rules, and hardening retains its inline fallback.
- Ordinary Codex sessions and side questions keep their existing launch and
  billing paths. Historical captures are unchanged.

## Alternatives considered

- Keep injecting an API key, in the environment or in scratch. That can change
  the payer and does not isolate the credential from code running as the user.
- Reuse the native profile with shell hooks or disabled shell alone. Neither
  proves tool isolation or prevents the runner from loading startup config.
- Broker authentication through Lucidos or grant writes to the shared profile.
  The former gives Lucidos custody of Codex credentials; the latter allows a
  review to affect later native sessions.
