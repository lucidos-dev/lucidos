---
name: lucidos-cli
description: 'Write files under the workspace data/ directory (artifacts/, knowhow/, apps/, triggers/). Also emit or query a domain event, apply a pending change, or spawn a thread, from a Lucidos worktree. Prefer it over Write/Edit for <workspace>/data/ paths: a file written in the worktree 404s. Triggers: "write to artifacts/", "write the report", "save to data/". More: "emit AnalysisCompleted", "query events", "send to dev", "run in another workspace", "apply the change". Skip it for mid-task bugs.'
---

# `lucidos` CLI — talking back to the parent workspace

This skill assumes a Lucidos-managed coding-agent session. Your git worktree is not the workspace. Files you write in the worktree do not appear in the workspace's `data/` directory.

The `lucidos` CLI is on your `PATH`. Use it whenever you need to:

- write a file that should appear in the workspace's `data/` directory (artifacts, knowhow, app code, trigger code)
- emit a domain event back to the parent workspace
- query existing events from the parent workspace
- spawn a new Lucidos thread — a sub-thread in this workspace, or a task in another workspace

## When to use which tool

| Task | Use |
|------|-----|
| Edit source code in this worktree | Your agent's file-editing tools |
| Create an artifact the user / app UI will see | `lucidos data write` |
| Tell the workspace something happened | `lucidos events emit` |
| Look up prior events | `lucidos events query` |
| Apply a pending change | `lucidos changes apply <id>` |
| Spawn a sub-thread or hand a task to another workspace | `lucidos spawn-thread` |
| See which model and effort an agent may pick for a coding agent | `lucidos intelligence-ladder` |
| Wait on something the engine will emit, without polling | `lucidos await-event` |
| Before finishing with a wait or a child pending, say when you expect to wake | `lucidos expect-wake <duration> --reason <text>` |
| End every turn with the read decision: `yes` for an answer with no change to apply, else `no` | `lucidos request-read yes\|no` |
| As a sub-thread with no *wake mode*, say whether your report wakes your parent: `yes` when it must act now, else `no` | `lucidos wake-parent yes\|no` |

**This rule extends to bash and python you write.** A Python script using `open('artifacts/foo.html', 'w')` from inside the worktree has the same problem your `Write` tool has — the file lands in the worktree, not the workspace. Inside scripts, shell out to `lucidos`:

```python
import subprocess
# Resolve the absolute path the workspace expects, then write directly.
path = subprocess.run(
    ['lucidos', 'data', 'path', 'artifacts/foo/report.html', '--mkdir'],
    capture_output=True, text=True, check=True,
).stdout.strip()
open(path, 'w').write(html)
# Or pipe content through stdin:
subprocess.run(['lucidos', 'data', 'write', 'artifacts/foo.json'],
               input=json.dumps(data), text=True, check=True)
```

```bash
# In bash, just call lucidos directly — no path dance needed.
lucidos data write artifacts/report.html --from /tmp/report.html
```

## Writing an HTML artifact: paste the type scale, never recall it

A mockup, report or dashboard under `artifacts/` is a **standalone document**. It links no Lucidos stylesheet, so it has no tokens unless you write them, and no body default unless you write that too. Every such file written from memory so far has come out **too large**. A reconstructed "sensible scale" assumes a 16px body, and Lucidos does not: **`1rem` is `--font-size-xl`, a section heading. Body text is `0.75rem`, the size chat renders at.**

Paste this into `:root` and use only these steps. Values are the ten in `crates/lucidos-app/src/styles/global/base.css`; if you are in the Lucidos repo, read them from there instead of trusting this copy.

```css
:root {
  --font-size-3xs: 0.5625rem;  --font-size-2xs: 0.625rem;
  --font-size-xs: 0.6875rem;   --font-size-sm: 0.75rem;   /* BODY */
  --font-size-md: 0.8125rem;   /* labels, controls */
  --font-size-lg: 0.875rem;    --font-size-xl: 1rem;      /* heading */
  --font-size-2xl: 1.125rem;   --font-size-3xl: 1.25rem;
  --font-size-display: 2.25rem;
}
body { font-size: var(--font-size-sm); line-height: 1.5; }
input, textarea, select, button { font-family: inherit; font-size: inherit; }
```

