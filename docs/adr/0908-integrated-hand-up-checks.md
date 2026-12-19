# 0908: An integrated sub-thread hands up its checked commit; the landing thread reviews the combined diff

- **Status**: Accepted
- **Date**: 2026-12-18
- **Amends**: [0278](0278-a-child-thread-can-move-to-top-level.md), [0451](0451-spawn-declares-the-wake-mode.md), [0465](0465-integrated-sub-threads.md), [0741](0741-integrated-sub-threads-report-decisions-to-the-parent.md), [0742](0742-repeat-integrated-child-reports-file.md), [0834](0834-integrated-sub-thread-attention.md)

## Context

The fast tier removed redundant engine test runs, but each integrated sub-thread still opened a review cycle before its parent could merge the work. A sub-thread that yielded to its reviewers could also look like a failed hand-up to the outer batch.

## Decision

The phase prompt chooses targeted checks. The sub-thread runs them together on its clean, committed worktree and attests to the exact SHA. Only the thread landing the combined work runs the review cycle and full hardening. Its agent integrates every intended slice by the reported SHA, not by a moving branch name.

The engine binds readiness to the latest check attempt, the proposal input and the successful idle, and still enforces the plan floor. Automatic wakes can continue the same attempt. New instructions, a newer attempt or a settled report invalidate it. Readiness is an attestation, not proof of test output, a reviewed head, or Apply authority.

An automatic yield leaves the outer batch open until the child owes no further wake. Dropping a queued batch member settles it atomically with a canceled report. Its reserved ID accounts for the missing slice, but never links to a thread.

`lucidos wake-parent yes --decision` lets an authenticated integrated sub-thread in either waking mode report a decision without a mergeable SHA. This spends the current callback even if the child awaits a descendant. A live event wait takes precedence. Plain `yes` continues to follow the declared mode, and `no-wake` cannot use the exception.

**Move to top level** cannot cut an integrated child's parent edge. The engine refuses the move before appending it; the menu omits the action. An independent child's move still carries its subtree without changing any internal edges.

## Rationale

A check on the slice lets the parent integrate working parts. Review on the combined diff then sees how those parts interact. Separating the two prevents a readiness claim from narrowing the landing review or authorizing a separate Apply.

## Consequences

Genuine legacy hardening certificates and the plan-only exception remain valid. A Pending or SetAside branch landing independently still needs full hardening. Lucidos records and delivers each hand-up; it does not merge the work for the agent.

Historical moves replay as written. A top-thread left by a past move can harden and propose on its own, but gains no hardening credit from its readiness record.

## Alternatives considered

- **Keep the fast review per slice.** It delays integration and looks at each slice without its siblings.
- **Trust the live branch or a success message.** Neither establishes which commit the child checked or what it actually handed up.
