---
name: implementation-plan
description: Create an actionable implementation plan before complex code changes, from the prompt, grill threads, ADRs and code reconnaissance. Use before the first edit for ADR- or design-thread-backed work, cross-layer changes, routing/topology/storage/security/migration/process changes, or any non-local implementation. If decisions are unsettled, use the grill skill first.
---

# Implementation Plan

## Purpose

Use this skill to convert settled design intent into an executable implementation plan before editing code. ADRs are useful inputs, but they are not required: invariants can come from the newest user instruction, a grill/design thread, an issue, existing docs, tests, or current behavior.

The output is **always a checked-in plan file** at `docs/plans/YYYY-MM-DD-<slug>.md` (the repo convention; date = today, slug = a short kebab-case description). Write and commit it before the first code edit. Put a brief summary on the approval card. The committed file is the source of truth.

**Manual checkout:** Write the same plan and get explicit user approval before editing. Skip the Lucidos marker and successor commands when there is no Lucidos thread.

**Enforcement (the Planned marker) + human approval.** Lucidos requires a gate-satisfying *Planned marker* on the branch before any source edit and before Apply. Running this skill records a **proposed** marker for you (after committing the plan file, run `lucidos planned mark --plan docs/plans/YYYY-MM-DD-<slug>.md`). A proposed plan awaits the human's approval before edits.
If `planned mark` reports that approval carried forward, proceed directly to implementation. For a **proposed** marker, follow "Review before approval", then put the plan summary on the approval card.

Once the user approves, run `lucidos planned approve` to flip the marker to gate-satisfying; only then are source edits and Apply unblocked. If the user requests changes, revise the plan file and re-commit. Then ask again, with a card naming only what changed (the marker stays proposed until approved). For genuinely local fixes that don't warrant a plan, the agent acknowledges instead with `lucidos planned mark --simple "<one-line reason>"` (no approval needed); that path does not use this skill.

## When nobody can be asked: the unattended run

This rule and the nightly orchestrator's own rule used to deadlock, and the
deadlock cost real security fixes. The nightly's cross-cutting rule is that a
sub-session never pauses for input and decides on its own. This gate wants a
human decision before a security change is edited. A security scan is
cross-layer by definition, so it tripped the gate every night. The child
correctly refused both available bypasses: `lucidos planned approve` records an
approval nobody gave, and `--simple` calls a cross-module credential fix local.
So it wrote a plan and stopped.

Two lanes resolve it. Both are for an **unattended** run only. If you can ask
the user, ask: everything above still applies to you unchanged.

**The bounded lane, for a fix that fits.** Take it for a security fix confined
to a small, named set of files, shipping a regression test that fails without
it. Such a fix may be committed with no prior plan decision:

```bash
lucidos planned mark --security-fix "<the finding, and the test that proves the fix>" \
  --files crates/lucidos-api-proxy/src/api/proxy.rs,crates/lucidos-api-proxy/src/api/proxy_tests.rs
```

That records `bounded_security_fix`, which satisfies the gate at once. It is a
distinct marker state on purpose. It claims neither that the work is local nor
that a human approved. It claims only that an unattended run bounded itself, and
asks the human to decide at review.

**Apply refuses the branch if it touched anything outside that list**, so the
bound is a check rather than a promise. If the fix has to grow, re-run the
command with the full list. The engine caps the list; a list that long is not a
bounded fix.

The lane is for **security work only**. It is not a general way past the gate,
and using it for anything else is the failure the whole rule exists to prevent.

**The blocked lane, for anything wider.** Do not stop silently and do not file
the finding as unfixable. Write the plan, commit it, record it with
`lucidos planned mark --plan <path>`, leave the marker `proposed`, and end your
final reply with this literal line:

```text
BLOCKED ON PLAN DECISION: <plan path> | <one line naming the decision the human owes>
```

That line is a *step outcome*, not a failure. The orchestrator reads it and
reports the run as blocked on a decision rather than as a failed scan. It then
carries on with the rest of the pipeline. Ending with a plan and that line is a
**complete** unattended run.

