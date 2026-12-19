# 0841: Show parked starts in chat and let hooks hand off workflows through knowhow

- **Status**: Accepted
- **Date**: 2026-11-29
- **Amends**: [ADR 0746](0746-event-hooks-can-stop-progress.md), [ADR 0838](0838-event-hook-input-cards.md)

## Context

A picker above the composer competed with the prompt. A blocking hook hid the original message while it asked for input. Software Factory work item triage needs the full request, a discussion of scope and workstreams, and sometimes several linked items.

## Decision

Show a parked starter in the ordinary transcript and use the shared question card and composer for hook input. Record a display event with the card. Admission remains a separate event, and the client reconciles the two by the original starter ID. Cancel leaves the starter visible.

An allowing start hook can return a knowhow ID. Lucidos records references on the admitted starter and resolves them with its knowhow reader when building chat and coding-agent prompts for that thread. An eligible Software Factory start uses that handoff so the agent can discuss, create and link work items in the original thread. Workstream membership uses the existing `part-of` relation.

## Rationale

A display event preserves context while keeping the admitted starter as the point that makes work runnable. The shared card already handles owner decisions on all clients. A reference keeps workflow policy in workspace knowhow and makes it available after recovery. Keeping triage in the original thread gives the agent and owner the same prompt, attachments and decision history.

## Consequences

An armed hook can select knowhow already readable by the engine. The reference is bounded and masked at the hook boundary. An absent document is reported in the prompt. Hook-returned domain events still commit with admission. Proposal and Apply checks retain their existing gate. Explicit hook arguments remain available to callers.

## Alternatives considered

The picker and inline Create action force a work item decision before the owner and agent can discuss workstreams. Recording the original starter eagerly would make a blocked start look admitted to event consumers. Having the hook return arbitrary prompt text would bypass the existing knowhow reader and the workspace's workflow documentation.
