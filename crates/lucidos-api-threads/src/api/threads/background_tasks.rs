use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use super::parse_thread_id;
use crate::api::AppState;
use crate::engine::bash_background::CompletionDelivery;
use crate::engine::child_report_channel::ChildReport;
use crate::engine::ports::agent_session::BackgroundTaskStart;

type HandlerResult = Result<Json<serde_json::Value>, (StatusCode, String)>;

pub(super) fn require_own_thread_agent(
    headers: &HeaderMap,
    thread_id: Uuid,
) -> Result<(), (StatusCode, String)> {
    use crate::core::subprocess_origin::SubprocessOrigin;
    match crate::core::subprocess_origin::subprocess_origin(headers) {
        SubprocessOrigin::Subprocess {
            source_thread_id: Some(caller),
            ..
        } if caller == thread_id => Ok(()),
        SubprocessOrigin::Subprocess { .. } => Err((
            StatusCode::FORBIDDEN,
            "A thread's background tasks are its own, and the id in the path is not the \
             calling thread. Drop the id: `lucidos background-task` acts on the thread you \
             are running in."
                .to_string(),
        )),
        SubprocessOrigin::NotSubprocess => Err((
            StatusCode::FORBIDDEN,
            "Background tasks are started by a coding agent inside its own thread, through \
             `lucidos background-task`."
                .to_string(),
        )),
    }
}

#[derive(Deserialize)]
pub(in crate::api) struct StartRequest {
    command: String,
    description: Option<String>,
    timeout_secs: Option<u64>,
    #[serde(default)]
    poll: bool,
}

pub(in crate::api) async fn start_background_task(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<StartRequest>,
) -> HandlerResult {
    let thread_id = parse_thread_id(&thread_id)?;
    require_own_thread_agent(&headers, thread_id)?;
    let started = state
        .engine
        .agent_session_port()
        .expect("agent session port registered")
        .start_background_task_for_agent(
            &state.engine,
            thread_id,
            &req.command,
            req.description.as_deref(),
            req.timeout_secs,
            if req.poll {
                CompletionDelivery::Poll
            } else {
                CompletionDelivery::EventWait
            },
        )
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    Ok(Json(start_response(started)))
}

fn start_response(started: BackgroundTaskStart) -> serde_json::Value {
    match started {
        BackgroundTaskStart::Watched {
            task_id,
            timeout_secs,
        } => serde_json::json!({
            "status": "watched",
            "task_id": task_id,
            "timeout_secs": timeout_secs,
            "message": format!(
                "Started background task {task_id} in this thread's worktree. It is killed \
                 if still running after {timeout_secs}s. An event wait re-opens this thread \
                 when it finishes, carrying the exit status and the tail of its output. \
                 Nothing is blocking: end your turn now. Read the output any time with \
                 `lucidos background-task output {task_id}`."
            ),
        }),
        BackgroundTaskStart::Unwatched {
            task_id,
            timeout_secs,
        } => serde_json::json!({
            "status": "unwatched",
            "task_id": task_id,
            "timeout_secs": timeout_secs,
            "message": format!(
                "Started background task {task_id}, but no event wait could be armed: this \
                 thread has hit a subscription limit. Nothing will re-open the thread when \
                 it finishes, so do not end your turn expecting a wake. Stop it with \
                 `lucidos background-task stop {task_id}` and run the command in the \
                 foreground instead."
            ),
        }),
        BackgroundTaskStart::Polled {
            task_id,
            timeout_secs,
        } => serde_json::json!({
            "status": "polled",
            "task_id": task_id,
            "timeout_secs": timeout_secs,
            "message": format!(
                "Started background task {task_id} in this thread's worktree. It is killed \
                 if still running after {timeout_secs}s. Keep your turn: run ONE `lucidos \
                 background-task wait {task_id}` per assistant message in the foreground, \
                 and re-issue it on the next turn until it reports finished (never batch \
                 or chain multiple waits in one turn). If your turn ends first, the engine \
                 re-opens this thread when it finishes."
            ),
        }),
        BackgroundTaskStart::Finished { task_id, output } => serde_json::json!({
            "status": "finished",
            "task_id": task_id,
            "message": format!("Background task {task_id} finished before this returned."),
            "output": output_json(&output),
        }),
    }
}

fn output_json(output: &str) -> serde_json::Value {
    serde_json::from_str(output).unwrap_or_else(|_| serde_json::Value::String(output.to_string()))
}