Do **not** bake the UI scale into the file (`html { font-size: 125% }`, or `20px` "for the 125% scale"): the preview already zooms the document by the viewer's UI scale, so a baked one applies twice. Size in `rem` and leave the root alone. Every `font-size` reads a step: no `0.9375rem`, no `1.05rem`, no `0.8rem`. Fuller version, including why the control line is needed, in `system-knowhow/best-practices/workspace-layout.md` § Standalone HTML.

## Subcommands

### `lucidos data path <relative> [--mkdir]`

Print the absolute path that `<relative>` resolves to inside the parent workspace's `data/` directory. Same normalization as the artifacts UI: a path that starts with a tree the engine's data route accepts (`artifacts/`, `apps/`, `knowhow/`, `triggers/`, `config/`, `auth-modules/`, `scripts/`, `themes/`) is kept as is. Anything else is prefixed with `artifacts/`.

```bash
$ lucidos data path data-analysis/foo/report.html
/Users/.../workspaces/myws/data/artifacts/data-analysis/foo/report.html

$ lucidos data path knowhow/my-app/notes.md --mkdir
/Users/.../workspaces/myws/data/knowhow/my-app/notes.md
```

### `lucidos data write <relative> [--from <path> | -]`

Write content to the resolved absolute path. Creates parent directories. Reads from a local file with `--from <path>`, or from stdin (default, also `--from -`).

```bash
# from a file you generated in /tmp
$ lucidos data write artifacts/data-analysis/2026-04-20/report.html --from /tmp/report.html

# from stdin
$ echo '{"hello": "world"}' | lucidos data write artifacts/foo.json
```

### `lucidos events emit <EventType> --payload <json> [--summary <str>]`

POST a domain event to the parent workspace's event store. Event types are PascalCase past tense (`AnalysisCompleted`, `DataImported`). The payload **must** include a `summary` string — pass it via `--summary` if you don't want to inline it in the JSON.

```bash
$ lucidos events emit AnalysisCompleted \
    --summary "UA analysis for 2026-04-20 finished" \
    --payload '{"artifact": "artifacts/data-analysis/2026-04-20/report.html", "rows": 1240}'
```

### `lucidos events query [--type T] [--since iso] [--until iso] [--limit N]`

GET events. Outputs the raw JSON array on stdout — pipe through `jq` if you need to slice it.

```bash
$ lucidos events query --type AnalysisCompleted --limit 5 | jq '.[0]'
```

### `lucidos changes list`

List pending + applied *changes*. Wraps `GET /api/v1/changes`; echoes the payload verbatim. Use it to find a pending change's id before `apply` — read `.pending[].id`. Don't scan `ChangeProposed` events (`lucidos events query`) for the id; this gives it directly.

```bash
$ CID=$(lucidos changes list | jq -r '.pending[0].id')
$ lucidos changes apply "$CID"
```

### `lucidos changes apply <change-id>`

Apply a pending *change* (a CC-proposed branch waiting on the Apply button). Wraps `POST /api/v1/changes/<id>/apply`; echoes the engine's typed `ApplyChangeResult` JSON on stdout.

```bash
$ lucidos changes apply fbcc4a3a-2c14-4d5b-8d1a-9e84d4c9d4ec
{"status":"applied","change_id":"fbcc4a3a-...","applied_commit":"9b1a...","commits_applied":3, ...}
```

**Always use this instead of hand-rolling the HTTP call.** A `Bash` block that runs `curl -X POST .../api/v1/changes/<id>/apply` from inside this worktree ships without the subprocess-origin headers, so the engine stamps `Api { mode: Human }` and the UI shows the resulting Apply card as **"You"**, wrongly attributing your action to the user. The CLI forwards `x-lucidos-agent-origin-token` from the engine-injected env var, so the card correctly says "Lucidos Agent" with the source thread linked. That one header carries both facts: the token is bound to the thread it was minted for, and the engine reads the source thread off the token itself.

