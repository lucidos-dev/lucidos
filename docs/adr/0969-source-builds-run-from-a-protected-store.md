# 0969: Source installs build and run from a store that agents cannot write

- **Status**: Accepted
- **Date**: 2026-12-29
- **Amends**: [0063: Launch binaries live outside cargo's target dir](0063-launch-binaries-live-outside-cargo-target.md).
  The owner's stack now takes them from the store's tree.
- **Amends**: [0645: Agent subprocesses run in an OS sandbox](0645-agent-subprocesses-run-in-an-os-sandbox.md).
  The policy also names installed programs.
- **Amends**: [0668: An engine build compiles a pinned snapshot](0668-engine-build-compiles-a-pinned-snapshot.md).
  A launch tree remains only for builds in place.

## Context

ADR 0645 confines an agent's processes. The engine and the gateway stay outside.
On a source install both ran files of the main checkout, which agents can write.
That covered build scripts, launch binaries and a helper on a 10 second timer.
The served `dist/` counts too, because the owner's browser runs it.

The plan, with what was proven and how, is
`docs/plans/2026-12-29-source-builds-run-from-a-protected-store.md`.

## Decision

Each checkout gets a *source store* in `~/.lucidos/private/source-builds/<id>/`,
which the sandbox hides from agents. The owner's stack builds and runs there.

- **A build compiles only *trusted main*.** A commit becomes trusted in three
  ways. The store reproduces the landing itself, `main` follows the confirmed
  origin, or the owner confirms that exact commit.
- **Any other commit of `main` waits.** The app offers **Trust and build** to a
  paired device, and a launch asks in the terminal. An agent's token gets a 403.
- **A launch may build uncommitted work.** The owner sees a fixed snapshot of it
  and answers once. A later edit waits for the next launch.
- **The sandbox policy names installed programs.** Each headless `runtime/` is
  read-only for agents, at any prefix that recorded itself.
- **No program loads a `.env` file.** The lookup walked up from the working
  folder, through folders that agents can write. One line there could make the
  engine's own scripts run an agent's code.

## Rationale

- **The checkout cannot be made read-only.** Worktree commits and Apply write its
  `.git`. So the trusted copy has to be another folder.
- **A commit id proves nothing by itself.** Hooks, merge drivers and objects of
  the checkout are agent-writable. The store therefore imports objects under
  `index-pack --strict` and merges again with its own drivers.
- **A difference asks, it never fails the Apply.** An agent that resolves a
  conflict is normal work. The owner confirms that result once more.
- **No compiler daemon.** An sccache client trusts whatever listens on a local
  port, and an agent can listen there. The store's warm `target/` takes its place.

## Consequences

### Landing and trust

- The engine records an announced move before `main` changes and settles after it.
  A push that failed or lost its answer keeps the record. A restart in between
  runs the same check again.
- The engine also records each push of its own to origin's `main`, before the push
  and with what origin had. Origin then vouches only for commits it had without
  that push. A push that the store cannot record does not happen.
- Origin still vouches for a commit that another host, the owner, or an agent
  with push rights sent there. The store cannot tell who pushed it.
- Revert uses the store's own merge as proof, through its own-checkout route.
- Merge drivers and `.gitattributes` come from trusted `main`. They run only the
  workspace's *pinned CLI*. With no pin, merges stay plain text and more landings
  wait for the owner.
- An origin over plain http, `git://` or a local path is never followed. One that
  needs a credential helper or an SSH alias still updates `main`, and its commits
  wait for the owner.
- In a trial over 25 recent merges, 7 would have asked. Some of the 25 may be
  merges inside one landing, so the real share can differ.
- **Trust and build** confirms the listed commit, also when `main` moved on. It
  never moves trust back to an older one. The act emits `MainTrusted`.
- A click trusts only the commit that the owner had in view. A review that
  replaced it meanwhile needs a look at the build log first.
- A `main` that went back behind the running engine offers the relaunch command
  instead. A switch only moves forward, so a click would do nothing.
- A confirmation in a terminal emits no event, since no engine takes part.

### Builds and launches

- Uncommitted work becomes a commit with a fixed author and the date of `HEAD`.
  The same edits then give the same id and compile nothing.
- Cargo starts in `/`, with the tree's own config and a `HOME` in the store. npm
  reads a store config. A mirror set in the home folder no longer applies.
- Only an owner launch with `-b` copies the Rust toolchain. A landed Rust version
  bump fails the background build and asks for a relaunch.
- The protected build environment lives in a subshell only. An engine never
  starts with it, because agents inherit theirs.
- A store build takes the `lucidos` CLI from the store alone.
- A build helper starts in its own tree, never in the workspace. Python and other
  interpreters load modules from the folder they start in.
- A launch without `-b` starts only a published build. Cargo's output in the
  store passed no preflight.
- The e2e harness, an agent worktree's build and the upgrade build run in place.
  No environment variable can claim that for another stack.

### Frontend

- One folder per commit, never changed after its publish. A finished engine build
  stays staged until a frontend that fits it exists.
- A frontend whose generated files need a new engine waits for that build. It
  never compiles the engine on its own.
- Each published frontend carries the SDK scripts of its commit, and the engine
  serves those. The frontend tree may already hold a later commit.
- At boot, an engine serves the best frontend known to fit it. When git gives no
  answer, it keeps the one that the same engine commit last served there. A first
  start after a switch has none, so it serves the newest until git answers.
- Saving a file in the main checkout no longer rebuilds the served app. Relaunch,
  or use a thread's *frontend preview*.
- `node_modules` is copied out to the checkout, never hard linked. A link would
  let an agent write the store's copy.

### Messages

- The relaunch, the review and the failed source check reuse the build failure
  toast. They win over an ordinary build failure, since the waiting commit can be
  its fix. **Switch to new version** still works beside a review.

### Still open

- Tools an agent can overwrite, such as Homebrew or nvm, and shell startup files.
- The service files of a headless install, new services, and the user service
  manager itself. One thread plans these together with the startup files.
- A command typed in the checkout, and the first copy of the toolchain.
- Agents that started before the update keep their old policy.
- `/Applications/Lucidos.app` was not tested. Its own engine's policy names it.

## Alternatives considered

- **Run the build steps in the agent sandbox.** The engine would still run the
  binary and serve the frontend that planted source produced.
- **Make the checkout read-only for agents.** Commits and Apply need its `.git`.
- **Ask before each build.** It stops automatic builds, and does nothing about
  the timer, the launch binary or a change the owner cannot see.
- **Run agents as another OS user.** It needs privileges that a one-click install
  does not have (ADR 0645).
- **Keep `.env`, but only from a protected folder.** Settings and the shell
  environment already cover it.
