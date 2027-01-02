---
name: Default flow: implementation plan
description: Review a plan before approval. Choose live model rungs for serial phases and parallel waves. Offer an approval handoff and use phase checkpoints during implementation.
---

# Default flow: implementation plan

A reference of `system-knowhow/coding-agent-flows`, which says how to take it.
Copy the block below into the plan flow, markers included. The repository's
own steps, such as how it records an approval, stay outside the block.

<!-- default-flow: implementation-plan -->
#### Plan phase execution

Use `### Phases` to group the work into serial steps and parallel waves.
Name the disjoint files or crates each phase owns in a wave. Wave phases
must not share changes to `Cargo.toml`, `Cargo.lock`, migrations or generated
contract files. Keep dependent work and tiny phases serial on the parent.

Give each phase a fit label and a concrete rung (backend, model and effort
when supported). Use these labels:

- `high-judgement`: Work with difficult trade-offs or a high cost of error.
- `settled`: Implementation from settled decisions that still needs judgement.
- `mechanical`: Routine edits or checks with explicit instructions.

Resolve the rungs from the live `lucidos successor offer` ladders under the
repository's backend policy. Use the plan-approval command below before
committing the candidate for review. If only one rung is servable, use it for
every phase. That does not block approval or prevent parallel work.

If no ladder is readable, keep the fit labels and name the gap on the card.
Plan to run serially without a rung switch rather than guessing a model.

#### Review before approval

Run plan review after committing the candidate and recording it for approval.
Review the candidate before the first approval card. Do the same for a user
revision before approval, with fresh review state. Do not review re-plans
during implementation here. An unattended run keeps its existing no-ask path.

Use this step in a Lucidos repository thread. In an app coding-agent thread or
manual checkout, skip it and state why. Skip it if the installed CLI lacks
`--cycle`, or if you cannot load the prompt. Continue to approval in every case.

Freeze `head` at the candidate commit. Pick `base` before the candidate's
changes, so the range includes the plan. Use `scope=full` initially. Load the
shared prompt and append the plan path, review scope and phase checks.
In these commands, `run` is an ignored directory unique to this
proposal and `plan` is the repository-relative plan path:

```bash
lucidos knowhow read system-knowhow/coding-agent-flows/implementation-plan/review-prompt \
  > "$run/prompt.md"
printf '\nPlan: `%s`. Scope: `%s`.\n' "$plan" "$scope" >> "$run/prompt.md"
printf '%s\n' \
  'Check that wave phases have disjoint boundaries and at most three concurrent integrated sub-threads.' \
  'Check that each phase names a rung suited to its fit, unless no ladder is readable.' >> "$run/prompt.md"
lucidos review spawn --base "$base" --head "$head" --scope "$scope" \
  --cycle plan --prompt-file "$run/prompt.md" > "$run/spawn.json"
```

Proceed past each command only on success. Use the repository's panel and cap
if it defines them. Otherwise omit `--reviewers` and `--max-rounds`.
Save the UTC time before the first spawn and each raw response under its round.
If reviewers spawn, end the turn without opening the approval card or arming
another wait. The engine wakes the parent once the panel settles.

On wake, read `ReviewVerdictRecorded` events since the saved time. Match parent,
review thread, cycle, round, family and frozen range to the saved response.
Do not filter the system event by `--thread-id`. Do not infer a verdict from a
reviewer's prose or from a completed thread. Keep verdicts and dispositions
across wakes. Do not use an older verdict to certify a newer candidate.

Validate findings against the repository. Record why each finding was fixed,
rejected or left open. Fix real blockers without changing a settled user
choice; put any choice that needs reopening on the card. Commit and record the
revised candidate for approval again. Review the delta from the last reviewed
head to the new candidate.

Repeat while findings lead to fixes, without asking between rounds. Follow the
repository's stop rule if it has one.

A refusal, an empty panel, missing verdicts or a round cap cannot prevent the
approval card. Name the cause and any open blockers there. Give one line per
reviewer with the family, outcome and findings with their dispositions. Name
unavailable families and reasons. Report incomplete review as incomplete,
never as clean. Continue to the approval checkpoint below.

#### Handoff checkpoints

