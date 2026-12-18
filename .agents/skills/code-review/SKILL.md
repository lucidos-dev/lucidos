---
name: code-review
description: 'Review the current branch diff for correctness bugs plus reuse, simplification, efficiency and altitude cleanups, scaled by an effort arg (low/medium: precision; high: recall-biased; xhigh/max: broader plus a gap sweep). Reports findings through the ReportFindings tool or an in-band array handoff, never pasted into chat. Phase 1 of /harden runs this repo-owned skill on every backend. Pass an effort word as the arg (default medium).'
---

# code-review (Lucidos, repo-owned)

Use this repo-owned reviewer for `/harden` Phase 1, not a harness's built-in reviewer.

- **Claude Code:** invoke `Skill skill: "code-review" args: "medium"`. The repo skill overrides the built-in skill of the same name.
- **Codex and Pi:** use the discovered repo skill or read `.agents/skills/code-review/SKILL.md` directly. Follow the phases against the branch diff.

**Subagents are optional.** If the session exposes them, run finder angles and verifiers in parallel. Otherwise, make separate inline passes. The procedure and output contract are the same.

**Under Lucidos, every `Agent` call blocks and returns its report inline.**
Claude Code's background mode is off there (ADR 0358). Put every `Agent` call
for one round in ONE assistant message, so they still run in parallel. Do not
pass `run_in_background`: the parameter does not exist, so the call fails.
Never wait by launching a filler agent, sleeping, or asking a placeholder
question.

## Effort scaling

The arg picks the recipe. Default to **medium** when no arg is passed.

| effort | bias | finder angles | candidates/angle | verify | Phase 3 sweep | max findings |
|---|---|---|---|---|---|---|
| low / medium | **precision** — every finding is one a maintainer would act on | 3 correctness + 3 cleanup + 1 altitude (7) | 6 | 1-vote, 3-state | no | 8 |
| high | **recall-biased** | 3 correctness + 4 cleanup-class + altitude (7) | 6 | 1-vote (recall-biased) | no | 10 |
| xhigh / max | **recall** — a missed bug ships; err toward surfacing | 5 correctness + 3 cleanup + 1 altitude (9) | 8 | 1-vote | yes | 15 |

`/harden` calls this at **high** on Round 1 (the full-branch review). Repeat fix
rounds use **Delta review mode** at **medium** precision (ADR 0846).

### Delta review mode (Round 2+ fix verification)

When reviewing a fix delta on Round 2 or later (`delta` scope or `medium`
verify-only pass):

- Scope the diff strictly to the fix commits (`<prev-round-head>...HEAD`), not
  the full branch.
- Use **medium** precision bias: report ONLY regressions, broken contracts, or
  incomplete fixes introduced by the changed lines in the fix delta.
- Do NOT flag pre-existing issues outside the fix delta, style nitpicks, or
  speculative edge cases.
- If the fix cleanly resolves its target without introducing new bugs, return
  an empty findings array (`[]`).

## Phase 0 — Gather the diff

