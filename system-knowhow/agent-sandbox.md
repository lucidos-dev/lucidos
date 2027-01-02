---
name: Agent sandbox
description: What the sandbox blocks. Load on "Permission denied" or "Operation not permitted", a refused spawn, a failed `sandbox-exec` or "am I sandboxed". Load before editing `~/.zshrc` or a user service.
---

# Agent sandbox

Every process an agent steers runs in an OS sandbox (ADR 0645). That covers
your own `run_bash` and `run_python`, scripts, triggers, coding agents,
background tasks, MCP servers and the frontend preview. macOS uses a seatbelt profile, and Linux
uses Landlock. Child processes inherit it, and nothing inside can lift it.

A permission error on a path below is the sandbox working, not a bug to work
around. Pick another route, or tell the user what you cannot do.

Coding agents use `"$TMPDIR"` for scratch, including helper scripts and background tasks. The directory is private to the thread. Do not write to `/tmp` or `/var/tmp`, even through links. No approval can lift this rule. Use artifacts for results that must survive the session.

Under enforced Seatbelt, or Landlock ABI 3 or later, trigger subprocesses write only in
the workspace, OS temp roots, `/dev` and current folder grants.
Existing protections inside those roots still apply. See `system-knowhow/triggers/grouping-triggers.md` § Program grants
for the permission request, and `system-knowhow/agent-sandbox/only-on-linux.md` § Only on Linux
for the read-only mounts.
A trigger script that hides a refused write and still exits 0 also gets that request.
Lucidos finds the folder in the script's output, or on macOS in the Seatbelt log.

## Is this process sandboxed?

Read `LUCIDOS_AGENT_SANDBOXED` inside the process you are checking:

```sh
printenv LUCIDOS_AGENT_SANDBOXED
```

A value of `1` marks a Lucidos sandbox, including one inherited from an outer engine.
An absent marker alone does not prove that no other sandbox applies.
Disposable packaged tests preserve this supplied marker through their cleared
launch environments so the nested engine recognizes its inherited sandbox.

The engine caches its own availability probe until the process ends.
To test enforcement for the current process, try creating a file directly inside the workspace's
`.lucidos/` folder. Use the actual workspace root, not a repository or worktree root:

```sh
probe="$(mktemp "<workspace>/.lucidos/sandbox-probe.XXXXXXXX")" && rm -- "$probe"
```

Replace `<workspace>` with that workspace's path.
Inside the sandbox, creation must fail with a permission error.
Use an existing `.lucidos/` folder; a missing folder proves nothing.
The probe avoids the writable subpaths listed below.
If it succeeds, it removes only the file it just created.
An inherited sandbox protects the outer engine's workspace, so probe that workspace.

A write into `$HOME` proves nothing about Lucidos sandbox enforcement:

| Process | Creating a new entry directly in `$HOME` |
|---|---|
| macOS seatbelt | Allowed, even inside the sandbox |
| Linux Landlock | Denied inside the sandbox |
| Codex exec protocol | Denied outside its writable roots |

New coding-agent sessions also record `SessionStarted.sandbox` in the event log.
It records the mode resolved for that spawn; older sessions have no field.
See `system-knowhow/thread-events.md` for its values.

The shared policy is defined in `crates/lucidos-store/src/core/agent_sandbox.rs`.

## What it denies, on both platforms

| Path | Inside the sandbox |
|---|---|
| `~/.lucidos/private/` | hidden: no read, no write, no listing of its contents |
| A private file an older release kept directly in `~/.lucidos/` (`local-token`, `secret-keys/`, `snapshots/`, `network.toml`, `run/`, `gateway/` and the rest) | hidden, the same way |
| The socket named by `LUCIDOS_DATABASE_URL` | connectable for gateway-managed bundled databases after disk and effective password checks; its folder stays hidden |
| Paths listed in Settings → Permissions → Private paths | hidden for newly started processes |
| Each gateway's data dir | hidden; only the active, verified legacy workspace can reopen inside it |
| `~/.lucidos/workspaces/` | outside private gateway data; normal workspace access rules apply |
| `~/.lucidos/claude-code/`, `~/.lucidos/codex/`, `~/.lucidos/pi/`, `~/.lucidos/copilot/` | read-only: agents can read and execute the managed binaries |
| `~/.lucidos/coding-agent-verdicts/` | read-only: agents can read cached signed verdicts, never overwrite or reset the serial floor |
| `~/.lucidos/pi/profiles/`, `~/.lucidos/copilot/profiles/` | hidden, except a session's own profile, which it can read but not write |
| `runtime/` of each headless install, at any prefix, and the folder or macOS bundle the running engine was installed in | read-only: agents can run the installed programs, never replace them |
| Every other workspace registered on this machine | read-only. See § Other workspaces |
| A workspace's `.lucidos/` | read-only |
| `~/.lucidos/compile-server/` | read-only: agents can run the sccache wrapper in it |
| The worktree a coding thread works in | writable for that thread and its background tasks |
| Every other folder in `.lucidos/worktrees/` | read-only. Chat, triggers and MCP servers can write no worktree. See § Worktrees of other threads |
| The active workspace's `.lucidos/pi-sessions`, `copilot-sessions`, `runtime`, `tmp`, `exhaust` and `staging` | writable; in another workspace only the folder around the active one is |
| Shell startup files, user services and other *start-up machinery* | read-only, missing files included. See § Start-up machinery |
| A workspace's `.lucidos/frontend-preview` | read-only for agents; writable only for the frontend preview process |

