# 0944: Require independent review coverage of the exact commit before recording a hardening marker

- **Status**: Accepted
- **Date**: 2026-12-26

## Context

A branch moved two sections of knowhow after its last independent review. All suites passed on the new commit. The engine accepted a marker for it, but the repository refused to certify it. Apply trusted the marker.

## Decision

The engine requires review coverage of the exact commit for both tiers of `lucidos hardened mark`. The repository queries the same evidence for review scope and `HardeningPassed`.

## Rationale

A marker can name the right commit even when the reviewer saw an older one. Only the engine can enforce the rule for every caller, including a local shell or an older flow.

A `reviewed` verdict covers its frozen head only if the effective base of the triple-dot diff already has coverage. Otherwise a narrow review could hide earlier work. The engine follows the branch thread's predecessors so handoffs preserve evidence. It matches the certifying cycle so a plan review cannot stand in for hardening.

Upstream means `main`, not the branch named by `origin/HEAD`. For a landing lane, `LaneBatchStarted` records the base the lane selected, including an origin-first base ahead of local `main`. When origin advances, `LaneBatchBaseVerified` records the new tip before catch-up. The coverage query uses the latest verified base without fetching or trusting a remote-tracking ref alone.

Upstream history needs no new review. An empty commit inherits coverage from its only parent. A clean two-parent merge can combine covered work without another verdict. The engine checks the merge tree and requires a covered first parent. The second parent must be upstream or certified. A certified range also needs a covered fork.

A fast marker covers only the integrated sub-thread's range from its recorded fork (ADR 0899). The parent must prove the fork separately. A full marker never inherits that exemption. Only child markers from the same canonical repository root count.

## Consequences

- [0476](0476-harden-runs-one-review-pass.md): review from the newest covered first parent, not the last attempted review. Include merge resolutions.
- [0854](0854-adaptive-hardening-and-build-throughput.md): small changes can use a lighter reviewer, but no nonempty delta qualifies for a skip.
- [0890](0890-hardening-certifies-the-commit-that-lands.md): refuse missing or unknown coverage before writing the marker. Keep engine carry and restamp rules.
- Apply waits for hardening on the thread, not on one turn. Every turn, event wait, question card and owed review report must end first (`hardening_busy`). A review report filed behind a working sibling stays owed until a turn carries it. Other sub-threads never hold Apply (ADR 0249). Apply Now's stall clock pauses on a card or event wait, even inside a live tool call, and on an owed review only between turns. A detached reviewer ends the wait, and the marker still decides.
- A verdict arriving after suites pass at the same commit and tier costs no rerun. Only a full, non-retry selection can produce the domain certificate.
- Coverage proves what the reviewer saw. Before reusing a verdict, the repository checks the panel's findings against their dispositions. Live dispositions require the fixing commits in the review target's history. A fresh run keeps the event IDs and the commit that closed triage, not the old budget. Missing triage history requires a new full review.

## Alternatives considered

- **Trust a local file, an inline check or a domain event.** The author can supply all three without an independent review.
- **Accept a tree matching any covered ancestor.** Reverting an upstream merge can restore that tree while silently dropping landed work.
- **Re-review the whole branch after each fix.** A chain of verified ranges gives the same coverage without repeating unrelated review.
