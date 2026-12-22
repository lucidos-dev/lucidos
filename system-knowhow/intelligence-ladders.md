---
name: Intelligence ladders
description: Explain the ladder or change my ladder. Rungs, bands, defaults, handoffs and permission to edit.
---

# Intelligence ladders

## Choosing a rung

Open **Settings → Intelligence** and choose the Lucidos Agent or a coding agent.
Each has its own ladder. A model at low effort and the same model at high effort occupy separate rungs.
Turning one off leaves the other alone. Agents can pick only rungs that are on.

Compare the intelligence, cost and time bands within that ladder.
For example, a cost of 0.5× means roughly half the reference cost per task.
A higher intelligence band does not guarantee a better answer on your task.
For the definitions and reference points, load `system-knowhow/glossary/advanced-coding-agents-2`.

The default rung is the starting choice. It stays on while available.
Use the rung control beside Send to change a thread's model and effort together.
During a turn, the new choice takes effect next turn. A coding agent can also hand off to a successor session on another rung.
Changing the thread's choice leaves the ladder alone.

## Why some rungs are off

Lucidos uses estimates to build the shipped ladder.
A rung can be off when another eligible choice offers equal intelligence for less or higher intelligence for the same cost or less.
For chat, configured routes and account availability affect which choices compete.
Choose **All** in Settings to find a missing rung. A supported effort without estimates can appear under **Not estimated** once enabled.

**Customised** means Lucidos saved your list and order. Shipped updates leave that list alone.
**Reset** removes the saved list and keeps your default model and effort.

## Editing for the owner

Load `system-knowhow/lucidos-cli/subcommands-4` for command syntax and workspace routing.
In a Lucidos Agent thread, use `run_bash` to run the CLI.

1. Read the requested surface with `lucidos intelligence-ladder` and its JSON option. Check the exact model, effort and current state.
2. Choose the smallest edit below. Give the surface and a reason describing the requested change.
3. If the CLI exits 2 with a permission request, pass the printed id alone to `ask_user_question`.
4. Stop on denial or cancellation. After approval, repeat the same command and read back the ladder.

| Owner's goal | Edit |
|---|---|
| Enable one rung at its listed position | `turn-on` |
| Disable one rung | `turn-off` |
| Enable a rung and make it the default | `set-default` |
| Replace or reorder the enabled list | `set-rungs` |
| Disable every effort of a model | `remove-model` |
| Put enabled rungs in intelligence order | `sort` |
| Copy compatible Lucidos Agent rungs to a coding agent once | `copy-from-chat` |
| Restore the shipped list | `reset` |

**Allow once** covers one successful edit. A refused edit returns that grant.
**Allow for this thread** covers further edits in the same thread for that workspace.
If the owner wants to disable the default, establish their replacement choice first.
Keep at least one rung on. Only the owner can change the long-prompt share in Settings.
