# 0975: Agents ask for Docker, and Lucidos starts no program an agent can replace

- **Status**: Accepted
- **Date**: 2026-12-30
- **Amends**: [0645](0645-agent-subprocesses-run-in-an-os-sandbox.md), where the policy gains the Docker endpoints and the database's port. [0968](0968-agents-stay-out-of-start-up-machinery.md), which left Docker and replaceable programs open.

## Context

The *agent sandbox* had two known ways out. A container runs outside it and can
change any file. And Lucidos started programs by bare name from folders that an
agent can write, some of them with a password or token.

Plan: `docs/plans/2026-12-30-docker-by-permission-and-replaceable-programs.md`.

## Decision

1. **Every Docker daemon of this machine is refused.** A *Docker relay* takes its
   place, and passes bytes while the owner's `use-docker` permission lasts.
2. **Allowed means full Docker.** Nothing filters the requests.
3. **Lucidos starts no *replaceable program* outside the sandbox.** One resolver
   in `lucidos-home` takes the next safe one on `PATH`. Without one:
   - `docker` and `op` run as a *saved copy*,
   - `gcloud`, `tailscale`, `git`, `python3` and image converters run sandboxed,
   - Postgres tools run in the database's container,
   - anything else is refused with its reason.
4. **Lucidos saves which Docker is the owner's, once.** Only `lucidos
   trust-program docker` in the owner's terminal changes it.
5. **A guard test lists every other start with its reason.**

## Rationale

**The engine decides, not the sandbox.** A running agent's rules are fixed. A
relay lets one tap work at once, on both systems.

**`~/.docker` cannot name Lucidos's daemon.** `docker login` needs agents to
write there. So an agent could send the database password to its own daemon.

**A copy needs no judgement of the original.** Lucidos cannot tell an update by
Homebrew from a swap by an agent. The owner can.

**The container's tools match its server.** An older client on `PATH` refuses a
newer server.

## Consequences

- Agents still install tools in every folder they could before.
- After an update of a copied `docker` or `op`, the earlier one keeps running.
  When it fails, the error names the command that renews it.
- After a move to another Docker, Lucidos keeps the earlier one until the owner
  types yes. The databases do not move.
- Agents cannot start or change a virtual machine of Lima, Colima, OrbStack or
  Rancher Desktop.
- As root, Lucidos checks only what an ordinary user could change.
- Known gaps: `system-knowhow/agent-sandbox/docker-and-programs.md` and
  `system-knowhow/agent-sandbox.md` list them.

## Alternatives considered

- **A filter for Docker requests.** It is large, and one missed field opens the
  whole machine.
- **Read-only folders for Homebrew, nvm and `~/.local/bin`.** Agents could no
  longer install tools.
- **Notices about changed programs.** They only report, and often.