`status` is `applied`, `noop`, `hardening`, or `conflict`. See `docs/apply-change-api.md` for the full response shape. Exit non-zero on transport / HTTP error with the engine's error body on stderr.

**Applying never restarts Lucidos.** With `restart_required: true`, the engine builds the new version in the background. The user then taps "Switch to new version" to restart onto it. So never tell them an apply restarts Lucidos.

### `lucidos await-event --on <EventType> [--condition <json>] --timeout-secs <n> --reason <text>`

Subscribe THIS thread to a Lucidos event, then **finish your session**. Returns
immediately and blocks nothing: the engine re-opens this thread with a follow-up
message when a matching event lands, or tells you the deadline passed. Wraps
`POST /api/v1/threads/<id>/event-waits`; `$LUCIDOS_THREAD_ID` names the thread.

```bash
# Watch a session ANOTHER thread spawned, then STOP.
$ lucidos await-event --on ChildThreadCompleted \
    --condition '{"child_thread_id": "<uuid>"}' --timeout-secs 5400 \
    --reason "the e2e session to report"

# A session nobody spawned emits no completion. Watch its turn boundary.
$ lucidos await-event --on CodingAgentIdled \
    --condition '{"thread_id": "<uuid>"}' --timeout-secs 5400 \
    --reason "the e2e session to go idle"
```

**Never await your own child.** A `--relation child` spawn reports to this
thread on its own, so the wait buys nothing. Its timeout also wakes you a second
time, for nothing.

A failure re-opens this thread, and so does a clean report under the child's
*wake mode*: `wake` for every report, `wake-when-all-done` for the
last of a batch. Under `no-wake`, and early in a batch, a clean report is filed,
and you read it at the front of your next prompt. To
watch another thread's child, name `ChildReportFiled` beside
`ChildThreadCompleted`.

`--reason` names **what** you await, as a short noun phrase, not the fact that
you await it. The transcript labels it `Waiting for <reason>`, so a reason
opening with a waiting word says it twice.

**Use it instead of a sleep-and-recheck loop.** A `while sleep 60; do lucidos
events query ...; done` for anything the engine emits burns a tool call per
poll, samples on an interval so it can miss a transition, and dies with your
session. This does not: the subscription is persisted and survives an engine
restart.

**State the expected wake.** With the keep-alive on, the output on a keep-warm
event asks when you expect to wake. It shows how long past waits like it
lasted here. Answer with `lucidos expect-wake 45m --reason "the release build"`
(units `s`, `m`, `h`) before you finish. A later run replaces it.

**Then actually stop.** Say what you subscribed to and end the turn. Do not poll
for it afterwards, and do not keep the session alive waiting. The thread is
plain idle while it watches, and the wake starts a fresh turn with the whole
conversation behind it.

Not for external state with no Lucidos event (a third-party API you can only
re-query, a file another process might write): nothing would wake you, so poll
for those. A rendezvous, not a stream: the first match consumes it, and a
standing "every time X happens" rule is a *trigger* instead.

`--on` repeats to watch several types. `--condition` is a JSON object filtering
the event's own payload fields, applied to every `--on`. `--timeout-secs` is
required and capped at 24 h. `--reason` is one line the user reads in the
waiting indicator. A refusal comes back as a `400` with the reason: read it
rather than retrying.

While a wait is live, a change you already proposed cannot be applied or
discarded (ADR 0106). It is not final: you will wake and may commit again. So
park freely, but do not tell the user their change is ready to Apply until you
have stopped watching.

### `lucidos spawn-thread --to <ws> [--relation child|top] [--wake-mode <mode>] [--coding-agent <backend>] [--repo <name>] --message <text> --title <text>`

Spawn a new Lucidos thread (chat or coding-agent session). Use this when:

