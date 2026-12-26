# 0872: Project turn state for boot recovery without adding event indexes

- **Status**: Accepted
- **Date**: 2026-12-07

## Context

Boot recovery scans event history to classify coding-agent branches, settle
orphan chat activity and estimate which trigger fires were cut. It also reads
and pairs every tool event in eligible threads to find open calls. The work
grows with workspace history and delays serving after an engine switch.

## Decision

Project thread turn state and open tool calls in the EventBus append
transaction. Start a cursor-based fill after serving and keep the history
queries as fallbacks until the fill completes.

## Rationale

Each reader can start from its own projected selector over a compact table.
The append and deletion transactions maintain the projections alongside the
event history. Per-thread append locks let the fill reconcile older events
without blocking boot. Sequence-based selectors stay separate from
creation-time selectors.

## Consequences

A workspace can use the history queries across any number of interrupted
fills. Every covered reader switches to the projection once the completion
marker is present. Upgrades that skip releases still require a fill when the
temporary history fallback is removed.

## Alternatives considered

- Partial indexes on events would still leave per-thread walks and historical
  tool pairing at boot. Building the indexes would also read the event table
  on upgrade.
- A fill in the migration would put the historical scan on the first switch
  onto this release.
