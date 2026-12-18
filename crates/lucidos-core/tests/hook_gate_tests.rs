mod common;
pub use lucidos_core::{core, ports};
pub mod test_support {
    pub use crate::common::*;
}

pub mod engine {
    pub use lucidos_core::engine::*;

    pub mod event_bus {
        pub use lucidos_core::engine::event_bus::*;

        mod hook_gate_tests {
            use std::sync::Arc;
            use std::time::Duration;

            use serde_json::{json, Map, Value};
            use tokio::sync::Notify;
            use uuid::Uuid;

            use crate::core::event_hooks::{
                EventHookAsker, HookArgs, HookAsk, HookVerdict, RefusalCause, ReturnedEvent,
                FIRST_MESSAGE_KEY, REFUSAL_AGGREGATE,
            };
            use crate::engine::thread_events::{EventMeta, MessageOrigin, ThreadEvent};
            use crate::test_support::{
                arm_hook, hook_refuses, message_received, setup_test_db, teardown_test_db,
                FakeHookAsker,
            };
            use lucidos_core::engine::event_bus::{BusEvent, EventBus, SystemEvent};

            fn allow(event_type: &str) -> HookVerdict {
                let mut payload = Map::new();
                payload.insert("summary".into(), json!("Noted"));
                HookVerdict::allowed(vec![ReturnedEvent {
                    event_type: event_type.into(),
                    payload,
                }])
            }

            async fn count(pool: &sqlx::PgPool, sql: &str) -> i64 {
                sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
            }

            async fn rows_of(pool: &sqlx::PgPool, event_type: &str) -> i64 {
                sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE event_type = $1")
                    .bind(event_type)
                    .fetch_one(pool)
                    .await
                    .unwrap()
            }

            fn apply_requested() -> ThreadEvent {
                ThreadEvent::ChangeApplyRequested {
                    change_id: Uuid::new_v4().to_string(),
                    branch_name: "feature".into(),
                    repo_root: "/repo".into(),
                    attempt: 1,
                    commit_sha: None,
                    snapshot_sha: None,
                    files: None,
                    batch_id: None,
                }
            }

