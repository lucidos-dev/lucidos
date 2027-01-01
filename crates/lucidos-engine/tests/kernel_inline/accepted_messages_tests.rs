pub use super::*;

mod tests {
    use super::*;

    #[test]
    fn the_first_post_of_an_id_is_admitted_and_a_repeat_is_not() {
        let accepted = AcceptedMessages::default();
        let id = Uuid::new_v4();
        assert!(accepted.admit(id));
        assert!(!accepted.admit(id));
    }

    #[test]
    fn a_forgotten_id_is_admitted_again() {
        let accepted = AcceptedMessages::default();
        let id = Uuid::new_v4();
        assert!(accepted.admit(id));
        accepted.forget(id);
        assert!(accepted.admit(id));
    }

    #[test]
    fn different_ids_do_not_shadow_each_other() {
        let accepted = AcceptedMessages::default();
        assert!(accepted.admit(Uuid::new_v4()));
        assert!(accepted.admit(Uuid::new_v4()));
    }

    #[test]
    fn an_id_is_forgotten_once_its_window_has_passed() {
        let accepted = AcceptedMessages::default();
        let id = Uuid::new_v4();
        let start = Instant::now();
        assert!(accepted.admit_at(id, start));
        assert!(!accepted.admit_at(id, start + REMEMBERED_FOR - Duration::from_secs(1)));
        assert!(accepted.admit_at(id, start + REMEMBERED_FOR));
    }

    #[tokio::test]
    async fn a_recorded_or_queued_event_id_is_found_and_a_new_one_is_not() {
        use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
        use crate::engine::thread_events::{ActorMode, EventChannel, EventMeta, ThreadEvent};
        use crate::engine::thread_queue::ThreadQueueKind;
        use crate::test_support::{setup_test_db, teardown_test_db};

        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());

        let message_id = Uuid::new_v4();
        bus.emit(BusEvent::Thread {
            thread_id: Uuid::new_v4(),
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "hello".into(),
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
                event_id: Some(message_id),
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .expect("seed MessageReceived")
        .expect("MessageReceived persists");

        let queued_id = Uuid::new_v4();
        bus.emit(BusEvent::System(SystemEvent::ThreadQueued {
            entry_id: Uuid::new_v4(),
            kind: ThreadQueueKind::SubThread,
            trigger_id: None,
            trigger_name: None,
            thread_id: Some(Uuid::new_v4()),
            summary: "queued".into(),
            request: serde_json::json!({ "type": "agent-chat", "event_id": queued_id.to_string() }),
            requeued: false,
            actor: None,
        }))
        .await
        .expect("seed ThreadQueued");

        assert!(chat_event_id_is_recorded(&pool, message_id).await.unwrap());
        assert!(chat_event_id_is_recorded(&pool, queued_id).await.unwrap());
        assert!(!chat_event_id_is_recorded(&pool, Uuid::new_v4())
            .await
            .unwrap());

        teardown_test_db(&db).await;
    }

    #[test]
    fn expired_ids_are_pruned_so_the_record_stays_bounded() {
        let accepted = AcceptedMessages::default();
        let start = Instant::now();
        for _ in 0..100 {
            accepted.admit_at(Uuid::new_v4(), start);
        }
        accepted.admit_at(Uuid::new_v4(), start + REMEMBERED_FOR);
        assert_eq!(lock(&accepted.accepted_at).len(), 1);
    }
}
