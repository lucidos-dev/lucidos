mod common;
pub use lucidos_core::{core, ports};
pub mod test_support {
    pub use crate::common::*;
}

pub mod engine {
    pub use lucidos_core::engine::*;

    mod event_bus_projection_thread_tests {
        use crate::engine::event_bus::write_thread_title;
        use crate::engine::event_bus::{BusEvent, EventBus};
        use crate::engine::thread_events::{ActorMode, EventChannel, EventMeta, ThreadEvent};
        use crate::test_support::{setup_test_db, start_cc_session, teardown_test_db};
        use uuid::Uuid;

        #[tokio::test]
        async fn plan_only_code_refusal_persists_through_the_event_projection() {
            use crate::engine::thread_events::UnproposedReason;
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = crate::test_support::seed_coding_thread(&bus, None).await;
            bus.emit(BusEvent::Thread {
                thread_id: thread,
                event: ThreadEvent::ProposalWithheld {
                    agent_returns: false,
                    branch_name: "feature/plan".into(),
                    files: vec!["src/main.rs".into()],
                    reason: UnproposedReason::PlanOnlyCode,
                    head_sha: None,
                    hook_refusal: None,
                },
                meta: EventMeta::NONE,
            })
            .await
            .unwrap()
            .expect("refusal persisted");
            let state: (String, Option<String>) = sqlx::query_as("SELECT coding_agent_change_state, coding_agent_unproposed_reason FROM thread_summaries WHERE thread_id = $1")
        .bind(thread).fetch_one(&pool).await.unwrap();
            assert_eq!(state, ("unproposed".into(), Some("plan_only_code".into())));
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn a_proposal_naming_a_lane_branch_is_refused_and_writes_nothing() {
            let (pool, db_name) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread_id = Uuid::new_v4();
            let branch = crate::core::git::lane_branch(Uuid::new_v4());
            start_cc_session(&bus, thread_id, &branch, None).await;

            let emitted = bus
                .emit(BusEvent::Thread {
                    thread_id,
                    event: ThreadEvent::ChangeProposed {
                        content: Default::default(),
                        change_id: Uuid::new_v4().to_string(),
                        description: Some("the batch".into()),
                        files: vec!["a.rs".into()],
                        requires_restart: false,
                        origin: None,
                        commit_sha: None,
                        branch_name: branch.clone(),
                        repo_root: "/repo".into(),
                        hardened: true,
                        incomplete: false,
                        set_aside: false,
                        path: String::new(),
                        diff: String::new(),
                    },
                    meta: EventMeta {
                        channel: Some(EventChannel::CodingAgent),
                        ..EventMeta::NONE
                    },
                })
                .await;

            assert!(emitted.is_err(), "a lane branch proposal must be refused");
            assert!(
                bus.changes_projection()
                    .get_open_by_branch(&branch)
                    .await
                    .unwrap()
                    .is_none(),
                "no change row names the lane branch"
            );
            let persisted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'ChangeProposed'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap();
            assert_eq!(persisted, 0, "the refused event rolls back with its writes");

            pool.close().await;
            teardown_test_db(&db_name).await;
        }

        async fn first_message(bus: &EventBus, thread_id: Uuid, parent: Option<Uuid>) {
            bus.emit(BusEvent::Thread {
                thread_id,
                event: ThreadEvent::MessageReceived {
                    provider: None,
                    reaction_event_id: None,
                    voice_session_id: None,
                    wake_mode: None,
                    text: "one prompt-wording change in the engine".into(),
                    user_image_hashes: vec![],
                    device_id: None,
                    image_description: None,
                    parent_thread_id: parent,
                    spawning_event_id: None,
                    mode: ActorMode::Agent,
                    model: None,
                    reasoning_effort: None,
                    origin: None,
                },
                meta: EventMeta::NONE,
            })
            .await
            .unwrap();
        }

        async fn stored_title(pool: &sqlx::PgPool, thread_id: Uuid) -> Option<String> {
            sqlx::query_scalar("SELECT title FROM thread_summaries WHERE thread_id = $1")
                .bind(thread_id)
                .fetch_optional(pool)
                .await
                .unwrap()
                .flatten()
        }

        #[tokio::test]
        async fn a_name_arriving_before_the_thread_row_reports_that_it_was_dropped() {
            let (pool, db_name) = setup_test_db().await;
            let mut tx = pool.begin().await.unwrap();

            let applied =
                write_thread_title(&mut tx, Uuid::new_v4(), "Ask-card rule for dangling items")
                    .await
                    .unwrap();

            assert!(
                !applied,
                "a title for a thread with no row must report the drop, not claim success"
            );

            tx.commit().await.unwrap();
            pool.close().await;
            teardown_test_db(&db_name).await;
        }

        #[tokio::test]
        async fn a_name_arriving_after_the_first_message_is_written() {
            let (pool, db_name) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread_id = Uuid::new_v4();
            first_message(&bus, thread_id, None).await;

            let mut tx = pool.begin().await.unwrap();
            let applied =
                write_thread_title(&mut tx, thread_id, "Ask-card rule for dangling items")
                    .await
                    .unwrap();
            tx.commit().await.unwrap();

            assert!(applied, "a title for an existing thread must apply");
            assert_eq!(
                stored_title(&pool, thread_id).await.as_deref(),
                Some("Ask-card rule for dangling items")
            );

            pool.close().await;
            teardown_test_db(&db_name).await;
        }

        #[tokio::test]
        async fn an_early_title_does_not_cost_a_sub_thread_its_parent() {
            let (pool, db_name) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let parent_id = Uuid::new_v4();
            let child_id = Uuid::new_v4();
            first_message(&bus, parent_id, None).await;

            bus.emit(BusEvent::Thread {
                thread_id: child_id,
                event: ThreadEvent::ThreadTitleGenerated {
                    title: "Ask-card rule for dangling items".into(),
                },
                meta: EventMeta::NONE,
            })
            .await
            .unwrap();
            first_message(&bus, child_id, Some(parent_id)).await;

            let (parent, depth): (Option<Uuid>, i32) = sqlx::query_as(
                "SELECT parent_thread_id, depth FROM thread_summaries WHERE thread_id = $1",
            )
            .bind(child_id)
            .fetch_one(&pool)
            .await
            .unwrap();

            assert_eq!(
        parent,
        Some(parent_id),
        "the child must keep its parent linkage, so the title event must not have created its row"
    );
            assert_eq!(depth, 1, "a child of a top-level thread sits at depth 1");

            pool.close().await;
            teardown_test_db(&db_name).await;
        }

        async fn emit_thread_event(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) {
            bus.emit(BusEvent::Thread {
                thread_id,
                event,
                meta: EventMeta {
                    channel: Some(EventChannel::CodingAgent),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();
        }

        async fn start_session_on(
            bus: &EventBus,
            thread_id: Uuid,
            coding_agent: crate::engine::thread_events::CodingAgent,
        ) {
            emit_thread_event(
                bus,
                thread_id,
                ThreadEvent::SessionStarted {
                    sandbox: None,
                    coding_agent,
                    session_id: String::new(),
                    branch: String::new(),
                    repo_id: None,
                    coding_agent_kind: Default::default(),
                    coding_agent_folder: String::new(),
                    app_id: None,
                    integrated: false,
                    fork_sha: None,
                    review: None,
                    auto_compact_window: None,
                    auto_compact_arm: None,
                    continuity: None,
                },
            )
            .await;
        }

        async fn backends_of(
            pool: &sqlx::PgPool,
            thread_id: Uuid,
        ) -> (Option<String>, Vec<String>) {
            sqlx::query_as(
                "SELECT coding_agent, coding_agents FROM thread_summaries WHERE thread_id = $1",
            )
            .bind(thread_id)
            .fetch_one(pool)
            .await
            .unwrap()
        }

        #[tokio::test]
        async fn coding_agent_identity_is_projected_before_the_session_starts() {
            use crate::engine::thread_events::CodingAgent::{Codex, Pi};
            let (pool, db_name) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            for agent in [Pi, Codex] {
                let thread_id = Uuid::new_v4();
                bus.emit(BusEvent::Thread {
                    thread_id,
                    event: ThreadEvent::MessageReceived {
                        text: "Start a coding-agent turn".into(),
                        user_image_hashes: vec![],
                        device_id: None,
                        image_description: None,
                        parent_thread_id: None,
                        spawning_event_id: None,
                        wake_mode: None,
                        mode: ActorMode::Agent,
                        model: None,
                        reasoning_effort: None,
                        provider: None,
                        origin: None,
                        reaction_event_id: None,
                        voice_session_id: None,
                    },
                    meta: EventMeta {
                        channel: Some(EventChannel::CodingAgent),
                        initial_coding_agent: Some(agent),
                        ..EventMeta::NONE
                    },
                })
                .await
                .unwrap();

                let expected = (Some(agent.as_str().into()), vec![agent.as_str().into()]);
                assert_eq!(backends_of(&pool, thread_id).await, expected);
                start_session_on(&bus, thread_id, agent).await;
                assert_eq!(backends_of(&pool, thread_id).await, expected);
            }
            pool.close().await;
            teardown_test_db(&db_name).await;
        }

        #[tokio::test]
        async fn the_backends_a_thread_used_are_listed_once_in_first_use_order() {
            use crate::engine::thread_events::CodingAgent::{ClaudeCode, Codex};
            let (pool, db_name) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread_id = Uuid::new_v4();

            start_session_on(&bus, thread_id, ClaudeCode).await;
            assert_eq!(
                backends_of(&pool, thread_id).await,
                (Some("claude-code".into()), vec!["claude-code".into()]),
                "one session"
            );

            start_session_on(&bus, thread_id, ClaudeCode).await;
            assert_eq!(
                backends_of(&pool, thread_id).await.1,
                vec!["claude-code"],
                "a second session on the same backend adds nothing"
            );

            emit_thread_event(
                &bus,
                thread_id,
                ThreadEvent::ContinuationStarted {
                    branch: String::new(),
                    origin: None,
                    reason: None,
                    resumed_abort_id: None,
                },
            )
            .await;
            assert_eq!(
                backends_of(&pool, thread_id).await.1,
                vec!["claude-code"],
                "a continuation names no backend"
            );

            start_session_on(&bus, thread_id, Codex).await;
            assert_eq!(
                backends_of(&pool, thread_id).await,
                (
                    Some("codex".into()),
                    vec!["claude-code".into(), "codex".into()]
                ),
                "a successor on another backend joins the list and becomes current"
            );

            start_session_on(&bus, thread_id, ClaudeCode).await;
            assert_eq!(
                backends_of(&pool, thread_id).await.1,
                vec!["claude-code", "codex"],
                "going back keeps the first-use order"
            );

            pool.close().await;
            teardown_test_db(&db_name).await;
        }

        const ADD_CODING_AGENTS: &str = include_str!(
    "../../lucidos-store/migrations/20261024054546_add_coding_agents_to_thread_summaries.sql"
);

        #[tokio::test]
        async fn the_backfill_lists_legacy_sessions_as_claude_code() {
            use crate::engine::thread_events::CodingAgent::{ClaudeCode, Codex};
            let (pool, db_name) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let (legacy, handed_off, fresh) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());

            start_session_on(&bus, legacy, ClaudeCode).await;
            start_session_on(&bus, handed_off, ClaudeCode).await;
            start_session_on(&bus, handed_off, Codex).await;
            first_message(&bus, fresh, None).await;

            sqlx::raw_sql(&format!(
                "UPDATE events SET payload = payload - 'coding_agent' \
           WHERE event_type = 'SessionStarted' AND aggregate_id = '{legacy}'; \
         UPDATE thread_summaries SET coding_agent = NULL WHERE thread_id = '{legacy}'; \
         ALTER TABLE thread_summaries DROP COLUMN coding_agents;"
            ))
            .execute(&pool)
            .await
            .unwrap();
            sqlx::raw_sql(ADD_CODING_AGENTS)
                .execute(&pool)
                .await
                .unwrap();

            assert_eq!(
                backends_of(&pool, legacy).await,
                (None, vec!["claude-code".into()])
            );
            assert_eq!(
                backends_of(&pool, handed_off).await.1,
                vec!["claude-code", "codex"],
                "first use first"
            );
            assert!(
                backends_of(&pool, fresh).await.1.is_empty(),
                "no session, no backend"
            );

            pool.close().await;
            teardown_test_db(&db_name).await;
        }

        #[tokio::test]
        async fn a_hold_reentry_clears_the_owner_reason_and_a_failed_reentry_restores_it() {
            use crate::engine::thread_events::UnproposedReason;
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = crate::test_support::seed_coding_thread(&bus, None).await;
            for agent_returns in [false, true, false] {
                bus.emit(BusEvent::Thread {
                    thread_id: thread,
                    event: ThreadEvent::ProposalWithheld {
                        branch_name: "feature/hold".into(),
                        files: vec!["src/main.rs".into()],
                        reason: UnproposedReason::HardeningMissing,
                        head_sha: None,
                        hook_refusal: None,
                        agent_returns,
                    },
                    meta: EventMeta::NONE,
                })
                .await
                .unwrap();
                let reason: Option<String> = sqlx::query_scalar(
            "SELECT coding_agent_unproposed_reason FROM thread_summaries WHERE thread_id = $1",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await
        .unwrap();
                assert_eq!(
                    reason.as_deref(),
                    if agent_returns {
                        None
                    } else {
                        Some("hardening_missing")
                    }
                );
            }
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn a_proposal_hook_refusal_reaches_the_summary_and_does_not_outlive_its_hold() {
            use crate::core::event_hooks::{HookAction, ProposalHookRefusal};
            use crate::core::store::fetch_thread_aggregate;
            use crate::engine::thread_events::UnproposedReason;

            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread_id = crate::test_support::seed_coding_thread(&bus, None).await;
            let refusal = ProposalHookRefusal {
                reason: "Evidence missing.".into(),
                action: Some(HookAction {
                    label: "Run checks".into(),
                    prompt: "Run the checks.".into(),
                }),
            };
            for (reason, hook_refusal) in [
                (UnproposedReason::HookRefused, Some(refusal)),
                (UnproposedReason::HardeningMissing, None),
            ] {
                bus.emit(BusEvent::Thread {
                    thread_id,
                    event: ThreadEvent::ProposalWithheld {
                        branch_name: "feature/hold".into(),
                        files: vec!["src/main.rs".into()],
                        reason,
                        head_sha: None,
                        hook_refusal: hook_refusal.clone(),
                        agent_returns: false,
                    },
                    meta: EventMeta::NONE,
                })
                .await
                .unwrap();
                let summary = fetch_thread_aggregate(&pool, thread_id)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(summary.proposal_hook_refusal, hook_refusal);
            }
            teardown_test_db(&db).await;
        }

        #[test]
        fn old_withheld_events_default_to_waiting_on_the_owner() {
            let event: ThreadEvent = serde_json::from_value(serde_json::json!({
                "type": "ProposalWithheld",
                "branch_name": "feature/hold",
                "files": [],
                "reason": "hardening_missing"
            }))
            .unwrap();
            assert!(matches!(
                event,
                ThreadEvent::ProposalWithheld {
                    agent_returns: false,
                    ..
                }
            ));
            assert!(serde_json::to_value(event)
                .unwrap()
                .get("agent_returns")
                .is_none());
        }

        #[tokio::test]
        async fn a_thread_with_no_summary_row_is_not_a_review_thread() {
            let (pool, _db) = setup_test_db().await;
            assert!(
                !crate::core::store::review::is_review_thread(&pool, Uuid::new_v4())
                    .await
                    .unwrap()
            );
        }

        #[tokio::test]
        async fn review_sub_thread_projects_monotonically_and_never_enters_review() {
            use crate::core::store::review::{is_review_thread, thread_review_range};
            use crate::engine::thread_events::{CodingAgent, ReviewRange};
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread_id = Uuid::new_v4();
            let range = ReviewRange {
                base_sha: "aaaa1111".to_string(),
                head_sha: "bbbb2222".to_string(),
                cycle: Some("anything".to_string()),
                round: Some(3),
            };

            emit_thread_event(
                &bus,
                thread_id,
                ThreadEvent::SessionStarted {
                    sandbox: None,
                    coding_agent: CodingAgent::Pi,
                    session_id: String::new(),
                    branch: String::new(),
                    repo_id: None,
                    coding_agent_kind: Default::default(),
                    coding_agent_folder: String::new(),
                    app_id: None,
                    integrated: false,
                    fork_sha: None,
                    review: Some(range.clone()),
                    auto_compact_window: None,
                    auto_compact_arm: None,
                    continuity: None,
                },
            )
            .await;

            assert!(is_review_thread(&pool, thread_id).await.unwrap());
            assert_eq!(
                thread_review_range(&pool, thread_id).await.unwrap(),
                Some(range.clone())
            );

            // Even if a ThreadReadRequested fires, a review sub-thread never enters Review.
            emit_thread_event(
                &bus,
                thread_id,
                ThreadEvent::ThreadReadRequested {
                    parent_report: false,
                },
            )
            .await;
            let read_requested: bool = sqlx::query_scalar(
                "SELECT read_requested FROM thread_summaries WHERE thread_id = $1",
            )
            .bind(thread_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(!read_requested);

            pool.close().await;
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn turn_start_events_clear_stale_unproposed_reason() {
            use crate::engine::thread_events::{CodingAgent, UnproposedReason};
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = crate::test_support::seed_coding_thread(&bus, None).await;

            let read_reason = |pool: sqlx::PgPool| async move {
                sqlx::query_scalar::<_, Option<String>>(
                    "SELECT coding_agent_unproposed_reason FROM thread_summaries WHERE thread_id = $1",
                )
                .bind(thread)
                .fetch_one(&pool)
                .await
                .unwrap()
            };

            let withhold = |bus: EventBus| async move {
                bus.emit(BusEvent::Thread {
                    thread_id: thread,
                    event: ThreadEvent::ProposalWithheld {
                        agent_returns: false,
                        branch_name: "feature/hold".into(),
                        files: vec!["src/main.rs".into()],
                        reason: UnproposedReason::HardeningMissing,
                        head_sha: None,
                        hook_refusal: None,
                    },
                    meta: EventMeta::NONE,
                })
                .await
                .unwrap();
            };

            // 1. Follow-up MessageReceived (not queued_for_permission) clears the stale reason,
            //    so ResponseGenerated before ChangeProposed never blinks the thread as Blocked.
            withhold(bus.clone()).await;
            assert_eq!(
                read_reason(pool.clone()).await.as_deref(),
                Some("hardening_missing")
            );

            bus.emit(BusEvent::Thread {
                thread_id: thread,
                event: ThreadEvent::MessageReceived {
                    provider: None,
                    reaction_event_id: None,
                    voice_session_id: None,
                    wake_mode: None,
                    text: "harden it".into(),
                    user_image_hashes: vec![],
                    device_id: None,
                    image_description: None,
                    parent_thread_id: None,
                    spawning_event_id: None,
                    mode: ActorMode::Human,
                    model: None,
                    reasoning_effort: None,
                    origin: None,
                },
                meta: EventMeta {
                    channel: Some(EventChannel::CODING_AGENT),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();
            assert_eq!(read_reason(pool.clone()).await, None);

            bus.emit(BusEvent::Thread {
                thread_id: thread,
                event: ThreadEvent::ResponseGenerated {
                    text: "Hardened.".into(),
                    images: vec![],
                    model: None,
                    reasoning_effort: None,
                },
                meta: EventMeta {
                    channel: Some(EventChannel::CODING_AGENT),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();
            assert_eq!(
                read_reason(pool.clone()).await,
                None,
                "ResponseGenerated before ChangeProposed must not surface a prior turn's hardening_missing"
            );

            // 2. MessageReceived queued_for_permission does not start a turn and preserves the reason.
            withhold(bus.clone()).await;
            assert_eq!(
                read_reason(pool.clone()).await.as_deref(),
                Some("hardening_missing")
            );

            bus.emit(BusEvent::Thread {
                thread_id: thread,
                event: ThreadEvent::MessageReceived {
                    provider: None,
                    reaction_event_id: None,
                    voice_session_id: None,
                    wake_mode: None,
                    text: "queued".into(),
                    user_image_hashes: vec![],
                    device_id: None,
                    image_description: None,
                    parent_thread_id: None,
                    spawning_event_id: None,
                    mode: ActorMode::Human,
                    model: None,
                    reasoning_effort: None,
                    origin: None,
                },
                meta: EventMeta {
                    channel: Some(EventChannel::CODING_AGENT),
                    queued_for_permission: true,
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();
            assert_eq!(
                read_reason(pool.clone()).await.as_deref(),
                Some("hardening_missing")
            );

            // 3. CodingAgentPromptSent (non-empty) clears the stale reason.
            bus.emit(BusEvent::Thread {
                thread_id: thread,
                event: ThreadEvent::CodingAgentPromptSent {
                    coding_agent: CodingAgent::Pi,
                    text: "continue".into(),
                    input_event_id: None,
                    origin: None,
                },
                meta: EventMeta {
                    channel: Some(EventChannel::CODING_AGENT),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();
            assert_eq!(read_reason(pool.clone()).await, None);

            // 4. TriggerStarted clears the stale reason.
            withhold(bus.clone()).await;
            assert_eq!(
                read_reason(pool.clone()).await.as_deref(),
                Some("hardening_missing")
            );

            bus.emit(BusEvent::Thread {
                thread_id: thread,
                event: ThreadEvent::TriggerStarted {
                    retry_of: None,
                    trigger_id: "trig-1".into(),
                    trigger_name: Some("test".into()),
                    prompt: None,
                    invocation: None,
                    origin: None,
                    go_to_review: false,
                    continue_key: None,
                    model: None,
                    provider: None,
                    reasoning_effort: None,
                },
                meta: EventMeta {
                    channel: Some(EventChannel::CODING_AGENT),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();
            assert_eq!(read_reason(pool.clone()).await, None);

            pool.close().await;
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn replay_and_unrelated_streaming_do_not_write_open_cards() {
            use crate::engine::event_bus::project_open_cards;
            let (pool, db) = setup_test_db().await;
            let mut tx = pool.begin().await.unwrap();
            let thread = Uuid::new_v4();
            let event_id = Uuid::new_v4();
            sqlx::query("INSERT INTO thread_summaries (thread_id) VALUES ($1)")
                .bind(thread)
                .execute(&mut *tx)
                .await
                .unwrap();
            let stream = ThreadEvent::TextStreamed {
                text: "token".into(),
            };
            project_open_cards(&mut tx, thread, Uuid::nil(), 0, &stream, &[])
                .await
                .unwrap();
            let empty_version: i64 = sqlx::query_scalar(
                "SELECT summary_version FROM thread_summaries WHERE thread_id = $1",
            )
            .bind(thread)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            assert_eq!(empty_version, 0);

            let prompt = ThreadEvent::McpPermissionRequested {
                request_id: "prompt".into(),
                tool_use_id: "tool".into(),
                server_id: "files".into(),
                server_name: "Files".into(),
                tool_name: "read".into(),
                arguments_summary: "{}".into(),
            };
            let sequence = sqlx::query_scalar(
                "INSERT INTO events (id, aggregate, aggregate_id, thread_id, event_type, payload)
                 VALUES ($1, 'thread', $2::uuid::text, $2, $3, $4) RETURNING sequence",
            )
            .bind(event_id)
            .bind(thread)
            .bind(prompt.event_type())
            .bind(prompt.to_payload(&EventMeta::NONE))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            for _ in 0..2 {
                project_open_cards(&mut tx, thread, event_id, sequence, &prompt, &[])
                    .await
                    .unwrap();
            }
            project_open_cards(&mut tx, thread, Uuid::nil(), sequence + 1, &stream, &[])
                .await
                .unwrap();
            let state: (i64, i32) = sqlx::query_as(
                "SELECT summary_version, jsonb_array_length(open_cards) FROM thread_summaries WHERE thread_id = $1",
            )
            .bind(thread)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            assert_eq!(state, (1, 1));
            tx.rollback().await.unwrap();
            teardown_test_db(&db).await;
        }
    }
}
