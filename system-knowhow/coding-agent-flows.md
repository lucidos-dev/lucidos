---
name: Coding Agent Flows
description: Handoff checkpoints in a repository's coding-agent flows, the default plan and hardening flows, and the landing check.
---

# Coding Agent Flows

A **flow** is a procedure a coding-agent thread follows: a plan skill, a review
command, a section of `CLAUDE.md` or `AGENTS.md`. The repository owns its flows.
Lucidos owns two primitives they call: the *handoff checkpoint* and the
*handoff estimate*. ADR 0505 records why.

A checkpoint is a named point in a flow where the work may continue in a fresh
*successor session*, in the same thread. The engine knows no checkpoint by name. A flow names one by
running a command at that point, and nothing else turns it on.

## Wiring a checkpoint

Put one line at the point in the flow, as an instruction to the agent:

```bash
lucidos successor offer --at <name> [--progress <done>/<total>] [--ask]
```

The agent runs it there and follows what it prints.

- **`--at <name>`**: lowercase letters, digits and hyphens, up to 64. Give each
  step its own name, and keep it stable.
- **`--progress <done>/<total>`**: the flow's units of work, when it has some.
- **`--ask`**: the checkpoint offers a question card. Leave it out for an
  automatic checkpoint.

**The name is the history.** The estimate reads past runs of the same name, in
the same repository, on the same model and effort. A renamed checkpoint starts
again from the default, so rename only when the step really changed.

## The two kinds

| Kind | Use it when | What it prints |
|---|---|---|
| Automatic | The flow asks the user nothing at this point. | The handoff steps, or "carry on". |
| Offered (`--ask`) | The flow already asks the user a question here. | The shape of that question's card. |

An **automatic** checkpoint prints one of two things:

- **Hand off**: the estimate pays. The agent writes a *handoff narrative*, runs
  `lucidos successor start` with the same `--at` and `--progress`, and ends its
  turn. A *successor session* then carries on in the same thread.
- **Carry on**: the estimate does not pay. The agent asks nothing.

A handoff never asks the owner for approval.

An **offered** checkpoint folds a fresh-session option into the flow's own
question. The flow names its option to stay, such as `Approve here`. It also
says what a pick does before the handoff, such as approving the plan.

## Backend policy belongs to the flow

Configure backend policy in the repository's flow instructions beside each
checkpoint. No new CLI flag or workspace setting is needed. Without a policy,
keep the current backend. A user request or a flow policy can permit comparison
or prefer another backend, for example Pi or Codex for straightforward implementation.
Choose sufficient intelligence for the remaining work before applying a backend
preference.

At plan approval, always offer a fresh session when handoff is available.
Offer each readable backend, merging an alternative into R when R names it.
Backend policy chooses the recommendation, never which backends appear there.
Other checkpoints offer alternatives only when the user or flow policy permits.
Merge an alternative into the recommendation when they name the same backend.
Preserve this policy in the
successor narrative alongside the remaining checkpoints.

Automatic checkpoints keep their own-backend verdict unless the user, approved
plan or approval pick named another backend. An offered checkpoint's policy
does not by itself authorize an automatic backend switch.

## What a unit is

A unit is a piece of work the flow repeats, such as a plan's phase. The estimate
multiplies the units left by the calls one unit took at past runs. Units left
are `total - done`, else one.

- Count units the flow already counts. Never invent them for the estimate.
- A flow with no repeated work leaves `--progress` out.
- Pass the units left at this point, not at the start. A plan of 5 phases at
  approval is `0/5`, and after its second phase it is `2/5`.

## Keeping a flow running after a handoff

The successor session reads only the narrative and the files. So the narrative quotes
the flow's remaining checkpoint instructions, and the successor runs them in
turn. Both outputs above say so. It starts at the step after the checkpoint
that started it, and never runs that checkpoint again. A flow file the successor will load anyway
needs no quote, only a pointer to the step.

## Taking a default flow

Lucidos ships two default flows, each as a reference file:

- `system-knowhow/coding-agent-flows/implementation-plan`: a plan flow with
  review before approval and handoff checkpoints at approval and between phases.
- `system-knowhow/coding-agent-flows/hardening`: a review flow, with an
  automatic checkpoint at its first entry.

Copy a default only when the user asks for it. Read it with
`lucidos knowhow read <id>` and copy its marked block verbatim, markers
included. Write the repository's own steps outside the block. Then a later
default can replace the block whole, and a check script can compare the copy.

## Adding a landing check

A *landing check* lets a repository judge a merge no harden certificate
covers. The landing lane runs it before `main` moves. The certificate covers
one snapshot, but the lane lands a merge of it onto the current `main`. Two
clean merges can still break a whole-tree rule together, such as a size
budget. ADR 0922 records why.

- **Opt in.** Commit an executable `scripts/landing-check.sh`, mode
  `100755`. With no such file, the lane lands as before.
- **Only an applied check runs.** The check runs outside the agent sandbox,
  so the lane runs it only when `main` holds the same file. A change that adds
  or edits it fails the check. It then lands on a fresh `main` or through a
  hardened lane batch.
- **When it runs.** Only when the merge's tree differs from the certified
  commit's tree. A change on a fresh `main` runs nothing.
- **Arguments.** `<main side> <certified> <candidate>`: the `main` it merges
  onto, the commit the certificate covers, and the merge that would land. The
  working directory is the repository root.
- **Scratch.** `LUCIDOS_LANDING_CHECK_SCRATCH` names an empty directory. Put
  checkouts and temporary files there. The engine removes it afterwards and
  prunes worktrees.
- **Exit.** Zero passes. Any other exit, a crash or the 300 s timeout fails.
  The timeout stops the whole process group.
- **On failure.** The change moves to a lane batch, and the lane thread's
  prompt quotes the end of the check's output. Write that output for the
  lane thread to act on.

Load every helper from the candidate, for example with
`git show "$3:path/to/helper"`. Never run the lander's working-tree copy. Then a
change that edits a helper is judged by its new version.

Keep the check fast. It runs under the merge lock, so every other landing
waits. Skip expensive work when the two sides cannot interact.
