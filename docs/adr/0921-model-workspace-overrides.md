# 0921: Built-in model definitions coexist with workspace overrides across chat and coding agents

- **Status**: Accepted
- **Date**: 2026-12-22

## Context

An earlier manual entry could win an exact ID conflict during a model seed.
That kept the user's chat routes but left the model outside the curated menus
of [ADR 0896](0896-coding-agent-menus-follow-live-model-registry.md).

## Decision

Keep the shipped definition and workspace overrides on the same registry row.
Native coding agents use the shipped identity and capabilities, subject to
discovery and entitlement. Pi and chat use the effective workspace routes.

## Rationale

Ownership of a chat setting does not determine support in a native CLI.
A user can keep a single provider without accepting new paid fallbacks.
An explicit provider default for reasoning also survives an upgrade.

## Consequences

A migration reconciles exact IDs and keeps saved routing separate from
eligibility for new choices when a collision blocked retirement.
A reviewed restore clears overrides only for the revision the user saw.
Unrelated custom IDs remain user-owned.

## Alternatives considered

Keeping the manual row unchanged would still hide supported coding models.
Replacing it wholesale could change costs or redirect calls.
Maintaining separate driver lists would duplicate the registry and drift.
