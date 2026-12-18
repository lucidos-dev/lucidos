# 0895: Check coding-agent provenance before creating a thread and let the owner grant trigger access on a permission card

- **Status**: Accepted
- **Date**: 2026-12-12
- **Amends**: [0641](0641-coding-agents-trust-by-provenance.md), decisions 2, 4 and 7

## Context

A chat tool or HTTP caller could report a successful coding-agent spawn
before the new thread checked its provenance. If an ungranted trigger fed
the work, the new thread failed before starting. A device reply carried the
same provenance and hit the same refusal.

## Decision

Check provenance before creating a coding-agent thread. The chat tool checks
before local queue submission or remote forwarding. HTTP and CLI entry
points return 403 for a refusal before creating a thread. Check again at
session start and resume against live grants for local provenance.

The source workspace checks live grants on each forwarded request.
An accepted start follows the destination workspace's remote-start policy.
Revoking the source grant blocks new requests that rely on it.

An ungranted trigger can open a `StartTriggerCodingAgent` permission card in
the calling chat. An existing coding-agent thread parks its start or resume
on the same card. Answering requires a signed owner device tap.

- **Allow for this thread** writes a live thread grant for the trigger
  definition on the card. It covers starts traced through the holding thread,
  including later fires that continue it.
- **Always allow for this trigger** sets the trigger's standing coding-agent
  grant. The answer, `TriggerUpdated`, and the trigger projection commit
  together. The writer checks that the trigger's definition still matches
  the one offered on the card.
- **Don't allow** declines the call or cancels the parked turn.

## Rationale

Checking before creation makes a refusal visible to the caller and keeps
the thread list free of refused spawns. Checking again at session start
covers a grant that changed after admission. A thread-scoped grant gives
the owner a way to authorize the current work without granting future
fires of the trigger.

## Consequences

Every feeding trigger needs authorization. The chat tool rechecks after
each answer and asks again for the next ungranted trigger. A hard refusal
ends admission immediately. A card cannot authorize a hard-refused origin
or a deleted trigger.

For an existing coding-agent thread, Allow records a continuation anchored
to the parked turn. Recovery can dispatch that continuation after a crash
or reconstruct it from the saved answer. The resumed start checks
provenance again.

## Alternatives considered

- **Treat a device follow-up as fresh provenance.** A reply still acts on
  work steered by the original triggers. A grant is an explicit decision
  about that input.
- **Require the standing grant for every start.** That grants future fires
  even when the owner wants to authorize only the current thread.
