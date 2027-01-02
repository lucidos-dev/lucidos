mod emit;

pub use lucidos_events::engine::thread_events::{
    affected_trigger, agent_thread_actor, agent_tool_actor, annotate_tool_result, apply,
    auto_compact, aux_capture, billing_provider, change_hold, checkpoint, classify_command_failure,
    classify_tool_failure, composer_submission, device_actor, http_tool_failure, keep_alive_status,
    landing_lane, liveness, main_check, may_delete_note, not_an_engine_turn_idle_sql, notification,
    queue, resolve_thread_id_arg, tool_failure_summary, tree_backfill, with_image_note, AbortCause,
    ActorMode, AgentDraft, AgentParticipant, AgentPauseCause, AgentSignInTarget, AllowScope,
    AnswerKind, ApplyAnswerStatus, ApplyNowOutcome, ArrangedTile, AutomationUnpauseCause,
    BackgroundWaitTiming, CacheKeepAliveNotKeptReason, CacheKeepAliveStatus, CancelCause, CapOdds,
    CapSource, CaptureFormat, CardGrant, CeilingCrossing, CeilingSource, ChangeContent,
    ChildCompletionStatus, CodingAgent, CodingAgentCommand, CodingAgentExit, CodingAgentExitStage,
    CodingAgentKind, CodingAgentMcpServerStatus, ContextCeiling, ContextProducer, ContextPurpose,
    ContextRole, ContextSection, CorrectedMemory, CoveringGrant, Dashboard,
    EmbeddingModelLoadState, EmbeddingModelStatus, EngineReason, EventChannel, EventMeta,
    EventWaitCancelCause, EventWaitOutcome, FireRetry, FormRequestOutcome, FreshSessionReason,
    GrantOffer, HandoffCause, HandoffConsent, HandoffOpening, HandoffRequest, HoldLiftCause,
    IntegratedBranch, LegacyArrangedTile, McpEnablementSource, McpTool, MemoryEntry,
    MemoryRebuildOutcome, MemorySource, MessageOrigin, OfferWithheld, OptionDomainEvent,
    OwnerApproval, PlanApprovalKind, PlanKind, PlanScope, PlannedWake, PluginSetupCause,
    PluginSetupOccasion, ProviderError, ProviderErrorCode, QuestionBatch, QuestionOption,
    RecalledMemory, RecoveredCompose, RemoteStartAsk, RetryOf, RetrySkipReason, ReviewRange,
    SandboxMode, ScriptTriggerRetryOutcome, SessionContinuity, SessionEndReason, SessionReading,
    SessionStart, SpawnVerdict, SubThreadPendingChange, TerminalExitCause, ThreadDirection,
    ThreadEvent, TodoItem, TodoStatus, ToolFailureKind, ToolResultOutcome, TriageProposalEntry,
    TriggerInvocation, TurnEndFacts, TurnEndStatus, UnproposedReason, UnqueueReason,
    VoiceSessionEndReason, WakeBucket, WakeMode, WakeSource, WidgetEmbed, WidgetParams,
    ALL_PURPOSES, AUXILIARY_CAPTURE_SQL, CACHE_KEEP_ALIVE_REASON_KIND, CC_ORIGINATING_EVENT_TYPES,
    CEILING_REENTRY_IDLE_REASON, CHAT_ORIGINATING_EVENT_TYPES, COVERS_THROUGH_SEQUENCE_KEY,
    EVENT_WAIT_REASON_KIND, HANDOFF_FLOOR_TOKENS, HOME_THREAD_TITLE, HUMAN_MESSAGE_SQL,
    JUDGE_FAILURE_NOTICE_TITLE, KEEP_ALIVE_ENDING_EVENT_TYPES, KEEP_ALIVE_IDLE_REASON,
    MAY_DELETE_NOTE, SECRET_READ_NOTE, STANDING_DENY_UNAVAILABLE_NOTE,
    STANDING_DENY_UNAVAILABLE_SECRET_READ_NOTE, START_HOOK_KNOWHOW_KEY,
    TOOL_EVIDENCE_GAP_INSTRUCTION, TURN_FINISHED_EVENT,
    UNPROVEN_WORKSPACE_DESTRUCTION_CONCERN_NOTE, UNPROVEN_WORKSPACE_DESTRUCTION_NOTE,
    UNSAVED_GRANT_NOTE,
};
pub use lucidos_store::engine::thread_events::sanitize_tool_summary;

pub mod input_order;

pub mod permission {
    pub use crate::engine::permission::device_session;
    pub use lucidos_events::engine::thread_events::permission::*;
}

pub use emit::{
    emit_apply_request, emit_apply_request_with_built_in_refused, emit_change_apply_answered,
    emit_change_apply_requested, emit_change_apply_requested_at,
    emit_change_apply_requested_with_batch, emit_continuation_requested_or_log,
    emit_response_aborted, emit_response_canceled, has_terminator_for, ApplyRequestError,
};

#[cfg(test)]
mod guard_tests {
    use super::liveness::LivenessState;

    #[test]
    fn every_liveness_state_has_one_glossary_row() {
        let repo = crate::paths::repo_root().expect("repo root resolves under cargo test");
        let glossary =
            lucidos_store::core::pref_domain::doc_family_text(&repo, "system-knowhow/glossary.md");
        let section = glossary
            .split_once("### Thread liveness\n")
            .unwrap()
            .1
            .split("\n### ")
            .next()
            .unwrap();
        let documented: Vec<_> = section
            .lines()
            .filter_map(|line| {
                line.strip_prefix("| `")?
                    .split_once("` |")
                    .map(|(state, _)| state)
            })
            .collect();
        assert_eq!(documented, LivenessState::ALL.map(LivenessState::as_str));
    }
}
