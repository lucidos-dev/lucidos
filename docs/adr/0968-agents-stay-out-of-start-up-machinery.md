# 0968: Agents stay out of the owner's start-up machinery

- **Status**: Accepted
- **Date**: 2026-12-29
- **Amends**: [0326](0326-gateway-hydrates-the-login-shell-env.md), where the engine binary now runs that shell inside the sandbox. [0645](0645-agent-subprocesses-run-in-an-os-sandbox.md) gains read-only paths, refused sockets and placed folders. [0690](0690-confinement-tests-run-outside-the-agent-sandbox.md) now covers a sandboxed Linux session too.
- **Amended by**: [0975](0975-lucidos-starts-no-program-an-agent-can-replace.md). Docker needs the owner's permission, and Lucidos starts no program that an agent can replace.

## Context

The *agent sandbox* ends where another program starts one for the agent. The
service manager, the login shell and a running tmux server all sit outside it,
as the same OS user. An agent could edit `~/.zshrc` or a systemd unit, or ask
the session bus to run a command. Each ran outside the sandbox.

*Start-up machinery* is the glossary's name for these routes.

Plan: `docs/plans/2026-12-29-agents-cannot-use-start-up-machinery.md`. It holds
the measurements for each route.

## Decision

1. **Start-up paths are read-only for every sandboxed process.** `start_up.rs`
   in `lucidos-agent-sandbox` is the one list.
2. **On Linux a supervisor makes each `connect()` for the caller.** A seccomp
   filter hands the call over. The supervisor refuses the session bus, the user
   manager, and a tmux or screen server that runs outside the sandbox.
3. **On Linux the same helper places new folders** in `~/.config`, `~/.local`,
   `~/.local/share` and the user runtime folder. It moves an empty folder with its own grant to the name
   an agent asks for. Only starts under the shared policy get this.
4. **On macOS the profile refuses launchers**: `job-creation`, `lsopen` and
   `appleevent-send`. It also refuses the known tmux and screen folders.
5. **The gateway starts the engine binary to read the login shell.** The engine
   applies the sandbox and then becomes the shell, under the same process id.
6. **The way through is a terminal suggestion.** The owner reads the exact line
   and presses Enter.

## Rationale

**Landlock cannot refuse a socket here.** The right that covers it needs ABI 9,
and current kernels have less. Seccomp needs no privilege.

**The supervisor connects itself, so the check cannot be raced.** A filter that
only judged the address would let another thread change it afterwards.

**Landlock has no subtraction.** A right to create entries in `~/.config` would
reach `~/.config/systemd` too. But a grant follows its folder when it moves, so
a folder prepared outside can be moved in.

**A nested sandbox relies on the outer supervisor.** The kernel takes one
listener per process. So an inner policy's own socket refusals do not apply, and
its file rules do. Before this decision Linux refused no socket at all.

**Lucidos runs `systemctl` from system folders only.** The question runs outside
the sandbox, and an agent can write in folders that the owner's `PATH` names.

**The gateway may not link the sandbox.** ADR 0738 lets no existing crate gain a
dependent. The engine binary already links it.

## Consequences

- Agents cannot edit shell startup files, install services, use `systemctl
  --user`, or open links on macOS. `system-knowhow/agent-sandbox.md` lists each
  one with its way through.
- The health check makes a trial start with one checked connect. A machine that
  forbids `pidfd_getfd` or `process_vm_readv` reads as unavailable, and agents
  do not start there. By reading, Docker's default seccomp profile does that, and so does
  `kernel.yama.ptrace_scope` above 1.
- A server sees the supervisor's process id as its peer. The user id is the same.
- A program that limits its own TCP connects through Landlock loses that limit.
- A signal can restart a placed `mkdir` or a connect. The helper remembers a
  placed folder for 5 ms. A restarted connect can read `EISCONN`, since a real
  second connect must answer that too.
- A start-up folder's links are followed, however many entries it has. What they
  lead to is read-only, and so is each link on the way. On Linux the folder of a
  linked file then takes no new entries.
- The kernel lists only the sockets of its own network namespace. A socket it does
  not list is refused while a multiplexer of the socket's owner runs in another
  one. The supervisor makes no connection to find out, since some servers take one client.
- `PR_SET_DUMPABLE` would hide a process from the supervisor. The process gets a
  core limit of one byte and an empty dump filter instead. It stays readable to
  its own sandbox.
- **Confinement tests in a sandboxed Linux session run through the engine**, as on
  macOS. They need a supervisor of their own.
- **Docker stays open.** A container can write any file the daemon can. Lucidos's
  own tests need Docker, so a refusal needs its own plan. Settings says when
  agents can use it.
- **Programs and sourced scripts in folders the owner owns stay open.** Agents
  install tools there.

## Alternatives considered

- **A mount namespace with read-only binds.** Root's files then look foreign, so
  `ssh` stops with "Bad owner or permissions". Many hosts also block user
  namespaces.
- **Read-only paths alone.** Agents then cannot create `~/.config/<tool>`, and
  the socket routes stay open.
- **A permission card that opens a path for a running agent.** Both backends fix
  their rules when a process starts.
- **Agents as another OS user.** It needs privileges that a one-click install
  lacks (ADR 0645).
- **A crate for the policy, shared by gateway and engine.** Built and backed out,
  since it broke three limits of ADR 0738.
