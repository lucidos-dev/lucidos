# 0566: A child report reaches a mid-turn coding agent through its own lucidos calls, never an interrupt

- **Status**: Accepted
- **Date**: 2026-10-23

## Context

A coding-agent parent could not see a child's report while its own turn ran.
The fan-in forwards the report as an input, and an agent reads input only at a
boundary: Codex at the next turn, Claude Code at its next tool boundary. A
Codex parent spawned a review child, then began a long `/harden` turn. The
child finished, the user saw its card, and the parent worked blind for the
rest of the turn. It started a second review of the same diff.

Plan: `docs/plans/2026-10-23-child-report-reaches-a-mid-turn-agent.md`,
`docs/plans/2026-12-05-child-report-take-acknowledged.md`.

## Decision

The agent pulls the report through its own `lucidos` calls. Most calls note a
waiting report on stderr, `lucidos background-task wait` returns early with
it, and `lucidos threads child-reports` reads it. After withdrawing the queued
copy, the engine persists `ChildReportTakeOffered` before sending the HTTP
reply. If persisting the offer fails, the engine omits that card from the reply
and retries it through normal admission. The CLI acknowledges each card after
printing it, and only then does the engine record `ChildReportTaken`. The
engine never interrupts a turn for a report.

## Rationale

- **An interrupt throws work away.** A child report is news, not a
  cancellation. Stopping a turn mid-build to deliver it costs the build, and
  `should_redirect_followup` already refuses to redirect a turn for an engine
  re-entry.
- **The agent already calls `lucidos` often.** A long turn polls a
  background task, and each poll is a natural point to hand over news. The
  call is the agent's own tool boundary, so the report lands where the agent
  can act on it.
- **A take needs a withdraw.** The queued copy is in the driver or in Claude
  Code's own input queue. If the driver already delivered it, the withdraw
  answers `AlreadyRead` and the CLI does not get a copy.
- **HTTP hand-off does not prove delivery.** The connection can drop before
  the CLI prints the report. Persisting `ChildReportTakeOffered` before
  replying makes the withdrawn card durable across crashes, holds, and open
  cards. Settlement (`ChildReportTaken`, `CodingAgentInputRead`, or
  `QueuedMessageRemoved`) closes the offer; until then, the engine keeps the
  card owed.

## Consequences

- Both Codex drivers now answer a withdraw: an input still in the driver's
  queue is dropped. One Codex already took stays unwithdrawable.
- `ChildReportTakeOffered` marks every withdrawn take before the HTTP reply
  leaves the engine. A card settles once `ChildReportTaken`,
  `CodingAgentInputRead`, or `QueuedMessageRemoved` names it.
- Unsettled offers never vanish across session death, holds, or open cards.
  The live session retries through normal input admission after 30 seconds.
  The next session delivers still-owed offers on startup, and lifting a hold or
  closing a card delivers them too. At boot, the engine wakes cleanly idle
  threads with unsettled offers after the restore boundary. Crash-interrupted,
  held, stopped, archived, discarded, or recovering threads stay untouched at
  boot.
- A coalesced write is not taken: the ledger cannot withdraw part of it, so
  that report still arrives at turn end.
- An agent that makes no `lucidos` call during its turn still reads the report
  only at turn end. Nothing pushes it.

## Alternatives considered

- **Interrupt the turn.** Delivers at once, but loses the in-flight work and
  breaks the rule that only a user follow-up redirects a turn.
- **Only the early `wait` return.** Smaller, but an agent holding no
  background task never learns of the report. Rejected by the user.
- **Copy the report into the call's answer and leave the queued copy.** The
  agent then reads the same report twice, once mid-turn and once at turn end,
  and may act on it twice.
