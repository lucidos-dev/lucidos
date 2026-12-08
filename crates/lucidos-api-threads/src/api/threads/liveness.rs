use std::collections::HashMap;

use axum::{
    extract::{Path, Query, State},
    Json,
};
use uuid::Uuid;

use crate::api::error::ApiError;
use crate::api::AppState;
use crate::engine::thread_liveness::{liveness_for_thread, liveness_for_threads, ThreadLiveness};

pub(in crate::api) async fn get_liveness(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
) -> Result<Json<ThreadLiveness>, ApiError> {
    let thread_id = Uuid::parse_str(&thread_id)
        .map_err(|e| ApiError::bad_request(format!("Invalid thread id: {e}")))?;
    liveness_for_thread(&state.pool, thread_id)
        .await
        .map_err(ApiError::db)?
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("Thread {thread_id} does not exist")))
}

#[derive(serde::Deserialize)]
pub(in crate::api) struct LivenessBatchQuery {
    ids: String,
}

pub(in crate::api) async fn get_liveness_batch(
    State(state): State<AppState>,
    Query(query): Query<LivenessBatchQuery>,
) -> Result<Json<HashMap<Uuid, ThreadLiveness>>, ApiError> {
    let ids = crate::api::batch_query::parse_ids("ids", &query.ids)
        .map_err(|(_, message)| ApiError::bad_request(message))?;
    liveness_for_threads(&state.pool, &ids)
        .await
        .map(Json)
        .map_err(ApiError::db)
}