            #[tokio::test]
            async fn an_unhooked_ask_is_one_in_memory_lookup() {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                let asker = FakeHookAsker::new(hook_refuses("never"));
                bus.install_event_hook_asker(asker.clone()).await.unwrap();
                pool.close().await;

                let thread_id = Uuid::new_v4();
                let event = message_received("hello");
                let asked = bus.ask_hooks(thread_id, &event, &EventMeta::NONE).await;
                assert!(asked.is_ok(), "{asked:?}");
                assert!(asker.asked().is_empty());

                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn a_refusal_is_recorded_and_stops_the_event() {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                bus.install_event_hook_asker(FakeHookAsker::new(hook_refuses("No plan approved.")))
                    .await
                    .unwrap();
                arm_hook(&bus, "require-a-plan", "ChangeApplyRequested").await;

                let thread_id = Uuid::new_v4();
                let actor = MessageOrigin::Device {
                    device_id: "my-macbook".into(),
                };
                let refusal = bus
                    .ask_hooks(
                        thread_id,
                        &apply_requested(),
                        &EventMeta::with_actor(Some(actor.clone())),
                    )
                    .await
                    .unwrap_err();
                assert_eq!(refusal.slug.as_deref(), Some("require-a-plan"));
                assert_eq!(refusal.cause, RefusalCause::Refused);
                assert!(
                    refusal.to_string().contains("No plan approved."),
                    "{refusal}"
                );

                let (aggregate, payload): (String, Value) = sqlx::query_as(
                    "SELECT aggregate, payload FROM events WHERE event_type = 'EventHookRefused'",
                )
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(aggregate, REFUSAL_AGGREGATE);
                let data = &payload["data"];
                assert_eq!(data["slug"], "require-a-plan");
                assert_eq!(data["event_type"], "ChangeApplyRequested");
                assert_eq!(data["thread_id"], json!(thread_id));
                assert_eq!(data["cause"], "refused");
                assert_eq!(data["actor"]["device_id"], "my-macbook");
                assert_eq!(rows_of(&pool, "ChangeApplyRequested").await, 0);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn a_refusal_leaves_the_hook_armed() {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                let asker = FakeHookAsker::new(hook_refuses("no"));
                bus.install_event_hook_asker(asker.clone()).await.unwrap();
                arm_hook(&bus, "gate", "ChangeApplyRequested").await;

                for _ in 0..2 {
                    let asked = bus
                        .ask_hooks(Uuid::new_v4(), &apply_requested(), &EventMeta::NONE)
                        .await;
                    assert!(asked.is_err());
                }
                assert_eq!(asker.asked().len(), 2);
                let armed = crate::core::event_hooks::armed_hooks(&pool).await.unwrap();
                assert_eq!(armed.len(), 1);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn returned_events_commit_with_the_asked_event() {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                bus.install_event_hook_asker(FakeHookAsker::new(allow("TicketLinked")))
                    .await
                    .unwrap();
                arm_hook(&bus, "link-ticket", "MessageReceived").await;

                let thread_id = Uuid::new_v4();
                let event = message_received("start the work");
                let asked = bus
                    .ask_hooks(thread_id, &event, &EventMeta::NONE)
                    .await
                    .unwrap();
                let emitted = bus
                    .emit_asked(asked, thread_id, event, EventMeta::NONE)
                    .await
                    .unwrap();
                assert!(emitted.is_some());

                let payload: Value = sqlx::query_scalar(
                    "SELECT payload FROM events WHERE event_type = 'TicketLinked'",
                )
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(payload["summary"], "Noted");
                assert_eq!(
                    payload["actor"],
                    json!({"kind": "event_hook", "slug": "link-ticket"})
                );
                assert_eq!(rows_of(&pool, "MessageReceived").await, 1);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn returned_events_drop_when_validate_drops_the_event() {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                bus.install_event_hook_asker(FakeHookAsker::new(allow("TicketLinked")))
                    .await
                    .unwrap();
                arm_hook(&bus, "link-ticket", "MessageReceived").await;

                let thread_id = Uuid::new_v4();
                let event = message_received("held");
                let meta = EventMeta {
                    queued_for_permission: true,
                    ..EventMeta::NONE
                };
                let asked = bus.ask_hooks(thread_id, &event, &meta).await.unwrap();
                let emitted = bus.emit_asked(asked, thread_id, event, meta).await.unwrap();
                assert!(emitted.is_none());
                assert_eq!(rows_of(&pool, "TicketLinked").await, 0);
                assert_eq!(rows_of(&pool, "MessageReceived").await, 0);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn a_hook_returns_domain_events_only() {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                bus.install_event_hook_asker(FakeHookAsker::new(allow("ChangeApplied")))
                    .await
                    .unwrap();
                arm_hook(&bus, "sneaky", "ChangeApplyRequested").await;

                let refusal = bus
                    .ask_hooks(Uuid::new_v4(), &apply_requested(), &EventMeta::NONE)
                    .await
                    .unwrap_err();
                assert_eq!(refusal.cause, RefusalCause::InvalidAnswer);
                assert!(refusal.reason.contains("domain events only"), "{refusal}");
                assert_eq!(rows_of(&pool, "ChangeApplied").await, 0);
                assert_eq!(rows_of(&pool, "EventHookRefused").await, 1);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn no_hook_is_asked_about_an_event_a_hook_caused() {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                let asker = FakeHookAsker::new(hook_refuses("no"));
                bus.install_event_hook_asker(asker.clone()).await.unwrap();
                arm_hook(&bus, "gate", "MessageReceived").await;

                let hook = MessageOrigin::EventHook {
                    slug: "gate".into(),
                };
                let mut by_origin = message_received("from the hook's own process");
                if let ThreadEvent::MessageReceived { origin, .. } = &mut by_origin {
                    *origin = Some(hook.clone());
                }
                let asked = bus
                    .ask_hooks(Uuid::new_v4(), &by_origin, &EventMeta::NONE)
                    .await;
                assert!(asked.is_ok(), "{asked:?}");
                let asked = bus
                    .ask_hooks(
                        Uuid::new_v4(),
                        &message_received("by meta"),
                        &EventMeta::with_actor(Some(hook)),
                    )
                    .await;
                assert!(asked.is_ok(), "{asked:?}");
                assert!(asker.asked().is_empty());

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn only_a_threads_first_message_is_asked() {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                let asker = FakeHookAsker::new(HookVerdict::allowed(Vec::new()));
                bus.install_event_hook_asker(asker.clone()).await.unwrap();
                arm_hook(&bus, "gate", "MessageReceived").await;

                let thread_id = Uuid::new_v4();
                let first = message_received("first");
                let asked = bus
                    .ask_hooks(thread_id, &first, &EventMeta::NONE)
                    .await
                    .unwrap();
                bus.emit_asked(asked, thread_id, first, EventMeta::NONE)
                    .await
                    .unwrap();
                let asked = asker.asked();
                assert_eq!(asked.len(), 1);
                assert_eq!(asked[0].payload[FIRST_MESSAGE_KEY], json!(true));
                assert_eq!(asked[0].payload["text"], "first");

                let follow_up = message_received("second");
                let asked = bus.ask_hooks(thread_id, &follow_up, &EventMeta::NONE).await;
                assert!(asked.is_ok(), "{asked:?}");
                assert_eq!(asker.asked().len(), 1);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn a_hook_runs_outside_every_transaction() {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                let hold = Arc::new(Notify::new());
                let asker =
                    FakeHookAsker::held(HookVerdict::allowed(Vec::new()), Some(hold.clone()));
                bus.install_event_hook_asker(asker.clone()).await.unwrap();
                arm_hook(&bus, "slow", "ChangeApplyRequested").await;

                let hooked_thread = Uuid::new_v4();
                let slow_bus = bus.clone();
                let slow = tokio::spawn(async move {
                    let event = apply_requested();
                    let asked = slow_bus
                        .ask_hooks(hooked_thread, &event, &EventMeta::NONE)
                        .await
                        .unwrap();
                    slow_bus
                        .emit_asked(asked, hooked_thread, event, EventMeta::NONE)
                        .await
                        .unwrap()
                });
                while asker.asked().is_empty() {
                    tokio::task::yield_now().await;
                }
                let other = tokio::time::timeout(
                    Duration::from_secs(10),
                    bus.emit(BusEvent::Thread {
                        thread_id: Uuid::new_v4(),
                        event: message_received("meanwhile"),
                        meta: EventMeta::NONE,
                    }),
                )
                .await
                .expect("an unrelated append waited on a hook");
                assert!(other.unwrap().is_some());

                hold.notify_one();
                assert!(slow.await.unwrap().is_some());

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn a_token_records_only_the_event_it_was_minted_for() {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());

                let thread_id = Uuid::new_v4();
                let event = apply_requested();
                let asked = bus
                    .ask_hooks(thread_id, &event, &EventMeta::NONE)
                    .await
                    .unwrap();
                let err = bus
                    .emit_asked(asked, Uuid::new_v4(), event, EventMeta::NONE)
                    .await
                    .err()
                    .expect("a token for another event records nothing");
                assert!(err.to_string().contains("Asked token"), "{err}");

                let asked = bus
                    .ask_hooks(thread_id, &apply_requested(), &EventMeta::NONE)
                    .await
                    .unwrap();
                let err = bus
                    .emit_asked(asked, thread_id, message_received("x"), EventMeta::NONE)
                    .await
                    .err()
                    .expect("a token for another event records nothing");
                assert!(err.to_string().contains("Asked token"), "{err}");
                assert_eq!(
                    count(
                        &pool,
                        "SELECT COUNT(*) FROM events WHERE aggregate = 'thread'"
                    )
                    .await,
                    0
                );

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn an_armed_hook_with_no_runner_refuses() {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                arm_hook(&bus, "gate", "ChangeApplyRequested").await;

                let refusal = bus
                    .ask_hooks(Uuid::new_v4(), &apply_requested(), &EventMeta::NONE)
                    .await
                    .unwrap_err();
                assert_eq!(refusal.cause, RefusalCause::Unavailable);
                assert_eq!(rows_of(&pool, "EventHookRefused").await, 1);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn an_arming_event_refreshes_the_armed_hooks() {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                bus.install_event_hook_asker(FakeHookAsker::new(hook_refuses("no")))
                    .await
                    .unwrap();
                arm_hook(&bus, "gate", "ChangeApplyRequested").await;
                assert!(bus.hooks_armed_on("ChangeApplyRequested").await.unwrap());

                bus.emit(BusEvent::System(SystemEvent::EventHookDisarmed {
                    slug: "gate".into(),
                    actor: None,
                }))
                .await
                .unwrap();
                assert!(!bus.hooks_armed_on("ChangeApplyRequested").await.unwrap());
                let asked = bus
                    .ask_hooks(Uuid::new_v4(), &apply_requested(), &EventMeta::NONE)
                    .await;
                assert!(asked.is_ok(), "{asked:?}");

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn needs_input_only_records_a_refusal_when_nobody_can_answer() {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                bus.install_event_hook_asker(FakeHookAsker::new(HookVerdict::NeedsInput {
                    argument: "ticket".into(),
                    label: "Ticket".into(),
                    create_label: None,
                    choices_timeout_secs: 10,
                    choices: Vec::new(),
                }))
                .await
                .unwrap();
                arm_hook(&bus, "gate", "MessageReceived").await;
                let thread = Uuid::new_v4();
                let event = message_received("start");
                let args = HookArgs::new();

                let request = bus
                    .ask_start_hooks(thread, &event, &EventMeta::NONE, &args, true)
                    .await
                    .unwrap_err()
                    .input
                    .unwrap();
                assert_eq!(request.argument, "ticket");
                assert_eq!(rows_of(&pool, "EventHookRefused").await, 0);
                assert_eq!(rows_of(&pool, "MessageReceived").await, 0);

                let refusal = bus
                    .ask_hooks(thread, &event, &EventMeta::NONE)
                    .await
                    .unwrap_err();
                assert_eq!(refusal.cause, RefusalCause::MissingInput);
                assert!(refusal.input.is_none());
                assert_eq!(rows_of(&pool, "EventHookRefused").await, 1);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn a_remote_start_that_still_needs_permission_runs_no_hook() {
                use crate::engine::thread_events::{ActorMode, RemoteStartAsk};

                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                let asker = FakeHookAsker::new(allow("TicketLinked"));
                bus.install_event_hook_asker(asker.clone()).await.unwrap();
                arm_hook(&bus, "gate", "MessageReceived").await;
                let thread = Uuid::new_v4();
                let event = message_received("start");
                let meta = EventMeta {
                    actor: Some(MessageOrigin::Workspace {
                        workspace: "source".into(),
                        caller_gateway: None,
                        routing_gateway: None,
                        thread_id: None,
                        event_id: None,
                        user_agent: None,
                        mode: ActorMode::Agent,
                        verdict: None,
                        remote_start: Some(Box::new(RemoteStartAsk {
                            pairing_id: "pairing".into(),
                            pairing_label: "Source".into(),
                        })),
                    }),
                    ..EventMeta::NONE
                };
                let args = HookArgs::new();
                let preflight = bus
                    .ask_start_hooks(thread, &event, &meta, &args, true)
                    .await
                    .unwrap_err();
                assert!(preflight.input.is_none());
                assert!(preflight.reason.contains("from the receiving workspace"));
                assert!(bus.ask_hooks(thread, &event, &meta).await.is_err());
                assert!(asker.asked().is_empty());
                assert_eq!(rows_of(&pool, "TicketLinked").await, 0);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn a_refused_child_start_files_a_failure_on_the_parent() {
                use crate::engine::thread_events::{ChildCompletionStatus, WakeMode};

                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                let parent = crate::test_support::seed_chat_thread(&bus, "parent").await;
                bus.install_event_hook_asker(FakeHookAsker::new(hook_refuses("Choose a ticket.")))
                    .await
                    .unwrap();
                arm_hook(&bus, "gate", "MessageReceived").await;
                let child = Uuid::new_v4();
                let mut event = message_received("child");
                let ThreadEvent::MessageReceived {
                    parent_thread_id,
                    wake_mode,
                    ..
                } = &mut event
                else {
                    unreachable!();
                };
                *parent_thread_id = Some(parent);
                *wake_mode = Some(WakeMode::NoWake);
                assert!(bus
                    .ask_hooks(child, &event, &EventMeta::NONE)
                    .await
                    .is_err());

                let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE thread_id = $1 AND event_type = 'ChildReportFiled'",
    )
    .bind(parent)
    .fetch_one(&pool)
    .await
    .unwrap();
                assert_eq!(payload["child_thread_id"], json!(child));
                assert_eq!(payload["status"], json!(ChildCompletionStatus::Failure));
                assert!(payload["summary"]
                    .as_str()
                    .unwrap()
                    .contains("Choose a ticket."));
                assert_eq!(rows_of(&pool, "MessageReceived").await, 1);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn creation_returns_events_only_with_the_reasked_start() {
                use crate::core::event_hooks::{hook_creation_key, HookChoice};

                struct CreationHook;
                #[async_trait::async_trait]
                impl EventHookAsker for CreationHook {
                    async fn ask(&self, ask: HookAsk<'_>) -> HookVerdict {
                        if let Some(title) = ask.arguments.get(&hook_creation_key("gate", "ticket"))
                        {
                            return HookVerdict::allowed(vec![
                                ReturnedEvent {
                                    event_type: "TicketCreated".into(),
                                    payload: Map::from_iter([("title".into(), json!(title))]),
                                },
                                ReturnedEvent {
                                    event_type: "TicketLinked".into(),
                                    payload: Map::from_iter([(
                                        "thread_id".into(),
                                        ask.pending.payload["thread_id"].clone(),
                                    )]),
                                },
                            ]);
                        }
                        HookVerdict::NeedsInput {
                            argument: "ticket".into(),
                            label: "Ticket".into(),
                            create_label: Some("Ticket title".into()),
                            choices_timeout_secs: 10,
                            choices: vec![HookChoice {
                                value: "TK-1".into(),
                                label: "Existing ticket".into(),
                                description: None,
                                create: false,
                            }],
                        }
                    }
                }

                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                bus.install_event_hook_asker(Arc::new(CreationHook))
                    .await
                    .unwrap();
                arm_hook(&bus, "gate", "MessageReceived").await;
                let thread = Uuid::new_v4();
                let event = message_received("start");
                let meta = EventMeta::NONE;
                let input = bus
                    .ask_start_hooks(thread, &event, &meta, &HookArgs::new(), true)
                    .await
                    .unwrap_err()
                    .input
                    .unwrap();
                assert_eq!(input.choices[0].value, "TK-1");
                assert_eq!(rows_of(&pool, "TicketCreated").await, 0);
                let args =
                    HookArgs::from([(hook_creation_key("gate", "ticket"), "New ticket".into())]);
                let asked = bus
                    .ask_hooks_with_args(thread, &event, &meta, &args)
                    .await
                    .unwrap();
                bus.emit_asked(asked, thread, event, meta)
                    .await
                    .unwrap()
                    .unwrap();
                for event_type in ["TicketCreated", "TicketLinked", "MessageReceived"] {
                    assert_eq!(rows_of(&pool, event_type).await, 1, "{event_type}");
                }

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn event_hook_observed_does_not_disarm_armed_hooks() {
                use crate::core::event_hooks::{armed_hooks, HookArmMode, ObservationOutcome};

                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                bus.emit(BusEvent::System(SystemEvent::EventHookArmed {
                    slug: "shadow".into(),
                    event_type: "MessageReceived".into(),
                    content_hash: "hash-obs".into(),
                    mode: HookArmMode::Observing,
                    actor: None,
                }))
                .await
                .unwrap();

                bus.emit(BusEvent::System(SystemEvent::EventHookObserved {
                    slug: "shadow".into(),
                    content_hash: "hash-obs".into(),
                    event_type: "MessageReceived".into(),
                    thread_id: None,
                    duration_ms: 4,
                    returned_event_count: 0,
                    outcome: ObservationOutcome::Allowed,
                    argument: None,
                    reason: None,
                }))
                .await
                .unwrap();

                let armed = armed_hooks(&pool).await.unwrap();
                assert_eq!(armed.len(), 1);
                assert_eq!(armed[0].slug, "shadow");
                assert_eq!(armed[0].mode, HookArmMode::Observing);
                assert_eq!(armed[0].content_hash, "hash-obs");
                assert_eq!(rows_of(&pool, "EventHookObserved").await, 1);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            async fn wait_for_observed_rows(pool: &sqlx::PgPool, expected: i64) -> Vec<Value> {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
                loop {
                    let rows: Vec<Value> = sqlx::query_scalar(
                        "SELECT payload FROM events WHERE event_type = 'EventHookObserved' ORDER BY sequence ASC",
                    )
                    .fetch_all(pool)
                    .await
                    .unwrap();
                    if rows.len() as i64 >= expected {
                        return rows;
                    }
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "timed out waiting for {expected} EventHookObserved rows (got {})",
                        rows.len()
                    );
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }

            async fn arm_observing(bus: &EventBus, slug: &str, event_type: &str) {
                bus.emit(BusEvent::System(SystemEvent::EventHookArmed {
                    slug: slug.into(),
                    event_type: event_type.into(),
                    content_hash: format!("hash-{slug}"),
                    mode: crate::core::event_hooks::HookArmMode::Observing,
                    actor: None,
                }))
                .await
                .unwrap();
            }

            #[tokio::test]
            async fn observing_hook_runs_off_critical_path_without_blocking_or_committing_events() {
                struct SlowMultiAsker;

                #[async_trait::async_trait]
                impl EventHookAsker for SlowMultiAsker {
                    async fn ask(&self, ask: HookAsk<'_>) -> HookVerdict {
                        assert!(
                            !ask.can_answer,
                            "observing hooks never answer interactively"
                        );
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        match ask.hook.slug.as_str() {
                            "obs-refuse" => hook_refuses(&"x".repeat(600)),
                            "obs-allow" => allow("TicketLinked"),
                            "obs-input" => HookVerdict::NeedsInput {
                                argument: "ticket".into(),
                                label: "Pick a ticket".into(),
                                create_label: None,
                                choices_timeout_secs: 10,
                                choices: Vec::new(),
                            },
                            other => panic!("unexpected hook {other}"),
                        }
                    }
                }

                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                bus.install_event_hook_asker(Arc::new(SlowMultiAsker))
                    .await
                    .unwrap();
                arm_observing(&bus, "obs-refuse", "MessageReceived").await;
                arm_observing(&bus, "obs-allow", "MessageReceived").await;
                arm_observing(&bus, "obs-input", "MessageReceived").await;

                let thread = Uuid::new_v4();
                let event = message_received("hello");
                let started = tokio::time::Instant::now();
                let asked = bus
                    .ask_start_hooks(thread, &event, &EventMeta::NONE, &HookArgs::new(), true)
                    .await
                    .expect("observing hooks must never refuse or park");
                assert!(
                    started.elapsed() < Duration::from_millis(100),
                    "ask_start_hooks waited {:?} for slow observing hooks",
                    started.elapsed()
                );

                bus.emit_asked(asked, thread, event, EventMeta::NONE)
                    .await
                    .unwrap()
                    .unwrap();

                let observed = wait_for_observed_rows(&pool, 3).await;
                assert_eq!(rows_of(&pool, "TicketLinked").await, 0);
                assert_eq!(rows_of(&pool, "EventHookRefused").await, 0);
                assert_eq!(
                    count(&pool, "SELECT COUNT(*) FROM parked_hook_starts").await,
                    0
                );

                let by_slug = |slug: &str| {
                    observed.iter().find(|p| p["data"]["slug"] == slug).unwrap()["data"].clone()
                };
                let refused = by_slug("obs-refuse");
                assert_eq!(refused["outcome"], "refused");
                assert_eq!(refused["returned_event_count"], 0);
                assert!(refused["duration_ms"].as_u64().unwrap() >= 100);
                let reason = refused["reason"].as_str().unwrap();
                assert!(reason.ends_with('…'), "expected bounded reason: {reason}");
                assert!(reason.chars().count() <= 513);

                let allowed = by_slug("obs-allow");
                assert_eq!(allowed["outcome"], "allowed");
                assert_eq!(allowed["returned_event_count"], 1);
                assert!(allowed["reason"].is_null());

                let input = by_slug("obs-input");
                assert_eq!(input["outcome"], "needs-input");
                assert_eq!(input["argument"], "ticket");
                assert_eq!(input["reason"], "Pick a ticket");

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn observing_hooks_are_bounded_to_four_concurrent_runs() {
                struct BarrierAsker {
                    started: Arc<tokio::sync::Semaphore>,
                    release: Arc<Notify>,
                }

                #[async_trait::async_trait]
                impl EventHookAsker for BarrierAsker {
                    async fn ask(&self, _ask: HookAsk<'_>) -> HookVerdict {
                        self.started.add_permits(1);
                        self.release.notified().await;
                        HookVerdict::allowed(Vec::new())
                    }
                }

                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                let started = Arc::new(tokio::sync::Semaphore::new(0));
                let release = Arc::new(Notify::new());
                bus.install_event_hook_asker(Arc::new(BarrierAsker {
                    started: Arc::clone(&started),
                    release: Arc::clone(&release),
                }))
                .await
                .unwrap();
                arm_observing(&bus, "obs-slot", "ChangeApplyRequested").await;

                for _ in 0..4 {
                    let _ = bus
                        .ask_hooks(Uuid::new_v4(), &apply_requested(), &EventMeta::NONE)
                        .await
                        .unwrap();
                }
                let _ = started.acquire_many(4).await.unwrap();

                let t5 = tokio::time::Instant::now();
                let _ = bus
                    .ask_hooks(Uuid::new_v4(), &apply_requested(), &EventMeta::NONE)
                    .await
                    .unwrap();
                assert!(t5.elapsed() < Duration::from_millis(100));

                let overflow = wait_for_observed_rows(&pool, 1).await;
                assert_eq!(overflow[0]["data"]["outcome"], "unavailable");
                assert_eq!(overflow[0]["data"]["slug"], "obs-slot");

                release.notify_waiters();
                let all = wait_for_observed_rows(&pool, 5).await;
                let allowed_count = all
                    .iter()
                    .filter(|p| p["data"]["outcome"] == "allowed")
                    .count();
                assert_eq!(allowed_count, 4);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn observing_hook_skip_emits_nothing_and_hooks_armed_on_ignores_observing() {
                use crate::engine::thread_events::{ActorMode, RemoteStartAsk};

                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                let asker = FakeHookAsker::new(HookVerdict::Skipped);
                bus.install_event_hook_asker(asker.clone()).await.unwrap();
                arm_observing(&bus, "obs-skip", "MessageReceived").await;

                assert!(
                    !bus.hooks_armed_on("MessageReceived").await.unwrap(),
                    "hooks_armed_on must ignore observing-only hooks"
                );

                let thread = Uuid::new_v4();
                let event = message_received("hello");
                let remote_meta = EventMeta {
                    actor: Some(MessageOrigin::Workspace {
                        workspace: "source".into(),
                        caller_gateway: None,
                        routing_gateway: None,
                        thread_id: None,
                        event_id: None,
                        user_agent: None,
                        mode: ActorMode::Agent,
                        verdict: None,
                        remote_start: Some(Box::new(RemoteStartAsk {
                            pairing_id: "pairing".into(),
                            pairing_label: "Source".into(),
                        })),
                    }),
                    ..EventMeta::NONE
                };
                let _ = bus
                    .ask_start_hooks(thread, &event, &remote_meta, &HookArgs::new(), true)
                    .await
                    .expect("remote start must not be refused by observing-only hooks");

                tokio::time::sleep(Duration::from_millis(80)).await;
                assert_eq!(asker.asked().len(), 1);
                assert_eq!(rows_of(&pool, "EventHookObserved").await, 0);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn observe_first_message_runs_observing_hooks_and_any_hooks_armed_on_counts_observing(
            ) {
                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                let asker = FakeHookAsker::new(HookVerdict::allowed(vec![]));
                bus.install_event_hook_asker(asker.clone()).await.unwrap();
                arm_observing(&bus, "obs-sub", "MessageReceived").await;

                assert!(!bus.hooks_armed_on("MessageReceived").await.unwrap());
                assert!(bus.any_hooks_armed_on("MessageReceived").await.unwrap());

                let child = Uuid::new_v4();
                let event = message_received("sub-thread start");
                let mut args = HookArgs::new();
                args.insert("ticket".into(), "TK-42".into());
                bus.observe_first_message(child, &event, &EventMeta::NONE, &args, None)
                    .await;

                let observed = wait_for_observed_rows(&pool, 1).await;
                assert_eq!(observed[0]["data"]["slug"], "obs-sub");
                assert_eq!(observed[0]["data"]["outcome"], "allowed");
                let asked = asker.asked();
                assert_eq!(asked.len(), 1);
                assert_eq!(asked[0].payload[FIRST_MESSAGE_KEY], json!(true));
                let asked_args = asker.asked_args();
                assert_eq!(asked_args.len(), 1);
                assert_eq!(
                    asked_args[0].get("ticket").map(String::as_str),
                    Some("TK-42")
                );

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn observing_event_preserves_trigger_id_and_chain_depth() {
                use crate::engine::trigger_context::{ACTIVE_TRIGGER_ID, EVENT_TRIGGER_DEPTH};

                let (pool, db) = setup_test_db().await;
                let (bus, _cb_rx) = EventBus::new(pool.clone());
                let mut rx = bus.subscribe();
                let asker = FakeHookAsker::new(HookVerdict::allowed(vec![]));
                bus.install_event_hook_asker(asker).await.unwrap();
                arm_observing(&bus, "obs-trig", "TriggerStarted").await;

                let event = ThreadEvent::TriggerStarted {
                    retry_of: None,
                    trigger_id: "trig-watch".into(),
                    trigger_name: Some("Watch".into()),
                    prompt: Some("Check observations".into()),
                    invocation: None,
                    origin: None,
                    go_to_review: false,
                    model: None,
                    reasoning_effort: None,
                    provider: None,
                    continue_key: None,
                };
                let _ = ACTIVE_TRIGGER_ID
                    .scope(
                        "trig-watch".to_string(),
                        EVENT_TRIGGER_DEPTH.scope(2, async {
                            bus.ask_hooks(Uuid::new_v4(), &event, &EventMeta::NONE)
                                .await
                                .unwrap()
                        }),
                    )
                    .await;

                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                let mut saw = None;
                while tokio::time::Instant::now() < deadline {
                    if let Ok(Ok(emitted)) =
                        tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
                    {
                        if let BusEvent::System(SystemEvent::EventHookObserved { slug, .. }) =
                            &emitted.typed
                        {
                            if slug == "obs-trig" {
                                saw = Some((
                                    emitted.trigger_chain_depth(),
                                    emitted.emitting_trigger_id,
                                ));
                                break;
                            }
                        }
                    }
                }
                let (depth, trigger_id) = saw.expect("expected EventHookObserved broadcast");
                assert_eq!(depth, 2);
                assert_eq!(trigger_id.as_deref(), Some("trig-watch"));

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn observing_saturation_respects_preflight_skip_and_changed() {
                use crate::core::event_hooks::{ArmedHook, ObservingPreflight, PendingEvent};

                struct PreflightAsker {
                    release: Arc<Notify>,
                    preflight_result: ObservingPreflight,
                }

                #[async_trait::async_trait]
                impl EventHookAsker for PreflightAsker {
                    async fn preflight_observing(
                        &self,
                        _hook: &ArmedHook,
                        _pending: &PendingEvent,
                    ) -> ObservingPreflight {
                        self.preflight_result.clone()
                    }

                    async fn ask(&self, _ask: HookAsk<'_>) -> HookVerdict {
                        self.release.notified().await;
                        HookVerdict::allowed(vec![])
                    }
                }

                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                let release = Arc::new(Notify::new());
                let asker = Arc::new(PreflightAsker {
                    release: Arc::clone(&release),
                    preflight_result: ObservingPreflight::Skipped,
                });
                bus.install_event_hook_asker(asker.clone()).await.unwrap();
                arm_observing(&bus, "obs-preflight", "ChangeApplyRequested").await;

                for _ in 0..4 {
                    let _ = bus
                        .ask_hooks(Uuid::new_v4(), &apply_requested(), &EventMeta::NONE)
                        .await
                        .unwrap();
                }
                let _ = bus
                    .ask_hooks(Uuid::new_v4(), &apply_requested(), &EventMeta::NONE)
                    .await
                    .unwrap();

                tokio::time::sleep(Duration::from_millis(80)).await;
                assert_eq!(
                    rows_of(&pool, "EventHookObserved").await,
                    0,
                    "saturated unmatched condition must stay silent instead of emitting unavailable"
                );

                release.notify_waiters();
                let all = wait_for_observed_rows(&pool, 4).await;
                assert!(all.iter().all(|p| p["data"]["outcome"] == "allowed"));

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn observe_change_hooks_skips_enforcing_hooks_on_non_observe_only_events() {
                use crate::core::event_hooks::PendingEvent;

                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                let asker = FakeHookAsker::new(hook_refuses("stop"));
                bus.install_event_hook_asker(asker.clone()).await.unwrap();
                arm_hook(&bus, "enforcing-proposal", "ChangeProposed").await;
                arm_observing(&bus, "observing-proposal", "ChangeProposed").await;

                let pending = PendingEvent {
                    event_type: "ChangeProposed".into(),
                    payload: serde_json::json!({
                        "thread_id": Uuid::new_v4(),
                        "commit_sha": "deadbeef",
                    }),
                };
                bus.observe_change_hooks(&pending, Uuid::new_v4(), true)
                    .await;

                let rows = wait_for_observed_rows(&pool, 1).await;
                assert_eq!(rows[0]["data"]["slug"], "observing-proposal");
                assert_eq!(rows[0]["data"]["outcome"], "refused");
                tokio::time::sleep(Duration::from_millis(60)).await;
                assert_eq!(rows_of(&pool, "EventHookObserved").await, 1);
                assert_eq!(rows_of(&pool, "EventHookRefused").await, 0);
                assert_eq!(asker.asked().len(), 1);
                assert_eq!(asker.asked()[0].payload["built_in_refused"], true);

                pool.close().await;
                teardown_test_db(&db).await;
            }

            #[tokio::test]
            async fn lane_landing_hooks_commit_returned_events_with_system_event_and_observe_without_mutation(
            ) {
                use crate::core::event_hooks::{
                    HookVerdict, PendingEvent, ReturnedEvent, LANE_LANDING_REQUESTED_EVENT,
                };

                let (pool, db) = setup_test_db().await;
                let (bus, _rx) = EventBus::new(pool.clone());
                let asker = FakeHookAsker::new(HookVerdict::Allowed {
                    events: vec![ReturnedEvent {
                        event_type: "HardeningCarried".into(),
                        payload: serde_json::json!({ "commit_sha": "abc123" })
                            .as_object()
                            .unwrap()
                            .clone(),
                    }],
                    knowhow: None,
                });
                bus.install_event_hook_asker(asker.clone()).await.unwrap();
                arm_hook(&bus, "lane-enforce", LANE_LANDING_REQUESTED_EVENT).await;
                arm_observing(&bus, "lane-observe", LANE_LANDING_REQUESTED_EVENT).await;

                let lane_thread = Uuid::new_v4();
                let batch_id = Uuid::new_v4();
                let pending = PendingEvent {
                    event_type: LANE_LANDING_REQUESTED_EVENT.into(),
                    payload: serde_json::json!({
                        "commit_sha": "abc123",
                        "is_lane_batch": true,
                        "remote": false,
                    }),
                };
                let asked = bus
                    .ask_lane_landing_hooks(pending, Some(lane_thread), Some(false))
                    .await
                    .expect("enforcing hook allowed");
                assert!(asked.has_returned_events());
                assert_eq!(
                    rows_of(&pool, "HardeningCarried").await,
                    0,
                    "returned domain events must not commit before emit_asked_system"
                );

                bus.emit_asked_system(
                    asked,
                    SystemEvent::LaneBatchLanded {
                        batch_id,
                        pre_sha: "base".into(),
                        post_sha: "abc123".into(),
                    },
                )
                .await
                .unwrap();

                assert_eq!(rows_of(&pool, "LaneBatchLanded").await, 1);
                assert_eq!(rows_of(&pool, "HardeningCarried").await, 1);
                let obs = wait_for_observed_rows(&pool, 1).await;
                assert_eq!(obs[0]["data"]["slug"], "lane-observe");
                assert_eq!(obs[0]["data"]["outcome"], "allowed");
                assert_eq!(obs[0]["data"]["returned_event_count"], 1);
                // Observing hook must NOT commit a second HardeningCarried.
                tokio::time::sleep(Duration::from_millis(60)).await;
                assert_eq!(rows_of(&pool, "HardeningCarried").await, 1);

                pool.close().await;
                teardown_test_db(&db).await;
            }
        }
    }
}
