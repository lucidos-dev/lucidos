pub use super::*;

mod tests {
    use super::*;

    const WINDOW_1M: Option<u64> = Some(1_000_000);

    #[test]
    fn parses_each_form() {
        assert_eq!(ContextCeiling::parse("off"), Ok(ContextCeiling::Off));
        assert_eq!(
            ContextCeiling::parse(" 300k "),
            Ok(ContextCeiling::Tokens(300_000))
        );
        assert_eq!(
            ContextCeiling::parse("30%"),
            Ok(ContextCeiling::WindowShare(30))
        );
        for raw in [
            "", "300", "300K", "0k", "-5k", "0%", "101%", "2.5k", "Off", "k",
        ] {
            assert!(
                ContextCeiling::parse(raw).is_err(),
                "{raw:?} must be refused"
            );
        }
        for ceiling in [
            ContextCeiling::Off,
            ContextCeiling::Tokens(300_000),
            ContextCeiling::WindowShare(30),
        ] {
            assert_eq!(ContextCeiling::parse(&ceiling.to_string()), Ok(ceiling));
            let wire = serde_json::to_value(ceiling).unwrap();
            assert_eq!(wire, serde_json::Value::from(ceiling.to_string()));
            assert_eq!(
                serde_json::from_value::<ContextCeiling>(wire).unwrap(),
                ceiling
            );
        }
    }

    #[test]
    fn caps_at_75_percent() {
        assert_eq!(
            ContextCeiling::Tokens(900_000).effective(WINDOW_1M),
            Some(750_000)
        );
        assert_eq!(
            ContextCeiling::Tokens(300_000).effective(Some(200_000)),
            Some(150_000)
        );
        assert_eq!(
            ContextCeiling::WindowShare(90).effective(WINDOW_1M),
            Some(750_000)
        );
        assert_eq!(
            ContextCeiling::WindowShare(30).effective(WINDOW_1M),
            Some(300_000)
        );
    }

    #[test]
    fn floors_at_handoff_floor() {
        assert_eq!(
            ContextCeiling::Tokens(50_000).effective(WINDOW_1M),
            Some(HANDOFF_FLOOR_TOKENS)
        );
        assert_eq!(
            ContextCeiling::Tokens(300_000).effective(Some(120_000)),
            Some(HANDOFF_FLOOR_TOKENS)
        );
        assert_eq!(
            ContextCeiling::WindowShare(1).effective(WINDOW_1M),
            Some(HANDOFF_FLOOR_TOKENS)
        );
    }

    #[test]
    fn no_window_no_cap() {
        assert_eq!(
            ContextCeiling::Tokens(900_000).effective(None),
            Some(900_000)
        );
        assert_eq!(
            ContextCeiling::Tokens(900_000).effective(Some(0)),
            Some(900_000)
        );
        assert_eq!(ContextCeiling::WindowShare(30).effective(None), None);
    }

    #[test]
    fn off_never_fires() {
        assert_eq!(ContextCeiling::Off.effective(WINDOW_1M), None);
        assert_eq!(ContextCeiling::Off.effective(None), None);
    }

    #[test]
    fn raises_compares_what_it_can_and_refuses_the_rest() {
        let k = ContextCeiling::Tokens;
        assert!(k(400_000).raises(k(300_000), None));
        assert!(!k(200_000).raises(k(300_000), None));
        assert!(!k(300_000).raises(k(300_000), None));
        assert!(ContextCeiling::Off.raises(k(300_000), None));
        assert!(!k(300_000).raises(ContextCeiling::Off, None));
        assert!(!ContextCeiling::Off.raises(ContextCeiling::Off, None));
        assert!(!k(200_000).raises(ContextCeiling::WindowShare(30), WINDOW_1M));
        assert!(k(400_000).raises(ContextCeiling::WindowShare(30), WINDOW_1M));
        assert!(k(200_000).raises(ContextCeiling::WindowShare(30), None));
    }

    mod db {
        use super::super::*;
        use crate::core::PreferenceStore;
        use crate::engine::event_bus::{BusEvent, EventBus};
        use crate::engine::thread_events::{EventMeta, ThreadEvent};
        use crate::test_support::{
            seed_chat_thread, seed_coding_thread, setup_test_db, teardown_test_db,
        };

        pub(crate) async fn set(bus: &EventBus, thread_id: Uuid, ceiling: ContextCeiling) {
            bus.emit(BusEvent::Thread {
                thread_id,
                event: ThreadEvent::ContextCeilingSet {
                    ceiling,
                    source: CeilingSource::Thread,
                },
                meta: EventMeta::NONE,
            })
            .await
            .expect("emit");
        }