pub(in crate::api) async fn background_task_output(
    State(state): State<AppState>,
    Path((thread_id, task_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> HandlerResult {
    let thread_id = parse_thread_id(&thread_id)?;
    require_own_thread_agent(&headers, thread_id)?;
    let output = state
        .engine
        .agent_session_port()
        .expect("agent session port registered")
        .background_task_output_for_agent(&state.engine, thread_id, &task_id)
        .await
        .map_err(|e| (StatusCode::NOT_FOUND, e))?;
    Ok(Json(output_json(&output)))
}

#[derive(Deserialize)]
pub(in crate::api) struct WaitQuery {
    max_secs: Option<u64>,
}

pub(in crate::api) async fn wait_for_background_task(
    State(state): State<AppState>,
    Path((thread_id, task_id)): Path<(String, String)>,
    Query(query): Query<WaitQuery>,
    headers: HeaderMap,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let thread_id = parse_thread_id(&thread_id)?;
    require_own_thread_agent(&headers, thread_id)?;
    let answer = state
        .engine
        .agent_session_port()
        .expect("agent session port registered")
        .background_task_wait_for_agent(
            &state.engine,
            thread_id,
            &task_id,
            query.max_secs,
            crate::api::actor::user_actor(&headers, None),
        )
        .await
        .map_err(|e| (StatusCode::NOT_FOUND, e))?;
    let mut response = Json(wait_response(
        &task_id,
        output_json(&answer.output),
        &answer.child_reports,
        answer.duplicate_in_turn,
    ))
    .into_response();
    response
        .extensions_mut()
        .insert(super::child_reports::ChildReportsCarried::default());
    Ok(response)
}

fn wait_response(
    task_id: &str,
    mut output: serde_json::Value,
    child_reports: &[ChildReport],
    duplicate_in_turn: bool,
) -> serde_json::Value {
    let running = output["finished"] == serde_json::Value::Bool(false);
    let message = match (running, child_reports.is_empty(), duplicate_in_turn) {
        (true, true, false) => format!(
            "Still running. Re-issue one `lucidos background-task wait {task_id}` in the \
             foreground on your next turn (never batch multiple waits in one message)."
        ),
        (true, true, true) => format!(
            "Skipped waiting: a `lucidos background-task wait` already ran in this \
             assistant turn. Emit only ONE wait per assistant message (never batch or \
             chain waits in one turn) so control returns to you inside the prompt cache \
             window. Issue a single `lucidos background-task wait {task_id}` on your next \
             turn."
        ),
        (true, false, false) => format!(
            "A child thread's report arrived, so this wait returned early: read it under \
             `child_reports`. The task is still running. Re-issue one `lucidos \
             background-task wait {task_id}` in the foreground on your next turn (never \
             batch multiple waits in one message)."
        ),
        (true, false, true) => format!(
            "A child thread's report arrived: read it under `child_reports`. Skipped \
             waiting because a `lucidos background-task wait` already ran in this \
             assistant turn. Emit only ONE wait per assistant message and issue a single \
             `lucidos background-task wait {task_id}` on your next turn."
        ),
        (false, false, _) => {
            "A child thread's report arrived: read it under `child_reports`.".to_string()
        }
        (false, true, _) => return output,
    };
    output["message"] = serde_json::Value::String(message);
    if !child_reports.is_empty() {
        output["child_reports"] = child_reports_json(child_reports);
    }
    output
}

pub(super) fn child_reports_json(child_reports: &[ChildReport]) -> serde_json::Value {
    child_reports
        .iter()
        .map(|report| {
            serde_json::json!({
                "card_id": report.card_id,
                "report": report.text,
            })
        })
        .collect()
}

pub(in crate::api) async fn stop_background_task(
    State(state): State<AppState>,
    Path((thread_id, task_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> HandlerResult {
    let thread_id = parse_thread_id(&thread_id)?;
    require_own_thread_agent(&headers, thread_id)?;
    let message = state
        .engine
        .agent_session_port()
        .expect("agent session port registered")
        .stop_background_task_for_agent(&state.engine, thread_id, &task_id)
        .await
        .map_err(|e| (StatusCode::CONFLICT, e))?;
    Ok(Json(
        serde_json::json!({ "status": "stopped", "message": message }),
    ))
}

#[cfg(test)]
#[path = "background_tasks_tests.rs"]
mod tests;
