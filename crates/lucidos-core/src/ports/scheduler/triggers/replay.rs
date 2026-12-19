use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::config::{TriggerConfig, TriggerRunStatus};

// INVARIANT: Return every lifecycle row in order, plus each run-history epoch's
// last `TriggerExecuted` and last one with a recognized outcome. A malformed
// create may not reset replay state, so probe every epoch and leave validation
// to Rust. The probes key on `aggregate_id`, which `SystemEvent::aggregate_id`
// sets to the payload's `trigger_id`, so they walk the aggregate index backwards
// instead of reading every run's payload. Legacy stamps keep the payload key.
pub const TRIGGER_REPLAY_SQL: &str = "
    WITH lifecycle AS MATERIALIZED (
        SELECT id, sequence,
               COALESCE(
                   CASE WHEN jsonb_typeof(payload->'trigger_id') = 'string' THEN payload->>'trigger_id' END,
                   CASE WHEN jsonb_typeof(payload->'task_id') = 'string' THEN payload->>'task_id' END
               ) AS trigger_id,
               event_type IN ('TriggerCreated', 'ScheduledTriggerCreated',
                              'TriggerDeleted', 'ScheduledTriggerDeleted') AS boundary
        FROM events
        WHERE aggregate = 'trigger'
          AND event_type IN ('TriggerCreated', 'ScheduledTriggerCreated',
                             'TriggerUpdated', 'ScheduledTriggerUpdated',
                             'TriggerDeleted', 'ScheduledTriggerDeleted',
                             'TriggerEnabled', 'ScheduledTriggerEnabled',
                             'TriggerDisabled', 'ScheduledTriggerDisabled',
                             'TriggerStarted', 'ScheduledTriggerStarted')
    ), epochs AS (
        SELECT trigger_id, sequence AS epoch_start,
               COALESCE(lead(sequence) OVER (PARTITION BY trigger_id ORDER BY sequence),
                        9223372036854775807) AS epoch_end
        FROM lifecycle
        WHERE boundary AND trigger_id <> ''
    ), runs AS (
        SELECT run.id, run.sequence
        FROM epochs ep
        CROSS JOIN LATERAL (
            (SELECT e.id, e.sequence FROM events e
             WHERE e.aggregate = 'trigger' AND e.aggregate_id = ep.trigger_id
               AND e.sequence > ep.epoch_start AND e.sequence < ep.epoch_end
               AND e.event_type = 'TriggerExecuted'
             ORDER BY e.sequence DESC LIMIT 1)
            UNION
            (SELECT e.id, e.sequence FROM events e
             WHERE e.aggregate = 'trigger' AND e.aggregate_id = ep.trigger_id
               AND e.sequence > ep.epoch_start AND e.sequence < ep.epoch_end
               AND e.event_type = 'TriggerExecuted'
               AND e.payload->'status' IN ('\"ok\"'::jsonb, '\"failed\"'::jsonb)
             ORDER BY e.sequence DESC LIMIT 1)
        ) run
    ), replayed AS (
        SELECT id, sequence FROM lifecycle WHERE trigger_id <> ''
        UNION
        SELECT id, sequence FROM runs
    )
    SELECT e.event_type, e.payload, e.created
    FROM replayed r JOIN events e ON e.id = r.id
    ORDER BY r.sequence";

#[cfg(test)]
#[path = "replay_db_tests.rs"]
mod db_tests;

#[derive(sqlx::FromRow)]
pub struct TriggerEventRow {
    pub event_type: String,
    pub payload: Value,
    pub created: DateTime<Utc>,
}

fn recorded_run_time(row: &TriggerEventRow) -> DateTime<Utc> {
    super::run_history::recorded_run_time(
        row.payload.get("last_run").and_then(|v| v.as_str()),
        row.created,
    )
}

