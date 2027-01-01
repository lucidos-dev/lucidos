# 0856: The protected-path write check resolves a variable redirect target, and counts an unresolved one as a write

- **Status**: Accepted
- **Date**: 2026-12-03

## Context

`command_guard::command_may_write_under` (ADRs 0634, 0638) decides whether a
command that names `.claude/` or another protected directory may write there.
A read-only head passed, and its redirect target was matched as text. So
`N=.claude/rules/x.md; cat > "$N"` read as "no write": the text `"$N"` names
no protected directory. A narrow grant such as `Bash(cat:*)` then covered a
write to a protected path, with no card.

The same check must still let a mention through. A handoff that writes
`N="${TMPDIR:-/tmp}/handoff.md"; cat > "$N" <<'EOF'` with a heredoc naming
`.claude/rules` only reads the protected directory.

## Decision

A redirect target with an expansion counts as a write unless every value it
can take resolves to a path outside the protected directories. Unknown is
never "no write". `command_guard/variable_targets.rs` resolves two things:

- **A plain assignment earlier in the same command.** The variable's first
  occurrence must be a standalone `N=value` that always runs. Nothing before
  it is conditional, grouped, piped, backgrounded or commented. Every later
  assignment of `N` must resolve too, and the target takes each value.
- **The temp dir, in its `${TMPDIR:-/tmp}` spelling only.** It counts as the
  scratch root when the inherited `TMPDIR` is a shared scratch root
  (`temp_dirs::inherited_tmpdir_is_scratch`) and the command never assigns
  `TMPDIR`. The path below it must be plain segments, with no `..`.

Anything else is unresolved. That covers:

- an inherited variable, a positional parameter or a loop variable;
- a variable the shell rewrites itself: `PWD`, `OLDPWD` and `_`;
- an operator such as `${N#x}` or `${N:=x}`, and a zsh modifier or subscript;
- a value holding a glob or a `~`;
- a command holding a substitution, a group, a backslash or a comment;
- a `${...}` holding a quote, a flag or another expansion;
- a quoted target the redirect reader cut off at a space;
- a target that takes more than 64 lookups or grows past 4096 bytes.

The heredoc reader also blanks the terminator line. Before, an `EOF` line read
as a head that does not only read. So a heredoc counted as a write whenever
the strict reader declined the command, as it declines a bare assignment.

## Rationale

The check decides whether a narrow grant covers a command. A wrong "no write"
is a silent protected write, while a wrong "may write" costs one card. So
the default for anything the reader cannot follow is a write.

An inherited variable cannot be resolved: the guard sees the engine's
environment, not the agent's shell. `TMPDIR` is the one exception, because
the guard already trusts it for scratch targets, under the same conditions
(`TMPDIR_SCRATCH_PREFIX`). The agent cannot rebind it without an assignment
the check sees, or a head such as `export` or `read` that already counts as a
write.

## Consequences

- `cat > "$OUT"` with an inherited `OUT` now needs a card when the command
  also names a protected directory.
- The check still gates on the command text naming a protected directory. A
  command that spells the directory only through a variable split, such as
  `D=.claude; cat > "$D/x"`, does not reach it.

## Alternatives considered

- **Resolve every variable from the engine's environment.** Wrong process: the
  agent's shell has its own environment.
- **Count every variable target as a write.** Simple, but it carded the common
  handoff idiom above, which only reads.
- **Order assignments by control flow.** A full shell evaluator is out of
  scope. Requiring the first occurrence to be an assignment that always runs
  covers the common idiom and refuses the rest.
