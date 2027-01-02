---
name: Agent sandbox, Confinement tests
description: Part of Agent sandbox. Its index lists the sections it covers.
---

One part of `system-knowhow/agent-sandbox`, which lists every part.

## Confinement tests

The confinement tests apply the real sandbox to prove what it denies. These
cover the sandbox crate, engine sandbox wiring, Python and the real-Chrome
browser tests. Chrome applies its own renderer seatbelt, which cannot nest
inside the agent's. The Chrome tests remain no-ops on hosts without Chrome.
The tests of the compile server need `sccache` and fail without it.

Sandbox probes fail when confinement cannot apply, and never skip. The ordinary
suites leave these tests out (`#[ignore]`). Only
`./scripts/confinement-tests.sh` runs them.

One test replays the commands that once had to be refused as text, about 3,700
deletes and moves of a workspace. Each runs for real in throwaway folders. The
script fails when that replay ran fewer commands than its list holds.

Hardening never refuses to start because a seatbelt cannot nest. Diffs reaching
the browser runtime select the confinement suite, just like sandbox wiring.

Outside a sandbox the tests run in place. On Linux a failed sandbox probe
routes them to a GitHub Linux runner through e2e GitHub mode. A local failure
stays a failure. `--commit SHA` pins the runner leg, as `/harden` does.

Inside a sandboxed coding-agent session the script asks the engine through
`lucidos confinement-tests run`. On macOS a seatbelt cannot nest. On Linux the
session's supervisor would answer for the one that the tests start. The engine
then runs the script outside the sandbox, in the thread's worktree. It runs
nothing else there.

That run needs the owner's `run-confinement-tests` permission. Without one
the engine raises a card: *Allow once*, *Always allow* or *Don't allow*. The run
executes the branch's code with no sandbox, so it can read Lucidos's secrets.
Only the owner can grant it. ADR 0690.

- `/harden` runs them as the `confinement` suite and never raises the card.
  With no grant the suite fails with exit 75: the tests did not run.
- Then run `lucidos confinement-tests run` in the foreground. It holds the
  card open until the owner answers.
- *Allow once* covers that one run. Commit first. The engine records the run
  with the commit it ran at. If it passed and the worktree is still clean at
  that commit, the harden retry round answers `passed` and exits 0. A new
  commit, an uncommitted edit or a later failing run voids that.
- An engine that itself runs inside a sandbox refuses the run, and so does a
  thread with no live coding-agent session. Neither raises a card.
- When GitHub mode is unavailable or produces no verdict, the Linux route
  exits 75 with the reason. It never skips.
- `--here` never leaves the host. The runner uses it, so a runner without
  Landlock fails with 75 rather than recursing.
