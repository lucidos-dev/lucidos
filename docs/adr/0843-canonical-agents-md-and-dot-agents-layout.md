# 0843: Adopt AGENTS.md and .agents/ as the canonical repo agent layout with .claude/ symlinks

- **Status**: Accepted
- **Date**: 2026-11-29

## Context

Lucidos supports three coding-agent backends: Claude Code, Codex and Pi.
Previously, this repository kept its working agreement in `CLAUDE.md` and its skills, rules and commands under `.claude/`.

That layout created concrete parity gaps across backends.
Codex 0.172.0 discovers skills from `.agents/skills/` and found zero of the 15 repo skills under `.claude/skills/`.
Pi dropped 6 of 15 skills because unquoted colons in YAML descriptions failed strict parsing.
Claude Code 2.1.332 natively loads `AGENTS.md` when `CLAUDE.md` is absent, and both Codex and Pi load `AGENTS.md` natively.

## Decision

Move the canonical root working agreement to `AGENTS.md` with no `CLAUDE.md` copy, and move canonical skills, rules and commands to `.agents/{skills,rules,commands}`.
Expose `.claude/{skills,rules,commands}` as relative symlinks to `../.agents/{skills,rules,commands}` while keeping Claude-specific hooks and settings under `.claude/`.
Update `startup_instructions/mod.rs` to mirror `AGENTS.md` when `CLAUDE.md` is absent, preserving Claude Code prompt-cache sharing (ADR 0513).

## Rationale

One canonical source under provider-agnostic paths lets Claude Code, Codex and Pi share the same instructions with zero duplicated files.
The three relative `.claude/*` symlinks preserve Claude Code discovery and existing engine paths without duplicating content.

This decision is orthogonal to [ADR 0004](0004-codex-as-second-coding-agent.md), which rejected runtime injection of `AGENTS.md` into external user repositories.
ADR 0004's prohibition against injecting `AGENTS.md` into user repos stands unchanged.
This ADR governs only Lucidos's own checked-in repository layout.
Likewise, `codex.rs` keeps its `CLAUDE.md` project-doc fallback so Codex still reads `CLAUDE.md` in external repos that lack `AGENTS.md`.

## Consequences

- Claude Code, Codex and Pi all load `AGENTS.md` natively in both Lucidos-managed and manual checkouts.
- Codex and manual Pi discover all 15 skills from `.agents/skills/`; Claude Code and Lucidos Pi read the same files through `.claude/skills`.
- `scripts/check-skills.sh` enforces strict YAML skill frontmatter, relative `.claude/*` symlinks and the absence of a duplicate `CLAUDE.md`.
- `scripts/rules-for.sh` lets Codex and Pi look up always-loaded and path-scoped rules under `.agents/rules/`.
- Claude Code prompt-cache sharing (`startup_instructions/mod.rs`) continues working for `AGENTS.md`-only checkouts while preserving `CLAUDE.md` precedence.
- `lucidos_cli.rs` and `restart_detection.rs` embed and track `.agents/skills/lucidos-cli/SKILL.md` directly, and `a_file_a_binary_embeds_requires_a_restart` rejects symlinked `include_str!` paths.
- Updating `prompts.rs` and `lucidos_cli.rs` runtime skill-install paths to reference `.agents/` remains a small follow-up for the Rust-lanes track.

## Alternatives considered

- **Keep `CLAUDE.md` and `.claude/` as canonical with `.agents/` symlinks.**
  Rejected because the repository should use provider-agnostic canonical paths rather than making Codex and Pi depend on `.claude/` as the source of truth.
- **Maintain both `CLAUDE.md` and `AGENTS.md`.**
  Rejected because Claude Code ignores `AGENTS.md` whenever `CLAUDE.md` exists, and two root files invite drift.
- **Inject `AGENTS.md` at runtime for Codex.**
  Already rejected by ADR 0004 because runtime injection dirties external repositories and leaks through shared git excludes.
