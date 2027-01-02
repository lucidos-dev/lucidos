# 0929: The floor judge may clear an unproven workspace-floor match for one command

- **Status**: Superseded by [ADR 0988](0988-os-blocks-workspace-deletion.md)
- **Date**: 2026-12-23

## Context

[ADR 0804](0804-workspace-floor-asks-when-unproven.md) settles an `Unproven` workspace-floor match before the judge.
The floor's conservative evidence is a text match. For example, it flags a script that mentions `lucidos_` and `pg_ctl` anywhere.
A coding agent's script built a throwaway Postgres under `target/` and stopped it with `pg_ctl`. It also read a crate named `lucidos_gateway_constants`.

The owner got an Allow-once card with a generic note. Nothing said what had matched, and no grant could cover the command.

## Decision

This amends ADR 0804 for `Unproven` matches on lanes that can ask.

| Floor verdict | Floor judge | Action |
|---|---|---|
| `Proven` | Never consulted | Refuse on every lane, as before. |
| `Unproven` | Confident `no` (P ≥ 0.85) | The match is cleared for this one command. The command continues through standing deny, grants and the normal judge lane. |
| `Unproven` | Anything else, a failure, or no judge | The Allow-once card from ADR 0804, now naming what the floor matched. |

A `FloorClearance` binds the command's language, its raw text and the root. Only the floor judge mints one.
Every later floor read for the request honours it, including grant coverage, the card offer and rechecks.
The chat lane asks the floor judge when the command guard and its judge are on. The coding-agent lane asks it whenever a judge host is present.

## Rationale

The conservative match exists because the scan cannot read what a command executes. A judge can read it.
A confident judgment that no workspace is touched is better evidence than a substring match. The bar is stricter than the lane's 0.7, since a cleared match skips a floor no grant could lift.
Proven destruction stays deterministic, so a fooled judge cannot delete a workspace the scan can prove.

## Consequences

Most false positives now run, or reach the normal card with its grant offers.
The background-task lane and MCP launches still refuse `Unproven`: they pass no clearance.
A judge can be wrong in the clearing direction. The residual risk is a conservative-only match the judge misreads, typically a shell variable it cannot resolve either. The question tells it to answer `yes` when unsure.
The card's note names the matched evidence (`GrantOffer::floor_concern`), on screen and in the voice and text forms.

## Alternatives considered

- **The judge explains, the owner decides.** No safety change, but the owner still taps every false positive. Rejected by the owner.
- **A smarter floor scanner.** Deterministic, but it fixes one false-positive family at a time.
- **A process-wide clearance cache.** It needs no threading, but it is hidden state, and lanes that never judged would inherit clearances.
