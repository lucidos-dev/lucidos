# 0866: A coding-agent grant names the command head; Lucidos's own matcher is the authority, and Claude Code's --allowedTools is only a shortcut

- **Status**: Accepted
- **Date**: 2026-12-05

## Context

A controller thread asked to run `env APP_WORKSPACE=… python3 -B …/stage.py run …`.
Its card offered `Bash(python3:*)`, the head behind the `env` wrapper and the assignment.
A later controller got the same card, and the owner's plan read it as a scope that cannot match.
Claude Code matches a `Bash(prefix:*)` rule against the literal command, which starts with `env`.

The evidence said otherwise. The earlier card resolved `allowed: true` with no `persist_scope`, so nothing was stored.
The owner confirmed it was an Allow once tap.

## Decision

A card keeps offering the command head (`Bash(python3:*)`), never a wrapper and never a literal prefix.
Lucidos's own matcher (`command_guard::grant_covers_command_with_paths`) decides whether a stored grant covers a request.

## Rationale

Every coding-agent permission request that the backend does not settle itself reaches Lucidos's permission hook.

- **Claude Code** gets the standing grants in `--allowedTools`. A literal miss there only means Claude Code asks the hook.
  The hook reads the same stored grant with a wrapper-aware matcher and allows the command with no card.
- **Codex** gets no `--allowedTools`. Every approval request reaches the hook.

So `--allowedTools` is a shortcut, not the authority. A head scope covers the next command with a different variable value or a different wrapper.
A literal prefix such as `Bash(env APP_WORKSPACE=demo python3:*)` would miss it and raise a fresh card.

## Consequences

- `agent_permission::tests::a_stored_offer_allows_the_same_wrapped_command_with_no_card` pins the request path.
  It stores each offered narrow and session scope, then sends the same wrapped command on both backends and expects no card.
- `a_wrapped_command_is_never_offered_its_wrapper` pins that no scope or deny names a head from `GRANTS_NOTHING_HEADS`.
- A backend that stops consulting the hook on a literal miss would break this. The tests above model only Lucidos's side.

## Alternatives considered

- **Offer the literal prefix through the head.** The plan first chose this.
  It needs a second pattern form in Lucidos's matcher, narrows the grant to one variable value, and fixes no observed failure.
- **Offer the wrapper (`Bash(env:*)`).** A wrapper runs its arguments, so the grant would cover any command.
