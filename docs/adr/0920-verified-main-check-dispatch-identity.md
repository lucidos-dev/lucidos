# 0920: Main check coverage verifies the Git push identity and API reads separately

- **Status**: Accepted
- **Date**: 2026-12-22

## Context

Software Factory dispatches the [main check](0464-main-check-on-github.md)
by pushing an `e2e/` branch. Hardening used the configured GitHub API
account's push grant as a prerequisite. An SSH key could push while that
separate account could only read, so dispatch worked and hardening ran the
full fallback.

## Decision

Use the same credential environment for dispatch and a Git dry-run push to
the resolved mirror destination. Require API reads of the active workflow,
its run list, and rulesets that could restrict dispatch.

## Rationale

Git's transport, not the API, starts the workflow. SSH can use a different
identity. HTTPS credential helpers can use the named account's token, so the
probe and dispatch must export the same token environment. The dry-run cannot
enforce server-side branch rules. Check every page and relevant detail against
the whole `e2e/` namespace, not one timestamped probe ref.

## Consequences

The API account need not have write access. Hardening falls back when a
prerequisite cannot be verified. Coverage never assumes a ruleset bypass. A
read-only account cannot see classic branch protection. If it blocks a push,
the Factory dispatch alert reports the failure and a later main check picks
up the unchecked range.

## Alternatives considered

An API push grant does not prove that Git uses that identity. Making an
actual probe push would start an extra workflow. Checking only a single ref
would miss rules that match a different dispatch date.