- The user asks you to send a task to another workspace ("send to dev", "do this in test ws") → omit `--relation` (default `top`, cross-workspace fire-and-forget)
- The user asks for the work to live as its own top-level thread in *this* workspace — they'll follow it themselves → `--relation top` against the same workspace
- The fix lives in a different repo than the one you're working in (your `$LUCIDOS_REPO`) and would otherwise need a cross-repo branch → `--relation child`
- The fix would balloon the current changeset to the point where the user can't reasonably review it as one Apply (e.g. a 5-file refactor surfacing during a 1-file bug investigation) → `--relation child`, but ask first

**Default: just fix it in the current thread.** When you discover a related bug while doing other work — even if it's "not strictly part of the current task" — fix it here. Each CC thread = one branch = one Apply, but the user would rather review one slightly-bigger Apply than juggle two threads. Don't ask "want me to spawn a sub-thread for this?" as a reflex; only ask when one of the bullets above actually applies.

The CLI reads `$LUCIDOS_WORKSPACE`, `$LUCIDOS_THREAD_ID`, `$LUCIDOS_EVENT_ID`, and `$LUCIDOS_REPO` from the env the engine sets on every CC subprocess, so you don't pass them by hand. The repo defaults to your own — a CC sub-thread stays in the same repo as its caller without you having to type `--repo` every time.

#### `--relation child` vs `--relation top`

**Pick by whether you will act on the result.** A child's report costs your thread a turn: a wake re-opens it, and a filed report stays in its context. If the user reads the result and you will not, spawn `--relation top` (ADR 0473). The bullets above that name `child` assume you merge or check the work afterwards. Where you will not, `top` is cheaper.

