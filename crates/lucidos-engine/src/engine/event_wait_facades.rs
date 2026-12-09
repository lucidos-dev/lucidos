//! Thin facade modules over `crate::engine::ports::event_wait` so callers
//! inside `lucidos-engine`, `lucidos-api`, `lucidos-voice`, and
//! `lucidos-landing` keep their module paths without depending on
//! `lucidos-event-wait`.

pub mod question_flushes {
    pub use crate::engine::ports::event_wait::{
        CardAsk, LoopEndsFlushes, QuestionFlushes, MCP_ASK_ID_PREFIX,
    };
}

pub mod expected_wake {
    pub use crate::engine::ports::event_wait::{
        describe_span, record_agent_expected_wake, record_expected_wake, ExpectedWake,
        EXPECT_WAKE_MINUTES_ARG, EXPECT_WAKE_REASON_ARG,
    };
}

pub mod held_deliveries {
    pub use crate::engine::ports::event_wait::{
        anchor_is_child_report, delivery_is_held, held_deliveries,
        resume_note_with_held_deliveries, HeldDeliveries,
    };
}

pub mod cc_question_wait {
    pub use crate::engine::ports::event_wait::{
        AnswerPayload, QuestionWaitHandle as QuestionWaitRegistry,
    };
}

pub mod bash_background {
    pub use crate::engine::ports::event_wait::{
        command_prefix, finalize_drain, truncate_output_tail,
        BackgroundBashHandle as BackgroundBashRegistry, CompletionDelivery, CompletionRecord,
        OutputSnapshot, RunningTaskHandle, TaskCommand, TaskProgress, TaskSpec, TeardownTask,
        UnreadResult, BASH_OUTPUT_MAX_WAIT_SECS,
    };
}

pub mod bash_background_recovery {
    pub use crate::engine::ports::event_wait::{
        abandoned_background_tasks, completion_event, task_start_time, AbandonedTask,
        ENGINE_CRASHED_NOTE, ENGINE_STOPPED_NOTE, REAP_WAIT,
    };
}

pub mod thread_queue {
    pub use crate::engine::ports::event_wait::{
        resolve_message_images, truncate_summary, CapacityPolicy, ExecutableEntry, OverflowPolicy,
        SubmitOutcome, ThreadQueueEntryView, ThreadQueueHandle as ThreadQueue, ThreadQueueKind,
        ThreadQueueRequest, ThreadQueueSnapshot, UserQueueEntry, UserSlotGuard,
        DEFAULT_MAX_CONCURRENT_CHILDREN_PER_THREAD, DEFAULT_MAX_EVENT_TRIGGER_DEPTH,
    };
}

pub mod event_wait {
    pub use crate::engine::ports::event_wait::{
        emit_cancel, expired_waits, is_awaitable_event, live_wait_from_payload,
        wait_delivery_names_any, waits_matching_at, waits_matching_row, AwaitEventOutcome,
        CancelEventWaitOutcome, CancelWaitOutcome, EventWaitView, KeepAliveSwitch, LiveWait,
        LiveWaitsHandle as LiveWaits, MissedEstimate, OwnerTurn, PendingCardPage, PendingChild,
        PendingWait, PendingWake, RegisteredEventWait,
        RememberedRequestsHandle as RememberedRequests, StoppedTask, WaitAgent, WaitReentry,
        WaitReentryRequest, DEADLINE_SWEEP_INTERVAL, MAX_LIVE_WAITS_PER_THREAD, MAX_TIMEOUT_SECS,
    };

    pub mod keep_alive {
        pub use crate::engine::ports::event_wait::{KeepAliveSwitch, WaitAgent};
    }
}

pub mod agent_question {
    #[cfg(any(test, feature = "test-support"))]
    pub use crate::engine::ports::event_wait::aq_test_helpers;
    pub use crate::engine::ports::event_wait::{
        answer_pending_question, answer_pending_question_picked_by, answer_pending_question_placed,
        answer_pending_question_with_event_id, answer_releases_held_messages,
        answered_question_recap, build_hook_answers, card_message, composer_submission,
        emit_superseding_follow_up, emit_watchdog_continuation, is_engine_card,
        lookup_active_question_tool_use_id, lookup_pending_question_tool_use_id,
        lookup_question_channel, parse_answer_images, resolve_pending_question_as_canceled,
        resolve_pending_question_as_superseded, try_lookup_pending_question_tool_use_id,
        with_answer_images, AnswerImages, AnswerResult, CardMessage, QuestionAsker,
        QuestionWalkError, QuestionWalkOutcome, TYPED_REPLY_NOTE,
    };
}
