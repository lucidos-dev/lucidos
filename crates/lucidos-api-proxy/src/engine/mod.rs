pub use lucidos_engine::engine::*;

pub(crate) mod proxy_wasm_host;
pub mod proxy_wasm_signer;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

/// Per-engine wasmtime runtime and compiled WASM signer module cache.
///
/// INVARIANT: Build the wasmtime engine ONCE — both `proxy_modules` (compiled
/// at startup or reload) and `WasmSignerLayer::apply` (instantiated
/// per-request in `proxy.rs`) MUST share this same engine. wasmtime interns
/// `FuncType` identity per-engine. A separate engine on either side rejects
/// the host imports as an incompatible import type or panics across slabs.
pub struct ProxyWasmState {
    pub wasm_engine: Arc<wasmtime::Engine>,
    pub proxy_modules:
        Arc<tokio::sync::RwLock<HashMap<String, Arc<proxy_wasm_signer::CompiledModule>>>>,
}

impl ProxyWasmState {
    pub fn load_for_workspace(workspace_path: &Path) -> Result<Self, String> {
        let wasm_engine = Arc::new(proxy_wasm_signer::build_wasmtime_engine()?);
        let dir = workspace_path.join("data/auth-modules");
        let modules = match proxy_wasm_signer::load_wasm_modules(&dir, &wasm_engine) {
            Ok(m) => {
                if !m.is_empty() {
                    log_legacy!(
                        "[Startup] loaded {} WASM auth module(s) from {}",
                        m.len(),
                        dir.display()
                    );
                }
                m
            }
            Err(e) => {
                log_legacy!(
                    "[Startup] WASM auth module load failed at {}: {} \
                     (proceeding with no signer modules)",
                    dir.display(),
                    e
                );
                HashMap::new()
            }
        };
        Ok(Self {
            wasm_engine,
            proxy_modules: Arc::new(tokio::sync::RwLock::new(modules)),
        })
    }
}

pub fn init_wasm_state(engine: &lucidos_engine::LucidosEngine) -> Result<(), String> {
    let _ = wasm_state(engine)?;
    Ok(())
}

pub(crate) fn wasm_state(
    engine: &lucidos_engine::LucidosEngine,
) -> Result<&ProxyWasmState, String> {
    let any = if let Some(existing) = engine.proxy_wasm_state().get() {
        existing
    } else {
        let state = Arc::new(ProxyWasmState::load_for_workspace(&engine.workspace_path)?);
        let _ = engine.proxy_wasm_state().set(state);
        engine
            .proxy_wasm_state()
            .get()
            .expect("proxy_wasm_state initialized above")
    };
    Ok(any
        .downcast_ref::<ProxyWasmState>()
        .expect("proxy_wasm_state slot holds ProxyWasmState"))
}