The legacy exception applies to subprocesses and in-process file tools. In-process
file writes also obey the policy's read-only rules, such as `.lucidos/`. The
exception never opens the whole gateway `workspaces/` folder or adjacent private
files. Configured private paths still take precedence. macOS allows only metadata
on the exact ancestors needed to resolve the reopened workspace path.

The file tools and the data API follow a link once, when they check the path. A
link swapped in after that check fails with an error that names it. Retry with
the real path. A link that stays inside its own `data/` tree still works. A
knowhow file, an intent or `user_profile.md` may link outside `data/`, but never
to a hidden path. A commit stores a link as a link, never the file behind it.

No file tool, download, saved attachment or data API call changes a file inside
a `.git` folder. The file tools also refuse to read one in a registered
repository. Use git commands there. `.gitignore`, `.gitattributes` and
`.github/` stay editable.

An event hook's choices script can write only under `/dev` for facilities such
as `/dev/null`. It uses the read-only agent database role. Lucidos refuses to run
it if the sandbox cannot protect file contents and metadata. On Linux, this
requires Landlock ABI 3 or newer and support for the read-only mount namespace.
See `system-knowhow/event-hooks.md` § Declared arguments.

A review sub-thread uses a strict
review write boundary (ADR 0852). It permits writes only under its private state
directory and `/dev/null`, never ambient temp roots, the workspace, or the
checkout. It refuses to start under inherited sandboxes, when the owner opted
out of the sandbox, or on platforms that cannot protect file contents and
metadata. Review sub-threads also cannot call mutating engine HTTP routes and
block external or network side-effect commands.

On Linux, review sub-threads need Landlock truncation protection and a working
mount namespace. Use Linux 6.2 or later with Landlock enabled. When either
check fails, the review reports the host refusal to the parent and contributes
no verified verdict.

### When AppArmor blocks the mount namespace

See `system-knowhow/agent-sandbox/apparmor-mount-namespace.md`. It covers the
profile Lucidos shows, the paths it matches and what it grants.

### Other workspaces

An agent can read another workspace on this machine. It cannot create, change,
move or delete anything in one, and no setting or grant opens it. A refused
write there comes back with this text:

> The sandbox keeps other workspaces read-only. Use `lucidos` commands with
> `--workspace`. Only the user can delete a workspace, in the workspace picker.

- **To change something there**, use a `lucidos` command with `--workspace`, or
  start a thread there with `lucidos spawn-thread --to <name>`.
- **To delete one**, tell the user. They delete it in the workspace picker.
- **A repository inside another workspace** is read-only too, so a coding thread
  on it fails at its start. Start the thread in that workspace instead.
- **A trigger folder grant** in another workspace no longer counts, a saved one
  included.
- **A workspace inside another one** stays usable. The deepest folder decides.

What this does not cover:

- A workspace that no gateway on this machine has registered.
- A workspace registered after your process started. That process keeps the
  rules it started with.
- A workspace folder that holds the home folder or a system temp folder. Only
  its `.lucidos/` is read-only, since closing it would stop every agent.
- A link deeper than `data/` itself. What it leads to outside the workspace
  stays writable.
- Linux before 6.2 (Landlock below ABI 3): a command can still empty a file
  there, though not delete it.

### Worktrees of other threads

A coding thread can write its own worktree and no other one. Chat, triggers and
MCP servers can write none. All of them can read every worktree.

