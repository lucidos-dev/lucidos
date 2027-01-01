//! INVARIANT: Bounded private evidence for the gateway bundle builder. Never a send path.
use super::{ApiError, AppState};
use crate::core::{credentials::stored_oauth_values, oauth_event_content};
use crate::engine::thread_events::ThreadEvent;
use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Utc};
use lucidos_diagnostic_log::{
    bundle::{Missing, Note},
    private,
    snapshot::{Snapshot, SnapshotRequest, ThreadTimeline, MAX_REPORT_REQUEST_BYTES},
    writer::Record,
};
use sqlx::Row;

#[path = "diagnostic_thread_timeline.rs"]
mod thread_timeline;

const FAILURE_TYPES: &[&str] = &[
    "ResponseFailed",
    "SupersededRunFailed",
    "EngineSupervisorRespawned",
    "InternalFaultRecorded",
];
use lucidos_diagnostic_log::snapshot::{
    FAILURE_WINDOW_DAYS, MAX_CURRENT_FAULTS, MAX_EVENT_PAYLOAD_BYTES, MAX_FAILURE_EVENTS,
};

fn event_record(
    id: uuid::Uuid,
    ts: DateTime<Utc>,
    kind: &str,
    payload: &str,
    secrets: &[String],
) -> Result<Record, sqlx::Error> {
    let kind = FAILURE_TYPES
        .iter()
        .copied()
        .find(|known| *known == kind)
        .unwrap_or("unknown");
    let (masked_payload, extra_parts) = match serde_json::from_str::<serde_json::Value>(payload) {
        Ok(mut value) => {
            let extra = if ThreadEvent::RUN_FAILURE_EVENT_TYPES.contains(&kind) {
                value
                    .as_object()
                    .map(thread_timeline::response_failed_fragments)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            oauth_event_content::mask_json(&mut value, secrets)?;
            (
                thread_timeline::mask_payload_secrets(value).to_string(),
                extra,
            )
        }
        Err(_) => (
            oauth_event_content::mask_text(payload, secrets)?
                .unwrap_or_else(|| payload.to_string()),
            Vec::new(),
        ),
    };
    let mut parts = vec![
        lucidos_diagnostic_log::Fragment::literal("event "),
        lucidos_diagnostic_log::Fragment::literal(kind),
        lucidos_diagnostic_log::Fragment::value(&id, format!(" {id}")),
    ];
    parts.extend(extra_parts);
    parts.push(lucidos_diagnostic_log::Fragment::literal(" "));
    parts.push(lucidos_diagnostic_log::Fragment::value(
        &private(()),
        masked_payload,
    ));
    let line = lucidos_diagnostic_log::Line::typed("event", parts);
    Ok(Record {
        ts: ts.to_rfc3339(),
        pid: 0,
        label: "Event".into(),
        msg: String::new(),
        line: Some(line),
    })
}

pub(super) async fn snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Snapshot>, ApiError> {
    require_local(&headers)?;
    take_snapshot(&state, SnapshotRequest::default()).await
}

async fn contextual_snapshot(
    State(state): State<AppState>,
    request: Request,
) -> Result<Json<Snapshot>, ApiError> {
    require_local(request.headers())?;
    let bytes = axum::body::to_bytes(request.into_body(), MAX_REPORT_REQUEST_BYTES)
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Diagnostic request too large",
            )
        })?;
    let options = serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::bad_request("Invalid diagnostic snapshot request"))?;
    take_snapshot(&state, options).await
}

fn require_local(headers: &HeaderMap) -> Result<(), ApiError> {
    if !super::local_auth::is_local_process(headers) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Diagnostic snapshots require a local process",
        ));
    }
    Ok(())
}

async fn take_snapshot(
    state: &AppState,
    options: SnapshotRequest,
) -> Result<Json<Snapshot>, ApiError> {
    crate::internal_faults::synchronize().await.map_err(|_| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Fault snapshot unavailable",
        )
    })?;
    let mut snapshot = collect(state).await.map_err(|_| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Diagnostic snapshot unavailable",
        )
    })?;
    snapshot.note = options.note.map(Note::mask_registered_secrets);
    if let Some(context) = options.context {
        snapshot.thread_timeline =
            Some(match thread_timeline::collect(&state.pool, context).await {
                Ok(timeline) => timeline,
                Err(_) => ThreadTimeline::Missing(Missing::Unreadable),
            });
    }
    Ok(Json(snapshot))
}

