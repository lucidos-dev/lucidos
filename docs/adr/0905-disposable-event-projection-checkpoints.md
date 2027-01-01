# 0905: Bind disposable event projection checkpoints to event history

- **Status**: Accepted
- **Date**: 2026-12-17

## Context

The Factory main check replayed every eligible event on each fire. An older
cache design was withdrawn because a paused trigger retained deleted payloads.
The event ID cursor also follows creation time, while the factory folds in
sequence order.

## Decision

Add opt-in, bounded sequence pagination for event replay. Allow local triggers
to seal an event projection with a workspace engine key scoped to their trigger
and the event history generation.

## Rationale

A committed horizon lets a reader checkpoint a complete sequence prefix even
when an earlier append commits late. A per-type sequence index keeps sparse
filters bounded. Existing timestamp queries keep their ordering and avoid the
horizon wait.

A statement trigger advances the generation for event mutations and for stored
secrets that affect masking. Direct agent inserts advance the generation too.
Other appends use the EventBus lock. Restore identity distinguishes restores with the
same numeric boundary. The engine refuses to open an older generation even if
the trigger is paused.

[ADR 0927](0927-oauth-refresh-keeps-event-history-generation.md) explains why
routine OAuth refresh preserves the generation.

## Consequences

A retained file holds ciphertext. The engine discards its key on restart and
retires the old key when it observes a generation change. The trigger can always
rebuild its projection from the event stream. This contract covers retained
files and supported reads, with live engine memory inside the trust boundary.

The repository script owns its checkpoint format and Git dependencies.
The engine provides pagination and sealing without a dependency on factory
policy or knowledge of where a trigger stores its checkpoint.

## Alternatives considered

A timestamp cursor cannot establish a complete sequence prefix. Anchor-only
validation misses a deleted event earlier in the prefix. A periodic refresh
leaves old payloads readable while the trigger is paused.
