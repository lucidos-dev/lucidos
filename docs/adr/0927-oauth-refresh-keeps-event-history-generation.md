# 0927: Keep event history generation across OAuth token refresh

- **Status**: Accepted
- **Date**: 2026-12-23

## Context

[ADR 0905](0905-disposable-event-projection-checkpoints.md) binds a projection checkpoint to event history generation.
Routine OAuth token refresh advanced the generation and forced triggers to replay history.

## Decision

The `oauth_accounts` statement trigger advances the generation on `INSERT`, `DELETE`, and `TRUNCATE`, but not `UPDATE`.
Connect and reconnect both use an upsert, which fires the `INSERT` statement trigger even when it updates an existing row.

## Rationale

The refresh path writes the provider response before it writes any event that could carry the new tokens.
Later event writes and reads can mask the new tokens from the updated account.
If rotation removes a token from the mask set, an existing checkpoint remains at least as masked as a fresh fold for that token.

## Consequences

Routine rotation no longer invalidates checkpoints.
Account removal and other tables' generation triggers are unchanged.
If a provider returns a token value already present in a checkpoint, the checkpoint may retain that value where a fresh fold would mask it.
Rotation still removes replaced tokens from read-time masking. It does not undo redaction already applied to stored events.

## Alternatives considered

Invalidating on every refresh would cover a token value that already appears in history, but would discard checkpoints after routine rotations.
Checking event payloads on every refresh was rejected because it would put a history scan on the refresh path.
