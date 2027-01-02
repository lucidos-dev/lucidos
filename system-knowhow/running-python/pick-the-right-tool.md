---
name: Running Python, Pick the right tool
description: Part of Running Python. Its index lists the sections it covers.
---

One part of `system-knowhow/running-python`, which lists every part.

## Pick the right tool

| Tool | When | Ceiling |
|------|------|---------|
| `run_python` | Quick scripts: data prep, plotting, file conversion, one-off transforms. Returns stdout synchronously when the script finishes: the first 100 KB, then a `[truncated: N bytes total]` marker. Write bigger output to a file. | 300 s hard, not adjustable |
| `run_python_background` | Anything that may run longer than ~30 s: backtests, model training, large data sweeps, batch downloads. Returns a `task_id` immediately; drain with `bash_output(task_id, wait_secs=…)`. | watchdog `timeout_secs` (default 600 s, max 3600 s) |
| `bash_output(task_id, wait_secs?)` | The drain tool for the two above AND for `run_bash_background`. Pass `wait_secs` to BLOCK server-side for that many seconds, or until the task finishes. | up to 120 s per call |
| `bash_kill(task_id)` | Cancel a running background task. Its completion does not re-open your thread: the stop stands down your own waits on it first. No-op if already finished. | n/a |

The background watchdog pauses while a build broker queues for a slot.
See `system-knowhow/lucidos-cli/subcommands-6.md` § `lucidos background-task run` for the cap.

Decision rule: if you'd reach for `time.sleep` inside `run_python`, use `run_python_background` plus `bash_output(task_id, wait_secs=N)` instead. Hand-rolled polling loops are the most common context waster in chat threads.

`run_python`'s 300 s ceiling is enforced. At it the interpreter is SIGKILLed,
and the call returns a failed tool result naming the ceiling. `run_python` has
no `timeout_secs` to raise. So a script you can't confidently size belongs in
`run_python_background` from the start. A killed run commits nothing: its
`data/` writes were only staged, so you lose the work but never half of it.

**Only `run_python` announces what it writes.** On success it commits the staged
files and emits `ArtifactCreated` / `ArtifactUpdated` (or `DataFileWritten`
outside `artifacts/`), so an open app showing that file re-reads it.
`run_python_background` writes straight to `data/` and announces nothing. When a
background script feeds an app, end it with `lucidos data write` for the file the
app reads. See `system-knowhow/building-an-app/visual-quality-bar-make-it-look-sleek-an.md` § Live data.

**Edits made before a command are committed first.** Before `run_python`,
`run_bash` or either background tool starts, Lucidos commits the edits in
`data/` that nobody committed. Git-ignored files are left out. So a command that
overwrites a file leaves the earlier version in history.

This is best effort and never stops the command. Lucidos skips it while Git has
staged entries, a conflict or an unfinished merge or rebase, and when `data/` is
a link. It also skips it when the scan or the wait for the repository takes over
5 seconds. The reply then says that earlier edits may not be in history. For a
background tool that text is in the `note` field. What a background or bash
command writes itself is not committed when it ends.

The same text comes when the history copy is not complete. The edits can be
committed then, but a wipe of the workspace could still lose them. See
`system-knowhow/agent-sandbox.md` § A wipe of your own workspace.

Artifact announcements resolve the writer from the calling thread when the staged write commits.
An unattended trigger's announced files remain on disk and in history but do not become workspace memory leaves.
A person joining the trigger thread changes attribution for later writes only.

Finished background Bash output is masked before it can be drained or replayed.
Do not print or pass credentials through tool output; exact-value redaction is a
backstop, not a way to send secrets, and cannot recognize arbitrary encodings.

## The drain pattern: never poll with `time.sleep`

WRONG (burns two tool calls per wait, doubles context, stalls the turn):

```python
# Tool call 1: spawn
run_python_background(code="result = expensive_thing(); print(result)",
                      description="the expensive calculation")
# → task_id = "abc"

# Tool call 2: sleep-poll  ← ANTIPATTERN
run_python(code="import time; time.sleep(120); print('waited')")

# Tool call 3: drain
bash_output(task_id="abc")
```

RIGHT (one drain call does the wait AND the read):