**Plan approval.** After the plan review, just before you ask for approval, run
`lucidos successor offer --at plan-approval --ask --progress 0/<phases>`, where
`<phases>` counts the plan's phases. A reading from before the review is stale:
the review itself grows this session. When the output names a reason to stay,
say it on the card. Use your normal user question tool with
relevant choices from the shape it prints. Follow-up questions may choose the
backend and then the rung.

Put a compact execution summary on the card alongside the plan summary and
user journey. Show the waves, which phases use integrated sub-threads and each
phase's rung. Implementation approval authorizes these rungs for integrated
spawns and serial phase handoffs. For an opening serial step, show which rung
each approval option starts on.

Always include the option to approve here and `Commit plan for later`.
If the repository supplies an option-bound approval recipe, follow it for
this card. Keep the same choices and handoff checkpoints.

Read the whole checkpoint output; never cut it with `head` or `tail`.
With a readable, handoff-capable reading, always offer R, a fresh session.
Always offer X when another backend's ladder is readable, merging it into R
when R names that backend. A non-paying R omits `(Recommended)`; mark
`Approve here (Recommended)` instead. The recommended option always comes first.

Follow the repository's backend policy to choose the recommendation, never to
remove these options. Without a policy, prefer this thread's backend.
Intelligence fit takes priority over backend preference.

Merge an alternative into the recommendation
when both name it. A typed reply requests changes; it needs no option. A real
fork that has no slot is named in the question as a typed reply. A re-plan runs this checkpoint again before it asks again, and prepares the card with the repository's option-bound approval recipe when it has one.

**A fresh-session pick.** It approves implementation: record the approval as
this repository does. Write the handoff narrative to `.lucidos/handoff.md` in
the current worktree. Run `lucidos successor start --narrative
.lucidos/handoff.md` with the checkpoint flags, then end your turn. The
narrative names the plan's path, says the user approved implementation, and
quotes the phase checkpoint below.

**Commit plan for later.** Record plan-only approval as this repository does
(`lucidos planned approve --plan-only` in Lucidos), commit only the plan, and
end the turn. Never edit source or begin implementation. A later implementer
proposes the applied plan and asks for implementation approval anew. If a rung
has retired, use the phase's fit label to resolve it from the current ladder.

**Approve here.** It approves building in this session. Record the approval as
this repository does, then start the first step in the same turn. An earlier
instruction to stop for approval is now met.

**Phase commit.** After each serial phase commit, or after integrating a
wave, run `lucidos successor offer --at phase-commit --progress <done>/<phases>`.
Count only phases whose commits are on the parent branch. Skip the checkpoint
after the last phase.

If the next serial phase has a meaningfully different approved rung, hand off
even with a small context. Use `lucidos successor start` with that rung and the
checkpoint flags. Skip the switch for a tiny tail phase that is quicker to
finish here. In other cases, follow the checkpoint verdict. Take an automatic
other-backend rung only when the user, plan or approval pick named that backend.

#### Run parallel waves

Default to integrated sub-threads for waves with two or more substantial,
genuinely disjoint phases. Run at most three integrated sub-threads per wave.
This applies only to Lucidos-source coding-agent threads (ADR 0465).
External-repo plans stay serial with rung handoffs at `phase-commit`.

Before spawning, commit any prior phase and the approved plan on the parent.
Keep parent HEAD fixed during fan-out so every sub-thread forks the same base.
Use this command shape once for each phase, with its approved rung:

```bash
lucidos spawn-thread --to "$LUCIDOS_WORKSPACE" --message "$phase_prompt" \
  --relation child --integrated --wake-mode wake-when-all-done \
  --coding-agent "$backend" --coding-agent-model "$model" --reasoning-effort "$effort"
```

Omit `--reasoning-effort` when the rung does not support it. Tell each sub-thread
its scope, targeted checks and where to find the approved plan. The sub-thread
commits its slice and runs all those checks in one
`./scripts/harden-gates.sh integration-check -- <command> [args...]` invocation.
It hands up the exact checked SHA without starting review. End the parent turn
after spawning the wave.

Merge reported SHAs, not branch refs. Resolve unexpected overlap and run a quick
compile or typecheck before the next step. A failure can wake the parent before
the batch settles. Fix, re-spawn or run the failed phase serially. Account for
all intended slices before advancing.

The thread landing the work runs `/harden`
once over the combined diff. An intermediate integrated parent hands up its
combined checked SHA instead.
<!-- /default-flow: implementation-plan -->
