---
name: Lucidos CLI (lucidos), Subcommands (continued)
description: Part of Lucidos CLI (lucidos). Its index lists the sections it covers.
---

One part of `system-knowhow/lucidos-cli`, which lists every part.

## Subcommands (continued)

### `lucidos changes apply <change-id>`

Apply a pending *change* (a coding-agent-proposed branch waiting on the Apply button). Wraps `POST /api/v1/changes/<id>/apply` and echoes the engine's typed apply-result JSON to stdout. Get the id from `lucidos changes list` (`.pending[].id`).

```bash
$ lucidos changes apply fbcc4a3a-2c14-4d5b-8d1a-9e84d4c9d4ec
{"status":"applied","change_id":"fbcc4a3a-...","thread_id":"1c1c34ef-...","message":"Change applied.","restart_required":false,"applied_commit":"9b1a...","previous_commit":"2a3b...","commits_applied":3,"files_changed":5}
```

The result also reports `version_build`: `started` (started or joined), `deferred` (waiting for active coding threads), or `none`. With `deferred`, `deferred_coding_threads` gives the count, and `message` says the new version waits for those threads to finish. The change is still applied. **Build now** overrides the hold; otherwise it starts after the threads finish. Older engines can omit these fields.

> **In-thread agent:** the chat Lucidos Agent has the `changes(action="apply")` LLM tool. It runs the same apply pipeline **in-process**. It stamps the apply as the agent, linked to the applying thread, so the route popover never mislabels it as "You". Use `changes(action="apply")` from a chat or trigger thread. Use this CLI from a `script:`-typed trigger or a bash or Python subprocess, which cannot call the in-process tool.

> **Both refusals below reach the LLM tool too.** `changes(action="apply")` asks the same gate this CLI's route asks (ADR 0233). A thread that has not settled, or a change with no files left, is refused there as well. The tool error names the way forward. It offers `changes(action="apply_when_settled")` for a *settling thread* or one parked on a question.

> **Applying work that has not finished:** `changes(action="apply_when_settled")` arms one eligible thread, even a coding-agent thread with no proposal yet. `changes(action="apply_as_they_settle")` applies ready changes and newly arms only *settling threads*. The sweep has no CLI form. Both use the same *standing apply* as the UI.

> **Only a proposal lands.** Once armed, it waits through a question, an event wait, a failed or cut-off turn, and a recoverable `ProposalWithheld`, such as missing hardening. It fires only when the thread settles with a ready change. An arm bound to a terminal change ends instead of moving to a later change. Do not re-arm a thread just to apply work that already landed.

> **Neither reaches a repo Lucidos does not apply into.** An *external-repo coding-agent thread* proposes no *change* at all, so `changes(action="apply_when_settled")` refuses one and the `changes(action="apply_as_they_settle")` sweep passes it over. That work is reviewed and pushed from the repo itself.

> **Taking one back:** `changes(action="cancel_standing_apply")` is the off for both. With a `thread_id` it cancels that thread's instruction. Without one it cancels every standing apply in the workspace. The Changes panel's Not finished toggle cancels only the changes it lists. It stops future applies only: a change already merging or hardening keeps going, and nothing already applied is reverted. Cancelling a running Apply All batch is a different action.

> **Setting a change aside:** `set_aside` keeps a pending change for later, out of Review and Apply All, and lets its thread be archived. On a live thread it also puts the thread on *hold*, so the change lists under On hold and Resume returns it. `bring_back` returns it to pending. Neither loses the branch. `set_aside` is refused where Discard is, and `apply` refuses a set-aside change until it is brought back. LLM-only, with no CLI form.

> **Bringing back unfinished work:** an incomplete set-aside row, such as one the archive net filed, never returns to pending. `bring_back` withdraws it and decides again, and proposes under a fresh id only if the last turn finished.

