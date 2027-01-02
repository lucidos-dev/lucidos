# 0991: The handoff estimate weighs the room left below the context ceiling

- **Status**: Accepted
- **Date**: 2027-01-01
- **Amends**: [0951](0951-handoff-estimate-counts-the-build.md), [0978](0978-handoff-estimate-real-cache-lifetime.md)

## Context

A plan card at 215k tokens recommended staying, by one cent. The ceiling was
300k and about 60 calls were left, so the session would hit it mid-build.

ADR 0978 counted a ceiling ahead only when a fresh session would finish the work
below it. Here a fresh session would cross it too, so the ceiling was dropped.

Plan: `docs/plans/2027-01-01-handoff-estimate-weighs-the-room-below-the-ceiling.md`.

## Decision

- **A ceiling ahead counts when at most half a fresh session's room is left.**
  Room is the ceiling minus the context size. The work left must cross the
  ceiling, and a fresh session must start below it. Exactly half counts.
- **The estimate names it `near_ceiling`**, and `pays` includes it.
- **`reaches_ceiling` keeps its meaning.** It is set only when `near_ceiling` is
  set and a fresh session finishes the work below the ceiling. An older CLI
  states exactly that to the user.
- **The estimate carries the `ceiling` in force**: a size, `off`, or `unknown`
  for a window share on a session whose window was never reported.
- **A checkpoint prints its inputs**, for a stay and for a handoff: the calls
  left, a fresh session's size, and this session's size against its ceiling.

## Rationale

ADR 0978 wanted a verdict that does not flip on remainders. This rule keeps that:
it compares two sizes and never counts later handoffs. More calls left can turn
the verdict on, and never off again.

Half is the knee of a replay of 277 checkpoints from one workspace. Ceiling
handoffs before the next checkpoint fell from 74 to 63. Fresh sessions that were
not needed fell from 46 to 42. At 60% of the room the first number falls only to
60, and the second rises to 56.

A small context with long work still stays. Its room is close to a fresh
session's, so a handoff would buy little.

## Consequences

- Long work near the ceiling now hands off at a checkpoint, even when the fresh
  session will hand off again later.
- Under a 200k ceiling the replay advised more unneeded fresh sessions, 9 against
  3, and had fewer forced handoffs, 68 against 91.
- Half is a judgement from one workspace, nearly all on one model. It can fit
  worse where fresh sessions start near their ceiling.
- The growth forecast reads high, because it averages in the opening file reads.
  It only decides whether the ceiling is ahead at all.

## Alternatives considered

- **Count the ceiling whenever the work left crosses it.** A session barely
  larger than a fresh one would hand off and gain no room.
- **Lean towards a fresh session on a near tie.** A 10% lean avoided 1 forced
  handoff and added 4 unneeded ones.
- **Change what `reaches_ceiling` means.** An older CLI would then claim that a
  fresh session finishes below the ceiling when it would not.
- **Pool the calls per unit differently, or take the median growth.** Neither was
  clearly better in the replay.
