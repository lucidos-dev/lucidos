pub use super::*;

mod tests {
    use super::*;

    fn sessions_map() -> Arc<Mutex<HashMap<Uuid, AgentSession>>> {
        Arc::new(Mutex::new(HashMap::new()))
    }

    #[tokio::test]
    async fn reaps_the_entry_it_inserted() {
        let sessions = sessions_map();
        let thread_id = Uuid::new_v4();
        let (session, _msg_rx) = AgentSession::for_test();
        let msg_tx = session.msg_tx.clone();
        sessions.lock().await.insert(thread_id, session);

        let reaped = reap_entry(&sessions, thread_id, &msg_tx)
            .await
            .expect("the entry belongs to this run");
        assert!(
            reaped.was_live,
            "the loop never set process_exited — this is a genuine dropped session"
        );
        assert!(
            !sessions.lock().await.contains_key(&thread_id),
            "a dropped run must not leave its entry behind"
        );
    }

    #[tokio::test]
    async fn reaps_but_does_not_claim_a_session_that_reached_teardown() {
        let sessions = sessions_map();
        let thread_id = Uuid::new_v4();
        let (mut session, _msg_rx) = AgentSession::for_test();
        session.process_exited = true;
        let msg_tx = session.msg_tx.clone();
        sessions.lock().await.insert(thread_id, session);

        let reaped = reap_entry(&sessions, thread_id, &msg_tx)
            .await
            .expect("the entry belongs to this run");
        assert!(
            !reaped.was_live,
            "process_exited means finalize ran — not a dropped session"
        );
        assert!(!sessions.lock().await.contains_key(&thread_id));
    }

    #[tokio::test]
    async fn leaves_a_replacement_session_alone() {
        let sessions = sessions_map();
        let thread_id = Uuid::new_v4();

        let (outgoing, _outgoing_rx) = AgentSession::for_test();
        let outgoing_tx = outgoing.msg_tx.clone();

        let (replacement, _replacement_rx) = AgentSession::for_test();
        let replacement_tx = replacement.msg_tx.clone();
        sessions.lock().await.insert(thread_id, replacement);

        assert!(
            reap_entry(&sessions, thread_id, &outgoing_tx)
                .await
                .is_none(),
            "the outgoing run must not claim an entry it does not own"
        );
        let guard = sessions.lock().await;
        let still_there = guard.get(&thread_id).expect("replacement must survive");
        assert!(
            still_there.msg_tx.same_channel(&replacement_tx),
            "the surviving entry must be the replacement, untouched"
        );
    }

    #[tokio::test]
    async fn the_dropped_session_terminal_carries_the_coding_agent_channel() {
        use crate::engine::thread_events::{ActorMode, EventChannel, ThreadEvent};

        let (pool, db_name) = crate::test_support::setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        crate::test_support::start_cc_session(&bus, thread_id, "claude-code/dropped", None).await;
        bus.emit(crate::engine::event_bus::BusEvent::Thread {
            thread_id,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "run the build".into(),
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
                channel: Some(EventChannel::CodingAgent),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap();

        settle_dropped_session(&pool, &bus, thread_id).await;

        let channel: Option<String> = sqlx::query_scalar(
            "SELECT payload->>'channel' FROM events \
             WHERE thread_id = $1 AND event_type = 'ResponseAborted'",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .expect("a running thread whose session dropped gets one abort");
        assert_eq!(channel.as_deref(), Some(EventChannel::CodingAgent.as_str()));

        pool.close().await;
        crate::test_support::teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn no_op_when_the_entry_is_already_gone() {
        let sessions = sessions_map();
        let thread_id = Uuid::new_v4();
        let (session, _msg_rx) = AgentSession::for_test();
        let msg_tx = session.msg_tx.clone();
        drop(session);

        assert!(reap_entry(&sessions, thread_id, &msg_tx).await.is_none());
    }

    #[test]
    fn drop_outside_a_runtime_is_inert() {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let guard = rt.block_on(async {
            let (session, _msg_rx) = AgentSession::for_test();
            let pool = sqlx::PgPool::connect_lazy("postgres://invalid/none").expect("lazy pool");
            let (bus, _rx) = EventBus::new(pool.clone());
            SessionEntryGuard::new(
                sessions_map(),
                Uuid::new_v4(),
                session.msg_tx.clone(),
                Arc::new(AtomicBool::new(false)),
                bus,
                pool,
            )
        });
        drop(rt);
        drop(guard);
    }
}
