pub use super::*;

mod tests {
    use super::*;
    use serde_json::json;

    fn event(event_type: &str, payload: serde_json::Value) -> Row {
        (Uuid::new_v4(), event_type.to_string(), payload)
    }

    fn start_failure() -> Row {
        event(
            "ResponseFailed",
            json!({ "error": "no login", "agent_exit": { "stage": "startup", "code": 1 } }),
        )
    }

    fn user_says(text: &str) -> Row {
        event("MessageReceived", json!({ "text": text, "mode": "human" }))
    }

    #[test]
    fn the_message_a_start_failure_never_delivered_comes_back() {
        let message = user_says("add prompt caching");
        let newest_first = vec![start_failure(), message.clone()];
        assert_eq!(
            owed_input_from(&newest_first, Owed::FailedStarts),
            Some(UndeliveredInput {
                text: "add prompt caching".into(),
                image_hashes: vec![],
                event_ids: vec![message.0],
            })
        );
    }

    #[test]
    fn an_allowed_start_carries_the_message_the_gate_parked() {
        let gate_refusal = event("ResponseFailed", json!({ "error": "waits for the owner" }));
        let parked = event(
            "MessageReceived",
            json!({ "text": "run the suite", "mode": "agent" }),
        );
        let read = event("CodingAgentInputRead", json!({}));
        let newest_first = vec![gate_refusal, parked, read, user_says("earlier")];
        assert_eq!(
            owed_input_from(&newest_first, Owed::ParkedStart).map(|u| u.text),
            Some("run the suite".into())
        );
        assert_eq!(owed_input_from(&newest_first, Owed::FailedStarts), None);
    }

    #[test]
    fn a_late_failure_reads_as_the_failure_it_replaces() {
        let late = |stage: &str| {
            event(
                "SupersededRunFailed",
                json!({ "error": "x", "agent_exit": { "stage": stage, "code": 1 } }),
            )
        };
        let owed = |failure: Row| {
            owed_input_from(
                &[user_says("second"), failure, user_says("first")],
                Owed::FailedStarts,
            )
            .map(|u| u.text)
        };
        assert_eq!(owed(late("startup")), Some("first\n\nsecond".into()));
        assert_eq!(owed(late("mid_turn")), Some("second".into()));
    }

    #[test]
    fn a_late_failure_hides_no_message_sent_after_its_run_started() {
        let starter = user_says("old");
        let late = event(
            "SupersededRunFailed",
            json!({ "error": "x", "request_event_id": starter.0 }),
        );
        let newest_first = vec![late, user_says("new"), starter, user_says("older")];
        assert_eq!(
            owed_input_from(&newest_first, Owed::FailedStarts).map(|u| u.text),
            Some("new".into())
        );
    }

    #[test]
    fn it_survives_a_second_start_failure_on_a_retry() {
        let newest_first = vec![start_failure(), start_failure(), user_says("first request")];
        assert_eq!(
            owed_input_from(&newest_first, Owed::FailedStarts).map(|u| u.text),
            Some("first request".into())
        );
    }

    #[test]
    fn several_messages_come_back_in_the_order_they_were_sent() {
        let newest_first = vec![user_says("second"), start_failure(), user_says("first")];
        assert_eq!(
            owed_input_from(&newest_first, Owed::FailedStarts).map(|u| u.text),
            Some("first\n\nsecond".into())
        );
    }

    #[test]
    fn images_ride_with_their_messages() {
        let newest_first = vec![
            start_failure(),
            event(
                "MessageReceived",
                json!({ "text": "look", "mode": "human", "user_image_hashes": ["h1", "h2"] }),
            ),
        ];
        assert_eq!(
            owed_input_from(&newest_first, Owed::FailedStarts).map(|u| u.image_hashes),
            Some(vec!["h1".to_string(), "h2".to_string()])
        );
    }

    #[test]
    fn a_user_stop_ends_the_search() {
        let newest_first = vec![
            event("ResponseCanceled", json!({ "cause": "user_stop" })),
            user_says("stopped on purpose"),
        ];
        assert_eq!(owed_input_from(&newest_first, Owed::FailedStarts), None);
    }

    #[test]
    fn a_message_the_agent_read_is_not_owed() {
        let newest_first = vec![
            start_failure(),
            event("CodingAgentInputRead", json!({})),
            user_says("already read"),
        ];
        assert_eq!(owed_input_from(&newest_first, Owed::FailedStarts), None);
    }

    #[test]
    fn a_finished_turn_ends_the_search() {
        let newest_first = vec![
            start_failure(),
            event("ResponseGenerated", json!({ "text": "done" })),
            user_says("answered long ago"),
        ];
        assert_eq!(owed_input_from(&newest_first, Owed::FailedStarts), None);
    }

    #[test]
    fn a_failure_that_is_not_a_start_failure_ends_the_search() {
        let newest_first = vec![
            event(
                "ResponseFailed",
                json!({ "error": "x", "agent_exit": { "stage": "mid_turn", "code": 1 } }),
            ),
            user_says("was read"),
        ];
        assert_eq!(owed_input_from(&newest_first, Owed::FailedStarts), None);
    }

    #[test]
    fn an_old_failure_with_no_agent_exit_ends_the_search() {
        let newest_first = vec![
            event("ResponseFailed", json!({ "error": "old" })),
            user_says("was read"),
        ];
        assert_eq!(owed_input_from(&newest_first, Owed::FailedStarts), None);
    }

    #[test]
    fn owed_input_from_replays_only_engine_work_openings_and_human_messages() {
        for (reason, owed) in [
            ("successor_session", true),
            ("merge_conflict", true),
            ("missing_hardening", false),
        ] {
            let opening = event(
                "MessageReceived",
                json!({
                    "text": "Finish the merge", "mode": "engine",
                    "origin": {"kind": "engine", "reason": {"kind": reason}}
                }),
            );
            let rows = [start_failure(), user_says("please continue"), opening];
            let input = owed_input_from(&rows, Owed::FailedStarts).unwrap();
            assert_eq!(
                input.text,
                if owed {
                    "Finish the merge\n\nplease continue"
                } else {
                    "please continue"
                },
                "{reason}"
            );
        }
    }

    #[test]
    fn an_engine_authored_message_is_not_the_users() {
        let newest_first = vec![
            start_failure(),
            event(
                "MessageReceived",
                json!({ "text": "Your changes have not been hardened.", "mode": "engine" }),
            ),
        ];
        assert_eq!(owed_input_from(&newest_first, Owed::FailedStarts), None);
    }

    #[test]
    fn a_thread_with_no_failure_owes_nothing() {
        assert_eq!(owed_input_from(&[], Owed::FailedStarts), None);
    }
}
