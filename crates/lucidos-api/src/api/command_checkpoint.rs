use super::*;
use crate::api::thread_reach::refuse_without_authority;
use crate::engine::command_permission::{command_checkpoint_origin, CommandCheckpointOrigin};
use crate::engine::permission::Action;

#[derive(Deserialize)]
pub(super) struct CommandCheckpointUndoRequest {
    pub checkpoint_id: String,
}

pub(super) async fn undo_command_checkpoint(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CommandCheckpointUndoRequest>,
) -> impl IntoResponse {
    let origin =
        match authorize_checkpoint_undo(&state.engine.event_bus, &headers, &body.checkpoint_id)
            .await
        {
            Ok(origin) => origin,
            Err(refusal) => return refusal.into_response(),
        };
    let actor = super::actor::user_actor(&headers, None);
    match state
        .engine
        .undo_command_checkpoint(&body.checkpoint_id, origin, actor)
        .await
    {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => {
            crate::log_legacy!(
                "[CommandCheckpoint] undo failed for {}: {}",
                body.checkpoint_id,
                e
            );
            (StatusCode::BAD_REQUEST, format!("[ERROR] {e}")).into_response()
        }
    }
}

pub(in crate::api) async fn authorize_checkpoint_undo(
    bus: &crate::engine::event_bus::EventBus,
    headers: &HeaderMap,
    checkpoint_id: &str,
) -> Result<CommandCheckpointOrigin, (StatusCode, String)> {
    let origin = command_checkpoint_origin(bus.pool(), checkpoint_id)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("[ERROR] {e}")))?
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!("[ERROR] no command checkpoint with id {checkpoint_id}"),
            )
        })?;
    refuse_without_authority(bus, headers, Some(origin.thread_id), Action::Revert)
        .await
        .map_err(|e| (e.status_code(), format!("[ERROR] {e}")))?;
    Ok(origin)
}

#[derive(Deserialize)]
pub(super) struct CommandCheckpointDiffQuery {
    pub checkpoint_id: String,
}

#[derive(Serialize)]
pub(super) struct CommandCheckpointDiff {
    #[serde(flatten)]
    pub diff: super::diff::RepoDiff,
    pub reclaimed: bool,
}

pub(super) async fn get_command_checkpoint_diff(
    State(state): State<AppState>,
    Query(query): Query<CommandCheckpointDiffQuery>,
) -> Result<Json<CommandCheckpointDiff>, ApiError> {
    let checkpoint_id = Uuid::parse_str(&query.checkpoint_id)
        .map_err(|_| ApiError::bad_request("Invalid checkpoint id"))?
        .to_string();

    let known: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM events \
         WHERE event_type = 'CommandCheckpointed' \
           AND payload->>'checkpoint_id' = $1 \
         LIMIT 1",
    )
    .bind(&checkpoint_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(ApiError::db)?;
    if known.is_none() {
        return Err(ApiError::not_found("Command checkpoint not found"));
    }

    let workspace = state.engine.workspace_path();
    if !crate::engine::git_ops::checkpoint_pair_available(workspace, &checkpoint_id).await {
        return Ok(Json(CommandCheckpointDiff {
            diff: super::diff::RepoDiff { files: Vec::new() },
            reclaimed: true,
        }));
    }

    let pre = crate::engine::git_ops::command_checkpoint_ref(&checkpoint_id);
    let post = crate::engine::git_ops::command_post_image_ref(&checkpoint_id);
    let output = crate::engine::git_ops::git_cmd(&["diff", &pre, &post, "--no-color"], workspace)
        .await
        .map_err(ApiError::internal)?;
    if !output.status.success() {
        return Err(ApiError::internal(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(Json(CommandCheckpointDiff {
        diff: super::diff::RepoDiff {
            files: super::diff::parse_diff_output(&String::from_utf8_lossy(&output.stdout)),
        },
        reclaimed: false,
    }))
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/command-checkpoint/undo", post(undo_command_checkpoint))
        .route("/command-checkpoint/diff", get(get_command_checkpoint_diff))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::subprocess_origin::{
        init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
    };
    use crate::engine::event_bus::{BusEvent, EventBus};
    use crate::engine::thread_events::{ActorMode, EventChannel, EventMeta, ThreadEvent};
    use crate::test_support::{setup_test_db, teardown_test_db};
    use axum::http::HeaderValue;

    fn agent_headers(source_thread_id: Option<Uuid>) -> HeaderMap {
        init_agent_origin_secret("command-checkpoint-test-secret".to_string());
        let token = mint_agent_origin_token(source_thread_id, 0, None).expect("mint origin token");
        let mut headers = HeaderMap::new();
        headers.insert(
            HEADER_AGENT_ORIGIN_TOKEN,
            HeaderValue::from_str(&token).expect("valid header value"),
        );
        headers
    }

    async fn two_top_threads(bus: &EventBus) -> (Uuid, Uuid) {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        for tid in [a, b] {
            bus.emit(BusEvent::Thread {
                thread_id: tid,
                event: ThreadEvent::MessageReceived {
                    provider: None,
                    reaction_event_id: None,
                    voice_session_id: None,
                    wake_mode: None,
                    text: "work".into(),
                    user_image_hashes: vec![],
                    device_id: None,
                    image_description: None,
                    parent_thread_id: None,
                    spawning_event_id: None,
                    mode: ActorMode::Human,
                    model: None,
                    reasoning_effort: None,
                    origin: None,
                },
                meta: EventMeta {
                    channel: Some(EventChannel::Chat),
                    ..EventMeta::NONE
                },
            })
            .await
            .expect("seed thread");
        }
        (a, b)
    }

    #[tokio::test]
    async fn a_token_for_one_thread_cannot_undo_another_thread_s_checkpoint() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let (a, b) = two_top_threads(&bus).await;
        let checkpoint_id = Uuid::new_v4().to_string();
        bus.emit(BusEvent::Thread {
            thread_id: b,
            event: ThreadEvent::CommandCheckpointed {
                checkpoint_id: checkpoint_id.clone(),
                command: "rm notes.md".into(),
                summary: "Deletes a file".into(),
                restores: 1,
                removes: 0,
            },
            meta: EventMeta::NONE,
        })
        .await
        .expect("seed the checkpoint on B");

        let (status, body) =
            authorize_checkpoint_undo(&bus, &agent_headers(Some(a)), &checkpoint_id)
                .await
                .expect_err("a token for A must not undo B's checkpoint");
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN, "{body}");

        for headers in [
            agent_headers(Some(b)),
            crate::api::gateway_stamp::test_support::stamped_device_headers("owner-phone"),
        ] {
            let origin = authorize_checkpoint_undo(&bus, &headers, &checkpoint_id)
                .await
                .expect("B itself and the user's device keep their undo");
            assert_eq!(origin.thread_id, b);
        }

        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}
