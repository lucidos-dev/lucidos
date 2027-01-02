mod actor;
pub mod affected_trigger;
mod agent_exit;
pub mod apply;
mod apply_now;
pub mod auto_compact;
pub mod aux_capture;
pub mod billing_provider;
mod capture;
mod cause;
pub mod change_hold;
mod channel;
pub mod checkpoint;
mod coding_agent_kind;
mod context_capture;
mod context_ceiling;
mod dashboard;
mod event;
mod event_impl;
mod id_argument;
pub mod input_order;
pub mod landing_lane;
pub mod liveness;
pub mod main_check;
pub mod tree_backfill;
pub use id_argument::resolve_thread_id_arg;
mod expected_wake;
mod form_request;
mod handoff_request;
pub mod keep_alive_status;
mod mcp;
mod memory;
mod meta;
pub mod notification;
pub mod permission;
mod plan;
mod provider_error;
mod question;
pub mod queue;
mod reaction;
pub use reaction::{valid_reaction, ReactionSide, ReactionTarget, Reactor};
mod session;
mod todo;
mod tool_grant;
mod tool_summary;
mod triage;
mod turn_end_facts;
mod turn_origin;

pub const TURN_FINISHED_EVENT: &str = "ResponseGenerated";

pub use crate::core::coding_agent::CodingAgent;
pub use coding_agent_kind::CodingAgentKind;
pub use context_capture::AUXILIARY_CAPTURE_SQL;
pub use context_capture::{ContextProducer, ContextPurpose, ContextRole, ContextSection};
pub use context_ceiling::{
    CeilingCrossing, CeilingSource, ContextCeiling, SessionReading, HANDOFF_FLOOR_TOKENS,
};
pub use handoff_request::HandoffRequest;
pub use tool_grant::{
    may_delete_note, AllowScope, CardGrant, CoveringGrant, GrantOffer, OfferWithheld,
    JUDGE_FAILURE_NOTICE_TITLE, MAY_DELETE_NOTE, SECRET_READ_NOTE, STANDING_DENY_UNAVAILABLE_NOTE,
    STANDING_DENY_UNAVAILABLE_SECRET_READ_NOTE, UNPROVEN_WORKSPACE_DESTRUCTION_CONCERN_NOTE,
    UNPROVEN_WORKSPACE_DESTRUCTION_NOTE, UNSAVED_GRANT_NOTE,
};
pub use {turn_origin::CC_ORIGINATING_EVENT_TYPES, turn_origin::CHAT_ORIGINATING_EVENT_TYPES};

pub use actor::{
    ActorMode, AgentParticipant, EngineReason, EventWaitOutcome, MessageOrigin, PluginSetupCause,
    PluginSetupOccasion, RemoteStartAsk, SpawnVerdict, ThreadDirection,
    CACHE_KEEP_ALIVE_REASON_KIND, EVENT_WAIT_REASON_KIND,
};
pub use agent_exit::{CodingAgentExit, CodingAgentExitStage};
pub use apply::ApplyAnswerStatus;
pub use apply_now::ApplyNowOutcome;
pub use capture::CaptureFormat;
pub use cause::{
    AbortCause, AgentPauseCause, AutomationUnpauseCause, CancelCause, EventWaitCancelCause,
    HoldLiftCause, UnproposedReason, UnqueueReason,
};
pub use channel::{
    EventChannel, FireRetry, RetryOf, RetrySkipReason, ScriptTriggerRetryOutcome, TriggerInvocation,
};
pub use dashboard::{ArrangedTile, Dashboard, LegacyArrangedTile, WidgetParams};
pub use event::{
    AgentDraft, AgentSignInTarget, BackgroundWaitTiming, CodingAgentCommand,
    CodingAgentMcpServerStatus, RecoveredCompose, TerminalExitCause, ThreadEvent, ToolFailureKind,
    ToolResultOutcome,
};
pub use event_impl::{
    not_an_engine_turn_idle_sql, CEILING_REENTRY_IDLE_REASON, KEEP_ALIVE_ENDING_EVENT_TYPES,
    KEEP_ALIVE_IDLE_REASON,
};
pub use expected_wake::{PlannedWake, WakeBucket, WakeSource};
pub use form_request::FormRequestOutcome;
pub use keep_alive_status::{
    CacheKeepAliveNotKeptReason, CacheKeepAliveStatus, CapOdds, CapSource,
};
pub use mcp::{McpEnablementSource, McpTool};
pub use memory::{
    CorrectedMemory, EmbeddingModelLoadState, EmbeddingModelStatus, MemoryEntry,
    MemoryRebuildOutcome, MemorySource, RecalledMemory,
};
pub use meta::{EventMeta, COVERS_THROUGH_SEQUENCE_KEY, START_HOOK_KNOWHOW_KEY};
pub use plan::{ChangeContent, PlanApprovalKind, PlanKind, PlanScope};
pub use provider_error::{ProviderError, ProviderErrorCode};
pub use question::composer_submission;
pub use question::with_image_note;
pub use question::{
    AnswerKind, OptionDomainEvent, OwnerApproval, QuestionBatch, QuestionOption, WidgetEmbed,
};
pub use session::{
    ChildCompletionStatus, FreshSessionReason, HandoffCause, HandoffConsent, HandoffOpening,
    IntegratedBranch, ReviewRange, SandboxMode, SessionContinuity, SessionEndReason, SessionStart,
    SubThreadPendingChange, VoiceSessionEndReason, WakeMode,
};
pub use todo::{TodoItem, TodoStatus};
pub use tool_summary::{
    annotate_tool_result, classify_command_failure, classify_tool_failure, http_tool_failure,
    tool_failure_summary, MAX_SUMMARY_CHARS, TOOL_EVIDENCE_GAP_INSTRUCTION,
};
pub use triage::TriageProposalEntry;
pub use turn_end_facts::{TurnEndFacts, TurnEndStatus};
pub use {actor::agent_thread_actor, actor::agent_tool_actor, actor::device_actor};

#[cfg(test)]
#[path = "../thread_events_tests/cause_session.rs"]
mod cause_session_tests;
#[cfg(test)]
#[path = "../thread_events_tests/event_meta.rs"]
mod event_meta_tests;
#[cfg(test)]
#[path = "../thread_events_tests/event_payload.rs"]
mod event_payload_tests;
#[cfg(test)]
#[path = "../thread_events_tests/event_type.rs"]
mod event_type_tests;
#[cfg(test)]
#[path = "../thread_events_tests/message_origin.rs"]
mod message_origin_tests;
#[cfg(test)]
#[path = "../thread_events_tests/origin_fields.rs"]
mod origin_fields_tests;
#[cfg(test)]
#[path = "../thread_events_tests/question.rs"]
mod question_tests;
#[cfg(test)]
#[path = "../thread_events_tests/todo.rs"]
mod todo_tests;

#[cfg(test)]
#[path = "../thread_events_tests/variants.rs"]
mod variant_tests;

/// INVARIANT: A human follow-up makes a trigger thread attended. Both projection and
/// recovery bind `$2` from `ActorMode::Human`, including legacy missing modes.
pub const HUMAN_MESSAGE_SQL: &str =
    "event_type = 'MessageReceived' AND COALESCE(payload->>'mode', $2) = $2";

pub const HOME_THREAD_TITLE: &str = "Home";

pub use context_capture::ALL_PURPOSES;
