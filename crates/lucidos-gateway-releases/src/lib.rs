//! The gateway's release features (ADR 0738): release checks and the update
//! relay feeds and bundles. New release and update code lands here, not in
//! the binary.

#![deny(clippy::print_stdout, clippy::print_stderr)]

pub mod release_check;
pub mod update_relay;
