//! The gateway's diagnostic features (ADR 0738): diagnostic bundles, drops
//! and slowness reports. The binary passes in what it owns as
//! `BundleInputs`. New diagnostic code lands here, not in the binary.

#![deny(clippy::print_stdout, clippy::print_stderr)]

pub mod diagnostic_bundle;
pub mod diagnostic_drop;
pub mod slowness;