async fn collect(state: &AppState) -> Result<Snapshot, Box<dyn std::error::Error + Send + Sync>> {
    // INVARIANT: Bound each payload in SQL before materializing it; even the owner's copy
    // must not read an unbounded conversation/tool payload into this response.
    let rows = evidence_rows(&state.pool).await?;
    let secrets = if rows.is_empty() {
        Vec::new()
    } else {
        stored_oauth_values(&state.pool).await?
    };
    let mut snapshot = Snapshot {
        healthy: state.engine.database_health().is_reachable() && !state.engine.is_shutting_down(),
        ..Default::default()
    };
    for row in rows {
        let kind: String = row.try_get("event_type")?;
        let payload: String = row.try_get("payload")?;
        let record = event_record(
            row.try_get("id")?,
            row.try_get("created")?,
            &kind,
            &payload,
            &secrets,
        )?;
        if kind == "InternalFaultRecorded" {
            if let Ok(crate::engine::event_bus::SystemEvent::InternalFaultRecorded { kind }) =
                serde_json::from_str::<crate::engine::event_bus::SystemEvent>(&payload)
            {
                let mut record = record;
                record.line = Some(lucidos_diagnostic_log::Line::typed(
                    "internal fault",
                    vec![
                        lucidos_diagnostic_log::Fragment::literal("internal fault "),
                        lucidos_diagnostic_log::Fragment::literal(kind.as_str()),
                    ],
                ));
                snapshot.faults.push(record);
                continue;
            }
            snapshot.faults.push(record);
        } else {
            snapshot.events.push(record);
        }
    }
    snapshot.versions.insert(
        "engine".into(),
        crate::build_identity().engine_version.into(),
    );
    snapshot
        .versions
        .insert("engine-build".into(), crate::build_identity().id.into());
    snapshot
        .versions
        .insert("release".into(), crate::build_identity().release.into());
    snapshot
        .configured
        .insert("llm".into(), state.engine.llm_configured());
    for provider in state.engine.configured_providers().unwrap_or_default() {
        snapshot
            .configured
            .insert(format!("provider-{provider}"), true);
    }
    Ok(snapshot)
}

async fn evidence_rows(pool: &sqlx::PgPool) -> Result<Vec<sqlx::postgres::PgRow>, sqlx::Error> {
    sqlx::query(
        "(SELECT id, created, event_type, CASE WHEN octet_length(payload::text) <= $4 THEN payload::text ELSE '[payload omitted: exceeds snapshot bound]' END AS payload, sequence FROM events
          WHERE event_type = ANY($1) AND event_type <> 'InternalFaultRecorded'
          AND created >= now() - make_interval(days => $3) ORDER BY sequence DESC LIMIT $2)
         UNION ALL
         (SELECT id, created, event_type, CASE WHEN octet_length(payload::text) <= $4 THEN payload::text ELSE '[payload omitted: exceeds snapshot bound]' END AS payload, sequence FROM events
          WHERE event_type = 'InternalFaultRecorded' AND sequence >
          (SELECT COALESCE(MAX(sequence), 0) FROM events WHERE event_type = 'DiagnosticBundleSent')
          ORDER BY sequence DESC LIMIT $5) ORDER BY sequence"
    ).bind(FAILURE_TYPES).bind(MAX_FAILURE_EVENTS).bind(FAILURE_WINDOW_DAYS).bind(MAX_EVENT_PAYLOAD_BYTES).bind(MAX_CURRENT_FAULTS).fetch_all(pool).await
}

