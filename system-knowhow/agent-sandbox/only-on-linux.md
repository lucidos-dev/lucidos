---
name: Agent sandbox, Only on Linux
description: Part of Agent sandbox. Its index lists the sections it covers.
---

One part of `system-knowhow/agent-sandbox`, which lists every part.

## Only on Linux

Landlock grants by folder, and it fixes the folder set at spawn. So inside
the sandbox nothing can create a new entry at the top of `$HOME`,
`~/.lucidos` or a workspace root. Write into an existing folder instead: the
engine creates `~/.cache`, `~/.config`, `~/.local` and the default e2e root
(`~/.lucidos/e2e-root`) before spawn. A hidden entry's name still shows when
you list its parent folder, but its contents stay closed.

Each start builds these grants again, one for each entry beside a protected
path. So agents, commands and engine git calls start slower when a workspace,
or a folder above it, sits beside very many entries. The usual hundreds cost
milliseconds, and 100,000 add about a quarter of a second. Move the workspace
to a quieter folder if that matters.

`~/.config`, `~/.local` and `~/.local/share` hold start-up machinery, so the
same limit applies there. It applies to the user runtime folder
(`$XDG_RUNTIME_DIR`) too. Chat commands and coding agents can still create a
new folder with `mkdir`, such as `~/.config/<tool>`. These fail:

- a new *file* or socket directly in one of those folders, or in `~/.config/containers`,
- a folder moved in with `rename`, or a ninth new folder on one disk from one
  command or session,
- any new folder there when `~/.config` is on another disk than `~/.lucidos`,
- any new folder there from a trigger, a review or another narrower sandbox,
- a new key or control socket in `~/.ssh`. `known_hosts` still takes entries.

A small supervisor process makes each network or socket connection for the
command, after checking the address. So a server sees the supervisor's process
id as its peer. A program that limits its own TCP connections through Landlock
loses that limit. `io_uring` is refused. A signal during a connect can, very
rarely, make it report "already connected".

A program that asks for no memory dumps (`PR_SET_DUMPABLE`) gets a core limit
of one byte and an empty dump filter instead. Other programs in the same sandbox
can still inspect it.

On Linux you may run tmux or screen in another network namespace, as in a
rootless container. Agents then reach none of your sockets served from one.

A sandbox started inside another one, such as a test engine in a coding-agent
session, keeps its own file rules. It has no supervisor of its own, so only the
outer sandbox refuses sockets.

Before Linux 6.2 (Landlock ABI 3) the sandbox cannot stop truncation. There
an agent can still empty a protected file, but it cannot read, change or
replace one. Settings → Permissions → Agent sandbox shows a note when this
applies.

A trigger subprocess also runs in its own user and mount namespace, where
the kernel allows unprivileged user namespaces. Everything outside the
trigger's write scope is mounted read-only there, so chmod, chown, touch and
setxattr fail outside the scope, as on macOS. Inside it, files owned by
other users show as owned by `nobody`. Chat and coding agents get no
namespace.

Where the kernel refuses the namespace (a hardened kernel, a default Docker
seccomp profile, an AppArmor user namespace restriction), the trigger runs
under Landlock alone. Contents, creation, deletion and rename outside the
scope stay refused, but metadata changes are not. Settings → Permissions →
Agent sandbox shows a note when this applies.

Landlock itself has no rule for permission bits. So a chat command or a coding
agent can `chmod` a file that is read-only for it, also in another workspace.
`rsync --delete` does that before a delete that then fails. The contents stay
as they were. macOS refuses the `chmod` too.

Neither system closes hard links: a file in a writable folder that shares
its contents with an outside name still accepts writes.
