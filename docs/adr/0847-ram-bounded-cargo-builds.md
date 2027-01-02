# 0847: Bound build slots and Cargo jobs by host RAM and defer early Cargo suites

- **Status**: Accepted
- **Date**: 2026-12-02
- **Amends**: ADR 0070, ADR 0210, ADR 0292

## Context

Under ADR 0070 and ADR 0210, a 48 GB Mac derived 3 build slots (`(48 - 8) / 12`).
A solo build also received up to 18 parallel `CARGO_BUILD_JOBS`. One `make lint`
holds ~4.5 GB RSS (`rustc` 2.6 GB plus `clippy-driver` 1.9 GB), and `Cargo.toml`
used `codegen-units = 256` with `CARGO_INCREMENTAL=1`.

At the same time, ADR 0292's `harden-suites.sh start --early` launched full
Cargo suites during review rounds and discarded them whenever a review produced
a fix. On a 48 GB Mac, repeated speculative Cargo runs ratcheted the macOS VM
compressor past 24 GB and tripped `build-memory-gate.sh`. `CARGO_INCREMENTAL=1`
also blocked `sccache` from caching workspace crates across worktrees.

The plan is `docs/plans/2026-12-02-harden-convergence-cap.md`.

## Decision

Cut local Cargo memory pressure in four places without sharing `CARGO_TARGET_DIR`
(ADR 0311):

1. **RAM-bounded slot capacity and `CARGO_BUILD_JOBS`.** In
   `crates/lucidos-build-slot/src/lib.rs`, raise `GIB_HOST_RESERVE` to `16` and
   `GIB_PER_BUILD` to `16` so a 48 GB host derives 2 slots instead of 3. Add
   `job_budget(ncpu, holders, capacity, total_ram_bytes)` with
   `GIB_PER_CARGO_JOB = 5`. A 48 GB host grants 6 jobs solo and 3 per slot at 2
   holders, while 128 GB+ hosts keep full core count. Explicit caller
   `CARGO_BUILD_JOBS` still wins untouched. Add `clear_capacity` and
   `lucidos build-slot --reset-capacity` to remove stale pinned capacity files.
2. **Lower `codegen-units` in `Cargo.toml`.** Set `codegen-units = 32` in
   `[profile.dev]` and `[profile.local-release]` to cut LLVM peak memory.
3. **Pre-review `precheck` and non-Cargo `--early`.** Add
   `scripts/harden-suites.sh precheck` to run `cargo check --locked` on touched
   crates before Round 1 review on Rust diffs. Make `start --early` skip
   Cargo-backed suites and `codegen-step`, running only non-Cargo suites during
   review. Phase 4.5 then runs Cargo suites once and carries passed non-Cargo
   suites forward.
4. **Disable incremental compilation in `harden-suites.sh`'s Cargo lane.** Export
   `CARGO_INCREMENTAL=0` in the Cargo lane so content-addressed `sccache` caches
   workspace crates safely across worktrees.

## Rationale

`rustc` and LLVM memory scale with parallel Cargo jobs and codegen units.
Bounding both slot count and `CARGO_BUILD_JOBS` by host RAM prevents smaller
laptops from thrashing swap while leaving large Linux hosts at full speed.

Running `cargo check` once before Round 1 catches compile errors before spending
review tokens. Deferring heavy Cargo suites until after reviews settle avoids
discarding gigabytes of work on every fix round.

## Consequences

- 16 to 48 GB machines run fewer concurrent Rust builds with bounded LLVM RAM,
  avoiding VM compressor spirals and `build-memory-gate.sh` refusals.
- Large hosts (96 to 128 GB+) keep full core utilization.
- Phase 4.5 runs the full Cargo lane once after reviews settle, carrying passed
  non-Cargo suites from `--early`.
- Worktrees keep isolated `target/` directories per ADR 0311.

## Alternatives considered

- **Sharing `CARGO_TARGET_DIR` or pooling target directories.** Rejected because
  ADR 0311 reproduced silent mislinking from Cargo mtime checks.
- **Removing `--early` completely.** Rejected because non-Cargo suites
  (`lint-static`, `scripts`, `ts`, `vite`) are cheap and still overlap cleanly
  with review sub-threads.
- **Hard-coding a global `CARGO_BUILD_JOBS` cap.** Rejected because it would
  throttle 128 GB Linux build hosts unnecessarily.
