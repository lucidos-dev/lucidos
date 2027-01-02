# 0995: Replace a failed Pi review once with Claude Code

- **Status**: Accepted
- **Date**: 2027-01-01
- **Amends**: [ADR 0898](0898-repository-review-budgets.md)

## Context

Delta rounds use one reviewer, normally Pi. When Pi fails before a verdict, the
range stays unreviewed. The plan flow then asked for approval with a gap, and
the harden flow escalated. One plan round failed that way with only
`Request blocked.`, and the provider gave no policy code. An agent recovered a
similar harden round by choice, so recovery was never guaranteed.

## Decision

When a panel with a Pi reviewer ends without any verdict,
`scripts/review-rounds.sh decide` prints `replace`. The flow then runs one Claude
Code review of the same base, head, scope and prompt, without asking. It counts
as a round toward the cap.

There is no replacement when a reviewer was stopped or aborted, or is still
running. The same holds for a policy block, a sandbox refusal, a rejected
verdict, a panel that included Claude Code, and a round at the cap. The flow
then reports the gap as before.

## Rationale

Pi stays the normal reviewer, so the change costs nothing until a failure. A
valid verdict from any panel member already covers the range.

The user chose to treat an unnamed block as an operational failure. Its cause is
unknown, and Pi reviews of overlapping ranges passed later. A block that names a
policy or the provider's safety systems is a refusal. A person decides what
follows it.

## Consequences

- Pi's parser keeps no provider code, so most blocks are told apart by their
  text. An unfamiliar wording of a refusal gets one replacement, under the same
  read-only review limits.
- Claude Code may share the author's model family. It still reviews in a fresh
  context, as the roster already allows when no other family can run.
- An aborted review gets no replacement, because a restart can resume it.
- Other repositories keep the default flows, which have no replacement step.

## Alternatives considered

- **Retry Pi.** Rejected because a block can repeat on the same input, and the
  retry would spend a round on it.
- **Replace inside the engine.** Rejected because review policy belongs to the
  repository (ADR 0898). The engine already accepts an explicit slot.
- **Also replace named policy blocks.** Offered on the approval card and not
  chosen.
- **Add Claude Code to every delta panel.** Rejected because it doubles the cost
  of rounds that succeed.
