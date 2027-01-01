---
name: Agent sandbox, AppArmor and the mount namespace
description: Part of Agent sandbox. Its index lists the sections it covers.
---

One part of `system-knowhow/agent-sandbox`, which lists every part.

## When AppArmor blocks the mount namespace

When sandboxing is on, Lucidos notifies the owner and names the running engine
in **Settings → Permissions → Agent sandbox**. If no profile covers the engine, that page
shows the profile to save under `/etc/apparmor.d/` and the command to run as
an administrator: `sudo apparmor_parser -r /etc/apparmor.d/<shown-filename>`.
Restart the workspace afterward so the next engine process picks up the profile.
Lucidos neither installs the profile nor runs the privileged command.

The profile matches `<stores>/*/tree/.launch/*/*/lucidos-engine` for protected
source stores, or `<prefix>/runtime/lucidos-*/lucidos-engine` for protected
packaged installs. The old `<checkout>/.launch` path is unused by protected
source builds. Other layouts, such as a worktree, get an exact path. If Lucidos
cannot safely represent the path, it shows no profile.

If a named profile already covers the engine, the page names the profile and
the refused step.
If AppArmor switched profiles, it also names the starting profile. It suggests
adding `userns,` only if AppArmor refused `unshare` itself. Editing an existing
profile affects every process under it, which may include the gateway.

The profile Lucidos generates attaches to the engine, not the gateway. Every
process the engine starts inherits it, agents included. They can create user
namespaces under this rule. With sandboxing on, Landlock still confines their
file access and blocks mounts.
Do not change the machine-wide AppArmor restriction.