**The blocked lane is only for a branch with no fix commits.** A proposed
marker makes Apply refuse the whole branch, so it holds every fix on the branch
hostage. If your session has committed a fix, or will commit one, do not write
a plan document and do not run `planned mark --plan`. Instead, list the finding
in your reply under `Decisions:`. Give the thorough fix and the narrow fix for
it. The orchestrator then has the plan written in a separate session, on its
own branch.

The orchestrator's half of this lives in the workspace knowhow
`lucidos-ops/nightly-pipeline`, § "Two cross-cutting rules every step carries",
§ "Step 3 detail" and § "A plan never rides on a branch that carries fixes".
The reasoning and the rejected alternatives are in
[ADR 0154](../../../docs/adr/0154-unattended-security-fixes-get-a-bounded-lane.md).

## Workflow

In a Lucidos thread, first run `lucidos planned start --kind implementation` to record Planning. This
records no approval and grants no source edit permission.

1. **Check whether decisions are settled.**
   If material design choices are still open, use the `grill` skill first. `grill` resolves the decision tree; `implementation-plan` consumes the settled decisions and makes them executable. If a grill/design thread already exists, read it and extract the resolved choices before planning.

2. **Gather only the context needed to plan.**
   Read the newest user instruction first, then linked threads/events, ADRs/plans/docs, and relevant code/tests. Do enough reconnaissance to understand boundaries, existing behavior, and verification hooks. Do not start implementation while gathering the plan.

3. **Extract implementation invariants.**
   An invariant is a property that must remain true for the implementation to be correct. Include compatibility promises, negative constraints, deliberately preserved behavior, security boundaries, routing/topology/storage/process contracts, and explicit non-goals.

   Use this shape for each invariant:

   ```md
   - **Invariant:** <exact property that must hold>
     Source: <user prompt | grill thread | ADR/plan/doc | existing behavior/test>
     Verification: <test, smoke check, inspection, or manual check>
     Failure signal: <what would prove this invariant was violated>
   ```

   Every load-bearing invariant needs a verification strategy. If verification is not practical in this session, mark it `manual` and explain why. If a load-bearing invariant is unclear, ask the user before editing.

4. **Plan the phases.**
   Split work into phases that preserve the invariants as early as possible.
   Name the files or modules likely to change. For each phase, list its touched
   invariants and checks. Use the phase execution guidance below to group the
   phases and choose their rungs.

5. **Carry the plan through implementation.**
   Before starting each major phase, re-read the invariant checklist. When changing topology, routing, storage, security, migrations, public APIs, or process behavior, explicitly keep the touched invariants in view. If a new invariant emerges, update the plan and mark the revised version before continuing. Ask for approval if the new marker is proposed, with a card from `§ Option-bound approval in the Lucidos repository`. Follow the phase checkpoint below at each serial commit or wave integration.

   A change that adds, removes or reorders a user step is a journey change, even in the backend. Update the User Journey and re-mark the plan the same way.

6. **Hand off to verification and hardening.**
   Final verification must map back to the invariants. `/harden` is a backstop that checks the planning rule was followed; it is not where invariants should first appear.

## Required Output

Write the plan to `docs/plans/YYYY-MM-DD-<slug>.md` using today's date and a short kebab-case slug. Commit it with `docs(plans): <summary>`. In a Lucidos thread, run `lucidos planned mark --plan <path>`.
If the prose or em-dash gate refuses the mark, fix the reported lines, commit the plan and mark it again before asking for approval.
When approval carries forward, start implementation. When the marker is proposed, review the candidate first, then ask for approval.

### Asking for approval

**In Lucidos, ask through the session's question tool, never in prose.** Use `AskUserQuestion` on Claude Code, the Lucidos MCP `ask_user_question` on Codex, or Pi's `ask_user_question` extension tool. The tool parks the thread and renders the options as buttons. For a manual checkout, ask through the host's interactive prompt or in prose if it has no question tool.

Follow the review step and then the plan-approval checkpoint below.
`./scripts/check-default-flows.sh` keeps the default flow and this copy identical.
Lucidos records an approval with `lucidos planned approve`.

