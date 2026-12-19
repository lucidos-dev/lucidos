use super::{ApiError, AppState};
use crate::diagnostic_bundles::{InboxEntry, InboxQueryResult};
use axum::{
    extract::{Path, Query, RawQuery, Request, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post},
    Json, Router,
};
use lucidos_diagnostic_log::bundle::MAX_COMPRESSED_BYTES;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[path = "diagnostic_drop.rs"]
mod diagnostic_drop;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/diagnostic-bundles", post(receive))
        .route("/diagnostic-bundles/sent", post(synchronize_receipts))
        .route("/diagnostic-bundles/fetch", post(diagnostic_drop::fetch))
        .route("/diagnostic-bundles/import", post(diagnostic_drop::import))
        .route("/diagnostic-bundles/inbox", get(list))
        .route("/diagnostic-bundles/:id/query", get(query))
        .route("/diagnostic-bundles/:id", delete(remove))
        .route("/diagnostic-bundles/fault-count", get(fault_count))
}

async fn synchronize_receipts(headers: HeaderMap) -> Result<StatusCode, ApiError> {
    if !super::local_auth::is_local_process(&headers) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Diagnostic receipts require a local process",
        ));
    }
    crate::internal_faults::synchronize().await.map_err(|_| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Diagnostic receipt recording is unavailable",
        )
    })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn receive(
    State(state): State<AppState>,
    req: Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    static RECEIVES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    ingest(&state.engine.event_bus, req, &RECEIVES)
        .await
        .map(|id| Json(serde_json::json!({"bundle_id": id})))
}

async fn ingest(
    bus: &crate::engine::event_bus::EventBus,
    req: Request,
    slots: &'static tokio::sync::Semaphore,
) -> Result<Uuid, ApiError> {
    let delivery = super::gateway_stamp::diagnostic_delivery(req.headers()).ok_or_else(|| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "An authenticated diagnostic delivery is required",
        )
    })?;
    let permit = slots
        .try_acquire()
        .map_err(|_| ApiError::new(StatusCode::TOO_MANY_REQUESTS, "Diagnostic receiver busy"))?;
    // INVARIANT: Enforce while streaming, including chunked bodies with no Content-Length.
    let bytes = axum::body::to_bytes(req.into_body(), MAX_COMPRESSED_BYTES)
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Diagnostic body unavailable or too large",
            )
        })?;
    let (permit, incoming) = tokio::task::spawn_blocking(move || {
        let incoming = if format!("{:x}", Sha256::digest(&bytes)) == delivery.body_digest() {
            crate::diagnostic_bundles::Incoming::new(
                delivery.origin(),
                delivery.delivery_key(),
                &bytes,
            )
        } else {
            Err("Diagnostic body digest mismatch".into())
        };
        // INVARIANT: Cancellation leaves the slot with this task until decoding finishes.
        (permit, incoming)
    })
    .await
    .map_err(|_| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Diagnostic receiver unavailable",
        )
    })?;
    let _permit = permit;
    // INVARIANT: Decoder errors may quote private input. Never return or log them.
    let incoming = incoming.map_err(|_| ApiError::bad_request("Invalid diagnostic bundle"))?;
    bus.receive_diagnostic_bundle(&incoming)
        .await
        .map_err(|error| {
            let status = if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists)
            {
                StatusCode::CONFLICT
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            };
            ApiError::new(status, "Diagnostic receipt could not be stored")
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InboxPage {
    limit: Option<u16>,
    #[serde(default)]
    offset: u32,
}

#[derive(Serialize)]
struct InboxList {
    bundles: Vec<InboxEntry>,
}

async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(page): Query<InboxPage>,
) -> Result<Json<InboxList>, ApiError> {
    require_inbox_reader(&headers)?;
    let limit = i64::from(page.limit.unwrap_or(50));
    if !(1..=200).contains(&limit) {
        return Err(ApiError::bad_request(
            "Diagnostic inbox limit must be 1 to 200",
        ));
    }
    let bundles =
        crate::diagnostic_bundles::list_received(&state.pool, limit, i64::from(page.offset))
            .await
            .map_err(ApiError::db)?;
    Ok(Json(InboxList { bundles }))
}

async fn remove(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_inbox_reader(&headers)?;
    let actor = super::actor::require_user_actor(&headers, &state.pool, None).await?;
    let deleted = state
        .engine
        .event_bus
        .delete_diagnostic_bundle(id, actor)
        .await
        .map_err(|_| ApiError::internal("The diagnostic bundle could not be deleted"))?;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

async fn fault_count(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    super::actor::require_user_actor(&headers, &state.pool, None).await?;
    let count = crate::internal_faults::count(&state.engine.event_bus)
        .await
        .map_err(|_| ApiError::internal("The diagnostic fault count is unavailable"))?;
    Ok(Json(serde_json::json!({ "count": count })))
}

async fn query(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Json<InboxQueryResult>, ApiError> {
    query_inbox(&state.pool, id, raw.as_deref(), &headers)
        .await
        .map(Json)
}

fn diagnostic_log_reader_allowed(headers: &HeaderMap) -> bool {
    !headers.contains_key(crate::app_reach_policy::APP_ID_HEADER)
        && matches!(
            crate::core::subprocess_origin::subprocess_origin(headers),
            crate::core::subprocess_origin::SubprocessOrigin::Subprocess { .. }
        )
}

fn require_inbox_reader(headers: &HeaderMap) -> Result<(), ApiError> {
    if diagnostic_log_reader_allowed(headers) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "The diagnostic inbox answers only this workspace's agents",
        ))
    }
}

async fn query_inbox(
    pool: &sqlx::PgPool,
    id: Uuid,
    raw: Option<&str>,
    headers: &HeaderMap,
) -> Result<InboxQueryResult, ApiError> {
    require_inbox_reader(headers)?;
    let filter = crate::diagnostic_log::query::parse_inbox(raw, chrono::Utc::now())
        .map_err(|_| ApiError::bad_request("Invalid diagnostic query"))?;
    crate::diagnostic_bundles::query_received(pool, id, &filter)
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "Diagnostic inbox unavailable or busy",
            )
        })?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "Diagnostic bundle not found or expired",
            )
        })
}

#[cfg(test)]
#[path = "diagnostic_bundles_tests.rs"]
mod tests;
