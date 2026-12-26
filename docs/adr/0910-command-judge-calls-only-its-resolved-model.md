# 0910: The command judge calls only its resolved model; a failure gates on the owner and never switches models

- **Status**: Accepted
- **Date**: 2026-12-18

## Context

A provider retired the command judge's model. Trigger runs then failed with no card, and a guarded turn with no judge model refused before its first tool.
The owner ruled that Lucidos never switches the judge model by itself.
Several earlier decisions let a background call move to another model on failure. For the judge, each one is a switch the owner did not make.

## Decision

For the `CommandJudge` purpose only:

- **ADR 0403 decisions 3 and 4 do not apply.** A failure neither skips the model in later selection nor retries the call on the next model. An unset default resolves by static reach only.
- **ADR 0519 predecessor routing does not apply.** The judge runs the resolved model, or a retired model's named successor, never a predecessor.
- **ADR 0363 System One fallback does not apply.** A picked System One endpoint that fails gates the command. It does not fall over to the auxiliary judge model.
- **A retirement migration still moves a stored judge pick to its named successor.** `retire_model` is a catalog decision at upgrade, and a retired model can never answer. The move records a `CommandJudgeRetired` event, and the owner gets one notification naming the successor and its provider.
- **ADR 0644 decision 3 is replaced.** An unresolved judge no longer refuses the turn. Commands the static path settles run, and every command that needs the judge gates on the owner.

Every judge failure records a `CommandJudgeFailureObserved` event and gates the command. The owner gets one notification per failing judge per six hours, naming one suggested model and its provider.

## Rationale

A judge that switches by itself sends command text to a model the owner never chose, often on another provider (ADR 0247).
A failure is visible and recoverable in one tap, so nothing is lost by asking.
The not-served ledger is the right tool for best-effort helpers, where a missed title costs nothing. For a security gate, a remembered failure must not quietly change who answers.

## Consequences

- A short outage gates commands until the judge answers again. Parked trigger runs re-check on a schedule, so most outages clear with no owner action.
- Other purposes keep ADRs 0363, 0403 and 0519 unchanged.
- The judge's own failure never seeds `NotServedLedger`.

## Alternatives considered

- **Automatic failover to the suggestion.** Rejected by the owner: it is a switch the owner did not make, and it can cross a provider boundary.
- **Exempt the judge from `retire_model`.** Rejected: the stored pick would name a model no provider serves, so every judged command would gate until the owner acted. The successor stays inside the model's lineage.
- **Keep refusing the turn when no judge resolves.** Rejected: it breaks every guarded turn, including ones whose commands the static path settles. Gating per command keeps the guard as strict and the turn usable.
