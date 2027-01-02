# 0899: Integrated sub-threads fork from the parent HEAD and certify only their own commit ranges

- **Status**: Accepted
- **Date**: 2026-12-14
- **Amends**: [0465](0465-integrated-sub-threads.md),
  [0829](0829-lane-members-certified-heads.md)

## Context

An integrated sub-thread needs the parent's committed work to build its phase.
Forking from `main` alone leaves out that work and the approved plan. Forking
from the parent without narrowing hardening also causes a review gap. A marker
that exempts every ancestor of the child's head would exempt the parent's work.

## Decision

A fresh integrated sub-thread forks from its parent's current branch HEAD.
If that HEAD cannot be resolved, it forks from `main`. `SessionStarted`
records the fork SHA. The thread summary projection sets
`thread_summaries.coding_agent_fork_sha` once and preserves it on later starts.

`lucidos hardened base` returns the fork SHA or `main` if none is recorded.
Fast-tier `/harden` uses that base to review `fork_sha..HEAD` when a fork is known.
`lucidos hardened reviewed-heads` emits `<fork_sha>..<head_sha>` for a certified
integrated head with a recorded fork. The parent's `harden-scope.sh` exempts
only commits in that range, not the parent's commits at or before the fork.

## Rationale

The parent decides when the shared base is ready by committing it before
spawning. The fork SHA records that exact snapshot even if the parent moves.
A bounded review claim proves what the child reviewed without vouching for its
prerequisites.

## Consequences

Siblings in a wave can build against the same committed base. Resumes keep
the original review boundary. The parent still reviews its own uncertified
work and merge resolutions, and runs the full tier over the combined work.

## Alternatives considered

- **Always fork from `main`.** A phase cannot use the approved plan or the
  work earlier phases committed only on the parent.
- **Exempt all ancestors of the child's reviewed head.** This would count
  unreviewed work inherited from the parent as reviewed.
- **Resolve the parent HEAD again during hardening.** It can move after the
  spawn, so it cannot establish what the child inherited.
