use super::LucidosEngine;
use crate::engine::thread_events::MessageOrigin;
use crate::engine::types::CcCommandsInfo;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

pub mod control;
pub mod merge_session;
pub mod spawn;

pub(crate) fn lookup_repo_commands_in_cache(
    cache: &HashMap<String, CcCommandsInfo>,
    repo_path: &str,
    agent_id: &crate::runtime::AgentId,
) -> CcCommandsInfo {
    let key = crate::runtime::agent_commands::commands_cache_key(repo_path, agent_id);
    cache.get(&key).cloned().unwrap_or_default()
}

pub(crate) fn hardening_succeeded(cancel_token_cancelled: bool, marker_present: bool) -> bool {
    !cancel_token_cancelled && marker_present
}

pub(crate) fn change_applied_concurrently(
    change_status: Option<crate::core::changes::ChangeStatus>,
) -> bool {
    change_status == Some(crate::core::changes::ChangeStatus::Applied)
}

#[cfg(test)]
pub(crate) use crate::engine::continuation_reason::STALE_RESUME_ERROR;

pub(crate) use crate::engine::types::SpawnAgentThreadParams;

#[cfg(test)]
pub(crate) use crate::engine::ports::agent_loop::settle_stuck_running_thread;
pub(crate) use crate::engine::ports::agent_loop::{emit_background_task_failure, stop_refusal};

pub use crate::engine::types::StopReason;

pub use crate::engine::ports::agent_loop::{RungPick, RungPickOutcome};

pub(crate) const SESSION_ALREADY_WAITING: &str = "Session is already waiting";

use crate::engine::session_claim_refusal::SESSION_STOPPING_MESSAGE;
#[cfg(test)]
pub(crate) use crate::engine::session_claim_refusal::{
    APPLY_IN_PROGRESS_MESSAGE, DISCARD_IN_PROGRESS_MESSAGE,
};

pub(crate) enum DiscardTarget {
    NoSession,
    Claimed {
        worktree: PathBuf,
        /// INVARIANT: The branch the reset may rewind. The worktree is reset only while
        /// it is still checked out on it.
        branch: String,
        claimant: tokio::sync::mpsc::UnboundedSender<crate::engine::AgentUserInput>,
    },
}

pub(crate) fn claim_for_discard(
    sessions: &mut HashMap<Uuid, crate::engine::AgentSession>,
    thread_id: Uuid,
) -> Result<DiscardTarget, Box<dyn std::error::Error + Send + Sync>> {
    let Some(session) = sessions.get_mut(&thread_id) else {
        return Ok(DiscardTarget::NoSession);
    };
    if let Some(refusal) = stop_refusal(session) {
        return Err(refusal.into());
    }
    if session.pending_stop.is_some() {
        return Err(SESSION_STOPPING_MESSAGE.into());
    }
    let worktree = session
        .worktree_path
        .clone()
        .ok_or("No worktree for this session")?;
    let branch = session
        .branch_name
        .clone()
        .ok_or("No branch for this session")?;
    session.change_claim = Some(crate::engine::types::ChangeClaim::Discard);
    Ok(DiscardTarget::Claimed {
        worktree,
        branch,
        claimant: session.msg_tx.clone(),
    })
}

pub use crate::engine::agent_host::SettleTerminal;

#[allow(clippy::too_many_arguments)]
pub fn spawn_hardening_session(
    engine: &LucidosEngine,
    thread_id: Uuid,
    worktree_path: PathBuf,
    branch_name: String,
    auto_apply_change_id: Option<Uuid>,
    batch_id: Option<Uuid>,
    actor: Option<MessageOrigin>,
) {
    use spawn::CodingAgentSpawnExt;
    engine.spawn_hardening_session(
        thread_id,
        worktree_path,
        branch_name,
        auto_apply_change_id,
        batch_id,
        actor,
    );
}

pub fn spawn_merge_session(
    engine: &LucidosEngine,
    thread_id: Uuid,
    claim: crate::engine::ApplyClaim,
    description: &str,
) {
    use merge_session::MergeSessionExt;
    engine.spawn_merge_session(thread_id, claim, description);
}

#[allow(clippy::too_many_arguments)]
pub async fn run_merge_session_tier2(
    engine: &LucidosEngine,
    thread_id: Uuid,
    claim: &crate::engine::ApplyClaim,
    thread_hold: crate::engine::session_claim::SpawnClaim,
    worktree_path: &Path,
    branch_name: &str,
    description: &str,
    resume_token: Option<String>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use merge_session::MergeSessionExt;
    engine
        .run_merge_session_tier2(
            thread_id,
            claim,
            thread_hold,
            worktree_path,
            branch_name,
            description,
            resume_token,
        )
        .await
}

pub async fn stop_agent(
    engine: &Arc<LucidosEngine>,
    reason: StopReason,
    thread_id: Option<Uuid>,
    actor: Option<MessageOrigin>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use control::ControlExt;
    engine.stop_agent(reason, thread_id, actor).await
}

pub async fn interrupt_agent(
    engine: &LucidosEngine,
    thread_id: Option<Uuid>,
    actor: Option<MessageOrigin>,
    terminal: SettleTerminal,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    use control::ControlExt;
    engine.interrupt_agent(thread_id, actor, terminal).await
}

pub async fn stop_turn_for_hold(
    engine: &LucidosEngine,
    thread_id: Uuid,
    actor: Option<MessageOrigin>,
) -> bool {
    use control::ControlExt;
    engine.stop_turn_for_hold(thread_id, actor).await
}

pub async fn auto_apply_proposed_change(
    engine: &Arc<LucidosEngine>,
    request_id: Uuid,
    actor: Option<MessageOrigin>,
) {
    use spawn::CodingAgentSpawnExt;
    engine.auto_apply_proposed_change(request_id, actor).await
}

pub fn spawn_apply_after_session_harden(
    engine: &LucidosEngine,
    thread_id: Uuid,
    change_id: Uuid,
    batch_id: Option<Uuid>,
    answered: tokio::sync::oneshot::Receiver<crate::engine::types::InputAnswered>,
    actor: Option<MessageOrigin>,
) {
    use spawn::CodingAgentSpawnExt;
    engine.spawn_apply_after_session_harden(thread_id, change_id, batch_id, answered, actor);
}

pub async fn run_agent_thread_spawn(
    engine: &Arc<LucidosEngine>,
    params: SpawnAgentThreadParams,
    thread_id: Uuid,
) {
    use spawn::CodingAgentSpawnExt;
    engine
        .clone()
        .run_agent_thread_spawn(params, thread_id)
        .await
}

#[cfg(test)]
#[path = "../coding_agent_tests/cache_status.rs"]
mod cache_status_tests;

#[cfg(test)]
#[path = "../coding_agent_tests/settle.rs"]
mod settle_tests;

#[cfg(test)]
#[path = "../coding_agent_tests/session.rs"]
mod session_tests;