```python
# Tool call 1: spawn
run_python_background(code="result = expensive_thing(); print(result)",
                      description="the expensive calculation")
# → task_id = "abc"

# Tool call 2: drain with server-side wait. Blocks the full 60 s,
# or returns early the moment the task finishes.
bash_output(task_id="abc", wait_secs=60)
# → { stdout: "...", finished: true, exit_code: 0, signal: null,
#     status: "exit code 0", elapsed_secs: 58, waited_secs: 58 }
```

`wait_secs` semantics:
- Up to 120 s per call (engine clamps higher values silently).
- Blocks for the **full** duration. Only two things end a wait early: the task finishing, and a user message. Read the message, answer it, then drain again.
- **New output does not wake you.** Chatty tasks (a cargo build, `notarytool`, an npm install) emit every few hundred milliseconds. Waking on output would turn "wait two minutes" into a poll every two seconds.
- On timeout it returns whatever accumulated, with `finished: false`. Decide whether to call again.
- Use the full 120 s for anything long you're following, and 30–60 s when you expect it to finish soon. Use 0 (or omit) for a quick liveness check between other actions.

The engine keeps a completed task drainable for a few minutes. So a drain that
lands as the task completes still returns the final tail with `finished: true`.

If `finished: true`, STOP polling. Nothing new can arrive. Inside that
few-minute window a repeat call returns an empty window. After it, calls fall
back to the event store and re-return the full final stdout/stderr each time.
Either way it wastes context.

### You do not have to sit through it: ending the turn is a valid wait

A thread started by a script can wait on an event hook card after the script exits. The owner answers in Lucidos. Keep the thread ID to follow its progress.

A background task **outlives your turn**. When you end a turn with one still
running, the engine subscribes the thread to that task's
`BackgroundBashCompleted`. It re-opens the thread with a new turn the moment
the event lands, and you drain the result then. The thread's indicator shows
the subscription to you and the user, so they can tell a sleeping thread from
a stalled one.

So for anything long (a release build, a full test suite, a notarization):
spawn it, drain once or twice to confirm it started cleanly, then **report
where things stand and end the turn**. Twenty 120-second drains spend twenty
turns of context to learn what one wake tells you for free.

Never promise to "check back later". You do not run between turns, and only a
subscription re-opens the thread. Use `await_event` to watch something *other*
than the task's completion. The completion subscription is armed for you.

A pending-card page from `await_event` lists sub-thread cards. Use its
continuation with `list_event_waits` to finish reading that report.

### A restart ends the task, and you will be told so

A background task is a child of the engine process. An engine restart, crash
or OOM ends it mid-flight, and nothing in the thread can prevent that.

You are guaranteed to hear. The engine records the task's
`BackgroundBashCompleted` itself, with `abandoned: true`, no `exit_code` and
no `signal`. Your subscription resolves on the next boot rather than waiting
out its deadline.

**The two ways it ends differ, and the `stderr` line says which.** An orderly
shutdown kills the task, then records it, so the output is everything the task
wrote. A crash records only that the loss happened, and no output survives.

**Neither promises the work stopped.** A crash kills nothing. An orderly
shutdown kills the task's process group, but not a process that detached into
its own session. Either can leave a child running under init. How to report
it: see `abandoned` in the next section.

### Never estimate elapsed time: read it

Every drain reports two clocks, and they are the only ones you have:

| Field | Meaning |
|---|---|
| `elapsed_secs` | How long the task has been running, or its total runtime once `finished` (frozen at completion). `null` only when the result came from an old `BackgroundBashCompleted` record written before the engine stored the timestamp pair: an honest "unknown" rather than a fabricated `0`. |
| `waited_secs` | How long **this one call** actually blocked. Well short of your `wait_secs`, with `finished: false`? The user sent a message, which cuts the wait so you can answer. Nothing is broken. |

Never infer elapsed time from how long you *asked* to wait, or from how many
drains you've made. One agent did, and narrated "roughly 20 minutes in Apple's
queue" ninety seconds into a release. Quote `elapsed_secs`, or say nothing
about timing.

### Oversized windows keep the tail

The background task registry accounts for bytes discarded before a drain.
The drain adds its own truncation to that count.

