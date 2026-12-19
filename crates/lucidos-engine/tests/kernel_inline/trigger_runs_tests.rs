pub use super::*;

mod tests {
    use super::*;
    use crate::triggers::{EventSubscription, TriggerRun};

    fn config(schedule: &[&str], on: &[&str], paused: bool) -> TriggerConfig {
        TriggerConfig {
            provider: None,
            id: "t-1".to_string(),
            name: "Nightly e2e".to_string(),
            slug: "nightly-e2e".to_string(),
            schedule: schedule.iter().map(|s| s.to_string()).collect(),
            timezone: "UTC".to_string(),
            run: TriggerRun::Intent {
                intent: "run the nightly e2e".to_string(),
            },
            on: on
                .iter()
                .map(|t| EventSubscription {
                    event_type: t.to_string(),
                    condition: None,
                })
                .collect(),
            paused,
            last_run: None,
            last_run_status: None,
            app_id: None,
            go_to_review: false,
            group_id: None,
            side_effect_grant: vec![],
            program_grants: vec![],
            folder_grants: vec![],
            program_denies: vec![],
            folder_denies: vec![],
            coding_agent_grant: false,
            context_ceiling: None,
            mcp_servers: vec![],
            plugin_id: None,
            model: None,
            reasoning_effort: None,
            continue_key: None,
            actor: None,
        }
    }

    #[test]
    fn cron_trigger_passes_every_precondition() {
        let c = config(&["0 0 2 * * *"], &[], false);
        assert_eq!(check_off_schedule_run("t-1", Some(&c), None, None), None);
    }

    #[test]
    fn cron_plus_event_trigger_is_allowed() {
        // It already experiences payload-less scheduled fires, so an
        // off-schedule run exposes no shape it has not had before.
        let c = config(&["0 0 2 * * *"], &["EmailReceived"], false);
        assert_eq!(check_off_schedule_run("t-1", Some(&c), None, None), None);
    }

    #[test]
    fn unknown_id_is_not_found() {
        assert_eq!(
            check_off_schedule_run("nope", None, None, None),
            Some(RunRefusal::NotFound {
                trigger_id: "nope".to_string()
            })
        );
    }

    #[test]
    fn paused_trigger_is_refused_rather_than_silently_dropped() {
        // The queue executor would drop a Cron entry for a paused trigger with
        // only a log line, reporting success to a caller that got nothing.
        let c = config(&["0 0 2 * * *"], &[], true);
        assert_eq!(
            check_off_schedule_run("t-1", Some(&c), None, None),
            Some(RunRefusal::Paused {
                name: "Nightly e2e".to_string()
            })
        );
    }

    #[test]
    fn event_only_trigger_is_refused_and_names_its_events() {
        let c = config(&[], &["UserQuestionAsked", "EmailReceived"], false);
        let refusal = check_off_schedule_run("t-1", Some(&c), None, None).expect("refused");
        assert_eq!(
            refusal,
            RunRefusal::EventOnly {
                name: "Nightly e2e".to_string(),
                event_types: vec!["UserQuestionAsked".to_string(), "EmailReceived".to_string()],
            }
        );
        let msg = refusal.message();
        assert!(msg.contains("UserQuestionAsked"), "{msg}");
        assert!(
            msg.contains("Emit"),
            "must name the action that does work: {msg}"
        );
    }

    /// The recursion guard is unconditional, unlike pause/resume/delete which
    /// permit self-action. A trigger that runs itself queues one entry per fire.
    #[test]
    fn inside_a_fire_is_refused_even_for_a_different_trigger() {
        let c = config(&["0 0 2 * * *"], &[], false);
        assert_eq!(
            check_off_schedule_run("t-1", Some(&c), Some("other-id"), Some("Other")),
            Some(RunRefusal::InsideTriggerFire {
                active_id: "other-id".to_string(),
                active_name: "Other".to_string(),
            })
        );
    }

    #[test]
    fn inside_a_fire_is_refused_for_the_firing_trigger_itself() {
        let c = config(&["0 0 2 * * *"], &[], false);
        assert_eq!(
            check_off_schedule_run("t-1", Some(&c), Some("t-1"), Some("Nightly e2e")),
            Some(RunRefusal::InsideTriggerFire {
                active_id: "t-1".to_string(),
                active_name: "Nightly e2e".to_string(),
            })
        );
    }

    #[test]
    fn refusal_messages_name_the_trigger() {
        assert!(RunRefusal::Paused {
            name: "Nightly e2e".to_string()
        }
        .message()
        .contains("Nightly e2e"));
        assert!(RunRefusal::NotFound {
            trigger_id: "abc".to_string()
        }
        .message()
        .contains("abc"));
    }

    /// The coalesced outcome must never read as "started". That is the exact
    /// lie the `coalesced` flag was added to prevent.
    #[test]
    fn already_running_does_not_claim_a_run_started() {
        let msg = RunOutcome::AlreadyRunning {
            name: "Nightly e2e".to_string(),
        }
        .message();
        assert!(msg.contains("nothing new was started"), "{msg}");
        assert!(!msg.contains("Started an off-schedule run"), "{msg}");
    }

    #[test]
    fn queued_outcome_reports_its_position() {
        let msg = RunOutcome::Queued {
            name: "Nightly e2e".to_string(),
            position: Some(3),
        }
        .message();
        assert!(msg.contains("position 3"), "{msg}");
    }

