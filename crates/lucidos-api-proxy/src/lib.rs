#![deny(clippy::print_stdout, clippy::print_stderr)]

#[macro_use]
extern crate lucidos_engine;

pub use lucidos_engine::*;
pub mod api;
pub mod engine;
pub mod port;

pub use engine::proxy_wasm_signer::jit_selftest;
pub use port::ApiProxyPort;

/// INVARIANT: Hidden re-exports of crate-internal items exercised by the wasmtime
/// integration tests in `tests/proxy_wasm_engine.rs` and `tests/wasm_signers.rs`.
///
/// **Why this exists.** Those tests originally lived in `#[cfg(test)]`
/// `mod tests` blocks inside `engine/proxy_wasm_*.rs` and friends. Each
/// test created a `wasmtime::Engine` (and a `Module`/`Store`), all of
/// which `MAP_JIT`-`mmap` JIT memory and exchange Mach messages with
/// the kernel under macOS. Moving the tests to a separate `[[test]]`
/// binary gives them their own process — own per-process budget — and
/// avoids exhausting Mach IPC ports.
///
/// `#[doc(hidden)]` keeps these out of public API docs. They're
/// re-exported individually (not as whole modules) because `pub use`
/// of a `pub(crate)` module is rejected (E0365).
#[doc(hidden)]
pub mod __wasm_test_internals {
    pub use crate::engine::proxy_auth_layer::{AuthLayer, AuthMutation, BodyView, LayerInput};
    pub use crate::engine::proxy_token_cache::ProxyTokenCache;
    pub use crate::engine::proxy_wasm_host::{
        register_host_imports, HostState, LogBudget, LOG_BYTES_PER_INVOCATION,
        LOG_LINES_PER_INVOCATION,
    };
    pub use crate::engine::proxy_wasm_signer::{
        build_wasmtime_engine, load_wasm_modules, BodyMode, CompiledModule, CredentialHandle,
        SecretResolver, SignInput, SignInputBody, SignOutput, SignerLimits, WasmManifest,
        WasmSignerLayer, CAP_READ_PRIOR_HEADERS, CAP_REPLACE_BODY, WITHHELD_HEADER_VALUE,
    };
    pub use wasmtime::Engine;

    use std::collections::HashMap;

    pub struct MapResolver(pub HashMap<String, Vec<u8>>);

    #[async_trait::async_trait]
    impl SecretResolver for MapResolver {
        async fn resolve(&self, credential_id: &str) -> Result<Vec<u8>, String> {
            self.0
                .get(credential_id)
                .cloned()
                .ok_or_else(|| format!("test resolver: no credential `{credential_id}`"))
        }
    }
}

#[cfg(test)]
#[doc(hidden)]
pub mod test_support {
    pub use lucidos_engine::test_support::*;

    pub async fn setup_test_db() -> (sqlx::PgPool, String) {
        crate::core::secret_store::key_store::install_test_key_store();
        lucidos_engine::test_support::setup_test_db().await
    }
}