A drain is capped at 100 KB per stream. When a window exceeds it, you get the
**most recent** bytes behind a leading marker. It opens `[truncated`, then a
dash, then `N earlier bytes dropped, showing the most recent M of T total]`
verbatim. So the
failure at the end of a build log is never dropped.

`N` is the whole gap, not only the part the drain trimmed. A task that emits
more than ~2 MB on one stream between two drains outruns the engine's buffer,
and `N` counts those bytes too. So a chatty task drained on a long `wait_secs`
can lose middle output, and the marker tells you. If you need all of it, have
the task `tee` to a file and `read_file` that.

## Deciding whether a background task succeeded

`bash_output` returns three status fields. **Read `status`**: it is the
one-line human phrase, the same one the completion summary uses, so the two
never disagree.

| Field | Meaning |
|---|---|
| `exit_code` | The normal exit status, and **only** that. `null` whenever there wasn't one. |
| `signal` | The Unix signal that killed the **shell Lucidos spawned**, if one did. A watchdog timeout or `bash_kill` gives `15` (SIGTERM), or `9` if the shell ignored SIGTERM through the 3 s grace. `null` otherwise, including when a signal killed a stage *inside* your pipeline, which arrives as an `exit_code` of `128 + signum`. |
| `status` | Rendered phrase: `"exit code 101"`, `"killed by SIGKILL (signal 9)"`, `"exit code 141 (probable SIGPIPE)"`, or `"exit code unknown"`. `null` while the task is still running. |

The success test is **`exit_code == 0`**, nothing weaker:

- `exit_code: null` is **never** success. The child died on a signal (see
  `signal`), or the engine got no status at all. Both are failures.
- A signal death is not an exit code. A task killed by SIGKILL reports
  `exit_code: null, signal: 9`, never `0`, `137` or `-1`.
- `timed_out: true` (watchdog) and `killed: true` (`bash_kill`) mean the engine
  ended the task. Both usually carry `signal: 15`. A command that traps SIGTERM
  and exits on its own carries that exit code instead, and the flag still says
  who ended it.
- `abandoned: true` means the engine STOPPED while the task ran. Nothing
  cancelled the work, and no status was ever reaped, so `exit_code` and `signal`
  are `null` and `status` reads `"exit code unknown"`. **`abandoned` overrides
  the rule above**: this unknown status is an interruption, not a failure.
  Report the run as interrupted, never as failed and never as done. Before
  starting the same work again, check it is not still running.
- While the task runs, every one of these is `null` / absent. Absence of a
  status is not a passing status.

**A failing pipeline stage is never masked by a later succeeding one.** The
engine runs commands under `bash -o pipefail`, so `pytest … | tee run.log`
reports pytest's status, not `tee`'s `0`. You do NOT need a sidecar file for
the exit code: `exit_code` is trustworthy on its own.
A foreground `run_bash` call with a non-zero exit records a failed tool result,
even when stdout contains data. Ordinary non-zero exits record
`failure_kind: "routine"` while keeping `[tool_outcome: error]` for the model;
timeouts and folder-sandbox refusals record `failure_kind: "actionable"`.

If a script calls `lucidos spawn-thread` without coding-agent permission, the CLI reports a refusal before creating a thread. See `system-knowhow/triggers/grouping-triggers.md` under "Coding-agent grant".

`pipefail` reports the **rightmost failing** stage, and `0` only when every
stage succeeded. So `sh -c 'exit 42' | sh -c 'exit 7'` reports `7`, not `42`.
It tells you *that* a pipeline failed. To learn *which* of several stages
failed, run them as separate commands.

A producer whose consumer closes the pipe early (`yes | head -1`,
`long_output | head -20`) dies of SIGPIPE, and the pipeline reports it. It
arrives as `exit_code: 141, status: "exit code 141 (probable SIGPIPE)"`,
**not** as `signal: 13` (see the `signal` row above). That is a real non-zero
status, not an engine bug. To ignore it, terminate the pipeline yourself, for
example `{ long_output || true; } | head -20`.