pub fn replay_trigger_events(events: Vec<TriggerEventRow>) -> HashMap<String, TriggerConfig> {
    let mut triggers = HashMap::new();

    for row in events {
        let trigger_id = row.payload["trigger_id"]
            .as_str()
            .or_else(|| row.payload["task_id"].as_str())
            .unwrap_or("")
            .to_string();

        if trigger_id.is_empty() {
            continue;
        }

        match row.event_type.as_str() {
            "TriggerCreated" | "ScheduledTriggerCreated" => {
                match TriggerConfig::from_created_payload(&row.payload) {
                    Ok(config) => {
                        triggers.insert(trigger_id, config);
                    }
                    Err(e) => crate::log_legacy!(
                        "[TriggerReplay] {} payload for {} did not parse: {}",
                        row.event_type,
                        trigger_id,
                        e
                    ),
                }
            }
            "TriggerUpdated" | "ScheduledTriggerUpdated" => {
                if let Some(config) = triggers.get_mut(&trigger_id) {
                    config.apply_update(&row.payload);
                }
            }
            "TriggerDeleted" | "ScheduledTriggerDeleted" => {
                triggers.remove(&trigger_id);
            }
            "TriggerEnabled" | "ScheduledTriggerEnabled" => {
                if let Some(config) = triggers.get_mut(&trigger_id) {
                    config.paused = false;
                }
            }
            "TriggerDisabled" | "ScheduledTriggerDisabled" => {
                if let Some(config) = triggers.get_mut(&trigger_id) {
                    config.paused = true;
                }
            }
            "TriggerExecuted" => {
                if let Some(config) = triggers.get_mut(&trigger_id) {
                    config.last_run = Some(recorded_run_time(&row));
                    // INVARIANT: The `status` field rides the payload as of the last-run-status
                    // change. A legacy `TriggerExecuted` without it leaves
                    // `last_run_status` untouched (→ None, "timestamp only"); an
                    // unknown/forward-compat value is ignored rather than wedging.
                    match row.payload.get("status").and_then(|v| v.as_str()) {
                        Some("ok") => config.last_run_status = Some(TriggerRunStatus::Ok),
                        Some("failed") => config.last_run_status = Some(TriggerRunStatus::Failed),
                        _ => {}
                    }
                }
            }
            "TriggerStarted" | "ScheduledTriggerStarted" => {
                // INVARIANT: Pre-run marker (LLM trigger thread start): stamps the run time
                // but carries no outcome — the trailing `TriggerExecuted` sets the
                // status. Leave `last_run_status` as-is here.
                if let Some(config) = triggers.get_mut(&trigger_id) {
                    config.last_run = Some(recorded_run_time(&row));
                }
            }
            _ => {}
        }
    }

    triggers
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_event(event_type: &str, payload: Value) -> TriggerEventRow {
        TriggerEventRow {
            event_type: event_type.to_string(),
            payload,
            created: Utc::now(),
        }
    }

    fn created_payload(id: &str, name: &str) -> Value {
        json!({
            "trigger_id": id,
            "name": name,
            "schedule": ["0 0 8 * * *"],
            "timezone": "Europe/Oslo",
            "run": { "type": "prompt", "text": "test prompt", "knowhow": [] }
        })
    }

    #[test]
    fn replay_created_builds_config() {
        let events = vec![make_event(
            "TriggerCreated",
            created_payload("t1", "Trigger 1"),
        )];
        let triggers = replay_trigger_events(events);
        assert_eq!(triggers.len(), 1);
        let t = triggers.get("t1").unwrap();
        assert_eq!(t.name, "Trigger 1");
        assert!(!t.paused);
    }

    #[test]
    fn replay_created_then_updated_merges() {
        let events = vec![
            make_event("TriggerCreated", created_payload("t1", "Trigger 1")),
            make_event(
                "TriggerUpdated",
                json!({ "trigger_id": "t1", "name": "Updated Name", "schedule": ["0 0 22 * * *"] }),
            ),
        ];
        let triggers = replay_trigger_events(events);
        let t = triggers.get("t1").unwrap();
        assert_eq!(t.name, "Updated Name");
        assert_eq!(t.schedule, vec!["0 0 22 * * *"]);
    }

    #[test]
    fn replay_created_then_deleted_removes() {
        let events = vec![
            make_event("TriggerCreated", created_payload("t1", "Trigger 1")),
            make_event("TriggerDeleted", json!({ "trigger_id": "t1" })),
        ];
        let triggers = replay_trigger_events(events);
        assert!(triggers.is_empty());
    }

    #[test]
    fn replay_created_then_disabled() {
        let events = vec![
            make_event("TriggerCreated", created_payload("t1", "Trigger 1")),
            make_event("TriggerDisabled", json!({ "trigger_id": "t1" })),
        ];
        let triggers = replay_trigger_events(events);
        assert!(triggers.get("t1").unwrap().paused);
    }

    #[test]
    fn replay_disabled_then_enabled() {
        let events = vec![
            make_event("TriggerCreated", created_payload("t1", "Trigger 1")),
            make_event("TriggerDisabled", json!({ "trigger_id": "t1" })),
            make_event("TriggerEnabled", json!({ "trigger_id": "t1" })),
        ];
        let triggers = replay_trigger_events(events);
        assert!(!triggers.get("t1").unwrap().paused);
    }

    #[test]
    fn replay_trigger_updated_with_paused_true() {
        let events = vec![
            make_event("TriggerCreated", created_payload("t1", "T")),
            make_event(
                "TriggerUpdated",
                json!({ "trigger_id": "t1", "paused": true }),
            ),
        ];
        let triggers = replay_trigger_events(events);
        assert!(triggers.get("t1").unwrap().paused);
    }

    #[test]
    fn replay_legacy_trigger_updated_with_enabled_false() {
        let events = vec![
            make_event("TriggerCreated", created_payload("t1", "T")),
            make_event(
                "TriggerUpdated",
                json!({ "trigger_id": "t1", "enabled": false }),
            ),
        ];
        let triggers = replay_trigger_events(events);
        assert!(triggers.get("t1").unwrap().paused);
    }

    #[test]
    fn replay_started_sets_last_run() {
        let events = vec![
            make_event("TriggerCreated", created_payload("t1", "Trigger 1")),
            TriggerEventRow {
                event_type: "ScheduledTriggerStarted".into(),
                payload: json!({ "trigger_id": "t1" }),
                created: chrono::DateTime::parse_from_rfc3339("2026-04-05T08:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc),
            },
        ];
        let triggers = replay_trigger_events(events);
        let t = triggers.get("t1").unwrap();
        assert!(t.last_run.is_some());
    }

    #[test]
    fn replay_executed_with_status_sets_last_run_status() {
        let events = vec![
            make_event("TriggerCreated", created_payload("t1", "Probe")),
            make_event(
                "TriggerExecuted",
                json!({ "trigger_id": "t1", "last_run": "2026-07-01T08:00:00Z", "status": "failed" }),
            ),
        ];
        let triggers = replay_trigger_events(events);
        let t = triggers.get("t1").unwrap();
        assert!(t.last_run.is_some());
        assert_eq!(t.last_run_status, Some(TriggerRunStatus::Failed));

        let ok = replay_trigger_events(vec![
            make_event("TriggerCreated", created_payload("t2", "Probe 2")),
            make_event(
                "TriggerExecuted",
                json!({ "trigger_id": "t2", "status": "ok" }),
            ),
        ]);
        assert_eq!(
            ok.get("t2").unwrap().last_run_status,
            Some(TriggerRunStatus::Ok)
        );
    }

    fn executed_with_clocks(
        id: &str,
        created: &str,
        payload_last_run: Option<&str>,
    ) -> TriggerEventRow {
        let mut payload = json!({ "trigger_id": id, "status": "ok" });
        if let Some(lr) = payload_last_run {
            payload["last_run"] = json!(lr);
        }
        TriggerEventRow {
            event_type: "TriggerExecuted".into(),
            payload,
            created: DateTime::parse_from_rfc3339(created)
                .unwrap()
                .with_timezone(&Utc),
        }
    }

    #[test]
    fn replay_executed_prefers_engine_clock_last_run_over_db_created() {
        let triggers = replay_trigger_events(vec![
            make_event("TriggerCreated", created_payload("t1", "Morning reminder")),
            executed_with_clocks(
                "t1",
                "2026-07-29T05:44:35.649839Z",
                Some("2026-07-29T05:49:15.783780Z"),
            ),
        ]);
        let last_run = triggers.get("t1").unwrap().last_run.unwrap();
        assert_eq!(
            last_run.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
            "2026-07-29T05:49:15.783780Z",
            "engine-clock payload.last_run must win over the DB-clock created"
        );
        let slot = DateTime::parse_from_rfc3339("2026-07-29T05:45:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(
            last_run >= slot,
            "the 07:49 run must register as having served the 07:45 slot"
        );
    }

    #[test]
    fn replay_executed_falls_back_to_created_without_payload_last_run() {
        let triggers = replay_trigger_events(vec![
            make_event("TriggerCreated", created_payload("t1", "Legacy")),
            executed_with_clocks("t1", "2026-07-29T05:44:35Z", None),
        ]);
        assert_eq!(
            triggers.get("t1").unwrap().last_run.unwrap(),
            DateTime::parse_from_rfc3339("2026-07-29T05:44:35Z")
                .unwrap()
                .with_timezone(&Utc)
        );
    }

    #[test]
    fn replay_executed_falls_back_to_created_on_malformed_last_run() {
        let triggers = replay_trigger_events(vec![
            make_event("TriggerCreated", created_payload("t1", "Garbled")),
            executed_with_clocks("t1", "2026-07-29T05:44:35Z", Some("not-a-timestamp")),
        ]);
        assert_eq!(
            triggers.get("t1").unwrap().last_run.unwrap(),
            DateTime::parse_from_rfc3339("2026-07-29T05:44:35Z")
                .unwrap()
                .with_timezone(&Utc)
        );
    }

    #[test]
    fn replay_legacy_executed_without_status_leaves_status_none() {
        let events = vec![
            make_event("TriggerCreated", created_payload("t1", "Probe")),
            make_event("TriggerExecuted", json!({ "trigger_id": "t1" })),
        ];
        let triggers = replay_trigger_events(events);
        let t = triggers.get("t1").unwrap();
        assert!(t.last_run.is_some());
        assert_eq!(t.last_run_status, None);
    }

    #[test]
    fn replay_created_defaults_status_none() {
        let events = vec![make_event(
            "TriggerCreated",
            created_payload("t1", "Never run"),
        )];
        let t = replay_trigger_events(events);
        assert_eq!(t.get("t1").unwrap().last_run_status, None);
    }

    #[test]
    fn replay_update_without_create_is_ignored() {
        let events = vec![make_event(
            "TriggerUpdated",
            json!({ "trigger_id": "t1", "name": "Ghost" }),
        )];
        let triggers = replay_trigger_events(events);
        assert!(triggers.is_empty());
    }

    #[test]
    fn replay_empty_events() {
        let triggers = replay_trigger_events(vec![]);
        assert!(triggers.is_empty());
    }

    #[test]
    fn replay_multiple_triggers() {
        let events = vec![
            make_event("TriggerCreated", created_payload("t1", "Trigger 1")),
            make_event("TriggerCreated", created_payload("t2", "Trigger 2")),
            make_event("TriggerDeleted", json!({ "trigger_id": "t1" })),
        ];
        let triggers = replay_trigger_events(events);
        assert_eq!(triggers.len(), 1);
        assert!(triggers.contains_key("t2"));
    }

    #[test]
    fn replay_handles_old_scheduled_prefix() {
        let events = vec![make_event(
            "ScheduledTriggerCreated",
            created_payload("t1", "Old Style"),
        )];
        let triggers = replay_trigger_events(events);
        assert_eq!(triggers.len(), 1);
        assert_eq!(triggers.get("t1").unwrap().name, "Old Style");
    }

    #[test]
    fn replay_create_with_null_trigger_id_is_ignored() {
        let events = vec![make_event(
            "ScheduledTriggerCreated",
            json!({
                "task_id": "t1",
                "trigger_id": null,
                "name": "Legacy",
                "schedule": ["0 0 8 * * *"],
                "timezone": "UTC",
                "run": { "type": "prompt", "text": "test", "knowhow": [] }
            }),
        )];
        let triggers = replay_trigger_events(events);
        assert_eq!(triggers.len(), 0);
    }
}
