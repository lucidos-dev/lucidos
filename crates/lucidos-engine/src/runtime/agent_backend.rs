//! Trait boundary between the engine / API layers and the concrete coding-agent,
//! Python, and headless-browser process drivers.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::PgPool;

use crate::core::script_output::ScriptSuccess;
use crate::engine::event_bus::EventBus;
use crate::llm::model_registry::ModelRegistry;
use crate::llm::LlmProvider;

use super::agent_sandbox::Sandbox;

/// Shared engine handles a coding-agent driver needs when constructed.
#[derive(Clone)]
pub struct CodingAgentContext {
    pub event_bus: EventBus,
    pub model_registry: ModelRegistry,
    pub llm: Arc<std::sync::RwLock<Arc<dyn LlmProvider>>>,
}

/// Process-backed Python execution surface used by tools, scheduled scripts,
/// and event hooks.
#[async_trait]
pub trait PythonBackend: Send + Sync {
    fn python_bin(&self) -> &Path;

    async fn ensure_venv(&self) -> Result<(), String>;

    async fn ensure_packages(&self, sandbox: &Sandbox, packages: &[&str]) -> Result<(), String>;

    async fn execute_file_with_env(
        &self,
        sandbox: &Sandbox,
        script_path: &Path,
        env_vars: Vec<(String, String)>,
    ) -> Result<ScriptSuccess, String>;

    async fn execute_staged(
        &self,
        sandbox: &Sandbox,
        code: &str,
        env_vars: Vec<(String, String)>,
        staging_dir: &Path,
    ) -> Result<String, String>;
}

/// Process-backed headless browser surface used by browser tools and shutdown.
#[async_trait]
pub trait BrowserBackend: Send + Sync {
    async fn open(
        &self,
        session_key: &str,
        url: &str,
        wait_for: Option<&str>,
        visible: bool,
    ) -> Result<String, String>;

    async fn extract(
        &self,
        session_key: &str,
        selector: &str,
        format: &str,
    ) -> Result<String, String>;

    async fn click(
        &self,
        session_key: &str,
        selector: &str,
        wait_navigation: bool,
    ) -> Result<String, String>;

    async fn type_text(
        &self,
        session_key: &str,
        selector: &str,
        text: &str,
        clear: bool,
        press_enter: bool,
    ) -> Result<String, String>;

    async fn evaluate(&self, session_key: &str, script: &str) -> Result<String, String>;

    async fn screenshot(
        &self,
        session_key: &str,
        path: &str,
        selector: Option<&str>,
        full_page: bool,
        url: Option<&str>,
    ) -> Result<String, String>;

    async fn close(&self, session_key: &str) -> Result<String, String>;

    async fn close_all(&self) -> Result<String, String>;

    async fn clear_data(&self) -> Result<String, String>;
}

/// Factory for Python and headless-browser runtimes.
#[async_trait]
pub trait AgentBackend: Send + Sync {
    fn new_python(&self, workspace_path: PathBuf) -> Result<Arc<dyn PythonBackend>, String>;

    fn new_browser(&self, workspace_path: PathBuf, pool: PgPool) -> Arc<dyn BrowserBackend>;
}

/// Test-only backend stub used by engine/API fixtures that do not spawn real
/// local runtime drivers.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Default, Clone, Copy)]
pub struct StubAgentBackend;

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl AgentBackend for StubAgentBackend {
    fn new_python(&self, workspace_path: PathBuf) -> Result<Arc<dyn PythonBackend>, String> {
        Ok(Arc::new(StubPythonBackend {
            python_bin: workspace_path.join(".lucidos/venv/bin/python"),
        }))
    }

    fn new_browser(&self, _workspace_path: PathBuf, _pool: PgPool) -> Arc<dyn BrowserBackend> {
        Arc::new(StubBrowserBackend)
    }
}

#[cfg(any(test, feature = "test-support"))]
struct StubPythonBackend {
    python_bin: PathBuf,
}

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl PythonBackend for StubPythonBackend {
    fn python_bin(&self) -> &Path {
        &self.python_bin
    }

    async fn ensure_venv(&self) -> Result<(), String> {
        Err("StubPythonBackend::ensure_venv called without a runtime driver".into())
    }

    async fn ensure_packages(&self, _sandbox: &Sandbox, _packages: &[&str]) -> Result<(), String> {
        Err("StubPythonBackend::ensure_packages called without a runtime driver".into())
    }

    async fn execute_file_with_env(
        &self,
        _sandbox: &Sandbox,
        _script_path: &Path,
        _env_vars: Vec<(String, String)>,
    ) -> Result<ScriptSuccess, String> {
        Err("StubPythonBackend::execute_file_with_env called without a runtime driver".into())
    }

    async fn execute_staged(
        &self,
        _sandbox: &Sandbox,
        _code: &str,
        _env_vars: Vec<(String, String)>,
        _staging_dir: &Path,
    ) -> Result<String, String> {
        Err("StubPythonBackend::execute_staged called without a runtime driver".into())
    }
}

#[cfg(any(test, feature = "test-support"))]
struct StubBrowserBackend;

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl BrowserBackend for StubBrowserBackend {
    async fn open(
        &self,
        _session_key: &str,
        _url: &str,
        _wait_for: Option<&str>,
        _visible: bool,
    ) -> Result<String, String> {
        Err("StubBrowserBackend::open called without a runtime driver".into())
    }

    async fn extract(
        &self,
        _session_key: &str,
        _selector: &str,
        _format: &str,
    ) -> Result<String, String> {
        Err("StubBrowserBackend::extract called without a runtime driver".into())
    }

    async fn click(
        &self,
        _session_key: &str,
        _selector: &str,
        _wait_navigation: bool,
    ) -> Result<String, String> {
        Err("StubBrowserBackend::click called without a runtime driver".into())
    }

    async fn type_text(
        &self,
        _session_key: &str,
        _selector: &str,
        _text: &str,
        _clear: bool,
        _press_enter: bool,
    ) -> Result<String, String> {
        Err("StubBrowserBackend::type_text called without a runtime driver".into())
    }

    async fn evaluate(&self, _session_key: &str, _script: &str) -> Result<String, String> {
        Err("StubBrowserBackend::evaluate called without a runtime driver".into())
    }

    async fn screenshot(
        &self,
        _session_key: &str,
        _path: &str,
        _selector: Option<&str>,
        _full_page: bool,
        _url: Option<&str>,
    ) -> Result<String, String> {
        Err("StubBrowserBackend::screenshot called without a runtime driver".into())
    }

    async fn close(&self, _session_key: &str) -> Result<String, String> {
        Ok("No browser session open.".into())
    }

    async fn close_all(&self) -> Result<String, String> {
        Ok("Closed 0 browser sessions.".into())
    }

    async fn clear_data(&self) -> Result<String, String> {
        Ok("Cleared browser data.".into())
    }
}