- **To change another thread's work**, send that thread a message. To take its
  commits, merge its branch in your own worktree.
- **To remove a worktree**, use Settings → System → Disk Usage. `git worktree add`
  works inside your own worktree or in a temp folder.

**Builds.** A build tool with a shared server, such as sccache or Gradle, can
fail here with "Permission denied". See `system-knowhow/agent-sandbox/build-servers`.

### A wipe of your own workspace

A command can delete all of your own workspace. Lucidos keeps a *history copy*
of its git history and uploads in `.lucidos/history/`, which you can only read.
When a command leaves the history, all files or all uploads gone or empty,
Lucidos restores them. The owner is notified: "Workspace files restored".

- **Uncommitted edits do not come back.** Lucidos restores what it saved before
  your command.
- **An ordinary delete stays deleted.** Git history is the undo for that.
- **Two deliberate acts look like a wipe** when one command does all of it.
  Use two commands:

| What the owner wants | First command | Second command |
|---|---|---|
| All uploads deleted | Delete all of them but one | Delete the last one |
| Git history rewritten and the old commits pruned | Rewrite | Prune |

- **An app, file or folder deleted through Lucidos** is never put back.
- **Settings → System → Backup** says so when the workspace has no such copy.
  One cause is a disk without hard links and with too little free space.

### Start-up machinery

*Start-up machinery* runs a program without a further act of the owner beyond a
login, a new shell or a restart. Such a program would run outside the sandbox,
so no agent may change these paths:

| Platform | Read-only |
|---|---|
| Both | The startup files of bash, zsh and sh in `$HOME` and `$ZDOTDIR`, compiled `.zwc` ones included, and `fish/` in the config folder |
| Both | `~/.pam_environment`, `~/.xinitrc`, `~/.xprofile`, `~/.xsession`, `~/.xsessionrc` |
| Both | `authorized_keys`, `authorized_keys2`, `rc` and `environment` in `~/.ssh` |
| Linux | `systemd/`, `containers/systemd/`, `autostart/`, `environment.d/` and `plasma-workspace/` in `~/.config` |
| Linux | `systemd/` and `dbus-1/` in `~/.local/share` and in the user runtime folder |
| macOS | `~/Library/LaunchAgents` |

A link in these folders also protects each link on the way and the target,
such as a unit file in a dotfiles repository. On Linux the folder of that
file then takes no new entries. Lucidos skips a link into a temporary folder.

No agent may ask another program to start one either. The sandbox refuses the
session bus, the user service manager, and a tmux or screen server that runs
outside it. On macOS it refuses launchd jobs, `open` and Apple events.

What to do instead:

| Task that fails | The way through |
|---|---|
| Edit `~/.zshrc`, `~/.bashrc` or another path above | Offer the exact line as a *terminal suggestion*. The owner reads it and presses Enter |
| Install, change or query a user service, or `install.sh` with a service | The same |
| `crontab`, `at`, `sudo` | The same |
| `open https://…` on macOS | Give the owner the link |
| `notify-send`, or a keyring login over the session bus, on Linux | Use `send_notification`, or a login that stores a file or a token |
| tmux on macOS, in its normal folder | Set `TMUX_TMPDIR` to a new folder of your own |

`system-knowhow/thread-terminal.md` covers the terminal suggestion. No
permission card opens these paths. Your own tmux server on Linux works.

**What stays open:**

- **Docker, once the owner allows it.** A container runs outside the sandbox,
  so it can change another workspace's files. On a source install it can also
  drop a workspace's database. Do neither: only the user deletes a workspace, in
  the workspace picker.
  See `system-knowhow/agent-sandbox/docker-and-programs.md` § Docker.
- **A Docker daemon that nothing names.** Lucidos knows the usual sockets and
  ports, `DOCKER_HOST` and the stored Docker contexts.
- **Programs and scripts in folders the owner owns.** A `.zshrc` that loads
  `~/.nvm/nvm.sh` still runs what is in that file.
- **Other running programs that take commands**, such as an editor or kitty. On
  macOS that includes a tmux server on a custom socket.
- **An SSH key that already opens this machine.**
- **Startup files of shells other than bash, zsh, sh and fish.**
- **Anything planted earlier.** The sandbox does not inspect existing files.

An agent that already runs keeps the rules it started with.

### Installed programs

Each headless gateway records its prefix and data folder in
`~/.lucidos/private/installs/` when it starts, and `install.sh` does the same.
A new agent process reads those records. So an install at another prefix is
covered once it has started on a version that writes them. An install inside a
system temp folder is not covered.