Some waits are unbounded: a 30-minute backtest, an all-night sweep, a download
you can't size. When several `wait_secs=120` drains show no end in sight
(judge by `elapsed_secs`, not call count), stop draining. **`await_event` on `BackgroundBashCompleted`, with a `condition` on the `task_id`**, then end the turn. A finished background task persists that event, so the subscription costs nothing and re-opens the thread when the task ends. Prose like "I'll report when it finishes" cannot wake you.

Do **not** use a one-option `ask_user_question` to get resumed instead. That makes the human your scheduler, lights the Blocked badge, and blocks Apply until they tap. The one-option *wake question* is only for an unbounded wait with **no** Lucidos event to subscribe to.

## The command guard (dangerous commands are gated)

Some commands are refused even when the command guard is off, and no grant covers
them. They are the *Catastrophic* lane below. Reading the local token or the shared
Postgres password is a secret read, which grants also cannot cover.

A command that holds a delete word and the full path of a registered workspace
offers only **Allow once** and **Deny**. So does one that drops the database of a
registered workspace, and one that holds a delete word and exactly `/`, `~` or
`$HOME`. A file or folder below the home folder does not count. The card names what
may be deleted, even with the command guard off.
Triggers, coding-agent background tasks and MCP launches refuse such a command.

That check is small on purpose: it follows no variable, folder change or script.
The OS agent sandbox is what protects workspaces. It keeps every other registered
workspace read-only, and Lucidos repairs a wipe of your own. What the sandbox
hides and what fails inside it: the `agent-sandbox` knowhow. That covers shell
startup files and user services, which no command or background task can change.

Coding-agent permission checks and background tasks apply the same two checks.
Each shell or Python call classifies and executes with the same sandbox snapshot,
including background calls. Secret roots follow that snapshot's policy.

Agents may report cleanup candidates. Deleting a protected workspace needs a paired
device and its exact typed name. A harness may delete only an ephemeral entry
whose registration minted its owner token.

While the command guard is on, which is the default, every `run_bash` / `run_bash_background` / `run_python` / `run_python_background` call is checked before it runs. A fast static pass settles the obvious cases (catastrophic vs. obviously-safe). A cheap LLM **judge** classifies everything in between. The lanes:

- **Catastrophic → refused.** These are **refused without running**, with a failed tool result explaining why:
  - recursive deletion of the filesystem root or home directory (`rm -rf /`, `rm -rf ~`);
  - fork bombs;
  - formatting or overwriting a raw block device (`mkfs`, `dd of=/dev/…`, `> /dev/sd…`).

  Don't retry a refused command; pick a different, safe approach.
- **Irreversible real-world side-effect or out-of-workspace destruction → asks the user.** This covers a command that looks like it:
  - sends mail, or makes a mutating HTTP request (`curl -X POST …`, a data upload);
  - runs a cloud-service mutation (`gh`/`aws`/`gcloud`), or spends money;
  - does the same from Python (`requests.post(…)`, `smtplib`);
  - **deletes/overwrites files outside the workspace**.

  Such a command **pauses and shows the user a permission card**, and the thread waits like `ask_user_question`. If the user allows, the command runs. If they deny (or pick "Allow for this thread" / "Always allow" for similar commands), a tool result tells you the outcome. A denied command was NOT run. Don't retry it: explain what you intended, or choose a side-effect-free alternative.
- **In-workspace deletion/overwrite → runs, after a safety copy.** Destroying files *inside* the workspace (`rm -rf data/tmp`, clobbering `data/artifacts/x`) is recoverable, so the guard doesn't prompt. It copies the workspace onto a git ref, then runs the command. The tool result names the ref and the command that restores a path. See [Bring back a deleted file](#bring-back-a-deleted-file).

A trigger's irreversible command runs when the trigger's program grant covers it. If the guard can offer a covering grant, an intent run pauses on a permission request in its own thread. A notification links it. Allow once or Always allow carries the run on, and Don't allow ends it. A script run fails instead, and its request offers to grant the program and run again.

When the command judge fails, the guard still requires permission or blocks the run.
The permission card or trigger failure notification gives a reason and a **Change judge model** action.
Changing the model does not approve or rerun the command.
A trigger command with a Postgres password in its URL gets no Allow once, so its run fails instead.
Name the database variable rather than writing the password.

