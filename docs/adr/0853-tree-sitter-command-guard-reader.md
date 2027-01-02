# 0853: Parse shell commands in command_guard with tree-sitter-bash using strict and literal readers

- **Status**: Accepted, amended by [ADR 0988](0988-os-blocks-workspace-deletion.md): the workspace floor it cites is gone
- **Date**: 2026-12-02

## Context

`command_guard.rs` and `command_guard/workspace_floor/` accumulated at least five separate hand-written shell tokenizers and quote state machines, totaling about 2,000 lines.
Because the guard does not know which login shell executes a command, it scanned each command under bash, zsh, and POSIX rules (`shell_segment_modes`).
Hand-rolled parsers drift from real shell grammar and cause false positives and maintenance friction across fast-path safety checks, danger floors, grant heads, and protected-path checks.

## Decision

Parse shell commands once with `tree-sitter-bash` under a time and node budget, and expose two readers over the syntax tree in `command_guard/shell_syntax.rs`:

- **Strict reader**: accepts only a narrow node-kind allowlist (plain words, quotes, concatenations, `/dev/null` redirects, fd duplications, joined by `&&`, `||`, `;`, and `|`). Only the strict reader may prove a command Safe.
- **Literal reader**: collects static words, redirect targets, substitution bodies, and exact `sh|bash|zsh -c|-lc <script>` unwraps across the tree to detect danger. It never proves a command Safe.

Keep agents on their existing shells without pinning `SHELL`.
Apply pre-checks to mark zsh-only syntax and known tree-sitter divergences as unknown.
Keep ADR 0804's unknown-syntax outcomes unchanged.

## Rationale

- **One parser replaces five tokenizers.** Consolidating into one syntax tree removes duplicated quote, escape, and separator logic across `command_guard`.
- **Two readers match proven industry design.** Codex, Claude Code, and Gemini CLI all parse with `tree-sitter-bash` and separate strict safe-proof reading from looser danger extraction.
- **Dialect-neutral strict subset avoids shell pinning.** The strict reader's subset means the same in bash and zsh, so Codex can keep `/bin/zsh -c` while zsh-only constructs fall back to unknown.
- **Fail-closed budgets bound cost.** Time and node limits prevent pathological inputs from stalling the guard and map overruns directly to unknown.

## Consequences

- `tree-sitter` and `tree-sitter-bash` join the workspace dependencies, compiled via `cc` alongside existing C dependencies (`ring`, `aws-lc-sys`).
- `shell_segment_modes` and the hand-written shell tokenizers are deleted as each caller migrates.
- Chat and coding-agent user-visible verdicts (cards, checkpoints, catastrophic refusals) stay as today, verified by replaying local workspace command history before switching.
- Python analysis (`python_program_proof`, `python_destruction_scope`) stays unchanged and remains out of scope.

## Alternatives considered

- **Pin `SHELL=/bin/bash` for every coding agent.** Rejected because Codex wraps about 97% of commands in `/bin/zsh -c` and changing user shells breaks user expectations and environment scripts.
- **Keep hand-written tokenizers and patch edge cases.** Rejected because five diverging state machines already required multi-dialect workarounds and could not guarantee grammar fidelity.
- **Use one permissive AST walker for both safety and danger.** Rejected because a walker loose enough to spot danger inside substitutions or partial parses cannot safely prove a command benign.
