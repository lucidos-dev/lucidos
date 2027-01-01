---
name: improvement-loop
description: Read the scoreboard and crate sizes, then write a dated report. Within the allowance, propose delivery findings, crate splits, or one kept-list batch. Use for the improvement loop or to find the next delivery improvement from the numbers.
---

# Improvement loop

One run of the *improvement loop*: read the scoreboard, compare it with the
last run, write a report, and propose within the allowance. The loop's trigger
starts the run on a schedule. A person may start it too.

## What a run never does

- It never edits source, commits, or applies a change.
- It never builds a proposal. A proposal is a planning thread that writes an
  implementation plan. The plan gate asks the owner for approval there.
- It never proposes more than its allowance.

## Inputs

The prompt gives the **allowance**: the number of proposals this run may
start. The trigger computed it from its limits and the earlier proposals.
With no allowance in the prompt, use 0. An allowance of 0 still writes the
report.

This thread runs in a worktree and cannot see the workspace's `data/` by
path. Use `lucidos data path artifacts/improvement-loop` to find the report
folder.

## Steps

1. **Read the scoreboard and crate sizes.** Run `./scripts/scoreboard.sh --json`
   and `./scripts/scoreboard.sh` (default 7 days). The number of changes behind
   each cell is part of the evidence. Also run `./scripts/check-crate-size.sh --json`.
   When any crate has `over_soft: true`, also run `./scripts/check-crate-graph.sh --json`
   to read 30-day `change_commits` churn.
2. **Run the lab, when it exists.** If a lab script is in `scripts/`, run it
   in the background class and in an idle window. With no lab script, skip
   this step and say so in the report.
3. **Compare with the last run.** Read the latest earlier report in the
   report folder. Name each measure that moved, by how much, and over how
   many changes. A first run has no earlier report: say so.
4. **Write the report.** Save the text and the JSON as
   `artifacts/improvement-loop/<YYYY-MM-DD-HHMM>.md` and `.json` with
   `lucidos data write`. Include an **Over-target crates** section listing every
   crate with `over_soft: true`, its `peak_lines`, `soft_target`, `hard_ceiling`,
   `over_soft_by`, and 30-day `change_commits`. Never overwrite an earlier file:
   the name holds the time.
5. **Decide what to propose.** Apply the delivery evidence rules first.
   If allowance remains, select over-target crates using the crate-size rules below.
   Use the kept-list fallback only if neither delivery findings nor crate-size
   proposals qualify and the allowance is positive.
6. **Propose.** Start one planning thread per selected proposal, up to the allowance.
   For a delivery finding, use `lucidos spawn-thread --to <this workspace> --coding-agent
   claude-code --relation top --title "Improvement proposal: <finding>"
   --message "<the plan request>"`. The trigger counts proposals by the title
   prefix, so keep it exact. The message names the measure, its value, its
   count, the earlier value, and the change you suggest. It asks for an
   implementation plan and nothing else.
   For an over-target crate, use the same command with the title
   `Improvement proposal: Split <crate>`. Ask only for an implementation plan.
   Name the peak target, `peak_lines`, `soft_target`, `hard_ceiling`,
   `over_soft_by`, 30-day `change_commits`, and [ADR 0738](../../../docs/adr/0738-engine-crates-stay-small-and-wide.md).
   For a kept-list batch, use the same command with the title
   `Improvement proposal: Kept-list batch for <group>`.
   Ask only for an implementation plan. Name the group, its eligible row count,
   and the [kept-list method](../../../docs/plans/2026-11-23-kept-list-enforce.md).
7. **End the turn.** Say what you wrote and what you proposed.

## Delivery evidence

A delivery finding needs all of these:

- A measure with at least 5 changes behind it. A "too few" cell justifies
  nothing.
- A number that stayed bad or got worse since the latest earlier report, and
  the counts behind both numbers.
- A cause you can name from the report: a stage, a wait, a unit cost or a
  class.
- A finding no earlier proposal covers. List the earlier proposals with
  `lucidos threads list --limit 1000` and read the titles that start with
  `Improvement proposal:`. A repeated finding adds no proposal.

When comparing the engine build breakdown, cite the coverage line for the
unit you use: joined builds by outcome, or covered engine changes. Use the
component's own sample count. A shared build counts once per completion but
can contribute timings for several changes. Start delay can include deferral;
the scoreboard cannot measure deferral on its own.

When comparing the ready-to-land breakdown, cite the coverage line from both
windows. Name the distinct changes and repeat visits behind each result.
Use each part's own sample count. The split measures recorded Apply wait,
not why the user waited. Do not treat the rest as engine or agent time.

When comparing the frontend refresh breakdown, cite both windows' coverage
lines for each path. Name the sample count, distinct proof events and largest
shared group. Use each activation interval's own count. Pending engine
changes are evidence of what was pending at Apply, not why activation proved
first live. Do not call the interval after the activated build a user wait.

When comparing hardening with and without main check coverage, cite the
recorded mode, reason and full-round counts for both windows. Report the
`unrecorded` count separately. Never infer coverage from the suite mix.
Compare only like rounds and give the sample count for each timing.

Numbers from this host describe this host. Never compare hosts.

## Crate-size proposals

- Consider every crate with `over_soft: true` from `./scripts/check-crate-size.sh --json`.
- Prioritize `over_hard: true` first, then `is_kernel: true`, then largest
  `over_soft_by` (breaking ties by higher 30-day `change_commits`).
- Skip any crate that already has an existing proposal thread titled
  `Improvement proposal: Split <crate>` in `lucidos threads list --limit 1000`.
- Propose at most one thread per crate, up to the remaining allowance.
- Never edit source directly; each thread writes an extraction plan only.

## Kept-list fallback

- Read remaining `keep` rows in [the kept list](../../../scripts/comment-strip/kept-list.tsv)
  in list order. Group related files as in the kept-list method.
- Skip crates that still have moves pending in the
  [engine crate split](../../../docs/plans/2026-11-19-engine-crate-stack-split.md).
  Compare each open unit's branch against its merge base with `main`.
  Exclude any file those diffs touch.
- Take the first group with eligible rows and no open proposal for that group.
  Count only eligible rows. If no group qualifies, start no proposal.

## Checklist before step 6

- Every delivery proposal cites its numbers and counts and passes the duplicate check.
- Every crate-size proposal cites `peak_lines`, `soft_target`, `hard_ceiling`,
  and 30-day `change_commits`, and passes the `Improvement proposal: Split <crate>`
  duplicate check.
- A kept-list proposal is the only proposal in its run. Its title names the
  group and its request gives the eligible row count and the method.
- The batch excludes files touched by open unit branches and crates due to move.
- Every title starts with `Improvement proposal:`.
- The count of proposals is at most the allowance.
- The report file is new and the earlier files are untouched.
