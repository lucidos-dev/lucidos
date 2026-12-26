use super::*;
use crate::{engine::thread_events::MessageOrigin, internal_faults::FaultKind};

impl EventBus {
    /// INVARIANT: Stable ids make an inbox replay after commit/exit harmless, including
    /// when a report was sent between the commit and the acknowledgement.
    pub(crate) async fn emit_internal_fault(
        &self,
        id: Uuid,
        kind: FaultKind,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        let kind = crate::internal_faults::to_wire_fault_kind(kind);
        self.append_diagnostic_signal(id, SystemEvent::InternalFaultRecorded { kind }, 0, None)
            .await
    }

    pub(crate) async fn emit_diagnostic_sent(
        &self,
        report: lucidos_diagnostic_log::sent::SentReport,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        let sources = serde_json::from_value(serde_json::to_value(report.sources)?)?;
        let event = SystemEvent::DiagnosticBundleSent {
            destination: report.destination,
            report_code: report.report_code,
            size_bytes: report.size_bytes,
            sources,
            actor: report
                .device_id
                .map(|device_id| MessageOrigin::Device { device_id }),
        };
        self.append_diagnostic_signal(report.id, event, 0, None)
            .await
    }

    pub(super) async fn append_diagnostic_signal(
        &self,
        id: Uuid,
        mut event: SystemEvent,
        depth: u32,
        trigger: Option<String>,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        self.redact_system_ingress(std::slice::from_mut(&mut event))
            .await?;
        let mut append = self.begin_append().await?;
        // INVARIANT: All fault kinds and the report boundary share this transaction lock,
        // across buses and process restarts. No in-memory counter is authority.
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(0x6469_6167_6661_756c_i64)
            .execute(&mut *append.tx)
            .await?;
        if let SystemEvent::InternalFaultRecorded { kind } = event {
            let fresh = sqlx::query(
                "INSERT INTO internal_fault_receipts (id) VALUES ($1) ON CONFLICT DO NOTHING",
            )
            .bind(id)
            .execute(&mut *append.tx)
            .await?
            .rows_affected()
                != 0;
            if !fresh {
                append.tx.rollback().await?;
                return Ok(None);
            }
            let duplicate: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM events WHERE id = $1 OR
                 (event_type = 'InternalFaultRecorded' AND payload->'data'->>'kind' = $2
                  AND sequence > (SELECT COALESCE(MAX(sequence), 0) FROM events
                                  WHERE event_type = 'DiagnosticBundleSent')))",
            )
            .bind(id)
            .bind(kind.as_str())
            .fetch_one(&mut *append.tx)
            .await?;
            if duplicate {
                append.tx.commit().await?;
                return Ok(None);
            }
        } else if matches!(event, SystemEvent::DiagnosticBundleSent { .. }) {
            let recorded: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM events WHERE id = $1)")
                    .bind(id)
                    .fetch_one(&mut *append.tx)
                    .await?;
            if recorded {
                return Ok(None);
            }
        }
        self.append_system_event(append, id, event, depth, trigger)
            .await
            .map(Some)
    }
}
