use super::integration::LaneWorktree;
use crate::engine::event_bus::late_failure::forwarded_to_a_session_sql;
use crate::engine::event_bus::{BusEvent, SystemEvent};
pub use crate::engine::ports::landing::{LaneDuty, LaneThreadEnd, LANE_THREAD_CLOSED};
use crate::engine::switch_recovery_sql::THREAD_START_EVENTS_SQL;
use crate::engine::thread_events::{
    EngineReason, MessageOrigin, ThreadEvent, CC_ORIGINATING_EVENT_TYPES,
};
use crate::engine::worktree_provision::setup_sandbox;
use std::path::Path;
use uuid::Uuid;

pub async fn ensure_lane_worktree(
    duty: &LaneDuty,
    repo_root: &Path,
    workspace: &Path,
    pool: &sqlx::PgPool,
) -> Result<(), String> {
    let sandbox = setup_sandbox(pool, workspace).await;
    super::integration::ensure_lane_worktree(
        repo_root,
        workspace,
        &duty.worktree,
        &duty.base_sha,
        sandbox.as_ref(),
    )
    .await
}

/// INVARIANT: A turn end does not settle a lane thread that still owes work or an answer.
/// Queued awaited children in `thread_queue` also keep it unsettled until their
/// `thread_summaries` rows exist.
pub(super) async fn lane_thread_still_works(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<bool, sqlx::Error> {
    use crate::core::store::{active_thread_statuses, awaits_children_sql, still_working_sql};
    use crate::engine::thread_events::WakeMode;

    sqlx::query_scalar(&format!(
        "SELECT {} OR {} FROM thread_summaries t WHERE t.thread_id = $1",
        still_working_sql("t", "$2"),
        awaits_children_sql("t", "t.thread_id", "$3"),
    ))
    .bind(thread_id)
    .bind(active_thread_statuses())
    .bind(WakeMode::NoWake.as_str())
    .fetch_one(pool)
    .await
}

pub(super) const LANE_THREAD_CLOSING_EVENT_TYPES: [&str; 2] = ["ThreadArchived", "ThreadsDeleted"];

/// INVARIANT: The threads `event` closes, each with who closed it. The lane fails the
/// open batch when one of them is its lane thread, whether or not a run is
/// live there.
pub(crate) fn lane_thread_closures(event: &BusEvent) -> Vec<(Uuid, Option<MessageOrigin>)> {
    match event {
        BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ThreadArchived,
            meta,
        } => vec![(*thread_id, meta.actor.clone())],
        BusEvent::System(SystemEvent::ThreadsDeleted {
            thread_ids, actor, ..
        }) => thread_ids.iter().map(|t| (*t, actor.clone())).collect(),
        _ => Vec::new(),
    }
}

/// INVARIANT: Whether `thread_id` was archived or deleted. A lane thread's id is fresh
/// for its batch, so any such event came after the batch opened.
async fn lane_thread_closed(pool: &sqlx::PgPool, thread_id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM events \
                        WHERE thread_id = $1 AND event_type = 'ThreadArchived') \
             OR EXISTS (SELECT 1 FROM events WHERE event_type = 'ThreadsDeleted' \
                        AND payload->'data'->'thread_ids' @> jsonb_build_array($1::text))",
    )
    .bind(thread_id)
    .fetch_one(pool)
    .await
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LaneThreadRole {
    NotLane,
    Resolving(LaneDuty),
    Ended {
        batch_id: Uuid,
        worktree: LaneWorktree,
    },
}

use crate::engine::thread_events::landing_lane::{lane_batch_of_thread, LaneMember};

async fn closed_batch_message(pool: &sqlx::PgPool, batch_id: Uuid) -> Result<String, sqlx::Error> {
    let (reason, members): (Option<String>, sqlx::types::Json<Vec<LaneMember>>) = sqlx::query_as(
        "SELECT CASE WHEN e.event_type = 'LaneBatchFailed' THEN \
                    COALESCE(NULLIF(trim(e.payload->'data'->>'reason'), ''), 'No reason was recorded.') END, \
                s.payload->'data'->'members' \
         FROM events s JOIN events e ON e.aggregate = s.aggregate AND e.aggregate_id = s.aggregate_id \
         WHERE s.aggregate = 'landing_lane' AND s.aggregate_id = $1 AND s.event_type = 'LaneBatchStarted' \
           AND e.event_type IN ('LaneBatchLanded', 'LaneBatchFailed') \
         ORDER BY e.sequence DESC LIMIT 1",
    ).bind(batch_id.to_string()).fetch_one(pool).await?;
    Ok(closed_batch_refusal(reason.as_deref(), &members))
}

