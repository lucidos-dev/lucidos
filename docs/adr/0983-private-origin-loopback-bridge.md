# 0983: Protected builds read a private HTTPS origin through a one-fetch loopback bridge

- **Status**: Accepted
- **Date**: 2026-12-31
- **Supersedes**: [0974](0974-linux-private-origin-verification.md) in its credential channel and its Linux limit. Its scope rule stands.

## Context

ADR 0974 handed the credential to Git's helper over an inherited descriptor, on Linux only. A Mac with a private origin kept asking for **Trust and build** after each sync. The descriptor design had no verified counterpart there.

An origin that asks to sign in also left no trace that the app could act on. The log held Git's error text, and nothing told the owner that a credential was missing.

Plan: `docs/plans/2026-12-31-guided-origin-access.md`.

## Decision

- **Git never receives the credential.** The engine binds a loopback port for one fetch. Git speaks plain http to it, and the engine adds the authorization header in its own TLS request.
- **The bridge serves one fetch.** It demands a random 256-bit header and forwards only Git's read requests under the confirmed address. It follows no redirect and serves no list of alternates. The port closes with the fetch.
- **The random header travels in a 0600 Git config file inside the protected store.** `GIT_CONFIG_GLOBAL` names the file.
- **The HTTP status decides the *access finding*.** The engine asks for `info/refs` itself. A 401 without a credential is missing, a 401 with one is refused, and a 403 or 404 with one is no repository. Anything else gives no finding.
- **Origin checks have their own credential order.** The row that the access guide saved comes first, then the newest row for exactly this address, then the usual order.
- **Origin checks on macOS skip 1Password references.** `op` would show its service account token to every process of the user, and these checks run often.

## Rationale

One path serves both platforms, and the secret stays in the process that already holds it. An agent that finds the port can ask nothing without the header, and it can read neither the file nor the header.

The status is the origin's own answer. Error text changes with the Git version and the locale.

## Consequences

- The source store crate now depends on an HTTP client and a small HTTP server.
- Git runs as in every other store command, so the check for a root-owned Git is gone.
- A private origin that serves plain files and borrows objects through alternates cannot be read this way.
- An origin whose certificate only Git's own TLS library accepts gives no finding.

## Alternatives considered

- **A Unix socket helper through `nc -U` on macOS.** Another process can join the peer check, and Git's refusal signal gets lost. The `xcrun` shim also defeats the check for a root-owned Git.
- **The header in the environment or in arguments.** On macOS, any process of the same user can read both.
- **The credential itself in the config file.** It would outlive a crash on disk, and a leaked header is worthless once its port closes.