Run `git diff @{upstream}...HEAD` (or `git diff main...HEAD` / `git diff HEAD~1`
if there's no upstream) to get the unified diff under review. If there are
uncommitted changes, or the range diff is empty, also run `git diff HEAD` and
include the working-tree changes in scope — the review often runs before the
commit. If a PR number, branch name, or file path was passed as an argument,
review that target instead. Treat this diff as the review scope.

## Phase 1 — Find candidates

Run the finder angles for the chosen effort (see table). Each surfaces **up to
N candidate findings** (N = candidates/angle) with `file`, `line`, a one-line
`summary`, and a concrete `failure_scenario`. Run the angles independently — do
NOT let one angle's conclusions suppress another's; if two angles flag the same
line for different reasons, record both.

Read `docs/code-review-priors.md` before you flag anything. It lists patterns
past reviews flagged and dismissed with evidence. Re-flag a listed pattern only
with new evidence that its guard or contract changed.

### Correctness angles

**Angle A — line-by-line diff scan.** Read every hunk in the diff, line by
line. Then read the enclosing function for each hunk — bugs in unchanged lines
of a touched function are in scope (the change re-exposes or fails to fix them).
For every line ask: what input, state, timing, or platform makes this line
wrong? Look for inverted/wrong conditions, off-by-one, null/undefined deref,
missing `await`, falsy-zero checks, wrong-variable copy-paste, error swallowed
in catch, unescaped regex metachars. Also look for security holes the diff
opens: injection, auth bypass, data exposure.

Report [population check](../../rules/build-for-users.md) violations as correctness findings of at least medium severity. Flag machine-specific guesses and fixes covering only one platform or setup.

**Angle B — removed-behavior auditor.** For every line the diff DELETES or
replaces, name the invariant or behavior it enforced, then search the new code
for where that invariant is re-established. If you can't find it, that's a
candidate: a removed guard, a dropped error path, a narrowed validation, a
deleted test that was covering a real case.

The same angle checks recent history. Run `git log --oneline -10 <file>` for
each touched file. Flag a change that reverts, contradicts or undermines a
recent fix or intentional refactor, and name the commit it undoes.

**Angle C — cross-file tracer.** For each function the diff changes, find its
callers (Grep for the symbol) and check whether the change breaks any call
site: a new precondition, a changed return shape, a new exception, a
timing/ordering dependency. Also check callees: does a parallel change in the
same diff make a call unsafe?

**Angle D — language-pitfall specialist** *(xhigh/max only).* Scan for the
classic pitfalls of the diff's language/framework — JS falsy-zero, `==`
coercion, closure-captured loop var; Python mutable default args, late-binding
closures; Rust panics on byte-index slicing, unwrap on user input; SQL
injection; timezone/DST drift; float equality. Flag any instance the diff
introduces.

**Angle E — wrapper/proxy correctness** *(xhigh/max only).* When the change
adds or modifies a type that wraps another (cache, proxy, decorator, adapter):
check that every method routes to the wrapped instance and not back through a
registry/session/global — e.g. a caching provider holding a `delegate` field
that resolves IDs via `session.get(...)` instead of `delegate.get(...)` will
re-enter the cache or recurse. Also check that the wrapper forwards all the
methods callers actually use.

### Cleanup + altitude angles

The angles above hunt for bugs; these hunt for cleanup in the changed code.

**Reuse.** Flag new code that re-implements something the codebase already has
— Grep shared/utility modules and files adjacent to the change, and name the
existing helper to call instead.

**Simplification.** Flag unnecessary complexity the diff adds: redundant or
derivable state, copy-paste with slight variation, deep nesting, dead code left
behind. Name the simpler form that does the same job.

**Efficiency.** Flag wasted work the diff introduces: redundant computation or
repeated I/O, independent operations run sequentially, blocking work added to
startup or hot paths. Name the cheaper alternative.

**Altitude.** Check that each change is implemented at the right depth, not as a
fragile bandaid. Special cases layered on shared infrastructure are a sign the
fix isn't deep enough — prefer generalizing the underlying mechanism over
adding special cases.

**Motion.** Flag UI in the diff that expands or collapses with no animation: a
bare conditional render, or one element swapped for another (a card replaced
by a row). Every expand and collapse rolls through `<Disclosure>`, per
`.claude/rules/frontend.md` § Every Expand and Collapse Rolls.

**Journey.** Run this on any diff that changes what a user sees, or a response
or state a screen renders. A plan is not required. For each state the diff
makes reachable, walk the step before, the screen and the step after. Flag:

- Copy that describes a different entry into the same screen, or a
  continuation that reads as failure or fallback.
- A state type that cannot tell its entries apart, so every entry gets one copy.

When the branch adds or changes an implementation plan under `docs/plans/`,
also compare the diff with its *User Journey* and *Visual Decisions*, and flag:

- A journey check the plan promised that the diff does not deliver.
- A diff that changes what is drawn, or a step the user takes, while a section
  reads `None`.
- A built step that departs from the planned journey: an extra step, a typed
  command where the plan had a tap, or a missing error or empty state.
- An engine change that builds a repository's own process: a Lucidos-only
  threshold, stop rule, prompt or step name in Rust. Compare it with the plan's
  *Layer Placement* (ADR 0746).
- A drawn element no visual decision covers, or one that differs from its
  picked picture.

Report these as `correctness` findings: the user meets them. A frontend
refactor that draws nothing is not a finding.

**Prose.** Flag writing in the diff that breaks `.claude/rules/prose.md` in a way
no script can see. `scripts/check-prose.sh` already covers the four measurable
limits, so do **not** re-report a long sentence or an over-long comment block.
This angle owns the rest:

- An imperative step over 20 words (the gate's 25 is the *descriptive* limit).
- Passive voice where the agent is known.
- A noun cluster of more than 3 words.
- Filler: "it is worth noting", "importantly", emphasis that only restates.
- The wrong shape: prose doing a list's job, or a list doing a table's.
- A comment doing another file's job. A rejected alternative belongs in
  `docs/adr/`, and what the code used to do belongs in the commit message.

Report against the rule and name the shorter form, the same way the
private-data angle names the placeholder.

**Private-data leak.** Flag any private/personal/company-internal data the diff
introduces into a **shipping** file (everything except `docs/plans/**` and
`WORKSPACES.md` ships verbatim to the public mirror — test fixtures and comments
included): real names used as fixtures, personal/family data, internal
repo/app/org names, real home paths, named live workspaces (`personal`/`work`).
The definition, carve-out (legitimate attribution), and approved placeholders
live in `.claude/rules/no-private-data.md` — flag against that rule and name the
placeholder to use.

**Compliance.** Check `AGENTS.md` and the rules for the changed paths. Use `./scripts/rules-for.sh <path>...` to find rules not loaded in context. Quote the rule each finding breaks. Skip general best practice no rule states,
and anything a lint suppression already silences. Three violations need a
look on every diff, because no script sees them:

- **Glossary and knowhow drift.** A new, renamed or retired term without its
  glossary entry (`.claude/rules/glossary.md`). A `system-knowhow/` file whose
  meaning the diff made stale, though its names still resolve. Check drawer and
  notification terms against the UI, coding-agent claims against each `driver.rs`,
  and `Settings → …` breadcrumbs against `searchIndex.ts`.
- **An untracked temporary measure.** Apply the inclusion test in
  `.claude/rules/temporary-measures.md`. A `remove after X` or `workaround
  until` comment, a new flag or kill-switch, a sunset shim, and a bare `TODO`,
  `FIXME`, `HACK` or `XXX` each need a row in `docs/temporary-measures.md`.
  Rewording a marker into a plain comment does not escape it. Skip the rule's
  OUT list: permanent back-compat, site-local suppressions, ADR-recorded
  decisions and open-ended debt.
- **A defending comment.** This is an added or changed comment that argues a
  shortcut is acceptable, such as "fine for now". See `.claude/rules/prose.md`
  § What a comment is for. A stated invariant is not one.

Flag only lines the diff adds or changes, never an untouched comment.

**Buried user-reaching finding.** Flag a diff that records a security,
data-exposure, or user-visible-correctness finding and then buries it. Burying
means a non-goal, known limitation, follow-up, deferred item, or release gate in
a plan file, an ADR, a commit message, or a session summary. The trigger is a
finding the session is not fixing that reaches users of the shipped product. The
session had to raise it with the question tool, and a sound reason for the
non-goal does not make the note sufficient. Flag against ADR 0239 and
`RAISE_USER_REACHING_FINDINGS_RULE`; a finding the diff also fixes, or a loud
harmless out-of-scope note, is not this.

Cleanup and altitude candidates use the same `file`/`line`/`summary` shape; in
`failure_scenario`, state the concrete cost (what is duplicated, wasted, or
harder to maintain) instead of a crash. **Correctness bugs always outrank
cleanup and altitude findings** when the output cap forces a cut, and
compliance findings rank between the two.

Pass every candidate with a nameable failure scenario through to Phase 2 —
finders that silently drop half-believed candidates bypass the verify step and
are the dominant cause of misses.

## Phase 2 — Verify (1-vote, 3-state)

Dedup candidates that point at the same line/mechanism, keeping the one with the
most concrete failure scenario. For each remaining candidate, run **one
verifier** (subagent if available, else an inline focused pass): give it the
diff, the relevant file(s), and the candidate, and have it return exactly one
of:

- **CONFIRMED** — can name the inputs/state that trigger it and the wrong output
  or crash. Quote the line.
- **PLAUSIBLE** — mechanism is real, trigger is uncertain (timing, env, config).
  State what would confirm it.
- **REFUTED** — factually wrong (code doesn't say that) or guarded elsewhere.
  Quote the line that proves it.

Keep candidates where the vote is CONFIRMED or PLAUSIBLE. In recall mode
(xhigh/max) a single non-REFUTED vote carries the finding — do NOT drop on
uncertainty.

## Phase 3 — Sweep for gaps *(xhigh / max only)*

Run **one more finder** as a fresh reviewer who has the verified list. Re-read
the diff and enclosing functions looking ONLY for defects not already listed.
Do not re-derive or re-confirm anything already there — the job is gaps. Focus
on what the first pass tends to miss: moved/extracted code that dropped a guard
or anchor; second-tier footguns (default evaluated once, `hash()`
non-determinism, lock-scope shrink, predicate methods with side effects);
setup/teardown asymmetry in tests; config defaults flipped.

Surface up to N additional candidates, each naming a defect not already on the
list, and run them through Phase 2. If nothing new, return an empty sweep — do
not pad.

## Output

Findings are **structured data for the caller** (`/harden` Phase 1), never a
message for the reader. Report them through the structured channel your runtime
offers — and **never print a findings array as prose: not empty `[]`/`{}`, not
populated, not fenced, not inline.** A bare `[]` in the transcript is meaningless
noise; it is the exact recurring bug this contract exists to prevent (see
`docs/temporary-measures.md` § "code-review findings array leaking into chat").
Keep the machine-readable findings path separate from the chat path — that
separation, not a downstream text filter, is the fix.

Each finding is an object, ranked most-severe first, capped at `max findings`:

```json
{
  "file": "path/to/file.ext",
  "line": 123,
  "summary": "one-sentence statement of the bug",
  "failure_scenario": "concrete inputs/state → wrong output/crash",
  "category": "correctness"
}
```

`category` is the angle class: `correctness`, `compliance` or `cleanup`.
Altitude, motion and prose findings count as `cleanup`, and private-data and
buried findings as `compliance`. The caller decides what to fix by it.

Route the findings by what your runtime offers:

- **You run as the other-model reviewer for `/harden`:** your prompt says so,
  and names a diff file to review in place of Phase 0's git commands. Run the
  correctness angles and Phase 2 inline, since you have no subagents. Read any
  file you need, and change nothing. Return the surviving findings as the
  structured output your caller's schema asks for, with an empty list when none
  survive. The hardening agent validates them in its own Phase 3.
- **You run as a subagent for `/harden` Phase 1:** do NOT call
  `ReportFindings`, since its result would stay in your own context. End with
  a final report listing each surviving finding with all five fields, ranked
  most-severe first, or the single line `No findings.`. The caller reads that
  report and tells the reader in prose.
- **You have a `ReportFindings` tool (Claude Code):** call it **exactly once**
  with the findings array — ranked most-severe first, and an **empty array when
  nothing survives verification**. It renders the findings structurally instead
  of as text, so the empty case never becomes a stray `[]`. Do NOT also print the
  findings. This is the whole handoff: the tool result stays in your context, so
  you still fix the real findings in `/harden` Phase 1.
- **You have no such tool (Codex / any other agent):** the findings array is your
  own structured working record — `/harden` Phase 1 runs this review inline, so
  *you* are the caller: build the array, then act on it directly (fix the real
  findings in Phase 1). Keep it internal — **report to the reader in prose only,
  never paste the array**. When nothing survives, write `No findings.` and proceed;
  never a bare `[]`.

See `harden.md` Phase 1 for the caller's apply/report rules.
