Harden the code: review changed code for reuse, quality, and efficiency, then fix any issues found. Check for bugs and CLAUDE.md compliance, then run the test suites for what was touched (iterating from Phase 1 if anything fails). Run this before finishing your session.

**No postpone option.** Never tell the user you're "postponing", "deferring", or "skipping" `/harden`. There is no such mode, so saying it misleads them. Apply runs hardening synchronously when the marker is `MISSING`, and the user waits at that point. Either Phase 0 reports `ALREADY_HARDENED` or `PLAN_ONLY` (say so and stop) or you run the full skill. The only honest answers are "already hardened, skipping", "plans only, no hardening needed" or "running hardening now".

**Iteration successor entry:** Before running Phase 0, check the successor narrative.
If it continues a `harden-iteration` handoff, go directly to **Resume at scope selection** under **Iteration boundary**.
Skip Phase 0 through Phase 0.6, including review-head deletion, the first-entry checkpoint and the merge of main.
This entry rule also applies when the successor receives "Run /harden now".

## Phase 0: Check if Already Hardened

`lucidos hardened query` prints `FRESH`, `STALE`, `MISSING` or `NOT_NEEDED`
for the branch in `$PWD`. `FRESH` means HEAD still matches the SHA recorded by
the last `/harden`; `STALE` means CC has committed since then and a re-run is
needed. `NOT_NEEDED` means the branch lands implementation plans only: the
engine decides that with the same predicate Apply reads, and Apply never
hardens such a branch.

```bash
case "$(lucidos hardened query 2>/dev/null)" in
  FRESH) echo "ALREADY_HARDENED" ;;
  NOT_NEEDED) echo "PLAN_ONLY" ;;
  *) echo "NOT_HARDENED" ;;
esac
```

If the output is `ALREADY_HARDENED`, inform the user: "Already hardened, skipping." and stop. Do NOT re-run hardening.

If the output is `PLAN_ONLY`, inform the user: "This branch carries only implementation plans, which need no hardening." and stop. Do NOT mark it hardened: the hardening runs on the branch that implements the plan.

On `NOT_HARDENED`, clear the review head an earlier run left, since only this
run's iterations may read it (§ Later iterations review only the fix):

```bash
rm -f .lucidos/harden-review-head
```

Then run the handoff checkpoint. It is Lucidos's copy of the default hardening
flow (`system-knowhow/coding-agent-flows/hardening`), and
`./scripts/check-default-flows.sh` keeps the two identical:

<!-- default-flow: hardening -->
#### Handoff checkpoints

**First entry.** Before any review, run
`lucidos successor offer --at pre-harden --default-floor` and follow what it
prints. Only a new hardening run enters here. A successor this checkpoint
started skips it and starts at the review. `--default-floor` makes the
surface's default rung the floor for this run.

**Iteration boundary.** When a completed iteration needs another review,
record its actual verdict and commit its fixes first. Then run exactly once:
`lucidos successor offer --at harden-iteration --default-floor`.
Do not invent a progress total: the engine estimates the next review cycle.

Follow its automatic verdict without asking the user. The engine owns the
configured context ceiling and handoff estimate; do not compare token counts
locally or change preferences. A failed or unavailable reading means carry on.
A passing final iteration goes straight to the marker, with no checkpoint.

**Before an iteration handoff.** Join or explicitly stop every session-owned
suite runner and reviewer, including a pending suite kickoff. Record stopped
or interrupted work as incomplete. No process is assumed to survive the turn.

Write the successor narrative with:

- Review head, current HEAD, next iteration number, tier and scope flags.
- Findings, fix commits, suite state paths and actual verdicts.
- Outstanding gates, reviewer status and exact next command.

Preserve evidence on disk; the repository's suite validator decides
whether completed results still count. Missing exit files, stale inputs and a
passing retry subset never certify a full run.

**Iteration successor entry.** Skip this checkpoint once and resume at the
next iteration's scope selection, preserving the review head, iteration count
and tier. Do not repeat first-entry initialization. Missing or unusable review
state widens the review; missing or invalid suite evidence requires rerunning
verification. After another completed iteration needs a repeat, evaluate the
iteration checkpoint again. These rules cover both Claude Code and Codex,
full and fast tiers, root threads and sub-threads.
<!-- /default-flow: hardening -->

It is automatic and asks nothing. A handoff is due when it pays, or when this
thread runs below the default rung. It names one rung above the default for
security work or a costly one-way door: judge that by its two tests, and say
why in one line. On "carry on", or when the command fails, continue below. On a
handoff, end your turn: the successor session runs `/harden` from the start,
but skips the first-entry checkpoint. An iteration handoff instead uses the
continuation entry below; it never restarts Phase 0.

Then read the tier this branch runs (ADR 0465):

```bash
lucidos hardened expected-tier 2>/dev/null || echo full
```

`fast` means an *integrated sub-thread*: its parent merges its branch and runs
every suite once over the merged work. The fast tier changes four phases:
Phase 0.3 is skipped, Phase 4 merges no `main`, Phase 4.5's script selects the
fast suites itself, and Phase 5 marks `--tier fast`. Review runs as usual.
`full` is every other branch, and the rest of this file as written.

## Phase 0.3: Catch Up With main

Merge `main` into the branch before you review or test anything. Then this
one run certifies the work and the merge together. Otherwise a conflict at
Apply spawns a resolver that hardens everything a second time (ADR 0345).

Run it once per `/harden`, and only after Phase 0 printed `NOT_HARDENED`. A
merge into a `FRESH` branch would make its marker stale.

**Skip it on the fast tier.** An integrated sub-thread never merges `main`:
its parent merges it, once, over all its children's work.

1. If `git rev-parse -q --verify MERGE_HEAD` succeeds, a merge is already in
   progress. Go to step 4 and finish it, since any commit now concludes it.
2. Commit your own uncommitted work, as its own commit. It must not ride
   inside the merge commit.
3. Register the merge drivers, then merge:

   ```bash
   ./scripts/merge-drivers.sh
   git merge main --no-edit
   ```

   The registration is idempotent. If it refuses (an old `lucidos` CLI), the
   merge still runs, as plain text. A clean merge commits itself, and
   "Already up to date" needs nothing. Either way, go on to Phase 0.4.
4. On a conflict, resolve every file. Read both sides and keep what each one
   meant, then `git add` the file. Ask the user when a conflict is ambiguous.
   A conflict left in a registry `.gitattributes` names (ADR 0460) is a real
   one: both sides edited the same entry.
   **A conflict in TypeScript, JavaScript or CSS beside a deleted comment
   comes from the comment strip.** Do not resolve it by hand. Run
   `git merge --abort`, then strip the files this branch changed and commit:

   ```bash
   git diff --name-only --diff-filter=d "$(git merge-base main HEAD)" \
     | xargs python3 scripts/comment-strip/strip_tree.py run --write --stripped-only
   ```

   Then merge again. Both sides now made the same deletions, so git merges
   them clean. The strip commit takes a `Knowhow-unchanged` trailer for each
   surface it touches.
