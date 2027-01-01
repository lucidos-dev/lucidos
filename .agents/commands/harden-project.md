Sweep a bounded part of the whole codebase, not a branch diff. Report bugs, security holes, dead code and rule violations, verify the serious ones, then fix confirmed critical and high findings.

One run reads one part of the tree. Never call the whole project clean.

| Arguments | What runs |
|---|---|
| `<path>...` | A sweep of those paths |
| none | A sweep of the paths you pick in step 1 |
| `cross-cutting` | The three whole-tree checks at the end of this file |

**Name no crate, module or folder in this file.** Structure comes from the live tree through `scripts/harden-project-chunks.sh` (ADR 0947).

## 1. Choose the scope

`status` and `plan` refuse a tree with uncommitted changes. Commit only what this session wrote. Anything else may be someone's only copy, so stop and report it. Never commit, stash or remove it.

Start with:

```bash
./scripts/harden-project-chunks.sh status
```

The first line says when the whole-tree checks last ran. Keep it for the report. The table shows the unread and open lines in each folder.

**With paths**, use them as given.

**Without paths**, pick the unread code where a bug would hurt most. Search the code for these traits, and rank by what it does rather than by its name:

- It parses input from outside: network requests, uploads, webhooks, model output.
- It stores, reads or forwards credentials.
- It decides who may do something.
- It opens a network listener.
- It starts a process or builds a shell command.
- It writes, migrates or deletes stored user data.

Create a new folder for the run, so no earlier report is counted, and plan into it:

```bash
run=".lucidos/harden-project/$(date +%Y%m%dT%H%M%S)"
mkdir -p "$run/reports"
./scripts/harden-project-chunks.sh plan <path>... > "$run/plan.json"
echo "$run"
```

- A path with no tracked files stops with an error. Report it, and do not guess another path.
- Files already swept are left out. Pass `--again` to read them anyway.
- Outside a Lucidos thread there is no sweep history. Use `plan --continue <earlier plan.json>` to carry on from an earlier run.
- No chunks means every file in scope is swept or skipped. Say so. Without paths, pick others.

Tell the user which paths this run reads, why you picked them, and the chunk and line counts. Then carry on without asking.

## 2. Find

Finders and verifiers are **read-only**. Before each wave of agents, note `git rev-parse HEAD` and `git status --porcelain`. Compare both when the wave ends. On a difference, stop and report it. Do not revert it yourself.

Launch one finder for each chunk, all in one message. A finder has no conversation context, so its prompt carries:

1. **The files**: the chunk's list from `plan.json`, with the line range of any split file.
2. **The rules**: run `./scripts/rules-for.sh <the chunk's files>` and pass the paths it lists, plus `AGENTS.md`. The finder reads them.
3. **Known non-bugs**: `docs/code-review-priors.md`. A finding listed there is not reported again.
4. **The limits**: change no file, run no build or test, and read every line it was given.
5. **What to look for**:
   - Bugs: a crash, a wrong result, lost data, a race, a swallowed error.
   - Security: missing authorization, injection, path traversal, an exposed secret.
   - Violations of the rules it read, private data included.
   - Dead code. Search the whole tree for callers first. A test is not a caller.
   - Duplicated logic, stale comments, and comments that defend a known-wrong behaviour.
6. **What to return**: the files it did not read in full, then its findings. Each has a severity, `file:line`, the defect, and the input or state that triggers it.

| Severity | Meaning |
|---|---|
| critical | Exploitable security hole, exposed private data, or lost user data |
| high | Crash or wrong result that a user can reach in normal use |
| medium | Wrong only in a rare case, or a rule violation with a real cost |
| low | Dead code, duplication, naming, comments |

Without subagents, read the chunks one at a time yourself, under the same limits.

### End-of-pass handoff checkpoint

Wait for all finders to finish, then collect their results one chunk at a time. Save each to `$run/findings-<chunk id>.md`.

If a finder left files unread, launch one more for those files before you count the chunk as collected.

After each collected chunk, run `lucidos successor offer --at harden-project-pass --progress <done>/<total>` and follow what it prints. `<done>` counts the chunks collected, and `<total>` counts the chunks in `plan.json`. The checkpoint asks the user nothing. Outside a Lucidos thread, skip it.

On a handoff, write the narrative and run `lucidos successor start` with the flags the checkpoint prints. Then end your turn. The narrative holds:

- the run folder, the scope and why it was picked, and the `status` first line
- the chunks collected and those outstanding
- the steps that remain, with this checkpoint's command and its progress definition

The successor carries on with the next uncollected chunk. It relaunches a finder only when that chunk's result was lost, and it does not repeat the checkpoint that started it.

## 3. Verify

Give every critical and high finding to a fresh-context agent. It gets the claim and the location, not the finder's reasoning. Its task is to **refute** the claim from the code: trace the callers, the guards and the tests.

