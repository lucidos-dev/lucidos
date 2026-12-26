//! Shared change-action refusal and per-thread action availability checks
//! used by both HTTP routes (`api/changes.rs`, `api/threads/`) and LLM tools
//! (`lucidos-tools`).

use uuid::Uuid;

use crate::core::changes::ChangeStatus;
use crate::engine::thread_lifecycle::{
    available_thread_actions, ArchiveState, ChangeStateKind, ChangeWork, ThreadAction,
    ThreadStatus, ThreadType,
};

#[derive(sqlx::FromRow)]
struct ThreadActionFacts {
    is_coding_agent: bool,
    status: String,
    archive_state: String,
    coding_agent_change_state: ChangeStateKind,
    coding_agent_is_external_repo: bool,
    blocking_descendant_count: i32,
    live_event_wait_count: i32,
    is_saved: bool,
    compose_text: Option<String>,
    compose_images: Option<serde_json::Value>,
}

/// INVARIANT: Server-side mirror of the frontend's per-thread action availability.
/// Loads DB-derivable facts from `thread_summaries` and runs the codegen'd
/// `available_thread_actions`. Mutating handlers guard on this so stale clients
/// or raw API callers cannot invoke disallowed actions. Returns `[]` for an
/// unknown thread.
pub async fn available_thread_actions_for(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<Vec<ThreadAction>, sqlx::Error> {
    let facts: Option<ThreadActionFacts> = sqlx::query_as(
        "SELECT is_coding_agent, status, archive_state, coding_agent_change_state,
                coding_agent_is_external_repo,
                blocking_descendant_count, live_event_wait_count,
                is_saved, compose_text, compose_images
         FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_optional(pool)
    .await?;
    let Some(f) = facts else {
        return Ok(vec![]);
    };
    let thread_type = if f.is_coding_agent {
        ThreadType::CodingAgent
    } else {
        ThreadType::Chat
    };
    let has_unsent_draft = crate::core::store::has_draft(
        f.compose_text.as_deref().unwrap_or_default(),
        f.compose_images
            .as_ref()
            .unwrap_or(&serde_json::Value::Null),
    );
    let holds_live_wait = f.live_event_wait_count > 0;
    let has_change_work = !f.coding_agent_is_external_repo
        && ChangeWork::of(f.coding_agent_change_state, holds_live_wait) != ChangeWork::None;
    Ok(available_thread_actions(
        thread_type,
        ThreadStatus::parse(&f.status),
        ArchiveState::parse(&f.archive_state),
        has_change_work,
        f.blocking_descendant_count > 0,
        holds_live_wait,
        has_unsent_draft,
        f.is_saved,
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeActionRefusal {
    NoFilesLeft,
    ThreadSettling,
    ThreadParked,
    ActionUnavailable,
    ChangeSetAside,
}

pub async fn change_action_refusal(
    pool: &sqlx::PgPool,
    change_id: Uuid,
    action: ThreadAction,
) -> Result<Option<ChangeActionRefusal>, sqlx::Error> {
    let row: Option<(Option<Uuid>, ChangeStatus, i32)> =
        sqlx::query_as("SELECT thread_id, status, file_count FROM changes WHERE id = $1")
            .bind(change_id)
            .fetch_optional(pool)
            .await?;
    if let Some((_, status, file_count)) = row.as_ref() {
        let apply = action == ThreadAction::Apply;
        if *status == ChangeStatus::Pending && *file_count == 0 && apply {
            return Ok(Some(ChangeActionRefusal::NoFilesLeft));
        }
        if *status == ChangeStatus::SetAside && apply {
            return Ok(Some(ChangeActionRefusal::ChangeSetAside));
        }
    }
    let Some((Some(thread_id), status, _)) = row else {
        return Ok(None);
    };
    let set_aside_discard = status == ChangeStatus::SetAside && action == ThreadAction::Discard;
    if status != ChangeStatus::Pending && !set_aside_discard {
        return Ok(None);
    }
    let unsettled = crate::core::changes::unsettled_thread_ids(pool, std::iter::once(thread_id))
        .await?
        .contains(&thread_id);
    if !unsettled {
        if set_aside_discard {
            return Ok(None);
        }
        let actions = available_thread_actions_for(pool, thread_id).await?;
        if actions.contains(&action) {
            return Ok(None);
        }
    }
    if crate::engine::question_park_sql::thread_parked_on_question(pool, thread_id).await? {
        return Ok(Some(ChangeActionRefusal::ThreadParked));
    }
    if crate::engine::standing_apply::settling_thread_ids(pool, std::iter::once(thread_id))
        .await?
        .contains(&thread_id)
    {
        return Ok(Some(ChangeActionRefusal::ThreadSettling));
    }
    if unsettled {
        return Ok(Some(ChangeActionRefusal::ThreadParked));
    }
    Ok(Some(ChangeActionRefusal::ActionUnavailable))
}