**In this repository, prepare every approval card with
`§ Option-bound approval in the Lucidos repository` below.** That holds for the
first ask and every re-ask. A re-ask is a new proposal: a hold, typed feedback,
a review revision or a changed invariant each needs a fresh `plan-card`. An
ordinary card records only the legacy marker, so the Factory observer still
reads the plan as awaiting approval.

**This repository's backend policy:** For straightforward implementation with
settled decisions, consider the live Pi and Codex ladders regardless of the
current backend. Choose sufficient intelligence for the work first. Then choose
the cheapest sufficient rung by the ladder estimates. Prefer Pi on a tie, or
when the two ladders' multiples do not compare.

For work needing more design judgement, keep the current backend unless the user
requests comparison or another backend. This preference chooses the
recommendation; every readable backend remains available at plan approval.
Users configure this policy in these flow instructions, not in a new CLI flag or
settings layer.

**This repository's plan review policy:** Check for `--cycle` and `--reviewers`
before computing a budget. If either is missing, name the reason and skip review.

Run `./scripts/review-budget.sh plan "$plan"` for the first candidate and save
the JSON in the run directory. Use `.panel` for the first panel and one
reviewer for every delta. Keep `.cap` as `--max-rounds` for every spawn.
If the budget cannot be read, name the reason and use one reviewer with the
engine's default cap.

Start `"$run/prompt.md"` from the repository copy of the plan review prompt:
`system-knowhow/coding-agent-flows/implementation-plan/review-prompt.md`.
Append the context from the shared step below. Use this block in place of
its spawn command:

```bash
(
  set -e
  set --
  if [ -s "$run/first-report.json" ]; then
    set -- --round-one-report "$run/first-report.json"
  fi
  ./scripts/review-roster.sh --cycle plan --scope "$scope" --panel "$panel" "$@" \
    > "$run/roster.args"
  set --
  if [ -n "${cap:-}" ]; then set -- --max-rounds "$cap"; fi
  while IFS= read -r arg; do set -- "$@" "$arg"; done < "$run/roster.args"
  lucidos review spawn --base "$base" --head "$head" --scope "$scope" \
    --cycle plan --prompt-file "$run/prompt.md" "$@" > "$run/spawn.json"
)
```

The helper probes `lucidos review capabilities` for model-family slots.
Only an absent subcommand or HTTP 404/405 selects the legacy `--reviewers`.
Record any other error as incomplete review on the card. Do not retry it as
legacy review.

Save the committed plan path, initial base, current head and UTC start time
under a run directory in `.lucidos/plan-review/`. Save spawn replies unchanged
as `"$run/spawns/<round>.json"` if they match the cycle and frozen range and
contain reviewers. Use the returned round number. Save `"$run/prompt.md"` as
`spawns/<round>.prompt.md` and the scope as `spawns/<round>.scope`, so a
replacement can replay them. Keep empty replies and
refusals outside `spawns/` for the card. On wake, resume the saved run.

Use the saved `.cap` after each completed panel:

```bash
./scripts/review-rounds.sh decide --spawns "$run/spawns" --cap "$cap" \
  --since "$(cat "$run/since")" --report "$run/report-$round.json"
```

Read `unresolved`, `nonblocking`, `downgraded`, `missing` and `verdicts`.
Copy the first panel's matched report to `"$run/first-report.json"` for delta
selection. Keep `spawns/resolutions.json` keyed by finding ID. Record `status`
(`fixed`, `rejected` or `edge`), the evidence `round` and a non-empty `reason`.
Use `rejected` for false positives and `edge` for real findings below the
prompt's blocking bar. Include each `downgraded` reason on the approval card.

Rerun `decide` on the unchanged head after rejections or downgrades, even if
they are the only changes or the initial decision was `escalate`. Follow the
updated decision. Record `fixed` only after committing the revision. Never
rerun `decide` on the pre-fix verdict to certify a fix.

- `done`: Continue to approval if the candidate still matches the reviewed head.
- `continue`: Fix real blockers and review the delta with one reviewer.
- `rework <region>`: Rewrite the region as a unit and commit it. Use the
  command below to record the triggering round in `spawns/reworks.json`.
  Review the delta from the reviewed head to the rewrite with one reviewer.
  Append the region as prompt context, not a file filter. Do not ask mid-round.
