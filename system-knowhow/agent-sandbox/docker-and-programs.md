---
name: Agent sandbox, Docker and programs
description: Part of Agent sandbox. Its index lists the sections it covers.
---

One part of `system-knowhow/agent-sandbox`, which lists every part.

## Docker

A container can change any file and start programs outside the sandbox. So the
sandbox refuses every Docker daemon on this machine: its sockets, and TCP ports
2375 and 2376. The same holds for Podman, and for the virtual machines of Lima,
Colima, OrbStack and Rancher Desktop.

`DOCKER_HOST` points at the *Docker relay* instead. Leave that variable alone. Until
the owner allows Docker, each `docker` command fails with "Docker is blocked for
agents":

1. Run `lucidos ask-permission use-docker --reason "<why>"`.
2. Ask your question tool with the id it prints. Lucidos shows its own card.
3. Run the same `docker` command again. It works at once, with no restart.

| The owner picks | Who may use Docker, and until when |
|---|---|
| **Allow once** | This thread, until its next turn starts |
| **Allow for this thread** | This thread. A sub-thread asks for itself |
| **Always allow** | Every agent, script and MCP server in the workspace, until the owner revokes it |
| **Don't allow** | Nobody. Say so, and carry on without Docker |

MCP servers, script triggers, app scripts, the frontend preview and engine git
hooks belong to no thread. Only **Always allow** covers them. Their error says to
ask Lucidos in chat, so ask with the same command from a thread.

When a permission ends, open connections close. Containers that already started
keep running. Settings → Permissions → Agent sandbox shows a note while **Always
allow** is in force. Reviews never get Docker.

A Docker daemon on another machine works without a permission, since it cannot
change files here. With the sandbox off, Docker is not restricted.

For a daemon on this machine that uses TLS, the client key is hidden and its
certificates are read-only. On Linux nothing new can then be created in that
folder. If it is `~/.docker`, `docker login` works only in the owner's terminal.

An agent cannot start or change a virtual machine of Lima, Colima, OrbStack or
Rancher Desktop. Offer the command as a *terminal suggestion*.

## Programs that Lucidos starts

An agent can write folders such as `~/.local/bin` or Homebrew's, and swap a
program there. So Lucidos itself starts such a program outside the sandbox only
where no agent can replace it. It takes the first safe one on `PATH`. Without
one:

| Program | What Lucidos does |
|---|---|
| `docker`, and `op` of 1Password | Runs its own copy, kept in the private folder |
| `gcloud`, `tailscale`, `git`, `python3`, image converters | Starts it inside the sandbox, without keys or tokens |
| `psql`, `pg_dump`, `pg_restore` | Runs the ones in the container of Lucidos's own database |
| Anything else | Refuses, and the error names the program |

The desktop app gives a Tailscale auth key only to a `tailscale` that no agent can
replace. With another one, the owner signs in through the browser instead.

Lucidos also remembers which Docker is the owner's, and never changes that by
itself. An agent cannot listen on the port of Lucidos's database.

| The error says | What the owner does |
|---|---|
| The installed `docker` or `op` has changed since Lucidos copied it | After an update of their own, runs the shown `lucidos trust-program` command |
| "Lucidos still uses your earlier Docker" | Starts that Docker again, or runs `lucidos trust-program docker` |
| Lucidos cannot read the Docker setup, or its context | Repairs it. Lucidos picks no other Docker by itself |

Only the owner can run that command, in their own terminal. See
`system-knowhow/lucidos-cli/subcommands-14.md` § `lucidos trust-program`. Never
offer it for a change that the owner did not make.

**What stays open:**

- Replaceable Postgres tools with a database outside Lucidos's own container,
  such as an old workspace database that has yet to move. They still get its
  password.
- Programs that the owner starts.
- A Lucidos that runs as root. It checks only what an ordinary user could change.
- A program swapped before Lucidos made its first copy.
- A Docker daemon that the owner first names while an agent runs, for that agent.
  Start the agent again to close it.
- On Linux, a 32-bit program that already ran when a daemon opened its TCP port.
- On Linux, an owner's Docker socket in a temporary folder such as `/tmp`. While
  that Docker is stopped, an agent can put its own socket there. Lucidos may then
  send its database password to it. Keep the socket outside temporary folders.
