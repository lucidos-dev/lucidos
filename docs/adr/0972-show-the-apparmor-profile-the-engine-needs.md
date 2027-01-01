# 0972: Show Linux owners the AppArmor profile the engine needs without installing it

- **Status**: Accepted
- **Date**: 2026-12-30

## Context

Some Linux systems use AppArmor to restrict unprivileged user namespaces.
The agent sandbox uses a mount namespace to protect file metadata ([ADR
0645](0645-agent-subprocesses-run-in-an-os-sandbox.md)). Without it, reviews and
hook choice scripts refuse to start, while folder-scoped triggers retain file
content protection but lose the guard on metadata. After [ADR
0969](0969-source-builds-run-from-a-protected-store.md), a source engine runs
outside its checkout, so an AppArmor profile tied to the old path stops matching.

## Decision

When the sandbox probe finds AppArmor evidence, show the running executable in
Settings and notify the owner. If no profile covers the executable, show the
profile and the manual load and restart steps, but never install or load it.
If a named profile refuses a step, name it and the step without proposing a
second profile. Also name the starting profile if AppArmor switched profiles.
Advise adding `userns,` only when AppArmor refused `unshare`.

## Rationale

The engine starts the sandboxed processes, so the generated profile attaches
to `lucidos-engine`, not the gateway. The attachment survives builds and updates
by varying only the parts of the path they change. That means the store,
profile and variant segments under protected source stores, or the release
segment in a protected packaged runtime. Outside those layouts, match the
exact path or offer no profile if the path cannot be safely represented.

## Consequences

Every process the engine starts, including agents, inherits the generated
profile and can create user namespaces under this rule. Editing an existing
profile affects every process under it, which may include the gateway.

Lucidos shows repair advice only while sandboxing is on. Landlock still
confines agents' files and blocks their mounts. The sandbox policy, review
refusals and trigger fallback are unchanged. Only the owner or their system
administrator changes host policy. Lucidos neither writes `/etc/apparmor.d/`
nor runs `sudo`.

## Alternatives considered

- Turn off the AppArmor user namespace restriction for the whole machine. That
  widens permissions for unrelated programs and is not recommended.
- Install or edit a profile automatically. That changes host policy, requires
  privilege and can conflict with the administrator's existing policy.
- Attach to the gateway. Its other children would inherit a rule they do not
  need. The engine is the narrower attachment point.