    /// `submit`'s Overflow arm enqueues the entry but reports `position: 0`,
    /// which is not a slot. The outcome must stay silent about the position
    /// rather than announce "position 0".
    #[test]
    fn queued_outcome_invents_no_position_when_the_queue_reported_none() {
        let msg = RunOutcome::Queued {
            name: "Nightly e2e".to_string(),
            position: None,
        }
        .message();
        assert!(!msg.contains("position"), "{msg}");
        assert!(msg.contains("Queued an off-schedule run"), "{msg}");
    }
}

mod read_your_writes_tests {
    use super::*;
    use crate::engine::event_bus::EventBus;
    use crate::engine::trigger_writes::{TriggerRegistryWriter, TriggerWrite};
    use crate::test_support::{setup_test_db, teardown_test_db};
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::RwLock;

    type Registry = RwLock<HashMap<String, TriggerConfig>>;

    fn created_payload(id: &str) -> serde_json::Value {
        json!({
            "trigger_id": id,
            "name": "Nightly e2e",
            "slug": "nightly-e2e",
            "schedule": ["0 0 2 * * *"],
            "timezone": "UTC",
            "run": { "type": "intent", "intent": "run the nightly e2e" },
        })
    }

    /// What the run endpoint would answer for this id, right now.
    fn refusal(configs: &Registry, trigger_id: &str) -> Option<RunRefusal> {
        let config = configs.read().unwrap().get(trigger_id).cloned();
        check_off_schedule_run(trigger_id, config.as_ref(), None, None)
    }

    #[tokio::test]
    async fn a_pause_is_refused_by_the_very_next_run_request() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let ws = tempfile::tempdir().unwrap();
        let configs: Registry = RwLock::new(HashMap::new());
        let write_lock = tokio::sync::Mutex::new(());
        let writer = TriggerRegistryWriter {
            event_bus: &bus,
            trigger_configs: &configs,
            workspace_path: ws.path(),
            write_lock: &write_lock,
        };

        writer
            .write(TriggerWrite::Created, "t-1", created_payload("t-1"), None)
            .await
            .expect("create");
        // A live trigger runs off-schedule; that is the baseline the refusal
        // has to be measured against.
        assert_eq!(refusal(&configs, "t-1"), None);

        writer
            .write(
                TriggerWrite::Updated,
                "t-1",
                json!({ "trigger_id": "t-1", "paused": true }),
                None,
            )
            .await
            .expect("pause");

        assert_eq!(
            refusal(&configs, "t-1"),
            Some(RunRefusal::Paused {
                name: "Nightly e2e".to_string()
            }),
            "the pause returned, so the next run request must already see it"
        );
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_delete_is_not_found_by_the_very_next_run_request() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let ws = tempfile::tempdir().unwrap();
        let configs: Registry = RwLock::new(HashMap::new());
        let write_lock = tokio::sync::Mutex::new(());
        let writer = TriggerRegistryWriter {
            event_bus: &bus,
            trigger_configs: &configs,
            workspace_path: ws.path(),
            write_lock: &write_lock,
        };

        writer
            .write(TriggerWrite::Created, "t-1", created_payload("t-1"), None)
            .await
            .expect("create");
        writer
            .write(
                TriggerWrite::Deleted,
                "t-1",
                json!({ "trigger_id": "t-1" }),
                None,
            )
            .await
            .expect("delete");

        assert_eq!(
            refusal(&configs, "t-1"),
            Some(RunRefusal::NotFound {
                trigger_id: "t-1".to_string()
            }),
            "a deleted trigger must not still be runnable"
        );
        teardown_test_db(&db).await;
    }

    /// The write is durable, not just fast. If the apply ran without the
    /// event landing, the registry would lead the log and a restart would
    /// silently undo the change.
    #[tokio::test]
    async fn the_event_is_persisted_alongside_the_registry_apply() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let ws = tempfile::tempdir().unwrap();
        let configs: Registry = RwLock::new(HashMap::new());
        let write_lock = tokio::sync::Mutex::new(());

        TriggerRegistryWriter {
            event_bus: &bus,
            trigger_configs: &configs,
            workspace_path: ws.path(),
            write_lock: &write_lock,
        }
        .write(TriggerWrite::Created, "t-1", created_payload("t-1"), None)
        .await
        .expect("create");

        let persisted: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type = 'TriggerCreated' AND aggregate_id = $1",
        )
        .bind("t-1")
        .fetch_one(&pool)
        .await
        .expect("count events");
        assert_eq!(
            persisted, 1,
            "the write must be in the log, not only in memory"
        );
        teardown_test_db(&db).await;
    }

    /// Emit first, then apply. A failed emit must apply nothing: a resume live
    /// in memory but absent from the log would come back paused after a
    /// restart, with nothing to explain it.
    #[tokio::test]
    async fn a_failed_emit_leaves_the_registry_untouched() {
        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let ws = tempfile::tempdir().unwrap();
        let configs: Registry = RwLock::new(HashMap::new());
        let write_lock = tokio::sync::Mutex::new(());
        let writer = TriggerRegistryWriter {
            event_bus: &bus,
            trigger_configs: &configs,
            workspace_path: ws.path(),
            write_lock: &write_lock,
        };

        writer
            .write(TriggerWrite::Created, "t-1", created_payload("t-1"), None)
            .await
            .expect("create");

        // Closing the pool is the cheapest real emit failure: the INSERT can no
        // longer be issued, so the emit returns Err before anything is written.
        pool.close().await;
        let result = writer
            .write(
                TriggerWrite::Updated,
                "t-1",
                json!({ "trigger_id": "t-1", "paused": true }),
                None,
            )
            .await;

        assert!(result.is_err(), "a closed pool must fail the emit");
        assert!(
            !configs.read().unwrap()["t-1"].paused,
            "a pause that was never persisted must not be live in memory"
        );
        teardown_test_db(&db).await;
    }
}