- `replace`: No reviewer gave a verdict after a Pi failure. Run the
  replacement below without asking.
- `escalate`: Put remaining blockers on the approval card. Do not open a
  separate escalation card or call the review clean.
- Decision error or no valid verdict: Proceed to approval and name the gap,
  with each cause from `failures`.
  Retain findings from earlier rounds and include any unresolved blockers.

```bash
./scripts/review-rounds.sh record-rework --spawns "$run/spawns" --round "$round"
```

One Claude Code review replaces a failed panel (ADR 0995). It counts toward the
cap and reviews the failed round's exact range, scope and prompt:

```bash
(
  set -e
  ./scripts/review-rounds.sh replacement-args --spawns "$run/spawns" \
    --head "$(git rev-parse HEAD)" > "$run/replacement.args"
  ./scripts/review-roster.sh --cycle plan --scope "$scope" --replacement \
    >> "$run/replacement.args"
  set --
  while IFS= read -r arg; do set -- "$@" "$arg"; done < "$run/replacement.args"
  lucidos review spawn --max-rounds "$cap" "$@" > "$run/spawn.json"
)
```

Save the reply and inputs under the new round, then end the turn. After an
interruption, first save any reply in `spawn.json` that has no round file yet,
instead of spawning again. If the candidate moved, review the range the error names as a normal round. On any
other error, proceed to approval and name the gap. Never replace by hand after
a stop, a policy block or a sandbox refusal. The card names both reviewers.

When a budget is unavailable, validate matching verdicts directly and follow
the shared stop rule. Keep the existing unattended lane unchanged.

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

Use normal user questions with at most four options each. Offer relevant
choices rather than every rung. Backend and rung may be separate questions.
The checkpoint prints example shapes. For choices sharing one question, fill
slots in priority A, P, X, R, F, T. The recommended option always comes first
and carries `(Recommended)`. Display R, X, T, A, P, F when R is recommended,
and A, R, X, P, F when staying here is:

| Code | Option | Eligibility |
|---|---|---|
| A | `Approve here` (or `Approve` with no readable handoff) | Always; reads `Approve here (Recommended)` unless paying or past ceiling |
| P | `Commit plan for later` | Plan approval only |
| X | `Implement in a fresh session: <rung> on <backend>` | Always with another readable backend ladder; merge into R when R names it |
| R | `Implement in a fresh session: <rung> (Recommended)` | Always with a readable, handoff-capable reading; omit `(Recommended)` unless paying or past ceiling |
| F | A real fork of the plan | When one exists; name it as a typed reply if slots fill |
| T | `Implement in a fresh session: <this thread's rung>` | Paying card, only if it differs from R |

Never include `Request changes`: the user can type a nuanced answer directly
into the card. With no handoff available, offer `Approve`, P, and a real fork
if any. Plan-only approval never opens the source edit gate. The plan as
written is the thorough, long-term fix; offer a narrower variant as a fork.

This is a **DECISION** question, not a post-work confirmation, so the "never ask about work you've already done" rule in the system prompt does not apply to it. The distinction is concrete: source edits are *blocked* until it is answered, and a plan is a proposal about work that has NOT been done, so there is nothing to hand off yet.

**Prose is not a lighter-touch version of the tool, it is silence.** The tool call is the only thing that parks the thread in `WaitingForUserAnswer`, the sole input to `thread_lifecycle::is_attention_needing`. That state does four things:

- it lights the Blocked badge;
- it keeps the thread in the Current section;
- it bubbles up the ancestor chain;
- it fires the "When agent needs me" trigger that notifies the user.

A question typed into your final message ends the turn instead. The thread then looks finished, and nobody is told you are waiting.

When the user approves implementation, run `lucidos planned approve`. This flips the marker to gate-satisfying and unblocks source edits and Apply. Then start the first phase in the same turn, unless the user picked a fresh session. It also rewrites the plan's `- **Status**: Proposed` line to `Approved` and commits that, so keep the line exactly as the template writes it.

