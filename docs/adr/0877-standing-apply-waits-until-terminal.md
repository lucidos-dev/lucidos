# 0877: A standing apply waits through recoverable pauses and ends only when it fires, is canceled, or its work is terminal

- **Status**: Accepted
- **Date**: 2026-12-08
- **Amends**: [0168](0168-a-thread-acts-in-its-own-subtree.md), [0266](0266-a-standing-apply-waits-through-an-event-wait.md), [0293](0293-apply-now-refuses-a-parked-question.md), and [0416](0416-unhardened-work-is-never-proposed.md).

## Context

A coding agent waiting for review can end its turn before hardening finishes.
The proposal gate correctly withholds the work, but the standing apply used to
drop. The review could then return and the thread could finish without applying.
Questions, failed turns and interrupted sessions could lose the instruction too.

## Decision

A standing apply survives a recoverable pause, even if the thread needs the
owner to answer or continue. It ends only when it fires, is canceled, or the
work it names can no longer land through that thread.

## Rationale

Readiness decides when the engine may act, not whether the owner's instruction
still holds. Answering a question or completing hardening advances the same
work. Neither should make the owner arm it again.

## Consequences

- A live event wait, an open question, a failed or cut-off turn, or a
  recoverable proposal hold keeps the arm. An eligible coding-agent thread can
  be armed before it has a proposal. A bound arm never moves to a later change. It ends when its
  change is resolved, set aside, withdrawn, or has nothing left to merge. Deletion, snapshot restore, and work carried by a parent or legacy
  successor also end the arm.
- Firing still requires an idle, settled thread with a ready proposal, no open
  question and no live event wait. The event-wake gap stays excluded, the
  proposal gate still holds unready work, and manual Apply and Discard keep
  their existing gates.
- The existing flag can be toggled during a pause where immediate Apply is
  absent. The Changes panel can arm eligible rows under **Not finished**.
  The workspace sweep still newly arms only settling threads, not idle, failed,
  or question-parked threads. Once armed, they all use the same resolver.

## Alternatives considered

- **Drop when a thread stops without a proposal.** This makes instructions
  short-lived but loses them on an ordinary pause, even one the engine will
  resume when reviews return.
- **Wait only through hardening.** This fixes the review case but leaves the
  same problem at questions, failures and other recoverable holds.
