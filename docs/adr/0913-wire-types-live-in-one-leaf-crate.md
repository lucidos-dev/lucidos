# 0913: Keep REST and gateway wire types in one pure leaf crate

- **Status**: Accepted
- **Date**: 2026-12-19

## Context

Lucidos REST handlers live across four tier-7 API leaf crates and the gateway
binary. Over 180 endpoints return untyped `Json<serde_json::Value>`, while the
frontend hand-maintains 322 matching TypeScript interfaces. Compiling the engine
just to generate those TypeScript types is slow.

## Decision

REST and gateway control wire types live in one pure tier `-3` support crate,
`crates/lucidos-wire`. Its only allowed dependencies are `serde`, `serde_json`,
`chrono`, and `uuid`, with zero workspace dependencies. Thread-event wire types
stay in `lucidos-events`.

## Rationale

`lucidos-wire-codegen` parses `crates/lucidos-wire` directly from disk with
`syn`. Regenerating TypeScript wire types takes under one second and never
compiles the engine. `lucidos-wire` has zero workspace dependencies. Both `lucidos-gateway` (a
front-door crate) and all four API leaf crates share it without violating
front-door isolation.

Keeping thread-event wire types in `lucidos-events` avoids moving 47 files
below tier 0. That move would create a crate with over 1,000,000 dependent
lines for zero codegen speedup, because `lucidos-wire-codegen` already reads
those files from disk.

## Consequences

- `lucidos-wire` is wired into all four API leaf crates (`lucidos-api`,
  `lucidos-api-threads`, `lucidos-api-diagnostics`, `lucidos-api-proxy`) and
  `lucidos-gateway` upfront so later family conversions never trip the
  `gained dependents` ratchet.
- [ADR 0738](0738-engine-crates-stay-small-and-wide.md) is amended narrowly to
  exempt `lucidos-wire` from the 150,000-line new-crate radius cap when its
  dependents stay within tier-7 leaves, `lucidos-engine-bin`, and front-door
  crates.
- A manifest guard test in `crates/lucidos-wire-codegen` enforces the allowed
  dependency set.
- `crates/lucidos-wire` sits in `CODEGEN_WIRE_INPUT_ROOTS` and
  `CODEGEN_COMPILE_ONLY`, so REST wire edits invalidate only the `wire` codegen
  step and keep the `engine` step a cache hit.

## Alternatives considered

- **Move thread events into `lucidos-wire` too.** That would pull 32 engine
  crates onto `lucidos-wire` and raise its blast radius above 1,100,000 lines
  with no codegen benefit.
- **Keep wire types inside each API leaf crate.** `lucidos-gateway` cannot
  depend on API leaf crates, and codegen would have to crawl five large crates
  instead of one pure data crate.
- **Wire only `lucidos-api` first.** That would stay under 150,000 lines on
  day one, but every follow-up conversion in `lucidos-api-threads` or
  `lucidos-gateway` would fail the `gained dependents` guardrail.