| Verdict | What happens |
|---|---|
| confirmed | Fixed in step 4, or left open and reported |
| rejected | Reported in one line, with the reason |
| undecided | Treated as open, and reported as undecided |

Without subagents, verify in a separate pass from the code alone, and say so in the report.

Then write one file for each chunk, `$run/reports/<chunk id>.json`:

```json
{"chunk": 1, "confirmed": ["path/of/a/file"]}
```

- `confirmed` lists each file with a confirmed or undecided critical or high finding. Include those you are about to fix: the record describes the content that was read.
- It may name a file outside the chunk. Write each path as `git ls-files` prints it.
- A chunk that was not read in full gets `"chunk": null`. Its confirmed files are recorded as open, and the rest stay unread.

## 4. Fix

Fix the confirmed critical and high findings. Leave medium and low ones to the report.

- Use the `bugfix` skill: a failing test first, then the root cause.
- One commit for each finding.
- Before deleting anything as dead, search the whole tree for callers again.
- Respect the plan marker. A local fix takes `lucidos planned mark --simple "<reason>"`. Anything wider needs an approved plan, so leave it open.
- A fix that needs a design choice is not yours to make. Leave it open.

**An open critical or high finding is never silent.**

- **Attended:** ask on a question card. Name the finding, what it can do to a user, and the options.
- **Unattended:** follow the `implementation-plan` skill, § "When nobody can be asked". A small security fix may take its bounded lane.
  - With fix commits on the branch, list the finding under `Decisions:` in the report. Mark no plan.
  - Without fix commits, commit a proposed plan. End the reply with the literal `BLOCKED ON PLAN DECISION:` line.

## 5. Harden, record, report

In this order:

1. If the run committed anything, run `/harden` once over all of it. It reviews the combined diff and runs the suites, so run none of your own here.
2. Record what was read:

   ```bash
   ./scripts/harden-project-chunks.sh record --plan "$run/plan.json" --reports "$run/reports"
   ```

   It is safe to repeat after a failure.
3. Report to the user:
   - what was read: paths, files and lines
   - the fixes, with their commits
   - the open findings by severity, with `file:line`
   - the rejected findings, one line each
   - what is still unread: the deferred files of this plan, and the total from `status`
   - when the whole-tree checks last ran

Link a long list as an artifact and summarize it. With nothing confirmed, name the files that were read and say that nothing was confirmed in them.

## Whole-tree checks: `/harden-project cross-cutting`

These three look for problems no single chunk shows. Run `status` for the date line, then launch one read-only agent for each check, all in one message. The read-only comparison of step 2 applies, without chunks or its checkpoint. Then follow steps 3 to 5, with two changes: write no chunk reports, and record with:

```bash
./scripts/harden-project-chunks.sh record --cross-cutting
```

Record only when all three checks finished. Each agent finds today's files itself.

### Cross-module sweep

- **Dead exports:** public items that nothing outside their definition uses. An item only its own tests reach is dead. Two exceptions stay: a deliberate test oracle, and a seam an integration test needs.
- **Unreachable files and build paths:** a tracked script or build file that no make target, script, workflow, skill, hook or usage line reaches. Also a build path nothing builds. A manual tool with a usage line in a rule stays.
- **Broken references:** imports, paths and links to things that no longer exist.
- **Duplicate definitions:** the same type, function or value defined in several modules.

### Temporary measures

The `code-review` skill checks a diff against `docs/temporary-measures.md`. This check covers the tree, in both directions, under `.agents/rules/temporary-measures.md`:

1. **Overdue rows.** Read the removal condition of each `active` or `open` row, and test it against the tree and the tags.
   - Proven met: do the cleanup the row names in step 4, whatever its severity. Set its status to `removed` or `resolved`, and keep the row.
   - Needs user data, an upstream fix you cannot verify, or a judgment: report it with the evidence.
   - Closing an investigation reports every measure tagged with its id.
2. **Missing rows.** Search for `TODO`, `FIXME`, `HACK`, `XXX`, "remove after", "temporary", "diagnostic-only" and "workaround until". Look also for feature flags, kill switches and sunset shims. Report each that passes the rule's inclusion test. The fix is to register it, never to reword the marker.

### Packaged runtime

A dependency can resolve on a developer's machine and be missing from an installed Lucidos. An installed service gets a minimal `PATH` and only the files the packaging stages.

First find the ground truth in the packaging, install and launch code: the list of staged files, and the environment each launcher sets. Then look for:

- **Unstaged or `PATH`-dependent dependencies.** Check each process spawn, configured command, asset read from disk, and path taken from the environment or the running binary. A bare command name must be on the minimal `PATH`. An asset must be staged. A tool the user installs is fine when the code probes for it and fails with a clear message.
- **Silent degradation.** Code that carries on after a binary or folder is not found, or trusts a variable without checking its path. Also a health check that passes while a required part is missing.
- **Drift between delivery paths.** Every packaging and launch path must stage the same files and set the same environment. Its validators must check what the runtime needs, not only that the lists agree.
