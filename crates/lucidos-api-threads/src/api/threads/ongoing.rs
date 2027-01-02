use std::collections::HashSet;

use axum::{
    extract::State,
    http::{header, HeaderMap},
    response::IntoResponse,
    Json,
};
use serde::Serialize;
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::engine::thread_events::MessageOrigin;
use crate::gateway_users::Reader;

use super::ongoing_rows::{ongoing_thread_rows, OngoingThreadRow};

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum LanePlace {
    InBatch,
    Waiting,
}

#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    thread: OngoingThreadRow,
    lane_place: Option<LanePlace>,
}

#[derive(Serialize)]
struct OngoingThreads {
    device_id: Option<String>,
    rows: Vec<Row>,
}

pub(super) async fn ongoing_threads(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let actor = crate::api::actor::user_actor(&headers, None);
    let reader = Reader::of(actor.as_ref(), &crate::gateway_users::current());
    let rows = ongoing_thread_rows(state.engine.pool(), reader.devices())
        .await
        .map_err(ApiError::db)?;
    let lane = state.engine.landing_lane_snapshot();
    let waiting: HashSet<Uuid> = lane.waiting.into_iter().collect();
    let in_batch: HashSet<Uuid> = lane
        .open_batch
        .into_iter()
        .flat_map(|batch| batch.members)
        .collect();
    let rows = rows
        .into_iter()
        .map(|thread| {
            let lane_place = thread.pending_change_id.and_then(|id| {
                if in_batch.contains(&id) {
                    Some(LanePlace::InBatch)
                } else if waiting.contains(&id) {
                    Some(LanePlace::Waiting)
                } else {
                    None
                }
            });
            Row { thread, lane_place }
        })
        .collect();
    let device_id = match actor {
        Some(MessageOrigin::Device { device_id }) => Some(device_id),
        _ => None,
    };
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(OngoingThreads { device_id, rows }),
    ))
}