pub(super) fn closed_batch_refusal(reason: Option<&str>, members: &[LaneMember]) -> String {
    use crate::engine::ports::landing::{FAILED_BATCH_REFUSAL_PREFIX, LANDED_BATCH_REFUSAL};
    let Some(reason) = reason.map(str::trim) else {
        return LANDED_BATCH_REFUSAL.into();
    };
    let mut places = Vec::new();
    for member in members {
        let place = match &member.remote {
            None => "in this workspace".into(),
            Some(remote) => match remote
                .gateway
                .as_deref()
                .map(str::trim)
                .filter(|g| !g.is_empty())
            {
                Some(name) => format!("on Lucidos on {name}"),
                None => "in the workspace that applied it".into(),
            },
        };
        if !places.contains(&place) {
            places.push(place);
        }
    }
    let places = if places.is_empty() {
        "where they were applied".into()
    } else {
        places.join(", ")
    };
    let period = if reason.ends_with(['.', '!', '?']) {
        ""
    } else {
        "."
    };
    format!("{FAILED_BATCH_REFUSAL_PREFIX}{reason}{period} Apply its changes again {places} to start a new landing batch.")
}

async fn lane_thread_role(
    pool: &sqlx::PgPool,
    workspace: &Path,
    thread_id: Uuid,
) -> Result<LaneThreadRole, sqlx::Error> {
    let Some((batch, base_sha, ended)) = lane_batch_of_thread(pool, thread_id).await? else {
        return Ok(LaneThreadRole::NotLane);
    };
    let Ok(batch_id) = Uuid::parse_str(&batch) else {
        return Ok(LaneThreadRole::NotLane);
    };
    let worktree = LaneWorktree::of(workspace, batch_id);
    Ok(if ended {
        LaneThreadRole::Ended { batch_id, worktree }
    } else {
        LaneThreadRole::Resolving(LaneDuty {
            batch_id,
            worktree,
            base_sha,
        })
    })
}

pub(super) fn lane_turn_reason() -> EngineReason {
    EngineReason::MergeConflict
}

pub(crate) const LANE_TURN_OUTLIVED_BATCH: &str = "The lane batch ended before its turn started.";

/// INVARIANT: Whether `request_event_id` is a turn the lane sent. A lane thread is
/// fresh for its batch, so such a turn was sent for that batch alone.
async fn is_lane_turn(pool: &sqlx::PgPool, request_event_id: Uuid) -> Result<bool, sqlx::Error> {
    let origin: Option<Option<serde_json::Value>> = sqlx::query_scalar(
        "SELECT payload->'origin' FROM events \
         WHERE id = $1 AND event_type = 'MessageReceived'",
    )
    .bind(request_event_id)
    .fetch_optional(pool)
    .await?;
    Ok(origin
        .flatten()
        .and_then(|origin| serde_json::from_value::<MessageOrigin>(origin).ok())
        == Some(MessageOrigin::engine(lane_turn_reason())))
}

/// INVARIANT: The lane duty a run on `thread_id` carries, if the thread is the lane
/// thread of an open batch. `request_event_id` is the input the run serves.
///
/// A turn the lane sent never outlives its batch: a Cancel can end the batch
/// while the turn waits for its worktree. Run anyway, it would merge every
/// member as an ordinary thread and propose them again.
///
/// A closed lane thread never becomes an ordinary worker. The run holds the
/// thread claim, so it can retire the integration branch before refusing.
pub async fn lane_duty_for_run(
    pool: &sqlx::PgPool,
    workspace: &Path,
    repo_root: &Path,
    thread_id: Uuid,
    request_event_id: Uuid,
) -> Result<Option<LaneDuty>, Box<dyn std::error::Error + Send + Sync>> {
    match lane_thread_role(pool, workspace, thread_id).await? {
        LaneThreadRole::NotLane => Ok(None),
        LaneThreadRole::Resolving(duty) => Ok(Some(duty)),
        LaneThreadRole::Ended { batch_id, worktree } => {
            if is_lane_turn(pool, request_event_id).await? {
                return Err(LANE_TURN_OUTLIVED_BATCH.into());
            }
            let refname = format!("refs/heads/{}", worktree.branch);
            let still_there = crate::engine::git_ops::git_answer(
                &["rev-parse", "--verify", "--quiet", &refname],
                repo_root,
            )
            .await
            .or_unknown(true);
            if still_there {
                super::integration::retire_lane_worktree(pool, repo_root, &worktree).await;
            }
            Err(closed_batch_message(pool, batch_id).await?.into())
        }
    }
}