Lucidos checks that the user approved: `lucidos planned approve` is refused unless the user tapped an approving option, or typed a plain approval such as `approve` or `lgtm`, after you proposed the plan. **A tapped fork is an approval too**: revise the plan file to the chosen variant, re-commit, then run `lucidos planned approve`. A fork pick does not re-mark.

**A typed reply that asks, suggests or questions is a request for changes, never an approval.** Revise the plan file, re-commit, run `lucidos planned mark --plan <path>` again, and ask again with a card from `§ Option-bound approval in the Lucidos repository` (the marker stays `proposed` until approved). When an invariant changes mid-implementation, update the file (per Workflow step 5).

A re-plan after approval re-runs `lucidos planned mark --plan <path>`.
If it reports that approval carried forward, continue implementation.
Otherwise, ask for approval of the revised plan with a card from
`§ Option-bound approval in the Lucidos repository`.

**The card carries the plan.** A message that also calls a tool never reaches the user, so the summary goes on the card. Write the card's question as a short markdown summary of the plan: what changes, the phases, the invariants that matter. Put the ask on its last line, such as "Approve the plan?". When the second option is a fork, name that trade-off in a few words.

#### Option-bound approval in the Lucidos repository

Keep `lucidos planned mark` and `lucidos planned approve` in use. When approval
carries forward, skip the card and do not emit a new proposal.

1. Build the usual card with the choices from the checkpoint. Add `approval`
   to each approving option in the input to `factory_evidence.py plan-card`.
   Use `{"scope":"implement"}` for approval here or any fresh session. Use
   `{"scope":"plan-only"}` for `Commit plan for later` or design approval.
2. For a tappable fork, prepare its exact plan text before asking. Commit it at
   the same path on an auxiliary git commit; do not change the active plan.
   Set `revision` to that commit's full SHA on the fork's `approval` object.
   If the option wins, restore those exact bytes into the active plan and
   commit before `lucidos planned approve`. Do not re-mark a tapped fork.
3. Prepare the card just before asking. The shell call prints one id and returns.

   ```bash
   set -o pipefail
   python3 scripts/lib/factory_evidence.py plan-card docs/plans/example.md <<'JSON' | lucidos prepare-question
   {"question":"<plan summary and approval question>","options":[
     {"label":"Approve here","approval":{"scope":"implement"}},
     {"label":"Commit plan for later","approval":{"scope":"plan-only"}},
     {"label":"Implement in a fresh session","approval":{"scope":"implement"}}
   ]}
   JSON
   ```

4. Call your native question tool with only the printed `qcard-…` id as the question text.
   On Claude Code, call `AskUserQuestion` with this shape:

   ```json
   {"questions":[{"question":"qcard-<printed uuid>","header":"Plan","multiSelect":false,
     "options":[{"label":"First","description":"Placeholder"},
                {"label":"Second","description":"Placeholder"}]}]}
   ```

   On other backends, pass the same text in their question field, with placeholder options if required.
   Lucidos swaps in the stored card, including its option events. The native tool waits for the pick.
   Do not attach `emits` to the native call. Use the prepared card once.

If the CLI or option schema is unavailable, use the ordinary question tool
and legacy marker flow. Check support before preparing the proposal, and
never ask twice if the first card appeared. A plain typed approval can still
pass the legacy gate but yields no device evidence. Never emit a replacement
approval for a typed answer, an inherited marker, or an agent decision.

For a simple change or bounded security fix, mark the legacy lane as usual.
Phase 5 of `/harden` reports that acknowledgment at the final commit, not at
the pre-edit commit. The acknowledgment is agent evidence, not user approval.

**A re-ask carries what changed.** The user has already read the plan, so the card says what moved and why, in a sentence or two. The committed file holds the rest. Include the review outcome for the revised candidate.

Fill the Reachable Population section using the [population check](../../rules/build-for-users.md).

