//! Shared outbound workspace-operation dispatch and routed-spawn reservation
//! helpers used by `lucidos-agent-loop`, `lucidos-api-threads`, and `lucidos-api`.

use axum::http::{header, HeaderValue, StatusCode};
use lucidos_gateway_stamp::workspace_operation::RoutingRequest;

use super::error::ApiError;

pub const ACK_REMOTE_START: &str = "remote_start";
pub const REMOTE_START_STARTED: &str = "Started.";
/// The `reason` of an operation that failed before anything was sent.
pub const OPERATION_NOT_SENT: &str = "operation_not_sent";

pub struct OutboundOperationReply {
    pub status: StatusCode,
    pub json: serde_json::Value,
    pub content_type: Option<HeaderValue>,
    pub bytes: Vec<u8>,
}

/// Dispatch an operation whose caller provenance and spawn verdict have
/// already been checked by the engine, without retrying an uncertain outcome.
pub async fn send_outbound_operation(
    request: RoutingRequest,
    thread: uuid::Uuid,
    verdict: String,
) -> Result<OutboundOperationReply, ApiError> {
    let signed =
        super::gateway_stamp::sign_operation(request, thread, verdict).ok_or_else(|| {
            ApiError::new(
                StatusCode::CONFLICT,
                "This engine has no gateway signing key, or the operation is invalid.",
            )
            .with_reason(OPERATION_NOT_SENT)
        })?;
    let port = crate::core::base_path::gateway_port().ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "This workspace has no registered gateway.",
        )
        .with_reason(OPERATION_NOT_SENT)
    })?;
    let client = crate::gateway_auth::client_builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| ApiError::internal(e.to_string()).with_reason(OPERATION_NOT_SENT))?;
    let url = format!(
        "{}/~/api/v1/workspace-operations",
        lucidos_local_token::client::origin(&port)
    );
    let mut response = match client.post(&url).json(&signed).send().await {
        Ok(response) => response,
        Err(error) if error.is_connect() || error.is_builder() => {
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "This workspace's gateway could not be reached.",
            )
            .with_reason(OPERATION_NOT_SENT))
        }
        Err(_) => {
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "The gateway operation did not finish. Its outcome may be uncertain; it was not retried.",
            ))
        }
    };
    let status = response.status();
    if response
        .headers()
        .get(lucidos_gateway_stamp::workspace_operation::PROTOCOL_HEADER)
        .is_none_or(|version| {
            version != lucidos_gateway_stamp::workspace_operation::PROTOCOL_VERSION
        })
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Upgrade this workspace's gateway to use routed workspace operations.",
        ));
    }
    let content_type = response.headers().get(header::CONTENT_TYPE).cloned();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "The operation reply could not be read; the operation was not retried.",
        )
    })? {
        if bytes.len() + chunk.len() > 32 * 1024 * 1024 {
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "The operation reply exceeds 32 MiB. Query events with pagination for a large thread.",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    let json = serde_json::from_slice(&bytes).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "The operation returned invalid JSON; the operation was not retried.",
        )
    })?;
    Ok(OutboundOperationReply {
        status,
        json,
        content_type,
        bytes,
    })
}

const SPAWN_LOCK_CLASS: i32 = 0x7273_706e;
static SPAWN_ADMISSION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub struct SpawnReservation<'a> {
    _transaction: sqlx::Transaction<'a, sqlx::Postgres>,
    _admission: tokio::sync::MutexGuard<'static, ()>,
}

pub async fn has_spawn_record(pool: &sqlx::PgPool, thread: uuid::Uuid) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM events WHERE event_type = 'ThreadQueued' AND payload->'data'->>'thread_id' = $1)",
    )
    .bind(thread.to_string())
    .fetch_one(pool)
    .await
    .map_err(|e| ApiError::internal(e.to_string()))
}

pub async fn reserve_spawn(
    pool: &sqlx::PgPool,
    thread: uuid::Uuid,
) -> Result<SpawnReservation<'_>, ApiError> {
    let admission = SPAWN_ADMISSION.lock().await;
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2))")
        .bind(SPAWN_LOCK_CLASS)
        .bind(thread.to_string())
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM thread_summaries WHERE thread_id = $1) OR EXISTS(SELECT 1 FROM events WHERE thread_id = $1) OR EXISTS(SELECT 1 FROM events WHERE event_type = 'ThreadQueued' AND payload->'data'->>'thread_id' = $2)",
    )
    .bind(thread)
    .bind(thread.to_string())
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?;
    if exists {
        return Err(existing_routed_spawn());
    }
    Ok(SpawnReservation {
        _admission: admission,
        _transaction: tx,
    })
}

pub fn existing_routed_spawn() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "A routed spawn can only start a new thread.",
    )
}
