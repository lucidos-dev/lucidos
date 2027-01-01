pub use super::*;

mod tests {
    use super::*;

    fn inputs(status: ThreadStatus, watching: bool) -> Snapshot {
        Snapshot { status, watching }
    }

    #[test]
    fn an_idle_thread_whose_question_ends_rebuilds_the_frame() {
        let mut watch = PendingChangeWatch::default();
        let thread = Uuid::new_v4();
        watch.note_question(thread, QuestionMove::Asked("toolu_q".into()));
        watch.observe(thread, true, inputs(ThreadStatus::Idle, false));
        watch.note_question(thread, QuestionMove::Untouched);
        assert!(!watch.observe(thread, true, inputs(ThreadStatus::Idle, false)));
        watch.note_question(thread, QuestionMove::Ended);
        assert!(watch.observe(thread, true, inputs(ThreadStatus::Idle, false)));
    }

    #[test]
    fn a_question_end_after_a_lag_rebuilds_the_frame_once() {
        let mut watch = PendingChangeWatch::default();
        let thread = Uuid::new_v4();
        watch.observe(thread, true, inputs(ThreadStatus::Idle, false));
        watch.forget_all();
        watch.observe(thread, true, inputs(ThreadStatus::Idle, false));
        watch.note_question(thread, QuestionMove::Ended);
        assert!(watch.observe(thread, true, inputs(ThreadStatus::Idle, false)));
        watch.note_question(thread, QuestionMove::Ended);
        assert!(!watch.observe(thread, true, inputs(ThreadStatus::Idle, false)));
    }

    #[test]
    fn only_the_open_questions_own_result_ends_the_park() {
        let mut watch = PendingChangeWatch::default();
        let thread = Uuid::new_v4();
        watch.note_question(thread, QuestionMove::Asked("toolu_q".into()));
        watch.observe(thread, true, inputs(ThreadStatus::Idle, false));
        watch.note_question(thread, QuestionMove::ResultOf("toolu_earlier".into()));
        assert!(!watch.observe(thread, true, inputs(ThreadStatus::Idle, false)));
        watch.note_question(thread, QuestionMove::ResultOf("toolu_q".into()));
        assert!(watch.observe(thread, true, inputs(ThreadStatus::Idle, false)));
    }

    #[test]
    fn a_question_reads_like_the_gate_predicate() {
        assert_eq!(QuestionMove::of(&agent_idled()), QuestionMove::Ended);
    }

    fn agent_idled() -> ThreadEvent {
        ThreadEvent::CodingAgentIdled {
            has_changes: true,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: None,
            worktree_head_sha: None,
            bg_bash_pending: false,
            turn_end: None,
        }
    }

    #[test]
    fn a_follow_up_on_a_thread_with_a_pending_change_rebuilds_the_frame() {
        let mut watch = PendingChangeWatch::default();
        let thread = Uuid::new_v4();
        watch.observe(thread, true, inputs(ThreadStatus::Idle, false));
        assert!(watch.observe(thread, true, inputs(ThreadStatus::Running, false)));
    }

    #[test]
    fn a_thread_seen_for_the_first_time_rebuilds_the_frame() {
        let mut watch = PendingChangeWatch::default();
        let thread = Uuid::new_v4();
        assert!(watch.observe(thread, true, inputs(ThreadStatus::Idle, false)));
        assert!(!watch.observe(thread, true, inputs(ThreadStatus::Idle, false)));
    }

    #[test]
    fn a_thread_back_in_its_cached_state_after_a_lag_rebuilds_the_frame() {
        let mut watch = PendingChangeWatch::default();
        let thread = Uuid::new_v4();
        watch.observe(thread, true, inputs(ThreadStatus::Running, false));
        watch.forget_all();
        assert!(watch.observe(thread, true, inputs(ThreadStatus::Running, false)));
    }

    #[test]
    fn events_inside_one_state_send_nothing_more() {
        let mut watch = PendingChangeWatch::default();
        let thread = Uuid::new_v4();
        assert!(watch.observe(thread, true, inputs(ThreadStatus::Running, false)));
        assert!(!watch.observe(thread, true, inputs(ThreadStatus::Running, false)));
    }

    #[test]
    fn a_question_a_wait_and_the_settle_each_rebuild_the_frame() {
        let mut watch = PendingChangeWatch::default();
        let thread = Uuid::new_v4();
        watch.observe(thread, true, inputs(ThreadStatus::Running, false));
        assert!(watch.observe(
            thread,
            true,
            inputs(ThreadStatus::WaitingForUserAnswer, false)
        ));
        assert!(watch.observe(thread, true, inputs(ThreadStatus::Idle, true)));
        assert!(watch.observe(thread, true, inputs(ThreadStatus::Idle, false)));
    }

    #[test]
    fn a_thread_without_a_pending_change_never_rebuilds_the_frame() {
        let mut watch = PendingChangeWatch::default();
        let thread = Uuid::new_v4();
        assert!(!watch.observe(thread, false, inputs(ThreadStatus::Running, false)));
        assert!(!watch.observe(thread, false, inputs(ThreadStatus::Idle, false)));
    }

    #[test]
    fn a_resolved_change_forgets_the_thread() {
        let mut watch = PendingChangeWatch::default();
        let thread = Uuid::new_v4();
        watch.observe(thread, true, inputs(ThreadStatus::Running, false));
        watch.observe(thread, false, inputs(ThreadStatus::Running, false));
        assert!(watch.last.is_empty());
    }
}
