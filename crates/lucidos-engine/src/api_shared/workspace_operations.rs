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

const HAS_SPAWN_RECORD_SQL: &str = "SELECT EXISTS(SELECT 1 FROM events WHERE event_type = 'ThreadQueued' AND payload->'data'->>'thread_id' = $1)";
const RESERVE_SPAWN_EXISTS_SQL: &str = "SELECT EXISTS(SELECT 1 FROM thread_summaries WHERE thread_id = $1) OR EXISTS(SELECT 1 FROM events WHERE thread_id = $1) OR EXISTS(SELECT 1 FROM events WHERE event_type = 'ThreadQueued' AND payload->'data'->>'thread_id' = $2)";
const THREAD_DELETED_SQL: &str = "SELECT EXISTS(SELECT 1 FROM events WHERE event_type = 'ThreadsDeleted' AND payload->'data'->'thread_ids' @> jsonb_build_array($1::text))";

pub async fn has_spawn_record(pool: &sqlx::PgPool, thread: uuid::Uuid) -> Result<bool, ApiError> {
    sqlx::query_scalar(HAS_SPAWN_RECORD_SQL)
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
    let exists: bool = sqlx::query_scalar(RESERVE_SPAWN_EXISTS_SQL)
        .bind(thread)
        .bind(thread.to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let deleted: bool = sqlx::query_scalar(THREAD_DELETED_SQL)
        .bind(thread.to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    if exists || deleted {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};
    use uuid::Uuid;

    fn assert_uses_thread_queued_partial_index(plan: &str, label: &str) {
        assert!(
            plan.contains("idx_events_thread_queued_thread_id"),
            "{label}: expected idx_events_thread_queued_thread_id in plan:\n{plan}"
        );
        assert!(
            plan.lines().any(|line| {
                line.contains("Index Cond:")
                    && line.contains("payload")
                    && line.contains("thread_id")
                    && line.contains('=')
            }),
            "{label}: expected equality Index Cond on payload thread_id:\n{plan}"
        );
        assert!(
            !plan.contains("idx_events_type_sequence"),
            "{label}: must not scan idx_events_type_sequence:\n{plan}"
        );
        assert!(
            !plan.contains("Seq Scan on events"),
            "{label}: must not sequentially scan events:\n{plan}"
        );
    }

    #[tokio::test]
    async fn routed_spawn_queries_use_thread_queued_partial_index() {
        let (pool, db) = setup_test_db().await;
        let known_thread = Uuid::new_v4();
        let missing_thread = Uuid::new_v4();

        // Populate ThreadQueued rows without thread_id, with JSON null, with real thread_ids,
        // and unrelated event types so the planner sees a realistic mix.
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, aggregate)
             SELECT gen_random_uuid(), 'ThreadQueued',
                    '{\"type\":\"ThreadQueued\",\"data\":{\"kind\":\"cron\"}}'::jsonb, 'system'
             FROM generate_series(1, 500)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, aggregate)
             SELECT gen_random_uuid(), 'ThreadQueued',
                    '{\"type\":\"ThreadQueued\",\"data\":{\"thread_id\":null}}'::jsonb, 'system'
             FROM generate_series(1, 50)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, aggregate)
             SELECT gen_random_uuid(), 'ThreadQueued',
                    jsonb_build_object('type', 'ThreadQueued',
                                       'data', jsonb_build_object('thread_id', gen_random_uuid()::text)),
                    'system'
             FROM generate_series(1, 50)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, aggregate)
             VALUES (gen_random_uuid(), 'ThreadQueued',
                     jsonb_build_object('type', 'ThreadQueued',
                                        'data', jsonb_build_object('thread_id', $1::text)),
                     'system')",
        )
        .bind(known_thread.to_string())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, aggregate)
             SELECT gen_random_uuid(), 'OtherEvent',
                    jsonb_build_object('data', jsonb_build_object('thread_id', gen_random_uuid()::text)),
                    'system'
             FROM generate_series(1, 50)",
        )
        .execute(&pool)
        .await
        .unwrap();

        // Exercise index creation over populated rows (mirrors upgrading an existing workspace).
        sqlx::query("DROP INDEX idx_events_thread_queued_thread_id")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(include_str!(
            "../../../lucidos-store/migrations/20261218081647_index_thread_queued_thread_id.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();

        let indexdef: String = sqlx::query_scalar(
            "SELECT indexdef FROM pg_indexes
             WHERE schemaname = 'public' AND indexname = 'idx_events_thread_queued_thread_id'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(
            indexdef.contains("ThreadQueued") && indexdef.contains("IS NOT NULL"),
            "unexpected partial index definition: {indexdef}"
        );

        sqlx::query("ANALYZE events").execute(&pool).await.unwrap();

        for (label, target) in [("hit", known_thread), ("miss", missing_thread)] {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("SET LOCAL enable_seqscan = off")
                .execute(&mut *tx)
                .await
                .unwrap();

            let has_plan: Vec<String> =
                sqlx::query_scalar(&format!("EXPLAIN {HAS_SPAWN_RECORD_SQL}"))
                    .bind(target.to_string())
                    .fetch_all(&mut *tx)
                    .await
                    .unwrap();
            assert_uses_thread_queued_partial_index(
                &has_plan.join("\n"),
                &format!("has_spawn_record ({label})"),
            );

            let reserve_plan: Vec<String> =
                sqlx::query_scalar(&format!("EXPLAIN {RESERVE_SPAWN_EXISTS_SQL}"))
                    .bind(target)
                    .bind(target.to_string())
                    .fetch_all(&mut *tx)
                    .await
                    .unwrap();
            assert_uses_thread_queued_partial_index(
                &reserve_plan.join("\n"),
                &format!("reserve_spawn ({label})"),
            );

            tx.rollback().await.unwrap();
        }

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn reserve_spawn_and_has_spawn_record_preserve_admission_semantics() {
        let (pool, db) = setup_test_db().await;
        let fresh_thread = Uuid::new_v4();
        let queued_thread = Uuid::new_v4();
        let existing_event_thread = Uuid::new_v4();

        sqlx::query(
            "INSERT INTO events (id, event_type, payload, aggregate)
             VALUES
               (gen_random_uuid(), 'ThreadQueued', '{\"type\":\"ThreadQueued\",\"data\":{}}'::jsonb, 'system'),
               (gen_random_uuid(), 'ThreadQueued', '{\"type\":\"ThreadQueued\",\"data\":{\"thread_id\":null}}'::jsonb, 'system'),
               (gen_random_uuid(), 'ThreadQueued',
                jsonb_build_object('type', 'ThreadQueued',
                                   'data', jsonb_build_object('thread_id', $1::text)),
                'system')",
        )
        .bind(queued_thread.to_string())
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO events (id, event_type, thread_id, payload, aggregate)
             VALUES (gen_random_uuid(), 'MessageReceived', $1, '{}'::jsonb, 'thread')",
        )
        .bind(existing_event_thread)
        .execute(&pool)
        .await
        .unwrap();

        assert!(!has_spawn_record(&pool, fresh_thread).await.unwrap());
        assert!(has_spawn_record(&pool, queued_thread).await.unwrap());
        assert!(!has_spawn_record(&pool, existing_event_thread)
            .await
            .unwrap());

        let reservation = reserve_spawn(&pool, fresh_thread).await;
        assert!(reservation.is_ok(), "fresh thread should be reserved");
        drop(reservation);

        let queued_err = reserve_spawn(&pool, queued_thread)
            .await
            .err()
            .expect("queued thread should be refused");
        assert_eq!(queued_err.status, StatusCode::FORBIDDEN);

        let existing_err = reserve_spawn(&pool, existing_event_thread)
            .await
            .err()
            .expect("existing event thread should be refused");
        assert_eq!(existing_err.status, StatusCode::FORBIDDEN);

        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn reserve_spawn_refuses_a_deleted_thread_id() {
        let (pool, db) = setup_test_db().await;
        let deleted_root = Uuid::new_v4();
        let deleted_child = Uuid::new_v4();

        sqlx::query(
            "INSERT INTO events (id, event_type, payload, aggregate, aggregate_id)
             VALUES (gen_random_uuid(), 'ThreadsDeleted',
                     jsonb_build_object('type', 'ThreadsDeleted',
                                        'data', jsonb_build_object('thread_ids', $1::jsonb)),
                     'ops', 'global')",
        )
        .bind(serde_json::json!([deleted_root, deleted_child]))
        .execute(&pool)
        .await
        .unwrap();

        let reservation = reserve_spawn(&pool, Uuid::new_v4()).await;
        assert!(reservation.is_ok(), "an unused id stays available");
        drop(reservation);

        for deleted in [deleted_root, deleted_child] {
            let refusal = reserve_spawn(&pool, deleted)
                .await
                .err()
                .expect("a deleted thread's id should be refused");
            assert_eq!(refusal.status, StatusCode::FORBIDDEN);
        }

        teardown_test_db(&db).await;
    }
}
