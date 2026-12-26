use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::Router;
use uuid::Uuid;

mod actions;
pub(crate) mod archive;
pub(crate) mod archive_all;
mod background_tasks;
mod cache_keep_alive;
mod cache_warmth;
pub(super) mod child_reports;
mod confinement_run;
pub(super) mod context_ceiling;
mod create_draft;
mod delete;
mod detach;
mod events_snapshot;
mod expected_wake;
mod follow_up;
mod list;
mod liveness;
mod reactions;
mod read_request;
mod search;
pub(crate) mod submit_draft;
mod successor;
mod switch_estimate;
mod thread_hold;
mod wake_decision;

pub(super) use actions::{
    answer_thread_question, continue_thread, get_thread_messages, harden_thread,
    move_thread_to_folder, rename_thread, save_thread, suggest_title, unsave_thread,
};
pub(super) use archive::archive_thread;
pub(super) use events_snapshot::{
    get_context_capture, get_event_location, get_thread_events_snapshot, get_tool_args,
    get_tool_result,
};
pub(super) use list::{
    count_thread_summaries, get_archived_count, get_filter_facets, get_older_threads,
    get_thread_summary, list_drafts, list_held_messages, list_thread_summaries, list_threads,
    read_filter_facets,
};
pub(super) use search::search_threads;

fn parse_thread_id(raw: &str) -> Result<Uuid, (StatusCode, String)> {
    Uuid::parse_str(raw).map_err(|e| (StatusCode::BAD_REQUEST, format!("Invalid thread_id: {e}")))
}