### Private paths

Add an absolute file or folder path outside workspaces and registered repositories.
Machine-wide paths apply to the workspaces on this Lucidos home.
A workspace can add external paths for its own agents.

A repository that keeps its files in a private folder is refused, even when the
repository itself is outside it: a `.git` file or linked folder that points there,
borrowed objects, or a worktree of a private repository. Adding, reviewing, cloning
or opening it in the app says "This repository keeps its files in a private folder,
so agents can't use it." Use another repository, or ask the owner to change the
private paths.

A repository can start to point there after it was registered. The file tools with
`repo` do not give that text, and `read_file` still reads the open folder's files.
With the sandbox on, `glob_files` and `grep_files` can report that git failed. They
count private files in `skipped`, whatever the pattern, and never name them.

Settings also refuses a private path that holds a registered repository's files.
The folder picker in Settings leaves private folders out and refuses to open one.

New agent processes get the current lists at start.
In-process file tools check them before opening a file.
On Linux with Landlock below ABI 3, the sandbox blocks reads and can still allow truncation.
Settings reports the enforcement level for this workspace.

A machine-wide path takes precedence when another workspace already registered a repository there.
On Linux, Landlock can limit new entries in the parent folders of a private path.
Settings refuses private paths that would limit access to the system temporary folders on Linux.

Trigger write scopes still use the OS temporary directories. Coding agents do not.

The bundled database always requires passwords, including after gateway adoption.
An older adopted engine with a passwordless database URL needs **Switch to new
version** before opening new database connections. Existing connections survive.
Lucidos does not restart that engine automatically.
Older engines missing the gateway's managed-database handoff also need the owner's Switch action before sandboxed Unix-database commands work.

Sandboxed Unix-database processes require a boot-pinned handoff from the gateway's bundled password-only backend.
External Unix databases refuse these processes, even when their current authentication appears safe: their administrators can later change loaded rules.
The owner can explicitly opt out of sandboxing in Settings → Permissions → Agent sandbox.

As defense in depth, Lucidos checks local
authentication rules and tests a fresh admin connection with an incorrect password.
Only an actual password rejection passes. Passwordless access, verification errors
and a five-second timeout refuse the process on both macOS and Linux.
A verification error names the database's own reason and SQLSTATE. For example,
"sorry, too many clients already, SQLSTATE 53300" means the shared database ran
out of connection slots, not that its authentication is unsafe.
TCP development databases and an explicit sandbox opt-out retain their behavior.

The active workspace's `data/`, other `$HOME` paths outside the table above, the network and the engine's HTTP API remain reachable.

Local e2e runs inside the sandbox. The harness keeps its workspaces, secrets
and Postgres under `~/.lucidos/e2e-root`, which no gateway registers.

## Git and setup steps the engine runs

The engine runs git for you: it commits a turn, merges `main` and takes backups.
That git runs in the same sandbox, and so does every program the repository names:
hooks, filters, merge drivers and credential helpers. In a Lucidos source
worktree, `codegen.sh` and `npm ci` do too. ADR 0963.

- A repository hook that writes a path in the table above fails, and the
  commit fails with it. Fix the hook. Do not retry the commit.
- Those programs see no provider key and no database URL. Git keeps host tokens
  such as `GITHUB_TOKEN`, and setup programs do not.
- `git_clone`, a plugin install and a marketplace scan run git the same way for a
  source on this machine. It can read only what an agent can read.
- Where the sandbox cannot apply, engine git refuses and the error names the
  reason. A refused spawn has the same cause, see § A refused spawn.
- Git's automatic maintenance is off in every confined process, through
  `GIT_CONFIG_COUNT` pairs that set `maintenance.auto=false` and `gc.auto=0`.
  Inside the sandbox it would prune worktrees it cannot see. The engine packs
  each repository once an hour instead, and never prunes a worktree. Git before
  2.31 ignores these pairs, so an agent's own git there is not covered. ADR 0970.
- A change that writes a protected path, such as a tracked file in `.lucidos/`,
  is refused at Apply. `main` does not move and nothing is pushed.
- A symlink planted at a file the engine writes in a worktree is replaced. A
  linked folder on the way there is refused if it leads out of the worktree.

## What fails because of it