pub(super) async fn lane_thread_state(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    lane_branch: &str,
) -> Result<super::recovery::LaneThreadState, sqlx::Error> {
    use super::recovery::LaneThreadState;
    // INVARIANT: First: a delete leaves no event on the thread, so it reads unopened.
    if lane_thread_closed(pool, thread_id).await? {
        return Ok(LaneThreadState::Closed);
    }
    let opened: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM events WHERE thread_id = $1)")
            .bind(thread_id)
            .fetch_one(pool)
            .await?;
    if !opened {
        return Ok(LaneThreadState::NotOpened);
    }
    let in_flight =
        crate::engine::branch_recovery_queries::branch_turn_in_flight(pool, lane_branch).await?;
    if in_flight == Some(false)
        && crate::engine::coding_turn_end::last_turn_ended_cleanly(pool, thread_id).await
    {
        return Ok(LaneThreadState::Finished);
    }
    Ok(match unreachable_model_error(pool, thread_id).await? {
        Some(error) => LaneThreadState::ModelUnreachable(error),
        None => LaneThreadState::Unfinished,
    })
}

/// INVARIANT: The error of the thread's newest run, when that run failed because the AI
/// model was unreachable. `None` when anything started or asked to continue since.
///
/// A continued run is anchored on its `ContinuationRequested`, and the
/// `ContinuationStarted` that follows belongs to the same run. So does a follow-up the
/// live session took. A run a finished child woke is anchored on its
/// `ChildThreadCompleted`, as every Claude Code turn origin is.
async fn unreachable_model_error(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    let latest: Option<serde_json::Value> = sqlx::query_scalar(&format!(
        "SELECT f.payload FROM ( \
             SELECT event_type, payload FROM events \
              WHERE thread_id = $1 AND event_type = ANY($2::text[]) \
              ORDER BY sequence DESC LIMIT 1 \
         ) f \
         JOIN events run ON run.thread_id = $1 \
          AND run.id::text = f.payload->>'request_event_id' \
          AND (run.event_type IN ('ContinuationRequested', {THREAD_START_EVENTS_SQL}) \
               OR run.event_type = ANY($3::text[])) \
         WHERE f.event_type = 'ResponseFailed' \
           AND NOT EXISTS ( \
               SELECT 1 FROM events later \
                WHERE later.thread_id = $1 AND later.sequence > run.sequence \
                  AND later.event_type IN ('ContinuationRequested', {THREAD_START_EVENTS_SQL}) \
                  AND NOT (run.event_type = 'ContinuationRequested' \
                           AND later.event_type = 'ContinuationStarted') \
                  AND NOT {forwarded})",
        forwarded = forwarded_to_a_session_sql("later")
    ))
    .bind(thread_id)
    .bind(ThreadEvent::TERMINATOR_EVENT_TYPES)
    .bind(CC_ORIGINATING_EVENT_TYPES)
    .fetch_optional(pool)
    .await?;
    let Some(payload) = latest else {
        return Ok(None);
    };
    let error = payload["error"].as_str().unwrap_or_default();
    let provider_error = payload
        .get("provider_error")
        .and_then(|typed| serde_json::from_value(typed.clone()).ok());
    Ok(
        crate::engine::model_reachability::model_is_unreachable(error, provider_error.as_ref())
            .then(|| error.to_string()),
    )
}

pub(crate) fn lane_thread_title(member_titles: &[String]) -> String {
    match member_titles {
        [only] => format!("Landing: {only}"),
        all => format!("Landing {} changes", all.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lane_thread_is_titled_for_what_it_lands() {
        assert_eq!(
            lane_thread_title(&["Fix the parser".into()]),
            "Landing: Fix the parser"
        );
        assert_eq!(
            lane_thread_title(&["a".into(), "b".into(), "c".into()]),
            "Landing 3 changes"
        );
    }
}