A Bash program grant can cover a command that starts with a proven move into the workspace, such as `cd data`. The guard checks the tool's launch environment and the directory on disk. An unproven move or a command that needs several grants may fail without a card. Read the refusal before telling the owner what happened.

On either card, Always deny ends the run and saves a *trigger deny*. Later runs that need the program then end at once, with no card. The upgrade review asks the owner to allow scopes from recorded runs. See `system-knowhow/triggers/grouping-triggers.md` § Program grants.

**An MCP server's start command is checked too.** The guard reads an MCP server setup (`mcp` tool, `setup`) as the command line the server spawns. A server reruns that command on every start, so a dangerous one asks rather than running after a safety copy. With the guard on, an `enable` or `start` of an unapproved registered server asks too. The guard judges that line with env values masked.

Each yes is remembered for that exact line, so the same server never asks twice. A changed command, argument or env value asks again. `lucidos mcp start` from a shell approves nothing, so an unapproved line is still refused. `mcp(action="list")` shows each server's line, whether it is approved, and the static check's verdict.

The guard is deliberately narrow. These all run with no prompt: reads anywhere on the machine (outside the workspace too, by design), a plain `curl https://…` GET, writes under `data/`, and redirects to `/dev/null`. An in-workspace deletion runs after the safety copy described above.

The fast path checks Python imports against a computation allowlist. Code with an unlisted import, or a tool call that installs packages, goes to the judge. The guard can still prove a literal `subprocess` call by checking the shell command it runs.

For Git, the fast path checks global options against an allowlist and recognizes `reflog show`, `reflog exists` and a bare or option-first `git reflog` as reads. An unknown global option or any other reflog form goes to the judge. The guard also checks abbreviated long options that can write output or launch a program.

A trigger subprocess under native write confinement can also need a folder grant. It asks the same way: an intent run pauses on the request, and a script run fails with it.
Lucidos uses absolute paths from failed subprocess diagnostics or the macOS Seatbelt log as evidence.
It asks only when Lucidos itself can write that folder, so a read, privacy or Unix permission refusal gets no request.
The failure keeps the subprocess output, and a command that succeeds never fails over a logged refusal.
Some refusals have no evidence the engine can attribute to that run.

A workspace can turn the guard off. Its other checks then stop, but the catastrophic refusals remain on. The secret-read gate remains on only where the sandbox cannot enforce the private storage boundary.

A gated command on a trigger fails the run. The failure text ends with a `Decision trace:` line. It names the deciding layer, the static evidence and the judge's distribution, and never the command text.

**With the judge off, the static pass decides alone.** In chat it asks about shapes it cannot prove safe, such as command substitutions, path-qualified heads, and preambles that can inject code. It also asks about Python that installs packages, shells out, or uses a network or mail library.

An unknown head such as `cargo build` can still run. An in-workspace deletion still runs after a safety copy unless the same command holds one of those ambiguous shapes.

### Bring back a deleted file

The guard keeps each safety copy for 30 days, on a git ref in the workspace repository. The user has no button for it, so restore on request.

1. **Find the copy.** The tool result of the deleting command names its ref. From another thread, list every copy with its date, thread and tool:

   ```bash
   git log --no-walk --glob='refs/lucidos/command-checkpoints/*' --format='%S %cI %s'
   ```

   Pick the copy taken just before the deletion. Check it with `git ls-tree -r --name-only <ref> -- <path>`.
2. **Compare first.** If the path exists now, read the saved version with `git show <ref>:<path>`. Ask the user before you replace the current file.
3. **Restore, from the workspace root.** This works for a file or a folder. `--overlay` keeps files that were added to the folder later. `--literal-pathspecs` stops a name like `report[1].csv` from also matching `report1.csv`. Quote a path that holds spaces or brackets.

   ```bash
   git --literal-pathspecs restore --overlay --source=<ref> --worktree -- <path>
   ```

4. **Say what you restored.**

**A copy has limits.** It holds no git-ignored file and nothing outside the workspace. It does not exist when the tool result says that no copy could be saved, or when the command guard is off. Then say that you have no copy.

**A wipe of the whole workspace needs no restore from you.** When a command leaves the git history, all files or all uploads gone or empty, Lucidos puts them back. See `system-knowhow/agent-sandbox.md` § A wipe of your own workspace.
