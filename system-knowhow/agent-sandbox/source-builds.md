---
name: Agent sandbox, Source builds
description: Part of Agent sandbox. Its index lists the sections it covers.
---

One part of `system-knowhow/agent-sandbox`, which lists every part.

## Source builds

A Lucidos that runs from source builds in a protected folder under
`~/.lucidos/private/source-builds/`. An agent can neither read nor write it. So
an edit in the main checkout never reaches the running app by itself. You cannot
build or publish it either. A change arrives through Apply.

The app may ask the owner for one of these things:

| Message | Meaning | What the owner does |
|---|---|---|
| "Relaunch Lucidos to finish a security update" | The running version still builds in the checkout | Runs the shown command once, in a terminal |
| "main has N commits to review before a build" | Lucidos cannot tell that the owner approved these commits | Reads **Show build log**, then **Trust and build** |
| "main went back to an older commit" | `main` moved back, and Lucidos cannot tell that the owner wanted it | Runs the shown command in a terminal. Without a command, **Trust and build** |
| "The source on disk does not match its commit" | A git object of the checkout has other content than its id says | Repairs the checkout, then **Retry build** |

A commit waits when someone made it by hand on `main`. It also waits when a
direct landing differs from its approved snapshots, or when a remote member is
unproven on origin. Hardened landing-lane batches whose members were approved
auto-trust, even with integration fixes (ADR 0998). An origin that needs a
credential helper or an SSH alias still waits. Only the owner can confirm, on a
paired device or in a terminal. Your call to the route is refused.

When a confirmed HTTPS origin asks Lucidos to sign in, **Set up access** opens Settings → Accounts.
The owner supplies a read-only token for this repository there, never in chat.
Linux also accepts a 1Password reference. On macOS, paste the token itself.

Only a paired owner device can check and save it through `POST /api/v1/engine/origin-access`.
The source store checks the commits again. Access alone never grants trust.
