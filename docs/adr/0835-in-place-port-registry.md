# 0835: Save the machine-wide port registry in place under its exclusive lock

- **Status**: Accepted
- **Date**: 2026-11-28

## Context

Linux sandboxed sessions can write an existing registry file.
Landlock forbids creating a sibling temporary file or renaming it over the registry.
See decision 11 in [ADR 0645](0645-agent-subprocesses-run-in-an-os-sandbox.md).

## Decision

Save changed offsets in place while holding the exclusive registry lock.
When a workspace has one entry and its offset already matches, leave the file untouched.

## Rationale

Every allocator reads the registry while holding the same lock.
The lock therefore keeps concurrent readers out until the write finishes.

## Consequences

A writer killed during the write can leave a truncated registry.
The next allocation still probes its candidate ports before choosing an offset.
Stopped workspaces whose entries were lost may get a different port on their next launch.

## Alternatives considered

Restoring a temporary file and rename would require permissions that ADR 0645 rules out.
A registry per e2e root would lose shared allocation state across runs, which
[ADR 0661](0661-local-e2e-runs-in-the-e2e-root.md) keeps machine-wide.
