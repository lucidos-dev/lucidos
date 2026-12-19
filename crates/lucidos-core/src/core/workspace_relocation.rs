use lucidos_home::workspace_relocation::WorkspaceRelocation;
pub use lucidos_store::core::workspace_relocation::{
    applied_sequence, native_session_starts_fresh, path_text, rebase_path_column, AppliedRelocation,
};

use super::changes_projection::ChangesProjection;
use super::store::EventStore;
use crate::engine::event_bus::{committed_event_horizon, EventBus};
use crate::engine::git_ops::{relocate_harden_marker_paths, relocate_plan_marker_paths};

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// INVARIANT: Callers have already relocated repository rows before this commits.
pub async fn commit_boot_relocation(
    bus: &EventBus,
    relocation: WorkspaceRelocation,
) -> Result<AppliedRelocation, Failure> {
    let pool = bus.pool();
    let sequence = committed_event_horizon(pool).await?;
    let mut tx = pool.begin().await?;
    ChangesProjection::relocate_workspace_paths(&mut tx, &relocation).await?;
    EventStore::relocate_coding_agent_folders(&mut tx, &relocation).await?;
    relocate_plan_marker_paths(&mut tx, &relocation).await?;
    relocate_harden_marker_paths(&mut tx, &relocation).await?;
    sqlx::query("INSERT INTO workspace_path_relocations (target, source, historical_sequence) VALUES ($1, $2, $3)")
        .bind(path_text(relocation.target())?).bind(path_text(relocation.source())?)
        .bind(sequence).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(AppliedRelocation::from_applied(relocation, sequence))
}
