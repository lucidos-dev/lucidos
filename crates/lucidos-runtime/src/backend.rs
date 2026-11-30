//! Concrete local subprocess implementation of `AgentBackend`, `PythonBackend`,
//! and `BrowserBackend`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::PgPool;

use crate::runtime::agent_backend::{
    AgentBackend, BrowserBackend, CodingAgentContext, PythonBackend,
};
use crate::runtime::agent_runtime::{AgentBinaryStatus, AgentRuntime, CodingAgent, SpawnArgs};
use crate::runtime::agent_sandbox::Sandbox;
use crate::runtime::browser::BrowserRuntime;
use crate::runtime::python::PythonRuntime;

/// Production implementation backed by the local subprocess drivers.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalAgentBackend;

#[async_trait]
impl AgentBackend for LocalAgentBackend {
    fn coding_agent(&self, agent: CodingAgent, _ctx: &CodingAgentContext) -> Arc<dyn AgentRuntime> {
        match agent {
            CodingAgent::ClaudeCode => panic!(
                "ClaudeCodeRuntime lives in lucidos-agent-claude-code; register ClaudeCodeDriver in AgentRegistry"
            ),
            CodingAgent::Codex => panic!(
                "CodexRuntime lives in lucidos-agent-codex; register CodexDriver in AgentRegistry"
            ),
            CodingAgent::Pi => panic!(
                "PiRuntime lives in lucidos-agent-pi; register PiDriver in AgentRegistry"
            ),
        }
    }

    async fn detect_agent_binary_with_version(
        &self,
        agent: CodingAgent,
        override_path: Option<&str>,
    ) -> AgentBinaryStatus {
        lucidos_engine::runtime::detect_agent_binary_with_version(agent, override_path).await
    }

    fn profile_env(
        &self,
        agent: CodingAgent,
        args: &SpawnArgs<'_>,
    ) -> std::io::Result<Vec<(OsString, OsString)>> {
        crate::runtime::agent_profile::profile_env(agent, args)
    }

    fn new_python(&self, workspace_path: PathBuf) -> Result<Arc<dyn PythonBackend>, String> {
        PythonRuntime::new(workspace_path)
            .map(|runtime| Arc::new(runtime) as Arc<dyn PythonBackend>)
    }

    fn new_browser(&self, workspace_path: PathBuf, pool: PgPool) -> Arc<dyn BrowserBackend> {
        Arc::new(BrowserRuntime::new(workspace_path, pool))
    }
}

#[async_trait]
impl PythonBackend for PythonRuntime {
    fn python_bin(&self) -> &Path {
        PythonRuntime::python_bin(self)
    }

    async fn ensure_venv(&self) -> Result<(), String> {
        PythonRuntime::ensure_venv(self).await
    }

    async fn ensure_packages(&self, sandbox: &Sandbox, packages: &[&str]) -> Result<(), String> {
        PythonRuntime::ensure_packages(self, sandbox, packages).await
    }

    async fn execute_file_with_env(
        &self,
        sandbox: &Sandbox,
        script_path: &Path,
        env_vars: Vec<(String, String)>,
    ) -> Result<lucidos_core::core::script_output::ScriptSuccess, String> {
        PythonRuntime::execute_file_with_env(self, sandbox, script_path, env_vars).await
    }

    async fn execute_staged(
        &self,
        sandbox: &Sandbox,
        code: &str,
        env_vars: Vec<(String, String)>,
        staging_dir: &Path,
    ) -> Result<String, String> {
        PythonRuntime::execute_staged(self, sandbox, code, env_vars, staging_dir).await
    }
}

#[async_trait]
impl BrowserBackend for BrowserRuntime {
    async fn open(
        &self,
        session_key: &str,
        url: &str,
        wait_for: Option<&str>,
        visible: bool,
    ) -> Result<String, String> {
        BrowserRuntime::open(self, session_key, url, wait_for, visible).await
    }

    async fn extract(
        &self,
        session_key: &str,
        selector: &str,
        format: &str,
    ) -> Result<String, String> {
        BrowserRuntime::extract(self, session_key, selector, format).await
    }

    async fn click(
        &self,
        session_key: &str,
        selector: &str,
        wait_navigation: bool,
    ) -> Result<String, String> {
        BrowserRuntime::click(self, session_key, selector, wait_navigation).await
    }

    async fn type_text(
        &self,
        session_key: &str,
        selector: &str,
        text: &str,
        clear: bool,
        press_enter: bool,
    ) -> Result<String, String> {
        BrowserRuntime::type_text(self, session_key, selector, text, clear, press_enter).await
    }

    async fn evaluate(&self, session_key: &str, script: &str) -> Result<String, String> {
        BrowserRuntime::evaluate(self, session_key, script).await
    }

    async fn screenshot(
        &self,
        session_key: &str,
        path: &str,
        selector: Option<&str>,
        full_page: bool,
        url: Option<&str>,
    ) -> Result<String, String> {
        BrowserRuntime::screenshot(self, session_key, path, selector, full_page, url).await
    }

    async fn close(&self, session_key: &str) -> Result<String, String> {
        BrowserRuntime::close(self, session_key).await
    }

    async fn close_all(&self) -> Result<String, String> {
        BrowserRuntime::close_all(self).await
    }

    async fn clear_data(&self) -> Result<String, String> {
        BrowserRuntime::clear_data(self).await
    }
}
