# 0942: The wake mode sets when a parent hears, and the child's brief sets who reads: a no-wake child reads its brief for its read decision

- **Status**: Accepted
- **Date**: 2026-12-26
- **Amends**: [0446](0446-read-decision-knows-the-parent-acts.md), [0451](0451-spawn-declares-the-wake-mode.md), [0473](0473-a-thread-spawns-a-top-thread-when-no-report-is-needed.md), [0545](0545-no-wake-child-files-every-report.md), [0607](0607-sub-thread-read-decision-knows-the-parent-acts.md)

Plan: `docs/plans/2026-12-26-wake-mode-is-not-readership.md`.

## Context

A home thread started about 400 `no-wake` children overnight, to be combined in
the morning. 395 of them landed in Review.

In that workspace, 408 of 409 unread `no-wake` children had asked to be read
themselves. ADR 0607 gave a `no-wake` child no sub-thread read rule, so it
followed the generic one: yes for a standalone answer. The judge got no note
about a filed report either (ADR 0446).

ADRs 0451 and 0545 defined `no-wake` as "the user reads the result in the
child". The home thread chose it for another reason, to avoid 400 wake-ups. One
word carried two decisions. Most of the sampled briefs did name the home thread
as the reader, and nothing told the child to use that.

## Decision

- **The wake mode sets when the parent hears.** It says nothing about who reads.
- **The brief sets who reads.** The parent's latest message on that wins.
- **A `no-wake` child gets a read rule that goes by the named reader.** For the
  parent, or a batch it reports on, a routine result is a no. When the user
  waits or reads the thread, or no reader is named, it decides as usual. A
  must-see item is a yes in every case.
- **The judge gets the same rule** as a closing note on a filed report, with the
  brief and the parent's latest message.
- **The parent is told at the choice**: in the home context, FAN-OUT, the spawn
  tools, the `no-wake` spawn result, the CLI help and the knowhow. Each pairs
  the reader with a wake mode, because a `no-wake` report wakes nobody.

It is guidance. The engine neither checks the brief nor overrides a yes.

## Rationale

The child already reads its brief, and only the brief knows whom the work is
for. A silent brief falls back to today's answer, so the rule errs towards a
visible read.

ADR 0446 left filed reports alone because the parent does not act on them now.
That still holds when the user waits, so the rule keeps a yes there.

## Consequences

- A batch briefed "report to me" stays out of Review, failures excepted.
- A parent that names itself under `no-wake`, while the user waits, delays the
  answer to its own next turn. The report is filed, not lost.
- `parent_report` stays absent for a `no-wake` child, and its later no clears
  nothing.
- The judge's answers to the filed note are not measured yet. `lucidos-eval
  read-decision` accepts `report_filed` for that.

## Alternatives considered

- **A declared `reader` field on the spawn.** Deferred: it needs a wire field, a
  column, a queue field and five documented surfaces, to carry what the brief
  already says. Reopen it if `no-wake` batches still flood Review.
- **Give `no-wake` children the rule of ADR 0607.** Rejected: an answer the user
  waits for would be filed and never listed.
- **Ignore a `no-wake` child's yes in the engine.** Rejected, as in ADR 0607: a
  failure would never reach Review.
- **Default the home thread's children to `wake-when-all-done`.** Rejected: it
  wakes Home for work it does not combine.
