//! Trait boundary between the engine / API layers and the concrete coding-agent,
//! Python, and headless-browser process drivers.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::PgPool;

use crate::core::script_output::ScriptSuccess;
use crate::engine::event_bus::EventBus;
use crate::engine::types::ChatImage;
use crate::llm::cc_model_discovery::CcModelCache;
use crate::llm::model_registry::ModelRegistry;
use crate::llm::LlmProvider;

use super::agent_runtime::{
    AgentBinaryStatus, AgentRuntime, CodingAgent, SessionCopyAsk, SessionCopyReply, SpawnArgs,
};
use super::agent_sandbox::{Sandbox, SandboxedCommand};
use super::pi_session_keys::{PiSessionKeys, PiWireFamily};

/// Shared engine handles a coding-agent driver needs when constructed.
#[derive(Clone)]
pub struct CodingAgentContext {
    pub event_bus: EventBus,
    pub pi_session_keys: PiSessionKeys,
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

/// Factory and out-of-band driver entry points for coding-agent, Python, and
/// browser runtimes.
#[async_trait]
pub trait AgentBackend: Send + Sync {
    fn coding_agent(&self, agent: CodingAgent, ctx: &CodingAgentContext) -> Arc<dyn AgentRuntime>;

    async fn ask_claude_side_question(
        &self,
        args: SpawnArgs<'_>,
        question: &str,
        images: &[ChatImage],
        deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>>;

    async fn ask_codex_side_question(
        &self,
        args: SpawnArgs<'_>,
        question: &str,
        image_paths: &[PathBuf],
        deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>>;

    async fn ask_pi_side_question(
        &self,
        args: SpawnArgs<'_>,
        keys: &PiSessionKeys,
        wire_family: PiWireFamily,
        question: &str,
        images: &[ChatImage],
        deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>>;

    async fn ask_session_copy(
        &self,
        args: SpawnArgs<'_>,
        text: &str,
        images: &[ChatImage],
        copy: SessionCopyAsk,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>>;

    async fn probe_cc_models(
        &self,
        args: SpawnArgs<'_>,
    ) -> Result<CcModelCache, Box<dyn std::error::Error + Send + Sync>>;

    async fn detect_agent_binary_with_version(
        &self,
        agent: CodingAgent,
        override_path: Option<&str>,
    ) -> AgentBinaryStatus;

    fn profile_env(
        &self,
        agent: CodingAgent,
        args: &SpawnArgs<'_>,
    ) -> std::io::Result<Vec<(OsString, OsString)>>;

    fn claude_auth_status_command(&self, args: &SpawnArgs<'_>)
        -> std::io::Result<SandboxedCommand>;

    fn new_python(&self, workspace_path: PathBuf) -> Result<Arc<dyn PythonBackend>, String>;

    fn new_browser(&self, workspace_path: PathBuf, pool: PgPool) -> Arc<dyn BrowserBackend>;
}

/// Test-only backend stub used by engine/API fixtures that do not spawn real
/// local runtime drivers.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Default, Clone, Copy)]
pub struct StubAgentBackend;

#[cfg(any(test, feature = "test-support"))]
struct StubAgentRuntime(CodingAgent);

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl AgentRuntime for StubAgentRuntime {
    fn kind(&self) -> CodingAgent {
        self.0
    }

    async fn spawn(
        &self,
        _args: SpawnArgs<'_>,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<super::agent_runtime::RunningAgent, Box<dyn std::error::Error + Send + Sync>> {
        Err(format!(
            "StubAgentRuntime::spawn({}) called in a test without a runtime driver",
            self.0.as_str()
        )
        .into())
    }
}

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl AgentBackend for StubAgentBackend {
    fn coding_agent(&self, agent: CodingAgent, _ctx: &CodingAgentContext) -> Arc<dyn AgentRuntime> {
        Arc::new(StubAgentRuntime(agent))
    }

    async fn ask_claude_side_question(
        &self,
        _args: SpawnArgs<'_>,
        _question: &str,
        _images: &[ChatImage],
        _deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        Err("StubAgentBackend::ask_claude_side_question called without a runtime driver".into())
    }

    async fn ask_codex_side_question(
        &self,
        _args: SpawnArgs<'_>,
        _question: &str,
        _image_paths: &[PathBuf],
        _deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        Err("StubAgentBackend::ask_codex_side_question called without a runtime driver".into())
    }

    async fn ask_pi_side_question(
        &self,
        _args: SpawnArgs<'_>,
        _keys: &PiSessionKeys,
        _wire_family: PiWireFamily,
        _question: &str,
        _images: &[ChatImage],
        _deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        Err("StubAgentBackend::ask_pi_side_question called without a runtime driver".into())
    }

    async fn ask_session_copy(
        &self,
        _args: SpawnArgs<'_>,
        _text: &str,
        _images: &[ChatImage],
        _copy: SessionCopyAsk,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        Err("StubAgentBackend::ask_session_copy called without a runtime driver".into())
    }

    async fn probe_cc_models(
        &self,
        _args: SpawnArgs<'_>,
    ) -> Result<CcModelCache, Box<dyn std::error::Error + Send + Sync>> {
        Err("StubAgentBackend::probe_cc_models called without a runtime driver".into())
    }

    async fn detect_agent_binary_with_version(
        &self,
        agent: CodingAgent,
        override_path: Option<&str>,
    ) -> AgentBinaryStatus {
        super::detect_agent_binary(agent, override_path)
    }

    fn profile_env(
        &self,
        _agent: CodingAgent,
        _args: &SpawnArgs<'_>,
    ) -> std::io::Result<Vec<(OsString, OsString)>> {
        Ok(Vec::new())
    }

    fn claude_auth_status_command(
        &self,
        _args: &SpawnArgs<'_>,
    ) -> std::io::Result<SandboxedCommand> {
        Err(std::io::Error::other(
            "StubAgentBackend::claude_auth_status_command called without a runtime driver",
        ))
    }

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::AgentRegistry;

    #[tokio::test]
    async fn stub_agent_backend_builds_legacy_agent_registry_in_canonical_order() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/lucidos_unused")
            .expect("lazy pool");
        let (event_bus, _rx) = EventBus::new(pool);
        let llm_provider: Arc<dyn LlmProvider> =
            Arc::new(crate::llm::mock::MockProvider::new("mock".to_string()));
        let ctx = CodingAgentContext {
            event_bus,
            pi_session_keys: PiSessionKeys::default(),
            model_registry: ModelRegistry::default(),
            llm: Arc::new(std::sync::RwLock::new(llm_provider)),
        };
        let backend: Arc<dyn AgentBackend> = Arc::new(StubAgentBackend);
        let registry = AgentRegistry::from_backend(&backend, &ctx);

        assert_eq!(registry.len(), CodingAgent::ALL.len());
        assert_eq!(
            registry.ids().map(|id| id.as_str()).collect::<Vec<_>>(),
            CodingAgent::WIRE_VALUES.to_vec()
        );
        assert_eq!(
            registry.legacy_default_id().as_str(),
            CodingAgent::LEGACY_DEFAULT.as_str()
        );
        assert!(registry.is_legacy_branch("claude-code/20260601-demo"));
        assert!(!registry.is_legacy_branch("lucidos-pi-demo"));
        for agent in CodingAgent::ALL {
            let driver = registry
                .get_legacy(agent)
                .expect("every legacy agent is registered");
            assert_eq!(driver.id().as_str(), agent.as_str());
            assert_eq!(driver.display_name(), agent.display_name());
        }
    }
}
