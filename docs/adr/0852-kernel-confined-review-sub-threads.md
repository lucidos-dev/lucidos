# 0852: Confine review sub-threads with the OS sandbox and API gate instead of a shell command allowlist

- **Status**: Accepted
- **Date**: 2026-12-02
- **Amends**: ADR 0844
- **Amended by**: [0858](0858-codex-review-native-sign-in.md) for Codex review admission.

## Context

ADR 0844 introduced engine-enforced read-only review sub-threads across Claude Code, Codex, and Pi.
Codex reviews already ran under the OS sandbox `StrictReview` write scope.
Claude Code and Pi reviews relied instead on a static shell allowlist (`review_command_allowed` and `review_shell_reads`).

Event-store analysis over two days showed 216 review command refusals, all on Pi.
The 30 refusals from the latest check were all harmless reads: plain `git log`, `ls docs/adr/*0821*`, and `cmd || true`.
Static allowlists cannot track ordinary read-only shell composition without endless patches.

## Decision

Move review sub-thread read-only enforcement to the OS sandbox (`Sandbox::for_review`, `StrictReview` write scope) on every backend: Claude Code, Codex, and Pi.
Delete `review_command_allowed` and `review_shell_reads`.
Block mutating engine HTTP API routes from review threads centrally in `mutating_gate.rs` through the attested `source_thread_id` on `LUCIDOS_AGENT_ORIGIN_TOKEN`, except driver-exempt internal harness routes.

Refuse to start a review, with a clear reason, whenever the exact write scope cannot apply.
That covers unsupported Linux hosts, inherited sandboxes, and `OwnerOptedOut` (`LUCIDOS_UNSAFE_NO_SANDBOX`).
Never fall back to an allowlist or run an unconfined review.

## Rationale

- **Kernel enforcement beats static parsing.** The OS enforces write denial for `>`, `git commit`, `sed -i`, `rm`, `touch`, and `git config` without restricting read-only shell syntax (`||`, pipes, globs, subshells, `$vars`).
- **Central API blocking beats CLI text parsing.** Checking the attested caller thread in `mutating_gate.rs` blocks every mutating `lucidos` call regardless of how a shell invokes it.
- **No persistence paths in write scope.** A review write scope holds no path a later session loads as config or runs (such as `~/.claude/settings*.json`, hooks, `~/.claude.json`, Pi profiles, `.git/`, or `.claude/`).
- **Fail closed preserves the guarantee.** Letting `OwnerOptedOut` or an unprobeable host pass would silently turn a read-only review into a writable one.

## Consequences

- Every macOS user (Seatbelt) and every Linux user whose kernel passes the exact write-scope probe runs confined reviews on all three backends.
- Linux hosts that fail the probe, and owners who opted out of the sandbox, cannot run reviews and receive a clear start failure.
- File-write tools and `ask_user_question` remain refused in the coding-agent permission path for review threads.
- Ordinary shell read commands run in review sub-threads without refusals or permission cards.
- A command-layer denylist (`review_side_effect_refusal`) blocks non-filesystem side effects that the OS write sandbox cannot express (network egress, pushes, deploys, mailers, inline script network calls).
- Network confinement stays out of scope because review agents require HTTPS access to LLM APIs. Direct unauthenticated loopback HTTP to credential-exempt engine routes is mitigated by the command-layer denylist, not kernel network isolation.

## Alternatives considered

- **Keep patching `review_command_allowed`.** Rejected because every new shell idiom (`true`, globs, pipes, `git` flags) breaks reviewers until manually added, while shell composition still risks bypasses.
- **Fall back to the static allowlist when the OS sandbox is unavailable.** Rejected because maintaining two enforcement models reintroduces the allowlist's maintenance and drift burden.
- **Parse `lucidos` CLI subcommands in shell text to block engine mutations.** Rejected because shell text can obscure invocations; `mutating_gate.rs` sees the attested origin token directly.
