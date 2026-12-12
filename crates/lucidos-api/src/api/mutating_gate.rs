pub use lucidos_engine::api_shared::mutating_gate::*;

#[cfg(test)]
use axum::http::Method;

#[cfg(test)]
#[path = "mutating_gate_tests.rs"]
mod tests;
