# 0838: Event hook input waits on the shared card slot

- **Status**: Accepted
- **Date**: 2026-11-28
- **Amends**: [ADR 0746](0746-event-hooks-can-stop-progress.md)

## Context

Event hooks could ask for a missing argument on a thread's first message.
The composer held the message locally, agents retried their spawn, and triggers failed.
Each path gave the owner a different way to resolve the same hook decision.

## Decision

A first `MessageReceived` or a `TriggerStarted` waits on an engine-owned question card when a hook asks for input.
The parked start holds the original event and accumulated arguments across engine restarts.
Each answer re-asks the hooks and can open another card.
An allow records the starter and returned domain events together.
Cancel records a missing-input refusal and settles the start as failed.

The ordinary question card can offer prompt-matched options.
The transcript shows the original starter while the card is open and after cancel.
An allowing start hook can select knowhow for the admitted thread.
See [ADR 0841](0841-regular-starts-with-hook-knowhow.md).
The composer sends a free-text reply to the current hook.
Callers can still supply `hook_args` up front.
Change proposal and Apply checks still refuse missing input.

## Rationale

The shared card slot already routes decisions to the owner and propagates them to ancestors.
Persisting the start with its card keeps an accepted start available while the owner decides.
An answered card gives startup recovery a durable signal to finish the decision.

## Consequences

Hook scripts can offer choices directly or use their choices script with masked prompt context.
When the hook needs more information, it can ask for another argument without committing its domain events.
The remote-start permission rules and fail-closed script failure rules still apply.

## Alternatives considered

A synchronous retry ties a start to the original caller and gives a trigger no answer channel.
Holding an Apply would keep a decision open while the landing files and branch state could change.