5. Make sure no marker survives. This must print nothing, since `git add`
   accepts a file that still holds markers:

   ```bash
   git diff --cached --name-only --diff-filter=d -z \
     | xargs -0 grep -lE '^(<<<<<<<|>>>>>>>)( |$)' --
   ```

   Then `git commit --no-edit`.

Then go on to Phase 0.4. The diff against `main` is now the branch's own
change, and Phase 0.4 lists this merge when the branch was hardened before.
Phase 4's merge for a failure that also fails on `main` still applies.

## Phase 0.4: Detect a Merge-Only or Incremental Diff

A branch hardened once needs only its new lines reviewed, not its whole diff
again. The earlier run already reviewed every line the branch wrote
(ADR 0295, ADR 0315).

```bash
HARDEN_REVIEWED_HEADS="$(lucidos hardened reviewed-heads 2>/dev/null)" \
  ./scripts/harden-scope.sh "$(lucidos hardened sha 2>/dev/null)"
```

`HARDEN_REVIEWED_HEADS` names the heads other runs certified: this branch's
integrated children's, and on a lane branch each member's full marker at the
snapshot the lane merged (ADR 0829). Every commit under one counts as
reviewed, as a commit on `main` does. So a merge of such a head adds only its
resolution to the review. A member without that marker forces FULL.

When the main-check setting is `here` or `another-host`, check for a
clean lane catch-up on a full marker with `--lane-suite-paths <hardened SHA>`.
If that succeeds, pass `HEAD^2` as the base to the review command above.
The second parent is the `main` tip the lane actually caught up to, which
can be newer than local `main`.

The first line is the answer:

- `MERGE_ONLY`: every commit since the hardened SHA that is not on `main` is
  a merge whose other parents bring only reviewed commits.
- `INCREMENTAL`: the branch also has commits of its own since then, such as a
  fix made during a merge session.
- `FULL <reason>`: go on to Phase 0.5 as usual.

The lines after it name what to review: `commit <sha>` (own commits, oldest
first), `merge <sha>`, `overlap <path>`, `other-model-base <sha>`, and
`fork-point <sha>`. The review covers these inputs, and nothing else:

- **The new lines:** one file holding each commit's patch and each merge's
  resolution. `git show --remerge-diff` shows what the resolver wrote against
  git's own conflicted result, including edits to files that merged clean.

  ```bash
  mkdir -p .lucidos && {
    for c in <each commit sha>; do git show --format='commit %H %s' "$c"; done
    for m in <each merge sha>; do git show --remerge-diff --format= "$m"; done
  } > .lucidos/review-target.diff
  ```
- **The overlap:** each `overlap` path is a file both sides of a merge
  changed. Read the branch's change there against the other side's. A
  semantic conflict can merge clean.

The phases then run as follows:

- Phases 0.5 and 0.6 are skipped.
- Phase 1 kickoff starts the early suite run unchanged. Pass the answer and
  any `other-model-base` sha to the review's `decide`. With that line, the
  other-model review runs against that base. `INCREMENTAL` without one runs
  it against `main`, which after Phase 0.3 is the branch's own change. A
  hardened SHA as the base would pull in all of main's new code. `MERGE_ONLY`
  skips it.
- Phase 1 runs `code-review` **inline**, with `.lucidos/review-target.diff`
  as its target, and also reads each overlap path. An empty file means a
  clean merge with nothing resolved: note "Phase 1: clean merge" and move on.
- Phase 2.5 gates on the review target.
- **Phases 4, 4.5 and 5 use the suite runner.** For a lane with main-check
  coverage, two rounds select suites from what the lane wrote. A clean
  catch-up directly on a full marker reads the overlap paths. A first harden
  on certified member heads reads its own commits, resolutions and overlap.
  The runner uses the full branch diff for other rounds.

**A `fork-point` line means the branch has no marker of its own.** The
reviewed heads cover what other runs certified, and the listed commits are
the branch's own since it forked. With `INCREMENTAL` that may be a lot of new
work. So Phases 0.5 and 0.6 run as usual, and Phase 1 runs the way they pick.
With `MERGE_ONLY` the branch wrote only resolutions, as a lane batch does, so
the `MERGE_ONLY` rules above apply. Every review input is still the review
target above.

This check runs in the first iteration only. A later iteration has its own (§ Later
iterations review only the fix).

## Phase 0.5: Detect Docs-Only Diff

Run `git diff main...HEAD --name-only`. If every changed file ends in `.md` or `.txt`, the diff is **docs-only**. In docs-only mode:

- Phase 1 skips the early suite run, and the review's `decide` skips the
  other-model review. It runs `code-review` **inline**, with
  only the compliance, prose, private-data and buried-finding angles. The
  correctness angles look for code-shaped bugs that prose does not have.
- Phase 3, Phase 4 and Phase 5 still run.
- Phase 2.5 auto-skips for docs-only via its own packaged-runtime gate.
- Phase 4.5 still runs `scripts/harden-suites.sh`, which picks the suites a docs-only diff needs. A `system-knowhow/**` edit runs the always-loaded budget tests. A compiled-in file such as `CHANGELOG.md` runs the suites of the crates that compile it.

Do NOT extend this fast path to "string-only" or "comment-only" `.rs` edits. Strings can carry format args, escape sequences, regexes, or be parsed at runtime — any `.rs` change keeps the full cycle.

## Phase 0.6: Detect a Small Diff

A small diff keeps every angle but runs the Phase 1 review inline, even on
Claude Code. A subagent re-reading a one-token diff costs more than the review
itself. The check ignores `.md` and `.txt` files, so a plan or glossary edit
alongside a small fix does not push it over.

```bash
files=$(git diff main...HEAD --name-only -- . ':(exclude)*.md' ':(exclude)*.txt')
lines=$(git diff main...HEAD --numstat -- . ':(exclude)*.md' ':(exclude)*.txt' \
  | awk '{ s += ($1 == "-" ? 0 : $1) + ($2 == "-" ? 0 : $2) } END { print s + 0 }')
n=$(printf '%s\n' "$files" | grep -c .)
if [ "$n" -le 3 ] && [ "$lines" -le 60 ] \
  && ! printf '%s\n' "$files" | grep -qE '\.(rs|sql|sh)$|(^|/)(Cargo\.(toml|lock)|Makefile)$'; then
  echo "SMALL_DIFF"
else
  echo "FULL_DIFF"
fi
```

In small-diff mode:

- Phase 1 runs `code-review` **inline**, other-model review included. It is the
  phase that finds real bugs in small CSS diffs, such as a forced-colors
  regression.
- Phase 2.5, Phase 3, Phase 4, Phase 4.5 and Phase 5 run unchanged.

This check runs in the first iteration only. A later iteration sizes its fix itself
(§ Later iterations review only the fix).

A `.rs`, `.sql`, `.sh`, `Cargo.toml`, `Cargo.lock` or `Makefile` change is never
small, whatever its size. The reason is the one Phase 0.5 gives for `.rs`
strings, and it also keeps every Phase 2.5 surface out of this mode.

## Every iteration records its verdict

An iteration runs from Phase 1 to its verdict. Count them from 1. Record each
one just before you act on its verdict: before any "return to Phase 1", and
before Phase 5.