- **Control-plane `lucidos` acts.** A command that needs the full-authority
  local token cannot read it, such as `lucidos workspaces review`. The CLI
  acts that go through the engine as this thread still work, such as
  `lucidos data write`, `lucidos events emit` and `lucidos workspaces list`.
  The `lucidos workspaces` broker verbs work too: the engine asks the gateway
  for you, under the owner's permission for that action.
  `lucidos spawn-thread --to <name>` reaches another workspace by name.
  `lucidos snapshot restore` and `restore-status` also work: the origin token
  proves the caller, so they need no local token.
- **Reading the host log.** `gateway.log` sits in the hidden gateway dir, so
  `grep` or `tail` on it fails. The command guard also cards each such read as
  a secret read, with no grant to offer. Run `lucidos diagnostic-log query`
  yourself for sanitized engine, gateway and desktop client lines.
  Never give the owner a Terminal command to collect Lucidos logs. See
  `system-knowhow/lucidos-cli/subcommands-2.md` § `lucidos diagnostic-log`.
  When the owner needs raw host evidence sent elsewhere, use its
  `prepare-host-transfer` / owner card / `transfer-host-logs` flow. The gateway
  sends only the approved recognized captures to the bound SSH recipient;
  neither approval nor status gives this process raw-log access. Consent
  cannot remove an inherited OS sandbox. Do not retry raw reads.

The command classifier uses the sandbox policy captured for the process that
executes the command, including resolved hidden roots on moved or second
installs. A workspace under an open subtree is a carve-out only when that
process enforces the sandbox; inherited, opted-out and missing snapshots keep
the secret-read card. Traversal remains secret, and the OS checks symlink
targets at open time. No lasting grant covers a secret read. Old command cards
without an engine-stamped offer have only Allow once and Deny.

Secret-read outcomes steer to `lucidos diagnostic-log query` and say not to
retry another spelling. Chat receives that text on allow and deny. Claude
Code can receive it on denial, but its allow payload has no explanation.
Codex's boolean permission bridge carries no explanation on either outcome.

## Other parts

| Part | Covers |
|---|---|
| `system-knowhow/agent-sandbox/source-builds` | A Lucidos that runs from source: its protected build folder and what the app asks the owner |
| `system-knowhow/agent-sandbox/build-servers` | Rust builds through the shared sccache server, and other build tools with a server |
| `system-knowhow/agent-sandbox/confinement-tests` | The tests that apply the real sandbox, and the owner permission they need |
| `system-knowhow/agent-sandbox/only-on-macos` | Only on macOS: nested seatbelts, `sandbox-exec`, `ps` and `top` |
| `system-knowhow/agent-sandbox/docker-and-programs` | Docker by permission, and how Lucidos starts programs that an agent can replace |
| `system-knowhow/agent-sandbox/only-on-linux` | Only on Linux: new entries, the socket supervisor, truncation, trigger namespaces |
| `system-knowhow/agent-sandbox/apparmor-mount-namespace` | When AppArmor blocks the mount namespace: the shown profile, its paths and grants |

## A refused spawn

Where the machine cannot apply the sandbox, the process does not start. The
error names the reason, and the owner gets one notification. The owner can
turn off **Sandbox agents** (`agents_unsandboxed=true`, Settings →
Permissions). This disables the full workspace policy, and the app shows a standing warning.
Coding agents still need private scratch and an OS boundary. An inherited sandbox cannot provide that boundary.
Linux requires Landlock ABI 3 or later and working user and mount namespaces.

If Claude Code reports “Claude Code settings differ”, compare the two paths in the error. Reconcile them before continuing a pinned default session. To select a different profile, set `CLAUDE_CONFIG_DIR` and start a new thread.

A Linux machine that forbids what the supervisor needs cannot sandbox agents.
Likely causes are Docker's default seccomp profile, when Lucidos runs in a
container, and `kernel.yama.ptrace_scope` above 1.

Never ask the user to turn it off to get past a single permission error. It
removes workspace protections for every agent, and only the owner
decides that.

## Diagnostic inbox access

Received diagnostic bundles stay in Postgres, outside git. The agent database
role can read receipt metadata but cannot read the compressed payload, even in
machine-made workspaces. Content reads use the bounded diagnostic bundle query,
with the diagnostic log's time, text, line-count and output-byte limits.

`GET /api/v1/diagnostic-bundles/:id/query` accepts this workspace's own
agent-origin token and refuses app stamps and device/local tokens alone. It
returns bounded timeline records, with no raw-bundle download. Deleted or
expired payloads remain unavailable even if the original delivery is retried.