- **`--relation child` — same-workspace child thread.** The CLI emits `parent_thread_id` + `spawning_event_id`; the spawned thread calls back to the parent on completion. `--to` must resolve to the same workspace as `$LUCIDOS_WORKSPACE`, else the CLI errors out. (`--relation sub` is accepted as a back-compat alias for `child` — the pre-glossary wire name; *child thread* is the direct descendant the spawn produces, while *sub-thread* is the transitive descendant concept.)

  `--wake-mode` decides what the report does. `wake` wakes the parent, and `wake-when-all-done` wakes it for a failure or when the batch is done. `no-wake` files every report, a failure too, for the parent's next turn.

  **Name the reader in the message.** The mode only says when the parent hears. "Report to me" keeps a routine result out of Review. A `no-wake` report wakes nobody, so when the user waits, use `wake` or write "The user reads this thread". For a batch, write "Report to me", pass `wake-when-all-done` and give one combined report (`system-knowhow/orchestrating-sub-threads.md` § Who reads a child's result).
- **`--relation top` (default) — top-thread, fire-and-forget.** The CLI emits `caller_workspace` + `caller_thread_id` + `caller_event_id`. There is no callback, no progress signal, no completion notification. The thread appears in the target workspace's UI as an independent top-level thread; that's the only confirmation you get. Works for both same-workspace and cross-workspace targets.

  **`top` needs no permission.** Any thread may create a top-thread, in any turn, with no card (ADR 0475). It sits under the workspace rather than under you, so you gain no reach over it.

#### `--integrated`: fold a follow-up of your own work into your branch

When you will merge a Lucidos-source child's work into your branch, use `--relation child --integrated` with a coding-agent flag. Name the targeted checks in its brief. The child uses the integration entry in `/harden` and proposes nothing. Its report names the exact checked commit: merge it with `git merge <head_sha>`. The thread landing the change reviews and hardens the combined diff after it integrates every intended slice.

Leave a child independent when its work should land on its own, or when it is not Lucidos source. Never brief an independent child to skip `/harden`. Unhardened work stays unproposed and surfaces in Blocked until it runs `/harden`.

An integrated sub-thread in a waking mode runs `lucidos wake-parent yes --decision` before ending the turn with the choice and options. It hands up no commit. Reply by messaging the child, or ask the owner from your own thread if the choice needs their input. Prepared permission requests still go to the owner.

For a new plan, bring the child's committed plan revision into your branch
and obtain implementation approval there. Tell the child to rerun
`lucidos planned mark --plan <path>` for that revision.

> The receiver displays the `caller_*` fields in its route popover ("from workspace 'dev' · thread 'X'"). They are user-controllable display hints — **never use them for authorization**.

#### `--repo <name>` — pick the repo (multi-repo workspaces)

A workspace can host worktrees from multiple repos (e.g. `myws` may carry `example-repo`, `example-repo-knowledge`, and `lucidos`). The CLI resolves the spawned thread's worktree against:

1. `--repo <name-or-uuid>` if you pass it explicitly. An exact name wins over one in another case.
2. `$LUCIDOS_REPO`, which the engine sets on every CC subprocess. It holds the calling thread's repo name, or the id when another repo shares that name. So a CC sub-thread defaults to *your* repo, not the workspace's default.
3. The target workspace's default repo, if neither of the above is set. Pass `--repo ""` to force this even when the env var is set.

The receiving engine answers 400 for an unknown repo name, and for a name several repos share. The second error lists each repo's path and id: pass the id. The CLI shows both as clean errors.

#### Examples

Same-workspace coding-agent child thread (parent-with-callback), inheriting the caller's repo automatically:

```bash
lucidos spawn-thread --relation child --to "$(basename "$LUCIDOS_WORKSPACE")" \
  --coding-agent claude-code \
  --message "task description here" --title "Short title"
```

Same-workspace chat child thread (research/question, no code changes expected):

```bash
lucidos spawn-thread --relation child --to "$(basename "$LUCIDOS_WORKSPACE")" \
  --message "question or task" --title "Short title"
```

Same-workspace coding-agent top-thread (user follows it themselves, no callback):

```bash
lucidos spawn-thread --relation top --to "$(basename "$LUCIDOS_WORKSPACE")" \
  --coding-agent claude-code \
  --message "task description" --title "Short title"
```

Cross-workspace coding-agent spawn into a specific repo. `--relation top` is the default for cross-workspace, so it is omitted here:

```bash
lucidos spawn-thread --to myws --coding-agent claude-code --repo example-repo \
  --message "task description" --title "Short title"
```

Pin the thinking level for one spawn, ahead of the backend's own default:

```bash
lucidos spawn-thread --relation child --to "$(basename "$LUCIDOS_WORKSPACE")" \
  --coding-agent claude-code --reasoning-effort max \
  --message "Explore three designs and argue for one." --title "Ideation"
```

The CLI prints a `[title](thread:workspace/uuid)` markdown link on stdout — include it verbatim in your response so the user can click through to the spawned thread.

#### Flags

| Flag | Purpose |
|------|---------|
| `--to <name\|path>` | **Required.** Target workspace name (resolved against `~/workspaces/<name>` or `$LUCIDOS_WORKSPACES_ROOT`) or absolute path. |
| `--message <text>` | **Required.** Task prompt — must be self-contained; the spawned session has zero context from yours. |
| `--title <text>` | **Required in practice** — the thread list shows titles, not message text. |
| `--coding-agent <backend>` | Spawn a coding-agent session instead of a chat thread: `claude-code`, `codex` or `pi`. Pi requires a registered runtime. Use for any code changes; chat threads are for research/questions. `--cc` and `--codex` are legacy shorthands for Claude Code and Codex. |
| `--relation <child\|top>` | `child` = same-workspace child thread (parent gets a callback when the spawned thread finishes). `top` (default) = independent top-level thread, no callback. (`sub` is accepted as a back-compat alias for `child`.) |
| `--wake-mode <mode>` | With `--relation child`: what the child's report does to you. `wake` wakes you every time, `wake-when-all-done` once the last child of the batch finishes, `no-wake` never, not even for a failure. Omitted: `no-wake` from the home thread, else `wake`. Under the other modes a failure always wakes you. |
| `--repo <name>` | Repo (name or UUID) the spawned worktree is created from. Defaults to `$LUCIDOS_REPO` (the caller's repo); pass `--repo ""` to force the target workspace's default repo. |
| `--coding-agent-model <m>` | Optional coding-agent model, either backend (`sonnet`, `opus`, `gpt-5.6-sol`). |
| `--reasoning-effort <level>` | Optional thinking level for the coding agent: `low`, `medium`, `high`, `xhigh`, `max`. Overrides the backend's own default for this spawn only. Needs a coding-agent flag. Codex offers `max` on the GPT-5.6 models only, so `--coding-agent codex --reasoning-effort max` also needs `--coding-agent-model` naming one of them. The CLI refuses the spawn otherwise. |
| `--model <m>` | Optional chat model. |
| `--mode <m>` | Override actor mode (defaults to `agent`, correct for CC-driven spawns). |

#### Writing the prompt

The spawned session is a fresh CC instance in a different worktree with none of your context. A few things look natural to write but are wrong here:

- **Don't say "open a PR" / "submit a PR" / "branch off main".** The Lucidos engine auto-merges every CC branch when the session ends — there is no PR workflow. Telling the spawned thread to open one will confuse it or cause redundant work.
- **Don't reference paths inside your own worktree.** Your `.lucidos/worktrees/cc-…` path doesn't exist in the spawned session. Use repo-relative paths (`crates/lucidos-engine/src/foo.rs`) or paths anchored at the workspace root.
- **Don't assume shared state.** No conversation history, no TodoWrite list, no exported env vars. Everything the spawned thread needs must be in `--message`.
- **Include the *why*, not just the *what*.** "Fix the broken test in foo.rs because the mock was removed in <commit>" gives the spawned thread enough to make judgment calls; "fix foo.rs" doesn't.

#### Rules

- **Always ask the user before spawning** — never create threads without approval.
- **Default to fixing in-thread, not spawning.** A related bug discovered mid-task belongs in the current changeset unless it's cross-repo, would balloon the changeset past reviewable size, or the user explicitly asked for a separate thread. Don't reflexively offer a sub-thread for every adjacent fix — just do it.
- **Bug tickets and fixes → always `--coding-agent`.** Plain chat threads are only for research/questions/planning with no code changes expected.
- **Cross-workspace is fire-and-forget.** Do not promise the user "I'll let you know when it's done" — you have no way to know. Tell them the thread was created in the target workspace and they can check there.

## Common pattern: write an artifact and announce completion

This is the canonical end of an analysis or report-generation session:

```bash
# 1. Generate the artifact (script, python, whatever).
python my-analysis.py > /tmp/report.html

# 2. Write it under data/ where the dev server can serve it.
ARTIFACT="artifacts/data-analysis/$(date +%Y-%m-%d)/report.html"
lucidos data write "$ARTIFACT" --from /tmp/report.html

# 3. Tell the workspace it's ready.
lucidos events emit AnalysisCompleted \
  --summary "UA analysis for $(date +%Y-%m-%d) finished" \
  --payload "{\"artifact\": \"$ARTIFACT\"}"
```

The `artifact` field uses the same path you passed to `data write` — the workspace's `lucidos.data.url(...)` helper will resolve it correctly because both speak the same `data/`-rooted convention.

## Workspace resolution

The CLI resolves "which workspace" by:

1. Walking up from `$PWD` looking for the first `.lucidos/ports` file. That ancestor directory is the parent workspace.
2. Falling back to `$LUCIDOS_WORKSPACE` env var (the engine sets this on every spawned subprocess).

You should never need to think about this — both fallbacks are configured automatically.

## Why not `Write` / `Edit`?

`Write artifacts/foo.html` from inside a worktree creates `<worktree>/artifacts/foo.html`, **not** `<workspace>/data/artifacts/foo.html`. The two are different directories. The dev server only serves from `<workspace>/data/`, so writing into the worktree produces 404 links. Always use `lucidos data write` for anything `data/`-rooted.