> **All six ask the same authority question the CLI does.** Applying a change from your own subtree needs nothing. Anything wider is the *workspace owner*'s, and the tool returns the refusal above rather than applying. `changes(action="apply_as_they_settle")` is always wider, since the sweep reaches every thread in the workspace, and so is a `changes(action="cancel_standing_apply")` naming no thread.

The response carries:

| Field | Meaning |
|---|---|
| `status` | `applied`, `noop`, `hardening`, `conflict` or `queued` (see `docs/apply-change-api.md` for the full table). `queued` means the *landing lane* holds a Lucidos-source change, and `ChangeApplied` follows when it lands. |
| `applied_commit` | 40-char SHA on `main` AFTER the merge (present on `applied` and idempotent `noop`) |
| `previous_commit` | 40-char SHA on `main` BEFORE the merge |
| `commits_applied` | Number of commits added to `main` (0 for `noop`) |
| `restart_required` | `true` when the change needs a new engine version. Apply never restarts Lucidos: it builds the new version in the background, and the user taps "Switch to new version" to restart onto it. Never tell them an apply restarts Lucidos. |
| `conflict_thread_id` / `review_thread_id` | Thread to focus when `status` is `conflict` / `hardening` |

The CLI prints the JSON verbatim on stdout. It exits non-zero on a transport error or a 4xx, with the engine's error body on stderr, like `lucidos proxy --fail`.

Two 409s are refusals rather than errors, and both name the resolution:

- The change's thread is still working: wait for it to idle.
- The change has **no file changes left** (`file_count` is 0). Its branch's commits cancelled out, so there is nothing to merge: discard it with the Discard button. A script applying changes treats a zero-`file_count` entry in `lucidos changes list` as "nothing to apply", not a change to retry.

A 403 is the third refusal, about authority rather than state. Applying a change acts on the thread that proposed it, so a change from your own subtree needs nothing. A change from anywhere else is the *workspace owner*'s to apply. You may apply it only with their standing instruction: a turn they opened, or a trigger firing they authorized. Discard answers the same way. The body names both shapes, so read it rather than retrying.

#### Why the CLI and not hand-rolled urllib / curl

A hand-rolled request gets two things wrong that the script cannot see. And the
rule at the top of this file forbids raw HTTP to the engine at all.

**It loses your identity.** The CLI forwards the subprocess-origin header
(`x-lucidos-agent-origin-token`). The engine reads it to stamp the
`ChangeApplied` event as `Api { mode: Agent, source_thread_id }`. The token is
*thread-bound*: the engine mints one per spawn and reads the spawning thread off
the token, so the popover links back to the thread that acted. Without it the
engine sees an unattributed API client.

Your agent action is recorded as an
anonymous one, and on the chat path it is refused outright. A `run_python` block
calling `urllib.request.urlopen(".../api/v1/changes/<id>/apply")` hits this,
because urllib does not read the env var.

An origin token lasts for one engine boot. The shared mutation identity gate
returns 401 with `reason: "origin_token_stale"` when an origin-token header
is present but no identity resolves. The message names a possible engine
restart and asks you to run the work again. Unknown tokens get the same
refusal; the engine cannot prove that a token came from an earlier boot.

The CLI prints the server body unchanged. There is no token refresh path.

With no credential presented, the existing 401 message still lists the four
credentials.

**It can reach the wrong engine.** The CLI resolves this workspace's engine and
asserts its workspace, so a wrong port comes back as a 409 naming the right
one. A hand-built `https://localhost:<port>/...` asserts nothing, and whichever
engine holds that port serves it in full.

```python
# WRONG: unattributed, and aimed at a port you guessed
import ssl, urllib.request as r
ctx = ssl._create_unverified_context()  # self-signed cert
r.urlopen(r.Request(f"https://localhost:{port}/api/v1/changes/{cid}/apply", method="POST"), context=ctx)

# RIGHT: the CLI forwards the headers and resolves the engine, so the UI says
# "Lucidos Agent" with the source thread linked
import subprocess
subprocess.run(["lucidos", "changes", "apply", cid], check=True)
```

The same rule applies to bash:

```bash
# WRONG: bare curl from inside a run_bash tool
curl -k -X POST "https://localhost:$LUCIDOS_API_PORT/api/v1/changes/$CID/apply"

# RIGHT: the CLI handles the headers and the target
lucidos changes apply "$CID"
```

**If there is no CLI subcommand for what you want, that is the answer.** Do not
substitute raw HTTP (see the top of this file). Only test harnesses and
external tools that cannot shell out speak to `/api/v1` directly, and neither is
an agent working around a refusal.

If you need the underlying URL for an operation the CLI covers, use
`$LUCIDOS_API_BASE_URL`, never one built from `$LUCIDOS_API_PORT`. See
§ "Workspace resolution" for why. See `docs/apply-change-api.md` for the apply
response shape and the full workflow.

### `lucidos changes arm-standing-apply <thread-id>`

Arm *standing apply* for one eligible thread in the current workspace.
The command uses the same Apply authority gate as the UI.

### `lucidos changes discard | set-aside | bring-back | revert <change-id>`

Act on one change, as its buttons do. `discard` throws the pending work away.
`set-aside` moves it out of the pending list and keeps its work, and
`bring-back` returns it. `revert` undoes an applied change with a new commit.
Each prints the engine's JSON reply. Add `--workspace <name>` to act in a
workspace you created (`system-knowhow/lucidos-cli/waiting-through-an-engine-restart.md` § Acting in a workspace you created).

### `lucidos changes apply-all | discard-all`

Apply every pending change whose thread has settled, or discard every pending
change. Each prints the engine's JSON reply and takes `--workspace <name>` the
same way.

### `lucidos db query | exec --sql <statement> --workspace <name>`

Run one SQL statement in a workspace you created, as its agent role. `query`
is read-only and prints at most 1000 rows. `exec` commits and prints
`rows_affected`. In your own workspace use `psql "$LUCIDOS_DATABASE_URL"`
instead. Details: `system-knowhow/lucidos-cli/waiting-through-an-engine-restart.md` § Acting in a workspace you created.

### `lucidos landing`

Read the *landing setting* for the current workspace.

### `lucidos landing setting`

Prints `here` if the workspace is a *lander*, or `another-host` if it hands
queued Lucidos-source changes to the lander through `origin`. A machine-made
workspace prints `another-host` whatever it stores. To change the setting,
use **Settings → Coding Agents**.

### Reading the Software Factory main check

From the source checkout, run `python3 scripts/main-check-factory/status.py --json`
against the workspace running the Factory trigger. From a host shell, set
`LUCIDOS_WORKSPACE` to that workspace. It reads the live range, findings, and
repair owner. If the Factory reports the same failure on `main`, its fix
thread owns it. Continue the repair from that thread. A landed repair or a
newer pass closes red.

`/harden` uses the [Factory coverage probe](../../scripts/main-check-factory/README.md).
Local coverage requires a matching, scheduled, unpaused, owner-authorized
trigger and successful preflight. Without it, the landing setting can
specify `another-host`; otherwise `/harden` runs the full round.

### `lucidos hardened mark [--tier fast|full] [--review-cycle LABEL]` / `query` / `sha` / `tier` / `expected-tier` / `base` / `reviewed-heads`

The hardening marker records the exact commit and tier of a `/harden` run on a Lucidos-source coding-agent branch.
Every subcommand resolves the repository and branch from `$PWD`'s Git worktree.
They wrap `POST /api/v1/internal/mark-hardened`, `GET /api/v1/internal/hardened-state` and `GET /api/v1/internal/reviewed-heads`.
Run `mark` from a Lucidos-spawned process or a shell on the machine holding the machine-local token.
The engine refuses anyone else with 403, including a request through the gateway.

