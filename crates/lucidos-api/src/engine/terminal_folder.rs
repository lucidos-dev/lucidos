//! Thin facade over `AgentLoopPort::resolve_terminal_folder` while Wave D completes Round 3.

use uuid::Uuid;

pub use crate::engine::ports::agent_loop::{FolderError, TerminalFolder};
use crate::engine::LucidosEngine;

pub(crate) async fn resolve(
    engine: &LucidosEngine,
    thread_id: Uuid,
    user_env: &[(String, String)],
) -> Result<TerminalFolder, FolderError> {
    if let Some(port) = engine.agent_loop_port() {
        return port
            .resolve_terminal_folder(engine, thread_id, user_env)
            .await;
    }
    let row: Option<(bool,)> =
        sqlx::query_as("SELECT is_coding_agent FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_optional(engine.pool())
            .await
            .map_err(|e| FolderError::Failed(e.to_string()))?;
    let (is_coding_agent,) = row.ok_or(FolderError::NoSuchThread)?;
    if !is_coding_agent {
        return Ok(TerminalFolder {
            cwd: engine.workspace_path().join("data"),
            profile: Vec::new(),
        });
    }
    Err(FolderError::Failed(
        "AgentLoopPort not registered on LucidosEngine".into(),
    ))
}