```bash
lucidos events emit HardenRunCompleted --summary "harden iteration <n>: <pass|fail>" \
  --payload "{\"thread_id\": \"$LUCIDOS_THREAD_ID\", \"branch\": \"$(git branch --show-current)\", \"head_sha\": \"$(git rev-parse HEAD)\", \"iteration\": <n>, \"verdict\": \"<pass|fail>\", \"failed_phase\": \"<phase, or empty on pass>\", \"tier\": \"<full|fast>\", \"findings\": {\"code_review\": <n>, \"other_model\": <n>, \"fixed\": <n>}, \"other_model_reviewer\": \"<codex|claude|none>\", \"other_model_status\": \"<verdict|no-verdict|unavailable|abandoned|skipped>\", \"suites\": $(./scripts/harden-suites.sh timings)}"
```

- `failed_phase` names the gate that failed, such as `4.5 prose` or
  `4.5 engine tests`.
- `suites` is each suite's queued, start, end and exit code in epoch seconds.
  Queued to start is the wait for the cargo lane or the codegen step.
  `codegen_step` has the same fields for the lane's codegen step, or is null
  when no suite waited for it. `round` says whether the round was a full run
  or a retry of what failed. The next round of tuning reads per-suite time
  from it.
- `findings` counts this iteration's findings by source. `code_review` is what
  the review returned, and `other_model` what the other-model review returned
  (0 when it did not run). `fixed` is how many of them led to a fix. A
  re-measure compares yield per source against ADR 0476.
- `other_model_reviewer` is the family the status line named. It is `none`
  only when no line named one, such as an unknown backend.
  `other_model_status` is that line's shape, or `abandoned` past the Phase 3
  cap.
- A domain event carries no thread of its own, so `thread_id` is what ties the
  run to its thread. The auto-compact trial counts these
  (`docs/plans/2026-10-13-auto-compact-trial-and-successor-threads.md`).

An emit that fails never blocks hardening: note it and go on.

## Iteration boundary

Every "return to Phase 1" routes through this boundary, including a failed
cheap gate, prose gate or suite verdict. Record the iteration's failure before
acting on it, stop suites before unsafe edits, and commit the fixes. Follow the
shared **Iteration boundary** checkpoint above exactly once, then continue at
scope selection below. RERUN and still-running suite results stay inside
Phase 4.5; they are not new review iterations. A formatting-only commit keeps
its existing Phase 4.5 path. A final PASS proceeds directly to Phase 5.

Before starting a successor, join the other-model review or abandon it using
Phase 3's cancellation procedure. Join the early kickoff shell too, so it
cannot start another runner after `./scripts/harden-suites.sh stop`. Then join
or stop the suites, and put their real statuses in the narrative. Preserve
`.lucidos/harden-review-head`, `.lucidos/harden-suites/`,
`.lucidos/harden-retry` and `.lucidos/harden-carried`; do not manufacture exit
files or delete a retry record to turn incomplete work into PASS.

**Resume at scope selection**, not Phase 0: restore the narrative's next
iteration number, tier, scope flags and outstanding gates. Skip the iteration
checkpoint once on this entry. Run the scope command below against the
retained review head. If narrative and disk disagree, or the head is missing
or unusable, widen to a full review without deleting the evidence. Recompute
scope flags conservatively if they cannot be restored.

Phase 4.5 validates retained suite evidence after the resumed review, using its normal wait and verdict handling.
Do not route a historical FAIL through the retry boundary again.
The predecessor already recorded that failure and committed its fixes.
A missing exit file or interrupted runner leaves the suite owed whole in a new run.
A passing retry completes hardening only with no commits or exclusively standalone test/spec commits since the last full round started.
The runner verifies that range; otherwise it requires the full set.

Run the cheap gates again on current HEAD. No marker exists until the resumed review and all
required verification pass for current HEAD and the expected tier.

## Later iterations review only the fix

Every "return to Phase 1" in this file starts a later iteration. The iteration before
reviewed every line up to the review head, so a later iteration reviews only what
came after it (ADR 0476). Phases 0 to 0.6 do not run again.

1. Find the new lines. Phase 4 writes the review head at the end of every
   iteration:

   ```bash
   ./scripts/harden-scope.sh "$(cat .lucidos/harden-review-head 2>/dev/null)"
   ```

   A `FULL` answer means the head is missing or unusable: run the iteration as
   the first iteration does. Otherwise build `.lucidos/review-target.diff` from
   the `commit` and `merge` lines exactly as Phase 0.4 does, and read each
   `overlap` path.
2. Size the target:

   ```bash
   grep -E '^[+-]' .lucidos/review-target.diff | grep -cvE '^(\+\+\+|---)( |$)'
   ```

3. Pass the size to the review's `decide` as `--fix-lines`. **60 lines or
   fewer:** `decide` skips the other-model review, and the review runs
   **inline** on the target. **Over 60:** run Phase 1 as the first iteration
   does, on the target. Pass an `other-model-base` line's sha to `decide`,
   else the review runs against `main`.
4. Phases 2.5 to 5 then run as usual.

## Phase 1: Run /code-review

At the start of each iteration, before review or suites, run the following
with the current iteration (starting at 1) and resolved tier:

```bash
./scripts/harden-gates.sh round-start <iteration> <full|fast>
```

Repeat this on a return to Phase 1. Phase 4.5 suite retries within a round
retain the original start.

**Docs-only:** if Phase 0.5 flagged this diff as docs-only, skip the early
suite run. The other-model kickoff runs only its `decide`, with `--docs-only`,
and notes the skipped line it prints. Run the review inline, with the angles
Phase 0.5 names.

### Phase 1 kickoff: start the early suite run (Claude Code only)

The Phase 4.5 test suites start now and run alongside the review phases
(ADR 0292). `start` owns the cheap-gate barrier and reports every failure
before launching compilation. Do not run the barrier separately before it.

Complete the manual private-data, compliance, glossary and buried-finding
checks on the intended start commit before launching the early suite run.
Format first, so the start commit is the one the suites test:

```bash
./scripts/harden-suites.sh stop
if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
  echo "Uncommitted changes: commit them, then re-run this step."
elif git diff main...HEAD --name-only | grep -q '\.rs$'; then
  make fmt && { git diff --quiet || git commit -qam "style: rustfmt"; }
fi
```

Then launch the suites in their own Bash call, behind a shell `&` with its
output redirected. Claude Code's own background mode is off under Lucidos
(ADR 0358), so the shell does the backgrounding:

```bash
mkdir -p .lucidos && ./scripts/harden-suites.sh start --early > .lucidos/harden-suites-start.log 2>&1 &
```

- **Codex-backend runs skip this step.** They have no background Bash, so they
  start the suites at Phase 4.5 and wait at once.
- **`stop` first is not padding.** It ends a run left over from an earlier
  iteration, since two cargo runs in one worktree can OOM the host.
- **The script decides what is selected.** A diff that selects nothing prints
  so, and Phase 4.5's verdict is then an empty PASS.

**While the early run is going, two rules hold until the Phase 4.5 join:**

- **Stop it before every review fix, including docs.** Run
  `./scripts/harden-suites.sh stop` before editing. Tests read the tree while
  they run. Commit the fix, then start a new round so its gates check every
  added line. Safe paths may preserve suite evidence, but never bypass gates.