        #[tokio::test]
        async fn unset_thread_follows_the_preference() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            assert_eq!(thread_ceiling(&pool, thread).await.unwrap(), None);
            assert_eq!(
                ceiling_of(&pool, thread).await.unwrap(),
                ContextCeiling::Tokens(300_000)
            );
            PreferenceStore::set(
                &pool,
                &bus,
                crate::core::prefs::CODING_AGENT_CONTEXT_CEILING.key(),
                "off",
                None,
            )
            .await
            .unwrap();
            assert_eq!(
                ceiling_of(&pool, thread).await.unwrap(),
                ContextCeiling::Off
            );
            set(&bus, thread, ContextCeiling::Tokens(200_000)).await;
            assert_eq!(
                ceiling_of(&pool, thread).await.unwrap(),
                ContextCeiling::Tokens(200_000),
                "the thread's own ceiling wins over the workspace's"
            );

            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn child_ceiling_frozen_at_spawn() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let parent = seed_coding_thread(&bus, None).await;
            set(&bus, parent, ContextCeiling::Tokens(200_000)).await;
            let child = seed_coding_thread(&bus, Some(parent)).await;
            let grandchild = seed_coding_thread(&bus, Some(child)).await;
            set(&bus, parent, ContextCeiling::Tokens(500_000)).await;
            for thread in [child, grandchild] {
                assert_eq!(
                    ceiling_of(&pool, thread).await.unwrap(),
                    ContextCeiling::Tokens(200_000)
                );
            }
            set(&bus, child, ContextCeiling::Tokens(150_000)).await;
            assert_eq!(
                ceiling_of(&pool, grandchild).await.unwrap(),
                ContextCeiling::Tokens(200_000),
                "the grandchild spawned before its parent's change"
            );
            let late = seed_coding_thread(&bus, Some(child)).await;
            assert_eq!(
                ceiling_of(&pool, late).await.unwrap(),
                ContextCeiling::Tokens(150_000)
            );

            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn trigger_ceiling_copied_at_fire() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let fired = seed_chat_thread(&bus, "fire").await;
            copy_trigger_ceiling(&bus, fired, ContextCeiling::Tokens(200_000))
                .await
                .unwrap();
            assert_eq!(
                thread_ceiling(&pool, fired).await.unwrap(),
                Some(ContextCeiling::Tokens(200_000))
            );
            let child = seed_coding_thread(&bus, Some(fired)).await;
            assert_eq!(
                thread_ceiling(&pool, child).await.unwrap(),
                Some(ContextCeiling::Tokens(200_000))
            );
            set(&bus, fired, ContextCeiling::Off).await;
            copy_trigger_ceiling(&bus, fired, ContextCeiling::Tokens(200_000))
                .await
                .unwrap();
            assert_eq!(
                thread_ceiling(&pool, fired).await.unwrap(),
                Some(ContextCeiling::Off),
                "a continuing fire keeps the person's raise"
            );

            teardown_test_db(&db).await;
        }

        fn refused(outcome: CeilingSet, reason: &str) {
            match outcome {
                CeilingSet::Refused(r) => assert_eq!(r.reason, reason, "{}", r.message),
                other => panic!("expected a refusal, got {other:?}"),
            }
        }

        async fn set_as(
            bus: &EventBus,
            setter: CeilingSetter,
            thread: Uuid,
            ceiling: ContextCeiling,
        ) -> CeilingSet {
            set_ceiling(bus, setter, thread, ceiling, EventMeta::NONE)
                .await
                .unwrap()
        }