```md
## Implementation Plan

- **Status**: Proposed

### Context
<brief summary of what is being implemented and the inputs used>

### Settled Decisions
<decisions from the prompt, grill/design thread, ADRs/plans, or docs>

### Non-goals / Deferred Work
<explicit boundaries so implementation does not drift>

### Reachable Population
<who the fix covers, who it excludes, and why>

### User Journey
<numbered steps from where the user starts to done, or None: <reason>>

### Visual Decisions
<one item per drawn choice with its artifacts/ picture or preview link, or None: <reason>>

### Layer Placement
<each part named as an engine primitive or a repository flow, with why, or None: <reason>>

### Implementation Invariants
<checklist using the invariant/source/verification/failure-signal shape>

### Phases
<ordered serial steps and parallel waves; name disjoint boundaries per wave>
<per phase: touched invariants, checks, intelligence fit and live rung>

### Verification
<tests, smoke checks, inspections, or manual checks mapped to invariants and journey steps>

### Open Questions
<None, or load-bearing questions that block edits>
```

If `Open Questions` contains a load-bearing unresolved decision, stop and ask the user instead of editing.

### User Journey and Visual Decisions

A plan is judged on the experience it ships, not only on its invariants.
`scripts/check-plan-sections.sh` makes `lucidos planned mark --plan` refuse a
plan without both sections.

- **User Journey** walks the user from where they start to done. Cover how
  they find the feature, first use, errors and empty states, and the way out.
  Cover desktop and phone when both reach the surface. Read each step as the
  user: a step that makes them hunt, type a command or guess is a design bug.
  Fix it in the plan or ask about it.
- **Trace every path to done, and join them.** A fallback or second path
  continues to done, and a step where two paths meet gets its own entry. Each
  step names what the user just did, what the screen says happened, and what
  comes next.
- **A surface with several entries lists each entry's copy.** Copy that
  continues a success never reuses failure or fallback copy.
- **Visual Decisions** lists every choice about what is drawn. Each item names
  the picked option and links its picture or live preview under `artifacts/`.
  Get those picks with the [visual-options](../visual-options/SKILL.md) skill
  before you write the plan.
- **`None: <reason>`** fits either section only when the change draws nothing
  and changes no step the user takes. A wrong `None` is a review finding at
  `/harden`. Reusing an existing surface is not `None`: name the reused
  component and the copy each new entry shows.
- **Verification** names the check for each journey step: a browser e2e step
  where one is practical, otherwise a screenshot check marked `manual`. A
  harness shortcut that skips a user step verifies nothing about that step.
- **The approval card shows the journey.** List its steps and embed the picked
  pictures, so the user approves the experience, not only the mechanism.

### Layer Placement

Lucidos owns primitives, and repositories own flows (ADR 0505, ADR 0746).
Build Lucidos's own process the way another repository's factory would: with
events and its own scripts. The same plan gate refuses a plan without this
section.

- **Engine primitive:** a capability or fact every install and repository
  needs, such as an event, a CLI flag or a generic API field. It names no
  Lucidos process step.
- **Repository flow:** how this repository plans, reviews, hardens or
  releases. Policy, thresholds, stop rules and prompts live in `scripts/`,
  skills and flow text. Each decision is posted as a domain event with
  `lucidos events emit`.
- **The test:** would another repository's flow want this exact behaviour, or
  only the means to build its own? Only the means belongs in the engine.
- **`None: <reason>`** fits a plan that changes no engine and no flow, such as
  a frontend-only fix.

### Implement in a fresh session

Apply the flow's backend policy above before choosing from the ladders.
The checkpoint reads every installed backend's ladder against one reference.
Compare intelligence, cost and time only when both references are present and
equal. Recommend a rung by the remaining work, never by a hardcoded model name.
Always offer a fresh session. Recommend it when the estimate pays or the
context ceiling is exceeded. Choose a rung by fit for the remaining work.
A higher pick takes only one or two rungs above this thread, never the top.

A handoff needs no permission card. A fresh-session pick approves implementation. Run `lucidos planned approve`, then write the six-section narrative to `.lucidos/handoff.md` in the current worktree.
Run `lucidos successor start --narrative .lucidos/handoff.md` with the checkpoint flags
and the chosen backend, model id and effort.

Use the full other-backend flags printed by the ladder; do not
retain this backend's model id when changing backends. The narrative names the
approved plan and quotes the phase checkpoint. End the turn so the successor
continues the approved plan without another approval question.
