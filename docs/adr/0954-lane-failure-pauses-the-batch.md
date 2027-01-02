# 0954: A lane agent failure pauses its batch for manual recovery unless the model is unreachable.

- **Status**: Accepted, amended by [0985](0985-lane-missing-merges-pause-and-lander-correlation.md)
- **Date**: 2026-12-28

- **Amends**: [0463](0463-landing-lane.md), [0662](0662-closed-lane-threads-stay-closed.md) and [0953](0953-lane-waits-for-an-unreachable-model.md)

## Context

A refused sign-in or a crash could cost a batch every merge and hardening round on its integration branch.
The lane closed the batch and removed the branch, so fixing the cause and pressing Continue could not help.

## Decision

Once a run takes lane duty, an agent failure pauses its batch like Stop, even during startup or worktree preparation.
Only an unreachable model gets the automatic retries in ADR 0953.

## Rationale

An agent error says nothing about the merges. Keeping the batch open lets the person fix the cause without repeating work.
Recovery already waits for an unfinished lane thread.

## Consequences

- Try again, Continue or a message resumes the same thread. Local and remote members wait until the batch lands or ends.
- After a failed start, manual Continue also replays unread successor openings and merge instructions on all coding-agent threads.
- A setup failure before a run takes duty still fails the batch unless ADR 0953 applies. So does a clean finish with unresolved merges.
- Cancel and explicit closure still end the batch. Closed threads explain where to apply failed changes again or how to follow up after landing.

## Alternatives considered

- **Pause only at startup.** A crash during a merge can cost just as much work.
- **Retry every failure.** A permanent refusal could loop forever without anyone correcting it.
- **Pause clean turns with unresolved merges.** Recovery would read the turn as finished and attempt to land it.