        #[tokio::test]
        async fn ceiling_raise_by_a_person_is_allowed() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            for ceiling in [ContextCeiling::Off, ContextCeiling::Tokens(900_000)] {
                assert_eq!(
                    set_as(&bus, CeilingSetter::Person, thread, ceiling).await,
                    CeilingSet::Set
                );
                assert_eq!(thread_ceiling(&pool, thread).await.unwrap(), Some(ceiling));
            }
            assert_eq!(
                set_as(
                    &bus,
                    CeilingSetter::Person,
                    Uuid::new_v4(),
                    ContextCeiling::Off
                )
                .await,
                CeilingSet::NoThread
            );
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn an_agent_lowers_its_own_ceiling_and_never_raises_it() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            let agent = CeilingSetter::Agent(Some(thread));
            assert_eq!(
                set_as(&bus, agent, thread, ContextCeiling::Tokens(200_000)).await,
                CeilingSet::Set
            );
            for ceiling in [ContextCeiling::Off, ContextCeiling::Tokens(250_000)] {
                refused(
                    set_as(&bus, agent, thread, ceiling).await,
                    RAISE_NEEDS_A_PERSON,
                );
            }
            assert_eq!(
                thread_ceiling(&pool, thread).await.unwrap(),
                Some(ContextCeiling::Tokens(200_000))
            );
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn a_child_ceiling_is_capped_at_the_parent() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let parent = seed_coding_thread(&bus, None).await;
            let child = seed_coding_thread(&bus, Some(parent)).await;
            let stranger = seed_coding_thread(&bus, None).await;
            set(&bus, parent, ContextCeiling::Tokens(200_000)).await;
            let agent = CeilingSetter::Agent(Some(parent));
            refused(
                set_as(&bus, agent, child, ContextCeiling::Tokens(250_000)).await,
                RAISE_NEEDS_A_PERSON,
            );
            assert_eq!(
                set_as(&bus, agent, child, ContextCeiling::Tokens(150_000)).await,
                CeilingSet::Set
            );
            refused(
                set_as(&bus, agent, stranger, ContextCeiling::Tokens(100_000)).await,
                OUT_OF_REACH,
            );
            refused(
                set_as(
                    &bus,
                    CeilingSetter::Agent(None),
                    child,
                    ContextCeiling::Tokens(100_000),
                )
                .await,
                OUT_OF_REACH,
            );
            teardown_test_db(&db).await;
        }

        async fn insert(
            pool: &PgPool,
            thread_id: Uuid,
            event_type: &str,
            payload: serde_json::Value,
        ) {
            sqlx::query(
                "INSERT INTO events (id, event_type, payload, thread_id, aggregate, aggregate_id) \
                 VALUES (gen_random_uuid(), $1, $2, $3, 'thread', $3::text)",
            )
            .bind(event_type)
            .bind(payload)
            .bind(thread_id)
            .execute(pool)
            .await
            .expect("insert");
        }

        async fn turn_at(pool: &PgPool, thread_id: Uuid, tokens: u64, idle_reason: Option<&str>) {
            insert(
                pool,
                thread_id,
                "ContextCaptured",
                serde_json::json!({
                    "usage": {"input_tokens": tokens},
                    "context_window": 1_000_000,
                }),
            )
            .await;
            let idle = match idle_reason {
                Some(reason) => serde_json::json!({ "reason": reason }),
                None => serde_json::json!({}),
            };
            insert(pool, thread_id, "CodingAgentIdled", idle).await;
        }

        #[tokio::test]
        async fn a_successor_that_grows_past_the_ceiling_in_its_opening_turn_hands_off() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            for tokens in [60_000, 299_000, 301_000] {
                insert(
                    &pool,
                    thread,
                    "ContextCaptured",
                    serde_json::json!({
                        "usage": {"input_tokens": tokens},
                        "context_window": 1_000_000,
                    }),
                )
                .await;
                record_capture_crossing(&bus, thread).await.unwrap();
            }
            let facts = ceiling_facts(&pool, thread, false).await.unwrap();
            assert_eq!(facts.crossing().map(|c| c.context_tokens), Some(301_000));
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn hardening_thread_shape_records_at_the_first_capture_past_the_ceiling() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            for tokens in [60_000, 299_000, 301_000, 365_000, 385_000, 474_000, 654_000] {
                insert(
                    &pool,
                    thread,
                    "ContextCaptured",
                    serde_json::json!({
                        "usage": {"input_tokens": tokens}, "context_window": 1_000_000,
                    }),
                )
                .await;
                record_capture_crossing(&bus, thread).await.unwrap();
            }
            let crossings: Vec<serde_json::Value> = sqlx::query_scalar(
                "SELECT payload FROM events WHERE thread_id = $1 AND event_type = 'ContextCeilingReached'"
            ).bind(thread).fetch_all(&pool).await.unwrap();
            assert_eq!(crossings.len(), 1);
            assert_eq!(crossings[0]["context_tokens"], 301_000);
            assert!(ceiling_crossing(&pool, thread, false).await.is_some());
            assert!(ceiling_crossing(&pool, thread, true).await.is_none());
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn a_session_whose_first_capture_tops_the_ceiling_never_fires() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            for tokens in [301_000, 350_000, 654_000] {
                turn_at(&pool, thread, tokens, None).await;
                record_capture_crossing(&bus, thread).await.unwrap();
                assert_eq!(past_ceiling(&pool, thread).await.unwrap(), None);
                assert_eq!(ceiling_crossing(&pool, thread, false).await, None);
            }
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn a_crossing_on_the_first_turn_after_a_shutdown_resume_hands_off() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            turn_at(&pool, thread, 60_000, None).await;
            insert(
                &pool,
                thread,
                "SessionStarted",
                serde_json::json!({
                    "coding_agent": "claude-code", "session_id": "resumed", "branch": "b",
                    "continuity": {"kind": "resumed"},
                }),
            )
            .await;
            insert(
                &pool,
                thread,
                "ContextCaptured",
                serde_json::json!({
                    "usage": {"input_tokens": 301_000}, "context_window": 1_000_000,
                }),
            )
            .await;
            record_capture_crossing(&bus, thread).await.unwrap();
            assert_eq!(
                ceiling_crossing(&pool, thread, false)
                    .await
                    .unwrap()
                    .context_tokens,
                301_000
            );
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn a_crossing_on_the_first_turn_after_a_stop_hands_off() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            turn_at(&pool, thread, 60_000, None).await;
            insert(
                &pool,
                thread,
                "ResponseCanceled",
                serde_json::json!({"cause": "user_stop"}),
            )
            .await;
            insert(
                &pool,
                thread,
                "ContextCaptured",
                serde_json::json!({
                    "usage": {"input_tokens": 301_000}, "context_window": 1_000_000,
                }),
            )
            .await;
            record_capture_crossing(&bus, thread).await.unwrap();
            assert_eq!(
                ceiling_crossing(&pool, thread, false)
                    .await
                    .unwrap()
                    .context_tokens,
                301_000
            );
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn a_new_session_starts_the_ceiling_over() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            turn_at(&pool, thread, 400_000, None).await;
            turn_at(&pool, thread, 400_000, None).await;
            insert(
                &pool,
                thread,
                "ContextCeilingReached",
                serde_json::json!({"context_tokens": 400_000, "ceiling": 300_000}),
            )
            .await;
            insert(
                &pool,
                thread,
                "SessionStarted",
                serde_json::json!({
                    "coding_agent": "claude-code",
                    "session_id": "successor",
                    "branch": "b",
                    "continuity": {"kind": "handoff", "opening": "narrative", "message": "m"},
                }),
            )
            .await;
            turn_at(&pool, thread, 60_000, None).await;
            let fresh = ceiling_facts(&pool, thread, false).await.unwrap();
            assert_eq!(fresh.owed, None);
            assert_eq!(
                crate::engine::handoff_state::session_reading(&pool, thread)
                    .await
                    .unwrap()
                    .tokens,
                Some(60_000)
            );

            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn session_reading_takes_the_latest_tokens_and_latest_positive_window() {
            use crate::engine::handoff_state::{session_reading, SessionReading};
            use serde_json::json;

            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            let capture = |tokens, window| {
                insert(
                    &pool,
                    thread,
                    "ContextCaptured",
                    json!({"usage": {"input_tokens": tokens}, "context_window": window}),
                )
            };
            let compact = |tokens| {
                insert(
                    &pool,
                    thread,
                    "CodingAgentCompacted",
                    json!({"post_tokens": tokens}),
                )
            };
            capture(350_000, 900_000).await;
            compact(80_000).await;
            insert(
                &pool,
                thread,
                "SessionStarted",
                json!({"continuity": {"kind": "handoff", "opening": "narrative"}}),
            )
            .await;
            assert_eq!(
                session_reading(&pool, thread).await.unwrap(),
                SessionReading::default()
            );

            capture(300_000, 500_000).await;
            compact(20_000).await;
            let expected = SessionReading {
                tokens: Some(20_000),
                window: Some(500_000),
            };
            assert_eq!(session_reading(&pool, thread).await.unwrap(), expected);

            capture(25_000, 0).await;
            let expected = SessionReading {
                tokens: Some(25_000),
                ..expected
            };
            assert_eq!(session_reading(&pool, thread).await.unwrap(), expected);
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn only_this_sessions_open_card_holds_the_ceiling_off() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            let ask = |id: &str| serde_json::json!({"tool_use_id": id, "question": "Which?"});
            insert(&pool, thread, "UserQuestionAsked", ask("old")).await;
            insert(
                &pool,
                thread,
                "SessionStarted",
                serde_json::json!({
                    "coding_agent": "claude-code",
                    "session_id": "fresh",
                    "branch": "b",
                    "continuity": {"kind": "fresh", "reason": {"kind": "change_applied"}},
                }),
            )
            .await;
            assert!(!ceiling_facts(&pool, thread, false).await.unwrap().busy);
            insert(&pool, thread, "UserQuestionAsked", ask("q1")).await;
            assert!(ceiling_facts(&pool, thread, false).await.unwrap().busy);
            insert(
                &pool,
                thread,
                "UserQuestionAnswered",
                serde_json::json!({"tool_use_id": "q1", "answer": {"kind": "canceled"}}),
            )
            .await;
            assert!(!ceiling_facts(&pool, thread, false).await.unwrap().busy);

            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn context_ceiling_steer_rechecks_unread_cards_permissions_and_driver() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            turn_at(&pool, thread, 100_000, None).await;
            turn_at(&pool, thread, 310_000, None).await;
            record_capture_crossing(&bus, thread).await.unwrap();
            let mut ledger = crate::engine::turn_requirements::ReentryLedger::default();
            assert!(
                ceiling_steer(&bus, thread, true, true, &mut ledger, &mut None)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                ceiling_steer(&bus, thread, false, false, &mut ledger, &mut None)
                    .await
                    .unwrap()
                    .is_none()
            );
            insert(
                &pool,
                thread,
                "UserQuestionAsked",
                serde_json::json!({"tool_use_id":"q","question":"Pick"}),
            )
            .await;
            assert!(
                ceiling_steer(&bus, thread, false, true, &mut ledger, &mut None)
                    .await
                    .unwrap()
                    .is_none()
            );
            insert(
                &pool,
                thread,
                "UserQuestionAnswered",
                serde_json::json!({"tool_use_id":"q"}),
            )
            .await;
            insert(
                &pool,
                thread,
                "CodingAgentPermissionRequest",
                serde_json::json!({"request_id":"p"}),
            )
            .await;
            assert!(
                ceiling_steer(&bus, thread, false, true, &mut ledger, &mut None)
                    .await
                    .unwrap()
                    .is_none()
            );
            insert(
                &pool,
                thread,
                "CodingAgentPermissionResolved",
                serde_json::json!({"request_id":"p"}),
            )
            .await;
            let input = ceiling_steer(&bus, thread, false, true, &mut ledger, &mut None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(input.kind, crate::engine::AgentInputKind::CeilingReentry);
            assert!(input.text.contains("safe point"));
            assert!(input.text.contains("successor inherits"));
            assert!(
                ceiling_steer(&bus, thread, false, true, &mut ledger, &mut None)
                    .await
                    .unwrap()
                    .is_none()
            );
            let gate = crate::engine::turn_requirements::TurnEndState::at_session_idle(
                true,
                false,
                crate::engine::turn_requirements::SessionFacts {
                    head: None,
                    held: None,
                    approved_plan_unstarted: false,
                },
                past_ceiling(&pool, thread).await.unwrap(),
            );
            assert!(
                ledger.take_due(&gate).is_none(),
                "turn end cannot send a second prompt"
            );
            let handoffs: i64 = sqlx::query_scalar("SELECT count(*) FROM events WHERE thread_id = $1 AND event_type = 'SessionHandedOff'")
                .bind(thread).fetch_one(&pool).await.unwrap();
            assert_eq!(handoffs, 0, "a deferral must not write a premature brief");
            assert!(brief(&bus, thread).await);
            let handoff = crate::engine::pending_handoff::pending_handoff(&pool, thread)
                .await
                .unwrap()
                .unwrap();
            assert!(
                handoff.message.contains("the full e2e suite"),
                "the mid-turn path retains running work"
            );
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn a_hold_withholds_the_ceiling_steer() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            turn_at(&pool, thread, 100_000, None).await;
            turn_at(&pool, thread, 310_000, None).await;
            record_capture_crossing(&bus, thread).await.unwrap();
            let crossing = past_ceiling(&pool, thread).await.unwrap().unwrap();
            let mut approved = Some(ceiling_reentry_input(&bus, thread, crossing).await.unwrap());
            crate::test_support::seed_hold(&bus, thread).await;
            let mut ledger = crate::engine::turn_requirements::ReentryLedger::default();
            assert!(
                ceiling_steer(&bus, thread, false, true, &mut ledger, &mut approved)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(approved.is_none(), "the hold drops the waiting approval");
            let cards: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM events WHERE thread_id = $1 \
                 AND event_type IN ('UserQuestionAsked', 'UserQuestionQueued')",
            )
            .bind(thread)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(cards, 0, "a hold raises no card");
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn ceiling_reentry_distinguishes_interrupted_and_finished_turns() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            for end in [None, Some("ResponseGenerated"), Some("CodingAgentIdled")] {
                let thread = seed_coding_thread(&bus, None).await;
                assert!(!reentry_cut_turn_short(&pool, thread).await.unwrap());
                let crossing = CeilingCrossing {
                    context_tokens: 335_000,
                    ceiling: 300_000,
                    window: Some(1_000_000),
                };
                record_ceiling_reached(&bus, thread, crossing)
                    .await
                    .unwrap();
                assert!(!reentry_cut_turn_short(&pool, thread).await.unwrap());
                if let Some(end) = end {
                    insert(&pool, thread, end, serde_json::json!({})).await;
                }
                record_ceiling_reentry(&bus, thread, crossing)
                    .await
                    .unwrap();
                let cut = reentry_cut_turn_short(&pool, thread).await.unwrap();
                assert_eq!(cut, end.is_none());
                let (_, starts) =
                    crate::engine::handoff_state::cause_and_start(true, false, false, true, cut);
                assert_eq!(
                    starts,
                    if cut {
                        crate::engine::thread_events::SessionStart::AfterThisTurn
                    } else {
                        crate::engine::thread_events::SessionStart::OnNextInput
                    }
                );
                insert(&pool, thread, "CodingAgentIdled", serde_json::json!({})).await;
                assert_eq!(reentry_cut_turn_short(&pool, thread).await.unwrap(), cut);
                insert(
                    &pool,
                    thread,
                    "SessionStarted",
                    serde_json::json!({"continuity": {"kind": "fresh"}}),
                )
                .await;
                assert!(!reentry_cut_turn_short(&pool, thread).await.unwrap());
            }
            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn the_crossing_is_recorded_before_the_reentry() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            let crossing = CeilingCrossing {
                context_tokens: 335_000,
                ceiling: 300_000,
                window: Some(1_000_000),
            };
            record_ceiling_reached(&bus, thread, crossing)
                .await
                .unwrap();
            let input = record_ceiling_reentry(&bus, thread, crossing)
                .await
                .unwrap();

            let rows: Vec<(String, serde_json::Value, uuid::Uuid)> = sqlx::query_as(
                "SELECT event_type, payload, id FROM events WHERE thread_id = $1 \
                   AND event_type IN ('ContextCeilingReached', 'PromptInjected') \
                 ORDER BY sequence",
            )
            .bind(thread)
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].0, "ContextCeilingReached");
            assert_eq!(rows[0].1["context_tokens"], 335_000);
            assert_eq!(rows[0].1["ceiling"], 300_000);
            assert_eq!(rows[0].1["window"], 1_000_000);
            assert_eq!(rows[0].1["actor"]["reason"]["kind"], "context_ceiling");
            assert_eq!(rows[1].0, "PromptInjected");
            assert_eq!(rows[1].1["mode"], "engine");
            assert_eq!(rows[1].1["origin"]["reason"]["kind"], "context_ceiling");

            assert_eq!(input.kind, crate::engine::AgentInputKind::CeilingReentry);
            assert_eq!(input.origin_event_id, Some(rows[1].2));
            assert_eq!(input.user_origin(), None);
            assert!(!input.kind.writes_prompt_sent());
            assert!(input.text.contains("335k") && input.text.contains("300k"));
            assert!(input
                .text
                .contains("lucidos successor start --narrative .lucidos/handoff.md"));
            for section in crate::engine::handoff_state::NARRATIVE_SECTIONS {
                assert!(input.text.contains(section), "{section}");
            }

            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn an_agent_sets_no_trigger_ceiling_above_the_workspace() {
            let (pool, db) = setup_test_db().await;
            let agent = CeilingSetter::Agent(None);
            assert_eq!(
                refuse_trigger_ceiling(&pool, agent, ContextCeiling::Tokens(300_000)).await,
                None
            );
            for ceiling in [ContextCeiling::Off, ContextCeiling::Tokens(400_000)] {
                assert!(refuse_trigger_ceiling(&pool, agent, ceiling)
                    .await
                    .is_some());
                assert_eq!(
                    refuse_trigger_ceiling(&pool, CeilingSetter::Person, ceiling).await,
                    None
                );
            }
            teardown_test_db(&db).await;
        }

        async fn past_the_ceiling(pool: &PgPool, bus: &EventBus) -> Uuid {
            let thread = seed_coding_thread(bus, None).await;
            turn_at(pool, thread, 400_000, None).await;
            turn_at(pool, thread, 400_000, None).await;
            insert(
                pool,
                thread,
                "ContextCeilingReached",
                serde_json::json!({
                    "context_tokens": 400_000, "ceiling": 300_000, "window": 1_000_000,
                }),
            )
            .await;
            thread
        }

        fn implementer() -> crate::engine::Implementer {
            crate::engine::Implementer {
                coding_agent: crate::runtime::CodingAgent::Codex,
                model: Some("gpt-5.5".to_string()),
                reasoning_effort: None,
            }
        }

        async fn brief(bus: &EventBus, thread: Uuid) -> bool {
            let running = crate::engine::handoff_state::StillRunning {
                tasks: vec!["the full e2e suite (`task-1`)".to_string()],
                ..Default::default()
            };
            record_ceiling_brief(bus, thread, implementer(), &running)
                .await
                .unwrap()
        }

        #[tokio::test]
        async fn only_a_raise_above_its_size_ends_past_the_ceiling() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = past_the_ceiling(&pool, &bus).await;
            assert_eq!(
                past_ceiling(&pool, thread).await.unwrap(),
                Some(CeilingCrossing {
                    context_tokens: 400_000,
                    ceiling: 300_000,
                    window: Some(1_000_000),
                })
            );
            set(&bus, thread, ContextCeiling::Tokens(200_000)).await;
            assert!(past_ceiling(&pool, thread).await.unwrap().is_some());
            set(&bus, thread, ContextCeiling::Tokens(500_000)).await;
            assert_eq!(past_ceiling(&pool, thread).await.unwrap(), None);
            turn_at(&pool, thread, 600_000, None).await;
            assert!(
                past_ceiling(&pool, thread).await.unwrap().is_some(),
                "a raise the session has outgrown still binds"
            );
            set(&bus, thread, ContextCeiling::Off).await;
            assert_eq!(past_ceiling(&pool, thread).await.unwrap(), None);

            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn a_reentry_without_a_handoff_ends_in_a_brief() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = past_the_ceiling(&pool, &bus).await;
            assert!(brief(&bus, thread).await);
            assert!(!brief(&bus, thread).await, "one handoff per session");

            let handoff = crate::engine::pending_handoff::pending_handoff(&pool, thread)
                .await
                .unwrap()
                .expect("the brief handoff is pending");
            use crate::engine::thread_events::{HandoffCause, HandoffOpening, SessionStart};
            assert_eq!(handoff.opening, HandoffOpening::Brief);
            assert_eq!(handoff.cause, Some(HandoffCause::ContextCeiling));
            assert_eq!(handoff.starts, SessionStart::OnNextInput);
            assert_eq!(handoff.implementer(), implementer());
            assert!(handoff.message.contains("context ceiling"));
            assert!(!handoff.message.contains("typed no request"));
            assert!(handoff.message.contains("## Still running"));
            assert!(handoff.message.contains("the full e2e suite (`task-1`)"));

            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn a_brief_only_where_no_handoff_stands_and_one_may() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = past_the_ceiling(&pool, &bus).await;
            insert(
                &pool,
                thread,
                "SessionHandedOff",
                serde_json::json!({
                    "opening": "narrative", "message": "m", "coding_agent": "claude-code",
                    "cause": "context-ceiling", "starts": "on-next-input",
                }),
            )
            .await;
            assert!(!brief(&bus, thread).await, "the narrative stands");
            insert(
                &pool,
                thread,
                "ResponseCanceled",
                serde_json::json!({"cause": "user_stop"}),
            )
            .await;
            assert!(brief(&bus, thread).await, "the Stop withdrew the narrative");

            let archived = past_the_ceiling(&pool, &bus).await;
            sqlx::query(
                "UPDATE thread_summaries SET archive_state = 'archived' WHERE thread_id = $1",
            )
            .bind(archived)
            .execute(&pool)
            .await
            .unwrap();
            assert!(!brief(&bus, archived).await);
            assert!(
                ceiling_facts(&pool, archived, false).await.unwrap().busy,
                "an archived thread never gets the re-entry"
            );

            let integrated = past_the_ceiling(&pool, &bus).await;
            sqlx::query(
                "UPDATE thread_summaries SET coding_agent_integrated = true WHERE thread_id = $1",
            )
            .bind(integrated)
            .execute(&pool)
            .await
            .unwrap();
            assert!(
                brief(&bus, integrated).await,
                "an integrated sub-thread hands off like any other"
            );

            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn ceiling_handoff_adds_no_sample() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = past_the_ceiling(&pool, &bus).await;
            assert!(brief(&bus, thread).await);
            let (samples, checkpoint): (i64, Option<String>) = sqlx::query_as(
                "SELECT (SELECT count(*) FROM events \
                          WHERE thread_id = $1 AND event_type = 'HandoffCheckpointReached'), \
                        (SELECT payload->>'checkpoint' FROM events \
                          WHERE thread_id = $1 AND event_type = 'SessionHandedOff')",
            )
            .bind(thread)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(samples, 0);
            assert_eq!(checkpoint, None);

            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn a_checkpoint_past_the_ceiling_hands_off_whatever_pays() {
            use crate::engine::handoff_estimate::{handoff_verdict, CheckpointRun};
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let run = CheckpointRun::parse("phase-commit", None).unwrap();
            let verdict = |thread| handoff_verdict(&pool, thread, &run);
            let capture = |thread, tokens: u64| {
                insert(
                    &pool,
                    thread,
                    "ContextCaptured",
                    serde_json::json!({
                        "usage": {"input_tokens": tokens},
                        "context_window": 1_000_000,
                    }),
                )
            };

            let thread = seed_coding_thread(&bus, None).await;
            capture(thread, 250_000).await;
            assert!(!verdict(thread).await.unwrap().past_ceiling);
            capture(thread, 350_000).await;
            let mid_turn = verdict(thread).await.unwrap();
            assert!(mid_turn.past_ceiling, "no crossing is recorded yet");
            assert_eq!(
                mid_turn.pays, None,
                "a capture with no model has no estimate"
            );
            set(&bus, thread, ContextCeiling::Tokens(400_000)).await;
            assert!(!verdict(thread).await.unwrap().past_ceiling);

            let reached = past_the_ceiling(&pool, &bus).await;
            assert!(verdict(reached).await.unwrap().past_ceiling);
            sqlx::query(
                "UPDATE thread_summaries SET coding_agent_integrated = true WHERE thread_id = $1",
            )
            .bind(reached)
            .execute(&pool)
            .await
            .unwrap();
            assert!(
                verdict(reached).await.unwrap().past_ceiling,
                "an integrated sub-thread hands off like any other"
            );
            sqlx::query(
                "UPDATE thread_summaries SET archive_state = 'archived' WHERE thread_id = $1",
            )
            .bind(reached)
            .execute(&pool)
            .await
            .unwrap();
            assert!(!verdict(reached).await.unwrap().past_ceiling);

            teardown_test_db(&db).await;
        }

        async fn withdraw(bus: &EventBus, setter: CeilingSetter, thread: Uuid) -> Withdrawal {
            withdraw_ceiling_handoff(bus, &Default::default(), setter, thread, EventMeta::NONE)
                .await
                .unwrap()
        }

        #[tokio::test]
        async fn withdraw_resumes_the_old_session() {
            use crate::engine::thread_events::HandoffOpening;
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = past_the_ceiling(&pool, &bus).await;
            assert_eq!(pending_ceiling_handoff(&pool, thread).await.unwrap(), None);
            assert!(brief(&bus, thread).await);
            assert_eq!(
                pending_ceiling_handoff(&pool, thread).await.unwrap(),
                Some(CeilingHandoff {
                    opening: HandoffOpening::Brief,
                    crossing: CeilingCrossing {
                        context_tokens: 400_000,
                        ceiling: 300_000,
                        window: Some(1_000_000),
                    },
                    size: 400_000,
                    raises_to: Some(500_000),
                })
            );

            assert_eq!(
                withdraw(&bus, CeilingSetter::Person, thread).await,
                Withdrawal::Withdrawn(500_000)
            );
            assert_eq!(
                crate::engine::pending_handoff::pending_handoff(&pool, thread)
                    .await
                    .unwrap(),
                None
            );
            assert_eq!(past_ceiling(&pool, thread).await.unwrap(), None);
            assert_eq!(
                ceiling_of(&pool, thread).await.unwrap(),
                ContextCeiling::Tokens(500_000)
            );
            let order: Vec<String> = sqlx::query_scalar(
                "SELECT event_type FROM events WHERE thread_id = $1 \
                   AND event_type IN \
                       ('ContextCeilingSet', 'SuccessorOfferDeclined', 'SessionHandoffWithdrawn') \
                 ORDER BY sequence",
            )
            .bind(thread)
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(
                order,
                [
                    "ContextCeilingSet",
                    "SuccessorOfferDeclined",
                    "SessionHandoffWithdrawn"
                ]
            );
            assert_eq!(
                crate::engine::handoff_state::latest_offer_decline(&pool, thread)
                    .await
                    .unwrap(),
                Some(400_000),
                "the Successor card holds back after a return"
            );
            assert_eq!(
                withdraw(&bus, CeilingSetter::Person, thread).await,
                Withdrawal::NoCeilingHandoff
            );
            assert!(!brief(&bus, thread).await, "a raised session owes no brief");
            let stale = crate::engine::handoff_state::NewHandoff {
                opening: HandoffOpening::Brief,
                message: "brief".into(),
                checkpoint: None,
                progress: None,
                implementer: implementer(),
                request: None,
                cause: crate::engine::thread_events::HandoffCause::ContextCeiling,
                starts: crate::engine::thread_events::SessionStart::OnNextInput,
                crossing: None,
            };
            assert_eq!(
                crate::engine::handoff_state::record_handoff(&bus, thread, stale, EventMeta::NONE)
                    .await
                    .unwrap(),
                crate::engine::handoff_state::HandoffRecord::CeilingLifted
            );

            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn withdraw_needs_a_person() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = past_the_ceiling(&pool, &bus).await;
            assert!(brief(&bus, thread).await);
            assert_eq!(
                withdraw(&bus, CeilingSetter::Agent(Some(thread)), thread).await,
                Withdrawal::NeedsAPerson
            );
            assert!(crate::engine::pending_handoff::handoff_pending(&pool, thread).await);

            let plain = seed_coding_thread(&bus, None).await;
            insert(
                &pool,
                plain,
                "SessionHandedOff",
                serde_json::json!({
                    "opening": "narrative", "message": "m", "coding_agent": "claude-code",
                }),
            )
            .await;
            assert_eq!(
                withdraw(&bus, CeilingSetter::Person, plain).await,
                Withdrawal::NoCeilingHandoff,
                "a checkpoint or user handoff is no ceiling handoff"
            );

            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn withdraw_refuses_once_a_run_holds_the_thread() {
            use crate::engine::session_claim::ClaimFor;
            use crate::test_support::claim_thread_for;
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = past_the_ceiling(&pool, &bus).await;
            assert!(brief(&bus, thread).await);
            let sessions = tokio::sync::Mutex::new(std::collections::HashMap::new());
            let _claim = claim_thread_for(
                &mut *sessions.lock().await,
                thread,
                crate::runtime::CodingAgent::ClaudeCode,
                ClaimFor::Run,
            )
            .expect("a free thread is claimed");
            let outcome = withdraw_ceiling_handoff(
                &bus,
                &sessions,
                CeilingSetter::Person,
                thread,
                EventMeta::NONE,
            )
            .await
            .unwrap();
            assert_eq!(outcome, Withdrawal::Starting);
            assert!(crate::engine::pending_handoff::handoff_pending(&pool, thread).await);

            teardown_test_db(&db).await;
        }

        #[tokio::test]
        async fn withdraw_refuses_a_session_above_the_window_cap() {
            let (pool, db) = setup_test_db().await;
            let (bus, _rx) = EventBus::new(pool.clone());
            let thread = seed_coding_thread(&bus, None).await;
            turn_at(&pool, thread, 760_000, None).await;
            turn_at(&pool, thread, 760_000, None).await;
            insert(
                &pool,
                thread,
                "ContextCeilingReached",
                serde_json::json!({
                    "context_tokens": 760_000, "ceiling": 300_000, "window": 1_000_000,
                }),
            )
            .await;
            assert!(brief(&bus, thread).await);
            let pending = pending_ceiling_handoff(&pool, thread).await.unwrap();
            assert_eq!(pending.map(|p| p.raises_to), Some(None));
            assert_eq!(
                withdraw(&bus, CeilingSetter::Person, thread).await,
                Withdrawal::CannotRaise
            );
            assert!(crate::engine::pending_handoff::handoff_pending(&pool, thread).await);

            teardown_test_db(&db).await;
        }
    }

    #[test]
    fn the_return_ceiling_clears_the_size() {
        assert_eq!(return_ceiling(352_400, WINDOW_1M), Some(453_000));
        assert_eq!(return_ceiling(352_000, None), Some(452_000));
        assert_eq!(return_ceiling(700_000, WINDOW_1M), Some(750_000));
        assert_eq!(return_ceiling(700_000, Some(1_050_000)), Some(787_000));
        assert_eq!(return_ceiling(750_000, WINDOW_1M), None);
    }
}
