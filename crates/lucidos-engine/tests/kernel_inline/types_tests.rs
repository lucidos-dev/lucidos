pub use super::*;

mod tests {
    use super::*;

    #[test]
    fn a_quiet_reply_replaces_the_agents_result_text() {
        let pick = |reply: Option<&str>| {
            Some(QuietPick {
                reply: reply.map(str::to_string),
            })
        };
        assert_eq!(
            QuietPick::terminal_text(pick(Some("Done.")), "ok", true),
            "Done."
        );
        assert_eq!(QuietPick::terminal_text(pick(None), "ok", true), "ok");
        assert_eq!(QuietPick::terminal_text(None, "ok", true), "ok");
    }

    #[test]
    fn a_stopped_or_aborted_turn_keeps_its_own_text_over_the_quiet_reply() {
        let pick = Some(QuietPick {
            reply: Some("Done.".to_string()),
        });
        assert_eq!(QuietPick::terminal_text(pick, "partial", false), "partial");
    }

    #[test]
    fn session_with_running_loop_is_live() {
        let (session, _msg_rx) = AgentSession::for_test();
        assert!(session.is_live());
    }

    #[test]
    fn session_whose_loop_was_dropped_is_not_live() {
        let (session, msg_rx) = AgentSession::for_test();
        drop(msg_rx);

        assert!(
            !session.process_exited,
            "precondition: a dropped future never gets to set this flag"
        );
        assert!(
            !session.is_live(),
            "a session whose receiver is gone must not read as live — \
             it fooled worktree cleanup, the chat fast path, and the resume guard"
        );
    }

    #[test]
    fn session_with_exited_process_is_not_live() {
        let (mut session, _msg_rx) = AgentSession::for_test();
        session.process_exited = true;
        assert!(!session.is_live());
    }

    #[test]
    fn phantom_mid_turn_session_is_not_in_flight() {
        let (mut session, msg_rx) = AgentSession::for_test();
        session.is_waiting = false;
        assert!(session.is_in_flight(), "live mid-turn session is in flight");

        drop(msg_rx);
        assert!(
            !session.is_in_flight(),
            "a phantom must never report an in-flight response"
        );
    }
}