pub(super) fn router() -> axum::Router<AppState> {
    axum::Router::new().route(
        "/engine/diagnostic-snapshot",
        axum::routing::get(snapshot).post(contextual_snapshot),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_diagnostic_log::Destination;
    #[test]
    fn event_payloads_and_unknown_names_are_private() {
        let r = event_record(
            uuid::Uuid::nil(),
            Utc::now(),
            "PRIVATE_KIND_MARKER",
            "PRIVATE_PAYLOAD_MARKER token=opaque-value",
            &[],
        )
        .unwrap();
        let maintainer = r.render(Destination::Maintainer);
        assert!(maintainer.contains("unknown"));
        assert!(!maintainer.contains("PRIVATE_"));
        assert!(r
            .render(Destination::Owner)
            .contains("PRIVATE_PAYLOAD_MARKER"));
        assert!(!serde_json::to_string(&r).unwrap().contains("opaque-value"));
    }

    #[test]
    fn response_failed_event_record_surfaces_closed_vocabulary_metadata_without_leaks() {
        let payload = serde_json::json!({
            "error": "Failed to create sparse-checkout app worktree: git checkout PRIVATE_BRANCH_MARKER timed out after 30s",
            "agent_exit": {"stage": "startup", "code": 1},
        })
        .to_string();
        let r = event_record(
            uuid::Uuid::nil(),
            Utc::now(),
            "ResponseFailed",
            &payload,
            &[],
        )
        .unwrap();
        let maintainer = r.render(Destination::Maintainer);
        assert!(maintainer.contains("code=worktree_timeout"), "{maintainer}");
        assert!(maintainer.contains("exit_stage=startup"), "{maintainer}");
        assert!(maintainer.contains("exit_code=1"), "{maintainer}");
        assert!(!maintainer.contains("PRIVATE_"), "{maintainer}");
        assert!(r
            .render(Destination::Owner)
            .contains("PRIVATE_BRANCH_MARKER"));
    }
    #[tokio::test]
    async fn oauth_diagnostic_evidence_masks_legacy_event_content() {
        use crate::core::secret_store::{OAuthAccessToken, OAuthRefreshToken, Secret};
        let (pool, db) = crate::test_support::setup_test_db().await;
        let thread = uuid::Uuid::new_v4();
        let refresh = "fixture-diagnostic-refresh-value";
        sqlx::query("INSERT INTO oauth_accounts (provider, access_token, refresh_token, scopes) VALUES ('fixture', $1, $2, '')")
            .bind(Secret::<OAuthAccessToken>::new("fixture-diagnostic-access-value"))
            .bind(Secret::<OAuthRefreshToken>::new(refresh))
            .execute(&pool).await.unwrap();
        let id: uuid::Uuid = sqlx::query_scalar("INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) VALUES (gen_random_uuid(), 'ResponseFailed', $1, $2, 'thread', $3) RETURNING id")
            .bind(serde_json::json!({"error":format!("failed {refresh}")}))
            .bind(thread).bind(thread.to_string()).fetch_one(&pool).await.unwrap();
        let rows = evidence_rows(&pool).await.unwrap();
        let evidence = event_record(
            id,
            Utc::now(),
            "ResponseFailed",
            rows[0].get::<&str, _>("payload"),
            &stored_oauth_values(&pool).await.unwrap(),
        )
        .unwrap();
        let context = lucidos_diagnostic_log::bundle::ReportContext {
            thread_id: thread,
            failed_event_id: Some(id),
        };
        let ThreadTimeline::Available(records) =
            thread_timeline::collect(&pool, context).await.unwrap()
        else {
            panic!("the selected failure must have a timeline");
        };
        for record in [&evidence, &records[0]] {
            assert!(record
                .render(Destination::Owner)
                .contains("failed [REDACTED]"));
            assert!(!serde_json::to_string(record).unwrap().contains(refresh));
        }
        sqlx::query("ALTER TABLE oauth_accounts RENAME TO unavailable_oauth_accounts")
            .execute(&pool)
            .await
            .unwrap();
        assert!(thread_timeline::collect(&pool, context).await.is_err());
        pool.close().await;
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn diagnostic_snapshot_reads_only_failures_and_current_faults() {
        use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
        use crate::internal_faults::{to_wire_fault_kind, FaultKind};
        let (pool, db) = crate::test_support::setup_test_db().await;
        let (bus, _) = EventBus::new(pool.clone());
        bus.emit(BusEvent::System(SystemEvent::InternalFaultRecorded {
            kind: to_wire_fault_kind(FaultKind::Panic),
        }))
        .await
        .unwrap();
        let rows = evidence_rows(&pool).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].get::<String, _>("event_type"),
            "InternalFaultRecorded"
        );
        bus.emit(BusEvent::System(SystemEvent::DiagnosticBundleSent {
            destination: "maintainer".into(),
            report_code: None,
            size_bytes: 5,
            sources: vec![],
            actor: None,
        }))
        .await
        .unwrap();
        assert!(evidence_rows(&pool).await.unwrap().is_empty());
        bus.emit(BusEvent::System(SystemEvent::InternalFaultRecorded {
            kind: to_wire_fault_kind(FaultKind::TaskPanic),
        }))
        .await
        .unwrap();
        assert_eq!(evidence_rows(&pool).await.unwrap().len(), 1);
        for i in 0..=MAX_FAILURE_EVENTS {
            bus.emit(BusEvent::System(SystemEvent::DomainEvent {
                event_type: "ResponseFailed".into(),
                payload: serde_json::json!({"index": i, "message": "PRIVATE_EVENT_MARKER".repeat(150)}),
                depth: 0, transient: false, actor: None,
            })).await.unwrap();
        }
        let rows = evidence_rows(&pool).await.unwrap();
        assert_eq!(rows.len(), MAX_FAILURE_EVENTS as usize + 1);
        let failure_rows = rows
            .iter()
            .filter(|r| r.get::<String, _>("event_type") == "ResponseFailed")
            .collect::<Vec<_>>();
        assert_eq!(failure_rows.len(), MAX_FAILURE_EVENTS as usize);
        for row in failure_rows {
            assert_eq!(
                row.get::<String, _>("payload"),
                "[payload omitted: exceeds snapshot bound]"
            );
        }
        crate::test_support::teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn diagnostic_bundle_sent_watermark_uses_partial_index_not_sequence_scan() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        sqlx::query(
            "INSERT INTO events (id, event_type, payload, aggregate)
             SELECT gen_random_uuid(), 'Heartbeat', '{}'::jsonb, 'system'
             FROM generate_series(1, 500)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("ANALYZE events").execute(&pool).await.unwrap();

        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SET LOCAL enable_seqscan = off")
            .execute(&mut *tx)
            .await
            .unwrap();
        let plan_rows: Vec<String> = sqlx::query_scalar(
            "EXPLAIN SELECT COALESCE(MAX(sequence), 0) FROM events
             WHERE event_type = 'DiagnosticBundleSent'",
        )
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        tx.rollback().await.unwrap();

        let plan = plan_rows.join("\n");
        assert!(
            plan.contains("idx_events_diagnostic_bundle_sent_seq"),
            "expected partial index idx_events_diagnostic_bundle_sent_seq in plan:\n{plan}"
        );
        assert!(
            !plan.contains("idx_events_sequence"),
            "must not scan idx_events_sequence across all events:\n{plan}"
        );
        crate::test_support::teardown_test_db(&db).await;
    }
}