fn extract_thread_uuid(request: &serde_json::Value) -> Result<Uuid, (StatusCode, String)> {
    let thread_id = request
        .get("thread_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "Missing thread_id".to_string()))?;
    Uuid::parse_str(thread_id)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Invalid thread_id: {}", e)))
}

pub(super) fn router() -> Router<super::AppState> {
    Router::new()
        .route("/threads", get(list_threads))
        .route("/threads", post(super::threads_compose::post_thread))
        .route("/threads/list", get(list_thread_summaries))
        .route("/threads/count", get(count_thread_summaries))
        .route(
            "/threads/drafts",
            get(list_drafts).post(create_draft::create_draft),
        )
        .route(
            "/threads/:thread_id/submit-draft",
            post(submit_draft::submit_draft),
        )
        .route("/threads/held-messages", get(list_held_messages))
        .route("/threads/archived-count", get(get_archived_count))
        .route("/threads/search", get(search_threads))
        .route("/threads/save", post(save_thread))
        .route("/threads/unsave", post(unsave_thread))
        .route("/threads/move-to-folder", post(move_thread_to_folder))
        .route("/threads/rename", post(rename_thread))
        .route("/threads/archive", post(archive_thread))
        .route(
            "/threads/archive-all-preflight",
            get(archive_all::archive_all_preflight),
        )
        .route("/threads/archive-all", post(archive_all::archive_all))
        .route("/threads/unarchive", post(archive_all::unarchive))
        .route("/threads/delete-preflight", get(delete::delete_preflight))
        .route("/threads/delete", post(delete::delete_thread_family))
        .route("/threads/suggest-title", post(suggest_title))
        .route("/threads/older", get(get_older_threads))
        .route("/threads/filter-facets", get(get_filter_facets))
        .route(
            "/threads/:thread_id/answer-question",
            post(answer_thread_question),
        )
        .route("/threads/:thread_id/messages", get(get_thread_messages))
        .route(
            "/threads/:thread_id/events",
            get(get_thread_events_snapshot),
        )
        .route("/threads/:thread_id/continue", post(continue_thread))
        .route("/threads/:thread_id/harden", post(harden_thread))
        .route(
            "/threads/:thread_id/event-waits",
            post(actions::register_thread_event_wait).get(actions::list_thread_event_waits),
        )
        .route(
            "/threads/:thread_id/event-waits/cancel",
            post(actions::cancel_thread_event_waits_for_agent),
        )
        .route(
            "/threads/:thread_id/event-waits/:wait_id/pending-cards",
            get(actions::pending_thread_event_wait_cards),
        )
        .route(
            "/threads/:thread_id/event-waits/:wait_id/cancel",
            post(actions::cancel_thread_event_wait),
        )
        .route(
            "/threads/:thread_id/reactions",
            get(reactions::list).post(reactions::add),
        )
        .route(
            "/threads/:thread_id/reactions/remove",
            post(reactions::remove),
        )
        .route(
            "/threads/:thread_id/read-request",
            post(read_request::request_thread_read),
        )
        .route(
            "/threads/:thread_id/read-request/seen",
            post(read_request::mark_thread_reply_seen),
        )
        .route(
            "/threads/:thread_id/expected-wake",
            post(expected_wake::record_thread_expected_wake),
        )
        .route(
            "/threads/:thread_id/wake-decision",
            post(wake_decision::record_thread_wake_decision),
        )
        .route(
            "/threads/:thread_id/background-tasks",
            post(background_tasks::start_background_task),
        )
        .route(
            "/threads/:thread_id/background-tasks/:task_id",
            get(background_tasks::background_task_output),
        )
        .route(
            "/threads/:thread_id/background-tasks/:task_id/wait",
            get(background_tasks::wait_for_background_task),
        )
        .route(
            "/threads/:thread_id/background-tasks/:task_id/stop",
            post(background_tasks::stop_background_task),
        )
        .route(
            "/threads/:thread_id/confinement-tests",
            post(confinement_run::run_confinement_tests),
        )
        .route(
            "/threads/:thread_id/child-reports/take",
            post(child_reports::take_child_reports),
        )
        .route(
            "/threads/:thread_id/child-reports/ack",
            post(child_reports::ack_child_reports),
        )
        .route(
            "/threads/:thread_id/follow-up",
            post(follow_up::follow_up_child),
        )
        .route("/threads/:thread_id/detach", post(detach::detach_thread))
        .route(
            "/threads/:thread_id/context",
            get(successor::thread_context),
        )
        .route(
            "/threads/:thread_id/cache-warmth",
            get(cache_warmth::get_cache_warmth),
        )
        .route("/threads/liveness", get(liveness::get_liveness_batch))
        .route("/threads/:thread_id/liveness", get(liveness::get_liveness))
        .route(
            "/threads/:thread_id/context-ceiling",
            put(context_ceiling::set_context_ceiling),
        )
        .route(
            "/threads/:thread_id/cache-keep-alive",
            post(cache_keep_alive::switch_cache_keep_alive),
        )
        .route(
            "/threads/:thread_id/hold",
            post(thread_hold::hold).delete(thread_hold::resume),
        )
        // A one-release alias (docs/temporary-measures.md).
        .route(
            "/threads/:thread_id/automation-pause", // INVARIANT: retired alias.
            post(thread_hold::hold).delete(thread_hold::resume),
        )
        .route(
            "/threads/:thread_id/switch-estimate",
            get(switch_estimate::get_switch_estimate),
        )
        .route(
            "/threads/:thread_id/handoff-checkpoints",
            post(successor::record_handoff_checkpoint),
        )
        .route(
            "/threads/:thread_id/successor",
            post(successor::spawn_successor),
        )
        .route(
            "/threads/:thread_id/successor-offer/decline",
            post(successor::decline_successor_offer),
        )
        .route(
            "/threads/:thread_id/successor/withdraw",
            post(successor::withdraw_successor),
        )
        .route(
            "/threads/:thread_id/successor-offer/continue",
            post(successor::continue_in_successor),
        )
        .route(
            "/threads/:thread_id/archive",
            post(archive::archive_thread_as_caller),
        )
        .route(
            "/threads/:id",
            get(get_thread_summary).delete(super::threads_compose::delete_thread),
        )
        .route(
            "/threads/:id/compose",
            put(super::threads_compose::put_compose),
        )
}

#[cfg(test)]
pub(in crate::api) use crate::api_shared::available_thread_actions_for;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