```bash
lucidos hardened mark              # /harden Phase 5: record HEAD as hardened, full tier
lucidos hardened mark --tier fast  # legacy integrated hardening only
lucidos hardened query             # FRESH (HEAD matches), STALE (commits since), MISSING, or NOT_NEEDED
lucidos hardened sha               # the recorded SHA, fresh or stale; exit 1 with no marker
lucidos hardened tier              # the recorded tier, fast or full; exit 1 with no marker
lucidos hardened expected-tier     # marker tier expected here: fast or full
lucidos hardened base              # diff base ref: fork_sha when branched from a parent branch, else main
lucidos hardened reviewed-heads    # certified child ranges (<fork_sha>..<head_sha>) and bare heads, one per line
```

**A fast marker counts only for an integrated sub-thread.** The engine refuses `--tier fast` on any other branch with a 409, since it would not count there. A full marker counts everywhere. `query` answers for the tier the branch needs, so a fast marker on a branch that needs the full run reads `MISSING`. A branch that lands implementation plans only reads `NOT_NEEDED` in place of `STALE` or `MISSING`: Apply never hardens it, so `/harden` stops there.

Run from a coding-agent session, `mark` also stops every background task the thread still has running, since this hardening supersedes it. Their completions will not re-open the thread (ADR 0369). It then prints what it stopped, and every wait still live on the thread:

```text
Hardening recorded: my-branch 1a2b3c4d5e6f
Stopped background task 5f0c2e1a-… (make lint): this hardening supersedes it, and its completion will not re-open this thread.
Still waiting on: the release build to finish. Ending your turn leaves this thread waiting, and Apply stays withheld until that resolves. …
```

A wait still live means the session is not finished: say so, or stand it down with `lucidos event-waits cancel`. From your own shell, `mark` stops nothing.

`query` prints `FRESH`, `STALE`, `MISSING` or `NOT_NEEDED`, which `/harden` Phase 0 and the `pre-push.sh` hook compare literally. `sha` reports the recorded marker, not the base for the next review. Use `coverage` for that base. Apply consumes the marker, so a freshly applied branch reads `MISSING`.

### `lucidos hardened coverage [--review-cycle LABEL]`

`GET /api/v1/internal/review-coverage` checks independent review of HEAD without writing a marker.
It prints JSON with `state` (`covered`, `uncovered` or `unknown`), `head_sha`, `covered_head`, `reason` and `links`.
Only verdict links carry an `event_id`. A covered commit need not have any verdict links.
`covered_head` is the newest covered commit on the first-parent chain, or `null` without one.

`coverage` uses the expected tier. For an integrated sub-thread, a fast marker can cover just the range from its recorded fork.
A full marker must also cover the parent's work before that fork.

Both `coverage` and `mark` default to the `harden` cycle. Pass the same `--review-cycle` to both for another repository's certifying cycle. Plan reviews never count.

`mark` requires coverage at both tiers, including from a local shell. It refuses with HTTP 409 in either case:

- `review-coverage-missing`: request independent review from `covered_head` to HEAD. Without a base, review the full branch.
- `review-coverage-unknown`: the engine could not verify the history or evidence. Resolve the failed probe before retrying.

### `lucidos integration mode` / `check-start` / `ready --attempt-id <ID> --head-sha <SHA>`

An integrated sub-thread starts an attempt before running its targeted checks. `check-start` prints the attempt ID. After all checks pass on the same clean commit, `ready` records that exact SHA for the parent. The thread needs a satisfying plan marker and an owed hand-up on its tracked branch. A newer attempt or a new instruction invalidates the older pass, even on the same SHA.

`mode` selects the repository flow for the current branch: `hand-up`, `standalone`, or `legacy` when the installed engine does not support integration checks. The check commands only act on the authenticated calling thread. They never record a hardening marker or authorize Apply.

### `lucidos planned start [--kind design|implementation]`

`lucidos planned start --kind design|implementation` records `PlanStarted` on the calling thread before writing the plan. The default kind is `implementation`. It grants no edit permission and requires a Lucidos-spawned thread. Repeating the same active start is idempotent, including concurrent requests; a kind switch or an intervening approval or landing begins a new stage.

