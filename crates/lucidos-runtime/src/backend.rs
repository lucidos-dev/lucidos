//! Concrete local subprocess implementation of `AgentBackend`, `PythonBackend`,
//! and `BrowserBackend`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::PgPool;

use crate::engine::types::ChatImage;
use crate::llm::cc_model_discovery::CcModelCache;
use crate::runtime::agent_backend::{
    AgentBackend, BrowserBackend, CodingAgentContext, PythonBackend,
};
use crate::runtime::agent_runtime::{
    AgentBinaryStatus, AgentRuntime, CodingAgent, SessionCopyAsk, SessionCopyReply, SpawnArgs,
};
use crate::runtime::agent_sandbox::{Sandbox, SandboxedCommand};
use crate::runtime::browser::BrowserRuntime;
use crate::runtime::claude_code::ClaudeCodeRuntime;
use crate::runtime::codex::CodexRuntime;
use crate::runtime::pi::PiRuntime;
use crate::runtime::pi_session_keys::{PiSessionKeys, PiWireFamily};
use crate::runtime::python::PythonRuntime;

/// Production implementation backed by the local subprocess drivers.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalAgentBackend;

#[async_trait]
impl AgentBackend for LocalAgentBackend {
    fn coding_agent(&self, agent: CodingAgent, ctx: &CodingAgentContext) -> Arc<dyn AgentRuntime> {
        match agent {
            CodingAgent::ClaudeCode => Arc::new(ClaudeCodeRuntime),
            CodingAgent::Codex => Arc::new(CodexRuntime),
            CodingAgent::Pi => Arc::new(PiRuntime::new(
                ctx.event_bus.clone(),
                ctx.pi_session_keys.clone(),
                ctx.model_registry.clone(),
                ctx.llm.clone(),
            )),
        }
    }

    async fn ask_claude_side_question(
        &self,
        args: SpawnArgs<'_>,
        question: &str,
        images: &[ChatImage],
        deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        crate::runtime::claude_code::ask_side_question(args, question, images, deadline).await
    }

    async fn ask_codex_side_question(
        &self,
        args: SpawnArgs<'_>,
        question: &str,
        image_paths: &[PathBuf],
        deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        crate::runtime::codex_side_question::ask_side_question(
            args,
            question,
            image_paths,
            deadline,
        )
        .await
    }

    async fn ask_pi_side_question(
        &self,
        args: SpawnArgs<'_>,
        keys: &PiSessionKeys,
        wire_family: PiWireFamily,
        question: &str,
        images: &[ChatImage],
        deadline: tokio::time::Instant,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        crate::runtime::pi_side_question::ask_side_question(
            args,
            keys,
            wire_family,
            question,
            images,
            deadline,
        )
        .await
    }

    async fn ask_session_copy(
        &self,
        args: SpawnArgs<'_>,
        text: &str,
        images: &[ChatImage],
        copy: SessionCopyAsk,
    ) -> Result<SessionCopyReply, Box<dyn std::error::Error + Send + Sync>> {
        crate::runtime::claude_code::ask_session_copy(args, text, images, copy).await
    }

    async fn probe_cc_models(
        &self,
        args: SpawnArgs<'_>,
    ) -> Result<CcModelCache, Box<dyn std::error::Error + Send + Sync>> {
        crate::runtime::claude_code::probe_cc_models(args).await
    }

    async fn detect_agent_binary_with_version(
        &self,
        agent: CodingAgent,
        override_path: Option<&str>,
    ) -> AgentBinaryStatus {
        crate::runtime::detect_agent_binary_with_version(agent, override_path).await
    }

    fn profile_env(
        &self,
        agent: CodingAgent,
        args: &SpawnArgs<'_>,
    ) -> std::io::Result<Vec<(OsString, OsString)>> {
        crate::runtime::agent_profile::profile_env(agent, args)
    }

    fn claude_auth_status_command(
        &self,
        args: &SpawnArgs<'_>,
    ) -> std::io::Result<SandboxedCommand> {
        crate::runtime::claude_code::auth_status_command(args)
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