- **Commit with explicit paths, never `git commit -a`.** An engine test
  briefly rewrites the two `VERSION` files and restores them. An `-a` commit
  during the run can capture that temporary content.

### Phase 1 kickoff: launch the other-model review (advisory, both backends)

Before running the `code-review` skill, launch a review by the other model
family **in the background**. It overlaps Phases 1 to 3 and adds almost no wall
clock.

It is the second reviewer beside `code-review`, and the only one from another
model family (ADR 0476). The reviewer is always a family other than yours:
Codex reviews a Claude Code run, and Claude reviews a Codex run. Claude reviews
a Pi run, or Codex where no Claude CLI is installed. Pi reviews nobody.

This step is **advisory**: its findings feed the same validate→fix pipeline as
every other reviewer (joined in Phase 3). A reviewer that is unavailable, slow,
erroring or timing out NEVER blocks the hardened marker.

First ask the script whether the review runs, in the foreground. It holds the
selection rules, so pass it the facts and never decide yourself:

```bash
mkdir -p .lucidos && rm -f .lucidos/other-model-review.done .lucidos/other-model-review.out
./scripts/harden-other-model-review.sh decide --hardened-by <claude-code|codex|pi> \
  [--docs-only] [--scope <Phase 0.4 answer>] [--other-model-base <sha>] [--fix-lines <n>]
```

The `rm` clears the last review's record first. A stopped review leaves
`.out` without `.done`, and the suite `wait` would read that as still running.

- **`--hardened-by`** is your own backend: `claude-code` under Claude Code,
  `codex` under Codex, `pi` under Pi.
- **`--docs-only`** when Phase 0.5 flagged the diff.
- **`--scope`** is Phase 0.4's first word. `--other-model-base` is the sha on
  its `other-model-base` line, when it printed one.
- **`--fix-lines`** is a later iteration's target size (§ Later iterations
  review only the fix).

It prints one line. A `<R> review: skipped (<why>)` line is the outcome: note
it verbatim and go on to the Phase 1 review. On `run <reviewer> <base>`, launch
the review as **one** Bash call, with `<base>` from that line:

```bash
lucidos background-task run --poll --description "the other-model review" \
  --timeout-secs "$(./scripts/harden-other-model-review.sh task-timeout)" -- \
  './scripts/harden-other-model-review.sh --hardened-by <backend> --base <base> > .lucidos/other-model-review.out 2>&1; rc=$?; touch .lucidos/other-model-review.done; exit $rc'
```

**Keep the task id that `run` prints.** It is the handle for the Phase 3 join.
Do NOT wait for the review here: continue immediately into the `code-review`
skill below.

The engine runs the task in this worktree, so one launch serves both backends.
A Codex run has no background shell of its own (ADR 0292). `.done` tells
`harden-suites.sh` that the review has ended, so the Codex driver tests can
start alone. The script header documents what it guarantees:

- **The last line of the output is always one status line**: a verdict,
  `NO VERDICT` with the upstream cause, or `unavailable`.
- **It probes the reviewer's CLI up to three times first.** An `npm install -g`
  of a CLI breaks its readiness checks for a few seconds.
- **It retries a reviewer that returns no verdict once**, and times out each
  attempt. The task timeout covers both attempts, so the status line always
  lands.
- **A verdict needs proof of read** (ADR 0681). The reviewer must return
  status `reviewed` and the diff's exact file list. An "unable to review"
  answer, in any wording, is `NO VERDICT`.
- **The Codex reviewer runs `codex exec` on a snapshot** of the frozen head.
  Its own sandbox is read-only where it applies, and off inside the Lucidos
  sandbox, which still wraps it. With neither, it is `unavailable`.
- **The Claude reviewer cannot write.** It reads a diff file the script
  writes, with read-only tools, no MCP and no Lucidos credential.
- **Each reviewer resolves its own CLI**, so never hardcode a path.

### Phase 1 review

Run the **repo-owned** `code-review` skill (`.claude/skills/code-review/SKILL.md`)
at **high** effort. It is the iteration's one review by your own model family,
beside the other-model review (ADR 0476). Its target is `git diff main...HEAD`, or
`.lucidos/review-target.diff` when Phase 0.4 or a later iteration built one.

Treat [population check](../rules/build-for-users.md) violations as correctness findings of at least medium severity.

- **Claude Code, first iteration of a full diff:** run it in ONE `Agent` subagent,
  so its file reads stay out of your long context. Tell it to read the skill
  file and follow it at high effort against the target. Also tell it that it
  runs as a subagent for `/harden` Phase 1, so it reports as the skill's Output
  section says. Under Lucidos the call blocks and returns the report inline
  (ADR 0358). Do not pass `run_in_background`: the parameter does not exist.
- **Inline cases** (small diff, docs-only, merge-only, incremental, or a small
  later-iteration fix): invoke it in your own session, `Skill skill: "code-review"
  args: "high"`. The project skill overrides Claude Code's built-in of the same
  name.
- **Codex / any agent without a Skill or Agent tool:** the skill is NOT in your
  available-skills list. **Read `.claude/skills/code-review/SKILL.md` and
  follow its phases directly**, inline, at high effort. Do not skip Phase 1
  because the Skill tool can't find it. Continue to Phase 3 in the same turn,
  and do not stop until Phase 5 has written the marker.

When `code-review` returns its findings:

- **No findings:** record that and go on to Phase 2.5.
- **Findings:** the skill's own verifier already confirmed each one, so do not
  validate them again. Act on each by its `category`:
  - `correctness`: fix it. If reading the code to fix it shows the finding is
    wrong, drop it and say why.
  - `compliance`: fix it. A rule requires each one, such as a registry row, a
    glossary entry or a placeholder for private data.
  - `cleanup`: list it in the Phase 4 report. Do not fix it and do not ask
    about it. A fix can void the early suite run and start another iteration.
- Run `./scripts/harden-suites.sh stop` before the first edit, per the kickoff
  rules above.
- **Commit any fixes** before Phase 2.5. Name the files: `git add <file>`,
  never `git commit -a`.

Do NOT pass `--comment` (that mode posts to GitHub PRs, which Lucidos does not use).

**Report Phase 1 in prose. The findings are structured data, not a message.**
The skill hands them to *you* through its Output section: a subagent's final
report, the `ReportFindings` tool, or an in-band list with an explicit
`No findings.` in the empty case. Translate the result into one sentence of
prose, such as "Phase 1: no findings" or "Phase 1 flagged N issues: …".

**Never paste a findings array into your reply**: not empty `[]`/`{}`, not populated, not fenced, not inline. The fix
sits at the source (the repo-owned skill), not in a frontend filter. See
`docs/temporary-measures.md` § "code-review findings array leaking into chat".

## Phase 2.5: Packaged-Runtime Dependency & Fail-Fast Check

**Gate:** run this phase only when `git diff main...HEAD` touches a packaged-runtime surface; otherwise note "Phase 2.5: not applicable" and skip. The trigger surfaces are any diff that:

- adds or changes a subprocess spawn (`Command::new(...)`, `tokio::process::Command::new(...)`), an MCP server `command:` entry, a `--permission-prompt-tool` / hook `command`, or any other place that shells out by name;
- reads a file/asset from disk at runtime, or flips an asset between `include_str!`/`include_bytes!` (baked) and disk-read (staged);
- adds or reads a `LUCIDOS_*_DIR` / `*_BIN` env var, or a `current_exe()`-relative path walk;
- edits the packaging / delivery / install contract: `scripts/lib/resource_contract.sh` (`resource_contract_names`, the one `RESOURCE_NAMES` source), `scripts/lib/stage_runtime.sh` (`stage_runtime_assemble`), `scripts/build-dmg.sh`, `scripts/build-headless.sh`, `scripts/lib/service.sh`, `install.sh`, `crates/lucidos-app/src/desktop.rs` (`spawn_gateway` env, the `*_RESOURCE_NAME` constants), or the gateway's engine / embedded-Postgres provisioning.

**Why:** the packaged `.app`, tarball and `install.sh` service run under a minimal launchd PATH and stage only the fixed `RESOURCE_NAMES` set. A dependency that resolves in dev can be absent when packaged, and the failure shows as a cryptic tool error or a boot hang. The worked catalog is `data/artifacts/audits/packaged-app-bundle-and-failfast-audit.md`.

For each runtime dependency the diff adds or changes, confirm BOTH:

- **Pattern A: staged + resolved, never PATH-dependent.** A binary, asset or dir the runtime requires must be staged by EVERY vehicle, from `resource_contract.sh`'s `resource_contract_names` through `stage_runtime_assemble`, `desktop.rs::bundled_resources` and the service env. It must also be resolved by absolute path or a guaranteed-set env var, never by a bare command name on PATH. A genuinely external user-install (`git`, `claude`, `codex`, `node`, `npx`, a non-bundled `psql`) is acceptable on two conditions. It resolves like `resolve_claude_binary`, absolute locations first, and its absence fails fast with an actionable message. Flag any bare `Command::new("name")` / `command: "name"` whose target is not on the launchd minimal PATH and not absolute-resolved, and any disk-read asset no vehicle stages.
- **Pattern B — fail fast, don't degrade.** A missing dep / `None` cli-dir / `Err` spawn / missing-file / unreachable-process must surface as an immediate, descriptive error at spawn or boot ("X not found at <path> — <feature> unavailable"), NOT a `log!`-and-proceed, a silent stub, or an unbounded wait. Flag any resolution that returns `None`/`Err` then proceeds anyway, any health check that reports healthy while a required surface is broken, and any "is the env var set?" check that never verifies the path actually exists.

If the diff edits the resource set or a staging/service/spawn-env path, run `./scripts/lib/resource_contract_test.sh` and both `--check` paths. The contract is one list, checked against the two launchers (ADR 0121). So a resource added to `resource_contract_names` alone is red until `service.sh` and `desktop.rs` resolve it too. Validate flagged items in Phase 3 and fix real ones in Phase 4 like any other finding.

## Phase 3: Validate Findings

### Join the other-model review (if launched in Phase 1)

If Phase 1 launched the review, join it now, in the foreground with
`timeout: 240000`:

```bash
lucidos background-task wait <id>
```

- **`finished`:** usual, since Phase 1 ran in parallel with it. Read the status
  line below.
- **Still running:** re-issue `wait`. Each call returns within 230 s, inside the
  prompt cache. Cap the join at about 5 minutes *since the launch*. The probes
  can hold the task for up to a minute before the review starts, and a retry
  runs a second review.
- **Past the cap:** abandon it with `lucidos background-task stop <id>`, so
  nothing spends after `/harden` moves on. Note "<R> review: abandoned after the
  wait (advisory), proceeding", and pass `--review-abandoned` to Phase 4.5's
  `wait`.

Once it has finished, the last line of `.lucidos/other-model-review.out` is the
status line, and everything above it is the review. `<R>` names the reviewer,
`Codex` or `Claude`. Read the status line first: it decides which case applies.

- **`verdict returned`:** fold the reviewer's findings into the validation set
  below. Treat each like any other reviewer's finding: confirm it against
  source, fix a real 🔴 in Phase 4, discard a false positive. Log recurring
  dismissals to `docs/code-review-priors.md`. Codex often returns "no
  actionable bugs", and Claude `No findings.`: record that outcome and move on.
- **`NO VERDICT`:** the reviewer started and failed. That is a lost review
  angle, never a pass and never "unavailable". Say so now, and quote the status
  line verbatim in the Phase 4 report, upstream cause included. It is still
  advisory, so proceed.
- **`unavailable`:** it is advisory. Note "<R> review: unavailable
  (advisory), proceeding" and continue. NEVER block the marker or stall the
  turn on the review.
