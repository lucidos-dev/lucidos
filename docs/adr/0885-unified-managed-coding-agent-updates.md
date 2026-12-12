# 0885: One managed update pipeline for Claude Code, Codex, Pi, and Copilot

- **Status**: Accepted
- **Date**: 2026-12-09
- **Amends**: [0831](0831-pi-as-third-coding-agent.md), [0861](0861-managed-coding-agent-installs-and-updates.md), [0863](0863-drift-gated-managed-agent-updates.md), [0881](0881-copilot-as-fourth-coding-agent.md)

## Context

Claude Code and Codex resolve releases upstream. Pi and Copilot use compiled pins.
Those pins require a Lucidos code change to update and can cause a download during turn startup.

## Decision

All four drivers use the managed installer and declare a protocol revision.
Pi and Copilot resolve official GitHub release assets using the published checksum files.
All four use the shared Settings row, update endpoints, skip preferences, and install events.

Turns resolve a custom path, then the managed release, then an external binary.
Installation happens through update controls. Existing managed receipts and release paths remain valid.
Removal includes managed profiles for Pi and Copilot. Provider readiness remains separate from binary availability.

The first Apply extends the verdict producer and macOS launch smoke to all four agents.
The second Apply enforces signed verdicts after the live feed and trusted public key are available.
Until then, managed updates select upstream releases using the existing owner controls.

Once an engine trusts a verdict key, checks use only the signed feed. Each verdict
binds the archive size and SHA-256 for each platform. The driver constructs the
official download URL without consulting upstream metadata. The engine keeps the
last verified feed for display, but every install needs a fresh verified feed.

## Rationale

One installer keeps verification, release retention, and update behavior consistent across agents.
A signed feed lets protocol compatibility checks run independently of the Lucidos release schedule.
Publishing before enforcing keeps installs available during rollout.

## Consequences

The owner can install, update, skip, or remove managed releases through the same controls.
Managed updates cover macOS and Linux on arm64 and x64 where upstream publishes an asset.
Custom and external binaries stay outside automatic updates.
Historical Pi and Copilot install events remain readable.

## Alternatives considered

Compiled pins keep a known release coupled to each Lucidos build.
They require a code change for routine updates and give Pi and Copilot different behavior.
Immediate verdict enforcement would block installs until the live feed and trusted key are available.
