# 0978: The handoff estimate prices a write at the session's own cache lifetime, and names why staying is right

- **Status**: Accepted
- **Date**: 2026-12-30
- **Amends**: [0505](0505-named-handoff-checkpoints.md), [0951](0951-handoff-estimate-counts-the-build.md)
- **Amended by**: [0991: The handoff estimate weighs the room left below the context ceiling](0991-handoff-estimate-room-below-the-ceiling.md)

## Context

Four faults made the *handoff estimate* wrong or hard to read.

- **It assumed the write rate.** Every write cost the 5-minute rate. A Claude
  Code main session writes at the 1-hour rate, so a fresh session looked
  cheaper than it is.
- **A session with no reported writes read as cold.** Turns through the ChatGPT
  plan report cache reads and zero writes. The estimate then credited every
  handoff with a full rewrite that staying would not pay.
- **A refusal gave no reason.** The size floor and an open change both read as
  "does not pay".
- **The ceiling forecast flipped on remainders.** It compared whole counts of
  later handoffs. Two readings a few calls apart disagreed, because a count six
  handoffs ahead moved by one.

Plan: `docs/plans/2026-12-30-handoff-estimate-uses-the-real-cache-lifetime.md`.

## Decision

- **`CacheTtl::write_share` is the one price of a write.** A known lifetime uses
  its rate. An unknown one uses the plain write rate, as `ApiUsage::usd_on`
  bills it. The switch estimate and the handoff estimate both call it.
- **The handoff estimate reads the session's latest main-session write.** A
  session that reports no write is priced at plain input.
- **Cache reads with no reported write mean Unknown.** This follows
  [ADR 0575](0575-cache-ttls-from-evidence-only.md): Unknown never says the
  cache is cold. A session with neither stays Cold.
- **A verdict that does not pay carries `stay_reason`**: `small-context`,
  `costs-more`, `open-change` or `already-handed-off`. The CLI words it and
  computes nothing.
- **A ceiling ahead counts only when a fresh session finishes the work below
  it.** This replaces ADR 0951's comparison of whole counts.
- **An offered reading is taken just before the question.** The output says to
  run the checkpoint again after more work, and the plan flow runs it after the
  plan review.

## Rationale

The session's own usage is the only authority on what its writes cost. A rate
keyed by backend or provider would guess, and would go stale.

A forecast one crossing ahead is steady. A forecast six crossings ahead
multiplies a small error in growth per call by every call left. On work that
long both sides hand off anyway, so the dollar figures decide.

## Consequences

- On 1-hour caches the estimate says yes less often near the break-even point.
- A thread that reads the cache and reports no write now gets the "may" wording
  on a switch. With Cache cards on, it also shows "Lifetime unknown".
- Long work with a small lead no longer pays on the forecast alone.
- The switch estimate keeps the plain write rate for a session with no reported
  write. A switch changes the model, so that record does not bind the target.

## Alternatives considered

- **Assume each provider's documented default lifetime.** ADR 0575 rejects it:
  a default is not evidence of what this session wrote.
- **Smooth the growth rate.** It moves the flip point and keeps the flip.
- **Round the later handoff counts, or add a margin.** Any threshold on a count
  still turns on a remainder.