- **A prior iteration's task still running:** stop it with `lucidos
  background-task stop <id>` before the new launch.

**A reviewer that returns nothing is configuration, not weather.** The status
line quotes the cause (`docs/harden-notes.md` § A silent other-model review is
configuration).

Then validate the findings that no verifier has checked, per the rest of this
phase.

### Validate other-model and Phase 2.5 findings

Validate each other-model finding and each Phase 2.5 finding **inline**, in your own
session. `code-review` findings skip this step, since the skill's verifier
already checked them (ADR 0476). For each one:

- Read the relevant source files, not just the diff.
- Confirm the issue actually exists in the code.
- Discard findings that are false positives or depend on assumptions about
  runtime state.

Only confirmed findings proceed to the report.

When validation dismisses a finding about a **pattern likely to be re-flagged
by future reviews** (a guarded construct that looks unguarded, a documented
deliberate behavior that looks like a bug), add a pattern-based entry to
`docs/code-review-priors.md` in the same change — that ledger is what keeps
the next review round from re-litigating it. One-off misreadings of the diff
don't need an entry; recurring-shaped ones do.

## Phase 4: Report and Fix

- If **no validated issues**: report "No bugs or compliance issues found."
- If **validated issues found**: list each issue grouped by severity (🔴 Bug,
  🟡 Nit) with file, line, and description. Fix 🔴 bugs and rule violations
  directly. List 🟡 nits and Phase 1 `cleanup` findings without fixing them,
  and do not ask the user about them. A fix can void the early suite run and
  start another iteration (ADR 0476).
- **Either way, name the other-model reviewer and what it returned.** Quote
  its status line, Codex or Claude. A `NO VERDICT` status
  line goes in verbatim, so the report never reads as two reviewers when it
  had one.

**A failure that also fails on `main` is main's bug, and another thread may be fixing it.** Run `lucidos main-check status` first. When main is red with a failure that matches, its fix thread owns it (ADR 0464). Do not fix it in this branch: note it in the report and carry on. Otherwise run `git merge main --no-edit`, since main moves every few minutes. Fix it here only if it still fails after that merge.

On the fast tier, merge no `main`. Note the failure for the parent, whose run merges it.

Commit any fixes from this phase before proceeding to Phase 4.5, naming the files. Every fix stops the early suite run first (`./scripts/harden-suites.sh stop`), including docs. Start a new round after committing, so the gates check the fix.

Then record the review head. Every line up to it has had this iteration's
review, so a later iteration starts from it (§ Later iterations review only the fix):

```bash
mkdir -p .lucidos && git rev-parse HEAD > .lucidos/harden-review-head
```

## Phase 4.5: Verify Tests Pass

The engine suite includes the deterministic command guard corpus in
`eval/command-guard/cases.toml`, with stubbed judge answers and no model calls.
Run `lucidos-eval command-judge` manually for model evidence before changing judge behaviour.
Model evidence does not replace the deterministic suite.

### Always first: the cheap gates

`harden-suites.sh start` runs `harden-gates.sh` for every diff before suites
or generated drift discovery. It prints a PASS or FAIL line per gate.
On failure, read its log, fix, commit, and return to Phase 1.
The commands below check individual fixes; do not repeat the entire barrier.

### The em-dash gate

```bash
./scripts/check-em-dashes.sh
```

Runs for **every** diff, with no docs-only skip, and is diff-scoped to added lines
(`.claude/rules/em-dashes.md`). A non-zero exit is a hardening failure: fix the
flagged lines, commit, and return to Phase 1. It also covers Codex, which has no
write-time hooks.

### Also always: the prose gate

```bash
./scripts/check-prose.sh
```

Runs for **every** diff, with no docs-only skip, over added lines only. The four
limits (20-line comment block, 25-word sentence, 6-sentence paragraph, no ISO date
in a comment) are in `.claude/rules/prose.md`. A non-zero exit is a hardening
failure: fix, commit, return to Phase 1. The unchecked rules (20-word imperative
step, active voice, 3-word noun clusters) are a `code-review` angle in Phase 1.

### Also always: the comment gate

```bash
./scripts/check-comments.sh
```

Runs for **every** diff. It fails a changed TypeScript, JavaScript or CSS file
that holds a comment outside the kept classes. A non-zero exit is a hardening
failure: move the fact into a name, a type or a test, commit, return to Phase 1.

### Also always: the whole-tree gates

Each one runs for **every** diff, docs-only included, and reads tracked files.
A merge can break a gate (`docs/harden-notes.md` § Why a gate is unconditional).
Fix a failure at its source, never by loosening the check.
Each script header holds the mechanism.

| Command | Fails on | Fix |
|---|---|---|
| `python3 scripts/recover-billing_test.py` (when the recovery utility changes) | Exact capture binding, conflict handling or immutable overlay parity regresses. | Fix the recovery utility; never broaden historical proof. |
| `python3 -m unittest discover -s scripts/main-check-shadow` (when the reader changes) | Paging, verdict comparison or artifact handling regresses. | Fix the shadow reader and preserve the engine's ownership. |
| `./scripts/check-crate-tiers.sh` and `./scripts/lib/check_crate_tiers_test.sh` | A workspace crate is missing a tier, adds an upward, sibling or forbidden leaf edge, or breaches the gateway and CLI boundary. | Place the crate in its approved tier and move or invert the edge. |
| `./scripts/check-crate-size.sh` and `./scripts/lib/check_crate_size_test.sh` | A compilation target exceeds its cap or ceiling, or a ceiling rises past 10% over the crate's largest target. | Split the target, or run `--reset <crate>` to give it 10% headroom (ADR 0738). |
| `./scripts/check-crate-graph.sh` and `./scripts/lib/check_crate_graph_test.sh` | A crate gains a transitive dependent that exists on `main`, the graph depth increases, or a new crate exceeds the blast radius cap. | Remove the new dependency edge or move code. Run `./scripts/check-crate-graph.sh --baseline` to report the new measurements. |
| `./scripts/check-codegen-inputs.sh` | A workspace crate the codegen renderers depend on is missing from `CODEGEN_INPUT_ROOTS`. A cache hit never compiles the renderer, so only this check sees a new crate before main's build misses. | Add the crate to `CODEGEN_INPUT_ROOTS` in `scripts/lib/codegen.sh`. |
| `./scripts/check-adrs.sh` | A duplicate ADR number, an ADR with no index line or the reverse, an index out of order, a missing required section (ADR 0460). | `--fix` repairs order only. Never auto-renumber a duplicate. Create ADRs with `./scripts/adr-new.sh`. |
| `./scripts/check-context-budget.sh` | The always-loaded set over `CONTEXT_BUDGET_CEILING`, a resident set that differs from the declared list, a path-scoped rule over its ceiling (`--report` prints the set). | Move content: reference to a skill, a convention to a scoped rule, maintainer prose to `docs/agent-config.md`. Raising a ceiling needs a reason in the commit message. |
| `./scripts/check-prompt-mirror.sh` | The process-safety prohibition (ADR 0025) missing from `CLAUDE.md` or the engine system prompt. | Restore the missing half, never delete the other. A second mirror needs the proof in `scripts/lib/prompt_mirror_scan.sh`. |
| `./scripts/check-build-script-paths.sh` | A `build.rs` that reads `env!("CARGO_MANIFEST_DIR")` and bakes a checkout path (ADR 0079). | Read the variable at run time, never exempt the file. |
| `./scripts/check-e2e-workflow.sh` | `e2e.yml` losing a security limit (ADR 0382): no secret, `contents: read`, triggers only on `e2e/**` and `main`, cache saved on `main` only, one-day artifacts. | Restore the limit. |
| `./scripts/mirror-push-gate.sh` then `./scripts/check-mirror-pushers.sh` | A tracked script, workflow or Rust source that pushes outside the allowlist or names the mirror's git URL (ADR 0462). The first command installs the refusing push URL. | Route the push through `release_tree_push`, never widen the allowlist. |
| `make lint-knowhow` | Unresolved knowhow paths, CLI flags, tool or event names, symbols, Settings chains or links; retired terms; broken audit scans. | Fix the stale claim. Domain examples declare their reason in the file that uses them. |
| `./scripts/check-knowhow-coupling.sh` | A committed surface change lacks its documentation or a reasoned `Knowhow-unchanged` trailer; malformed surface or audit-source declarations. | Update the mapped documentation and affected audit sections, or explain unchanged behavior in each source-changing commit's trailer. |
| `./scripts/lib/check_knowhow_coupling_test.sh` | A coupling regression fixture fails. | Preserve failures for missing inputs, source-only edits, stale trailers and deleted or renamed sources. |
| `./scripts/lib/check_audit_scans_test.sh` | An audit-scan regression fixture fails. | Fix the checker, preserving hit, miss and missing-input fixtures. |
| `./scripts/lib/check_knowhow_refs_test.sh` and `./scripts/lib/check_knowhow_generated_test.sh` | A forward-reference or freshness regression fixture fails. | Fix the checker. Keep hit, miss and missing-input fixtures. |
| `./scripts/check-default-flows.sh` | A copy of a default coding-agent flow that differs from its knowhow block (ADR 0505). | Copy the block back, or change the default and every copy together. Lucidos's own steps stay outside the markers. |
| `./scripts/check-workspace-client-contract.sh` and `./scripts/lib/check_workspace_client_contract_test.sh` | The engine `/api/v1` routes, event names or generated wire files differ from `workspace-client-surface.txt`. A peer gateway's client depends on them (trusted pairing). | Breaking for an older client: bump `VERSION` first. Then run the check with `--accept` and commit the record. |
| `./scripts/lib/check_retired_terms_test.sh` | A retired-term regression fixture fails. | Fix the checker without loosening its tracked-tree contract. |
| `./scripts/lib/hooks_registered_test.sh` | A `.claude/settings.json` hook that is not valid, missing or not executable. | Fix the mode or path. |
| `node --test scripts/scoreboard/*.test.mjs` | The stage rules disagree with their fixtures, or an event they read changed shape. | Update the rules and fixtures in the same change as the event. |

The `knowhow-generated` suite runs `./scripts/check-knowhow-generated.sh` for every
diff, including docs-only and fast-tier changes. It runs `--cached-only`: it
compares the committed surface with the rendering the Cargo lane's codegen step
cached, so the suite itself runs outside the lane. Missing inputs or a mismatch
fail closed. Regenerate with `./scripts/codegen.sh` and commit the surface.

### Then the test suites: join, and read the verdict

`scripts/harden-suites.sh` owns the suites: which ones run, their commands,
the early suite run, and whether its result still counts (ADR 0292). Join it
in the foreground with `timeout: 240000`:

```bash
./scripts/harden-suites.sh wait
```

`wait` joins the run. It then starts the two Codex driver modules alone in the
background and joins them too. Last, it prints one line per suite and a
verdict. It returns within 230 s, inside the 5-minute prompt cache, so exit 3
is routine: re-issue it. Act on its exit status:

| Exit | Verdict | Do this |
|---|---|---|
| 0 | PASS | Proceed to Phase 5. |
| 1 | FAIL | Read the named log, fix, commit, return to Phase 1. A FAIL comes at the first failing suite. When it names suites still running, run `./scripts/harden-suites.sh stop` before the next start. |
| 2 | RERUN | Format, start a normal run, and `wait` again (below). After passing retries with non-test or unverifiable changes, this run is the full set. |
| 3 | still running | Re-issue `wait`. It says if the other-model review or the driver tests are what it waits on. |

**Join inline, never in a subagent.** Run `wait` yourself and follow the table.
Add `--review-abandoned` when Phase 3 abandoned the other-model review. Each `wait`
ends inside the prompt cache, so polling costs one cache read per call. A
subagent join blocks you for the whole run, usually past the cache. You then
write your whole context again when it returns (ADR 0517).

Run tests only through `harden-suites.sh`. Never call `cargo test`, `make test`
or `./scripts/test-engine.sh` directly: the script's one cargo lane keeps two
cargo runs from overlapping. The lane runs `codegen.sh` once first, and the
frontend suites wait for it outside the lane. On FAIL, fix the root cause, never weaken or skip
a test.

**A FAIL makes the next round a retry of what failed** (ADR 0536). The verdict records the failed
engine tests and browser specs by name in `.lucidos/harden-retry`, and any
other failed suite whole. It also records unfinished, missing or invalid suites as whole-suite obligations.
Completed checks and the original baseline survive while every remaining obligation stays recorded.
Selection drift invalidates that baseline. Whole-browser obligations expand to the current selected specs.
The next `start`, early or normal, runs only those
and says `a retry of what failed`. A passing retry completes hardening when every commit since the last full round started changes only standalone test/spec files, including no commits. Its evidence records the judged range and classification. Fixtures, imported shared helpers, source, configuration, uncertain paths or missing baseline evidence require RERUN and the full set. Never delete the record to skip the retry.

**Request additional suites when the plan requires them.** For example, use
`./scripts/harden-suites.sh start --include-suite gateway`. Repeat
`--include-suite <name>` to add several canonical suites. Includes only add to
automatic selection in full and fast tiers, even when a main check covers them.
Unknown names fail before work starts or existing evidence is replaced.
Suite commands remain authoritative in `hs_suite_command`; included Cargo suites
share the first serial lane, browser suites await spec selection, and `driver`
waits for the join.

Requests persist for this worktree in `.lucidos/harden-included-suites` and are
copied to each run's `.lucidos/harden-suites/included-suites` evidence.
Ordinary starts, retries and full reruns retain them, without repeating flags.
An existing retry keeps its failed subset; adding a new include forces a full
round with all retained requests. There is no removal flag.

**A passing touched-spec suite carries into the next round** (ADR 0616). The
verdict records each spec in `.lucidos/harden-carried`. A later round skips a
spec whose record is valid, and prints `PASS carried from <commit>` when no
spec is left. A source edit since that commit voids the carry. A retry round
carries nothing.

**A startup refusal reports FAIL.** Start collects cheap-gate, independent
suite and selected host prerequisite failures before generation or compilation.
Native package checks follow the selected build scope. The build slot rechecks
memory when it starts a command. Retry after resolving the reported deficiency.
Previous evidence stays intact, but
`wait` and `verdict` report the refusal rather than an older verdict.
Read `.lucidos/harden-suites-start.log` before starting again.
A start rejected before admission may leave no run, reported as MISSING.

**RERUN means the early result no longer describes the branch.** A fix
outside `HARDEN_SAFE_PATHS` landed, or the run was stopped, or no run exists.
That is the normal outcome whenever review fixed code, and it costs no more
than the old order did. Run the kickoff's format block, then start a normal
run behind a shell `&`, as at the kickoff, and `wait` again:

```bash
./scripts/harden-suites.sh start > .lucidos/harden-suites-start.log 2>&1 &
```

**A VOID that says the safe-path allowlist is off names the files that turned
it off.** Read each one. A file that never reads the path goes on
`HS_READ_CHECK_KNOWN` in `scripts/lib/harden_suites.sh`, at the count the
check printed, in this change. Otherwise every later early run voids on it too.

**Codex-backend and docs-only runs start here.** They have no early run, so
they format, run `start` (Codex in the foreground), then `wait`.

**rustfmt runs before every start** (ADR 0270). `make lint` only checks it, and
`make test` is chained after it, so one rewrapped line otherwise skips the whole
engine suite. A `style: rustfmt` commit does not send you back to Phase 1,
because rustfmt changes no behaviour.

**The Codex driver tests run alone, after the other-model review is joined.**
The early run skips both driver modules, and `wait` starts them by themselves.
If Phase 3 abandoned the review, re-issue
`./scripts/harden-suites.sh wait --review-abandoned`. Never treat a driver-test
failure as a finding until that module has run alone on a quiet host
(`docs/harden-notes.md` § Timeouts under load).

**A main check covers most rounds** (ADR 0694). `start` asks the engine for the
main-check setting and records it. Under `here` or `another-host`, the slow
suites leave the round, and the main check runs them after landing:

- `engine-touched` replaces the engine suite. It runs guard tests and module
  filters in the engine libraries the diff touches directly. The broader run
  covers explicit filters, migration tests, workspace-wide reach and diffs
  that touch no engine library directly.
- A small crate runs its suite only when the diff touches it directly.
  `gateway`, `cli`, `app-lib`, `eval` and the touched browser specs leave.
- `script-libs` runs each changed script library's own test.
- The release suite stays: the main check tests the mirror tree, which lacks it.

Under `off`, or when no engine answers, the round keeps every suite. A test that
reads the source tree at run time belongs in a `mod guard_tests`. A meta-test,
itself a guard test, fails the round otherwise.

**The fast tier is the script's call, not yours.** `start` asks the engine for the
tier and records it, and no variable overrides the answer. It keeps the two lint
halves in place of the engine suite, plus tsc, Vitest, `vite build` and the script tests.
It drops every crate's test suite, the installer, the release path, the
first-paint check and the touched browser specs. The integrating parent runs
them all.

**Suite selection lives in code.** `hs_select_suites` maps the branch's changed
paths to suites, and `hs_suite_command` holds each command, both in
`scripts/lib/harden_suites.sh`. Its test pins every row, so change a row there,
never in prose. Cargo suites run one after another in one lane. Every other suite
runs in parallel beside them. `docs/harden-notes.md` § Suite rows explains the
rows a reader would not guess.

These matter when you read a verdict:

- **A file a crate compiles in selects that crate's suites, whatever its
  extension.** `CHANGELOG.md` and `sdk_iframe.css` both do.
- **Rust selection follows the reached crates** (ADR 0594). A Rust-relevant path
  maps to its owning crates, and the reached set is their reverse closure over
  the `cargo metadata` graph. The suites are `lint-rust` (rustfmt, and clippy
  scoped by `CLIPPY_SCOPE`), `crates` (the small crates), `gateway`, `cli`, `app-lib`,
  `eval`, `engine`, `engine-filtered` and `confinement`. A gateway edit therefore skips the
  engine suite.
- **These paths select every crate:** `Cargo.lock`, the root `Cargo.toml`,
  `.cargo/**`, `rust-toolchain.toml`, `clippy.toml`, `Makefile`,
  `crates/vendor/**`, a Rust path no crate owns, and a failed graph.
- **A `system-knowhow/**` edit is never a docs-only skip.**
- **CSS is never a skip.** The script runs `npx vite build` beside the other suites.
- **A first-paint input runs the growth check** (ADR 0454). On FAIL, move what the
  first frame skips behind a dynamic import. Otherwise add a
  `First-paint-growth:` trailer saying why the first frame needs it.
- **A frontend change runs the browser specs it can break** (ADR 0502), unless a
  main check covers the round.
  `e2e-touched` runs them here on the debug engine in an e2e slot, without
  mobile-webkit. `e2e-touched-webkit` sends the mobile-webkit ones to GitHub on every
  host, pinned to the start commit, beside the local suite (ADR 0536, 0616). On
  FAIL, read the log the FAIL line
  names. Either the spec follows the UI change, or the UI change was
  wrong.
- **A busy e2e lock is a `SKIP`, and a `SKIP` passes** (ADR 0541). Every e2e
  slot was held, so the specs did not run here. The main check runs them after
  landing. Never wait for the lock and never rerun on a timer. Name the skipped
  specs in your summary.
- **The `confinement` suite runs the tests that apply the real agent sandbox.**
  A diff reaching `lucidos-agent-sandbox`, or the engine's sandbox wiring,
  selects it. A macOS session sandbox cannot nest one, so the engine runs them
  outside it under the owner's `run-confinement-tests` permission. The suite
  never raises that card, because a later step would overtake it.
  On Linux, only a failed sandbox probe routes to the GitHub confinement job.
  That leg tests the start commit; a local test failure never routes there.
- **A `confinement` FAIL with exit 75 means no passing verdict.** On Linux,
  read the GitHub mode reason: unavailable mode or no verdict stays a failure.
  There is no skip. On macOS, run
  `lucidos confinement-tests run` yourself, in the foreground with
  `timeout: 240000`. It holds the owner's card open and follows the run. If the
  run outlasts the call, follow it with `lucidos background-task wait <task_id>`.
  A failing run is a test failure: fix it.

  Commit first: a run on a dirty tree cannot certify the retry. After a
  passing run, the retry round passes on its own, under *Allow once* as well as
  *Always allow*. The suite answers `passed` and names the earlier run. A new
  commit or an uncommitted edit voids that, and the next run needs a grant.
  On a Linux host where the sandbox cannot apply (no Landlock, say), the
  suite runs the tests on a GitHub runner instead. When
  that run gives no verdict either, it exits 75: report the suite as not run.
  `--here` never routes elsewhere, including on the runner.
- **`make lint` is the per-change lint gate, never `cargo check`.** `/harden` is
  the only stage between a change and `main`. Never restate its flags.

**Keep suite waits in the active session.** Apply sends "Run /harden now", waits for the next idle, and then refuses a branch with no marker. So do NOT hand the suites to `lucidos background-task run` and end your turn here, as the general rule suggests for long work: that idle would read as a finished `/harden`. Only an explicit successor
handoff at the iteration boundary may end a session with hardening still in
progress; its narrative carries the remaining work.

Claude Code has no blocking wait tool. So `start` runs behind a shell `&`, and each suite writes an exit file under `.lucidos/harden-suites/` when it ends. `wait` joins on those files in the foreground.

Each exit file holds the suite's real exit code: redirecting is not piping. `wait` and `verdict` print a few lines, so the logs never flood your context. Read the detail from the log a FAIL line names, with `tail -40` or `grep -nE "^error|test result:"`.

**A jsdom test that times out at exactly 5000 ms is contention, not a finding.**
Re-run those files alone before believing them.

**Never pipe the test command through `| tail`, `| head` or `| grep`.** A pipeline
reports the last command's exit code, so a red cargo run reads as PASS
(`docs/harden-notes.md` § Never pipe a test command). Run each suite un-piped. To
trim output, redirect to a log, capture `$?` first, then read the log. A "tests
pass" claim needs the real exit code and the `test result: ok.` line.

Either way, record the iteration first (§ Every iteration records its verdict).

If the verdict is PASS, proceed to Phase 5.

If it is FAIL: fix the failures (or the code that caused them), commit the
fixes, and **return to Phase 1**. Fixes are new code no review has seen, so
the next iteration reviews them (§ Later iterations review only the fix). Iterate
until tests pass on a fully-hardened diff.

## Phase 5: Create Marker

After all phases complete (and any bug fixes are applied), record this branch's
HEAD as hardened in the parent workspace's DB:

```bash
lucidos hardened mark
```

On the fast tier, mark the tier you ran instead:

```bash
lucidos hardened mark --tier fast
```

The engine refuses a fast marker on any branch but an integrated sub-thread's,
since it would not count there. A fast marker hands the child's branch up to
its parent, and Lucidos proposes nothing for it.

All the git inspection and the HTTP call live in that subcommand, so this stays
a stable one-liner even when the storage scheme changes.

State lives in the `hardened_branches` DB table (keyed by repo root + branch),
not on disk — do not look for or manage any marker files.

The marker also stops every background task this thread still has running
(`lucidos background-task run`), since this hardening supersedes it. Their
completions will not re-open the thread (ADR 0369). Then it names every wait
still live on the thread. Read what it printed:

- **Stopped background tasks**: name them in your summary as superseded.
- **Still waiting on**: the thread will re-open when that arrives, and Apply
  stays withheld until it does. Either say so plainly, or stand the wait down
  with `lucidos event-waits cancel` if you no longer need it. Never call the
  session finished while it holds one.

Then inform the user: "Hardening complete. Session can finish."
