//! Where a thread terminal's shell starts, and with which agent profile
//! (ADR 0820 decisions 2 and 3).
//!
//! INVARIANT: A chat thread's shell starts in `<workspace>/data`. A
//! coding-agent thread's shell starts in its worktree, with the profile
//! folders its agent resolves.

use std::ffi::OsString;
use std::path::PathBuf;

use uuid::Uuid;

use crate::engine::agent_sign_in::{self, ContextError};
use crate::engine::sign_in_contexts::SignInContext;
use crate::engine::LucidosEngine;
use crate::runtime::CodingAgent;

#[derive(Debug)]
pub(crate) struct TerminalFolder {
    pub cwd: PathBuf,
    pub profile: Vec<(OsString, OsString)>,
}

#[derive(Debug)]
pub(crate) enum FolderError {
    NoSuchThread,
    NoWorkingFolder,
    WorkingFolderRemoved,
    Failed(String),
}

pub(crate) async fn resolve(
    engine: &LucidosEngine,
    thread_id: Uuid,
    user_env: &[(String, String)],
) -> Result<TerminalFolder, FolderError> {
    let row: Option<(bool, Option<String>, String)> = sqlx::query_as(
        "SELECT is_coding_agent, coding_agent, archive_state FROM thread_summaries \
         WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_optional(engine.pool())
    .await
    .map_err(|e| FolderError::Failed(e.to_string()))?;
    let (is_coding_agent, agent, archive_state) = row.ok_or(FolderError::NoSuchThread)?;
    if !is_coding_agent {
        return Ok(TerminalFolder {
            cwd: engine.workspace_path().join("data"),
            profile: Vec::new(),
        });
    }
    let agent = engine
        .agent_registry()
        .parse_stored_agent(agent.as_deref())
        .map_err(FolderError::Failed)?;
    let archived = archive_state == "archived";
    coding_agent_folder(engine, thread_id, agent, archived, user_env).await
}

async fn coding_agent_folder(
    engine: &LucidosEngine,
    thread_id: Uuid,
    agent: CodingAgent,
    archived: bool,
    user_env: &[(String, String)],
) -> Result<TerminalFolder, FolderError> {
    let context = if archived {
        durable_context(engine, thread_id, agent, archived, user_env).await?
    } else {
        match agent_sign_in::sign_in_context(engine, thread_id, agent).await {
            Ok(context) => context,
            Err(ContextError::ThreadNotFound) => return Err(FolderError::NoSuchThread),
            Err(ContextError::Database(e)) => return Err(FolderError::Failed(e.to_string())),
            Err(ContextError::WrongAgent | ContextError::Unavailable) => {
                durable_context(engine, thread_id, agent, archived, user_env).await?
            }
        }
    };
    let args = context.spawn_args(engine.workspace_path(), thread_id);
    let profile = engine
        .agent_registry
        .profile_env(&agent.agent_id(), &args)
        .map_err(|e| FolderError::Failed(e.to_string()))?;
    Ok(TerminalFolder {
        cwd: context.cwd.clone(),
        profile,
    })
}

/// The context the agent's next spawn would build, for a thread that has not
/// run since the engine started.
async fn durable_context(
    engine: &LucidosEngine,
    thread_id: Uuid,
    agent: CodingAgent,
    archived: bool,
    user_env: &[(String, String)],
) -> Result<SignInContext, FolderError> {
    let failed = |e: &dyn std::fmt::Display| FolderError::Failed(e.to_string());
    let cwd = agent_sign_in::thread_cwd(engine, thread_id)
        .await
        .map_err(|e| failed(&e))?
        .ok_or(if archived {
            FolderError::WorkingFolderRemoved
        } else {
            FolderError::NoWorkingFolder
        })?;
    let account_pin = if engine
        .agent_registry
        .capabilities(&agent.agent_id())
        .is_some_and(|c| c.supports_account_pin)
    {
        crate::engine::agent_session::lookup_pinned_cc_config_dir(engine.pool(), thread_id)
            .await
            .map_err(|e| failed(&e))?
            .map(|pin| pin.resolve(user_env))
    } else {
        None
    };
    let sandbox =
        crate::runtime::agent_sandbox::Sandbox::resolve(engine.pool(), engine.workspace_path())
            .await
            .map_err(|e| failed(&e))?;
    Ok(SignInContext {
        agent,
        cwd,
        user_env: user_env.to_vec(),
        binary_override: agent_sign_in::configured_binary_override(engine, agent).await,
        account_pin,
        sandbox,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pi_next_has_no_terminal_folder() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
        let thread_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries
             (thread_id, title, source, is_coding_agent, coding_agent, message_count, last_activity, has_response, is_saved)
             VALUES ($1, 't', 'claude_code', TRUE, 'pi-next', 1, NOW(), FALSE, FALSE)"
        )
        .bind(thread_id)
        .execute(&pool)
        .await
        .unwrap();

        assert!(matches!(resolve(&engine, thread_id, &[]).await,
            Err(FolderError::Failed(message)) if message.contains("pi-next")));

        drop(engine);
        pool.close().await;
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn pi_thread_resolves_its_worktree_with_empty_profile() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
        let thread_id = Uuid::new_v4();
        let worktree = crate::engine::session_queries::deterministic_worktree_path(
            engine.workspace_path(),
            thread_id,
        );
        std::fs::create_dir_all(&worktree).unwrap();
        sqlx::query(
            "INSERT INTO thread_summaries
             (thread_id, title, source, is_coding_agent, coding_agent, message_count, last_activity, has_response, is_saved)
             VALUES ($1, 't', 'claude_code', TRUE, 'pi', 1, NOW(), FALSE, FALSE)",
        )
        .bind(thread_id)
        .execute(&pool)
        .await
        .unwrap();

        let folder = resolve(&engine, thread_id, &[]).await.unwrap();
        assert_eq!(folder.cwd, worktree);
        assert!(folder.profile.is_empty());

        drop(engine);
        pool.close().await;
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn archived_chat_thread_resolves_workspace_data_folder() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
        let thread_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries
             (thread_id, title, source, is_coding_agent, archive_state, message_count, last_activity, has_response, is_saved)
             VALUES ($1, 't', 'chat', FALSE, 'archived', 1, NOW(), FALSE, FALSE)",
        )
        .bind(thread_id)
        .execute(&pool)
        .await
        .unwrap();

        let folder = resolve(&engine, thread_id, &[]).await.unwrap();
        assert_eq!(folder.cwd, engine.workspace_path().join("data"));
        assert!(folder.profile.is_empty());

        drop(engine);
        pool.close().await;
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn archived_coding_agent_thread_resolves_when_worktree_exists_and_reports_removed_when_missing(
    ) {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
        let thread_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries
             (thread_id, title, source, is_coding_agent, coding_agent, archive_state, message_count, last_activity, has_response, is_saved)
             VALUES ($1, 't', 'claude_code', TRUE, 'pi', 'archived', 1, NOW(), FALSE, FALSE)",
        )
        .bind(thread_id)
        .execute(&pool)
        .await
        .unwrap();

        assert!(matches!(
            resolve(&engine, thread_id, &[]).await,
            Err(FolderError::WorkingFolderRemoved)
        ));

        let worktree = crate::engine::session_queries::deterministic_worktree_path(
            engine.workspace_path(),
            thread_id,
        );
        std::fs::create_dir_all(&worktree).unwrap();
        let folder = resolve(&engine, thread_id, &[]).await.unwrap();
        assert_eq!(folder.cwd, worktree);
        assert!(folder.profile.is_empty());

        drop(engine);
        pool.close().await;
        crate::test_support::teardown_test_db(&db).await;
    }
}
