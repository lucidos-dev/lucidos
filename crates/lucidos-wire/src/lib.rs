//! Pure wire data types for Lucidos REST and gateway control endpoints.
//!
//! `lucidos-wire-codegen` parses source files under `src/rest/` and
//! `src/control/` directly from disk with `syn` to generate TypeScript
//! declarations without compiling the engine. This crate stays a pure leaf
//! crate with zero workspace dependencies and only `serde`, `serde_json`,
//! `chrono`, and `uuid`.

pub mod rest;
