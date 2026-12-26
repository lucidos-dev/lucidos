use serde::{Deserialize, Serialize};

use crate::engine::thread_events::UnproposedReason;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadType {
    Chat,
    /// INVARIANT: `CodingAgent` serializes as `"claude_code"` to keep the wire format.
    /// Renaming the wire string requires updating DB, frontend, and projections together.
    #[serde(rename = "claude_code")]
    CodingAgent,
}

pub const CODING_AGENT_SOURCE: &str = "coding_agent";
pub const LEGACY_CODING_AGENT_SOURCE: &str = "claude_code";

/// Returns true for persisted coding-agent thread sources, accepting both the
/// canonical `"coding_agent"` value and legacy `"claude_code"` rows during
/// upgrades or from older fixtures.
pub fn is_coding_agent_source(source: &str) -> bool {
    matches!(source, CODING_AGENT_SOURCE | LEGACY_CODING_AGENT_SOURCE)
}

/// Maps the persisted `thread_summaries.source` column to the HTTP/SSE wire
/// `channel` value. Keeps `"claude_code"` on the wire while the frontend and
/// external API clients still speak that token.
pub fn coding_agent_source_wire_channel(source: String) -> String {
    if source == CODING_AGENT_SOURCE {
        LEGACY_CODING_AGENT_SOURCE.to_string()
    } else {
        source
    }
}

impl ThreadType {
    pub fn from_source(source: &str) -> Self {
        if is_coding_agent_source(source) {
            Self::CodingAgent
        } else {
            Self::Chat
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveState {
    Archived,
    Inbox,
}

impl ArchiveState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Archived => "archived",
            Self::Inbox => "inbox",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "inbox" => Self::Inbox,
            _ => Self::Archived,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplaySection {
    Saved,
    OnHold,
    Current,
    Archive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    Idle,
    Running,
    /// INVARIANT: **Nothing writes this any more.** Historical rows keep their meaning.
    /// `ThreadStatus::parse` maps `waiting` here rather than `Idle`, and the variant
    /// stays in `ALL`, the CLI filter, and the generated TS union.
    ///
    /// `AbortCause::status_sql()` used to write `'waiting'` when a pending change existed,
    /// hiding `Paused` / `Failed`. Now `resolveVisualStatus` owns that ranking. See
    /// `docs/plans/2026-08-22-a-restart-verdict-survives-a-pending-change.md`.
    ///
    /// Every settle path writes `STATUS_FROM_PROPOSED_CHANGE` (`'idle'`). Proposed
    /// changes surface via `proposed` change state and `is_blocking` clause 3. For a
    /// loop parked on human input, use `WaitingForUserAnswer`.
    Waiting,
    WaitingForUserAnswer,
    /// INVARIANT: The user's *Switch to new version* interrupted this turn and the
    /// engine will resume it. `AbortCause::status_sql()` sets this only for
    /// `AbortCause::promises_auto_resume()` (`EngineShutdown` with a device actor).
    ///
    /// Nothing failed here. Previously switch teardown wrote `Failed`, showing red dots
    /// on turns about to auto-resume. Unresumed interruptions (crashes, bare shutdowns,
    /// or broken resume promises) stay `Failed` with Continue and needs-attention.
    /// Unlike `WaitingForUserAnswer`, a paused turn is already on its way back.
    ///
    /// Written even when a pending change exists; `resolveVisualStatus` ranks them.
    /// Like `Failed`, this verdict must survive trailing turn events via
    /// `preserving_verdict`, so recovery's `CodingAgentIdled` does not reset it to `Idle`.
    Paused,
    Failed,
}

impl ThreadStatus {
    /// INVARIANT: Every status in human order: idle, the three open-turn states,
    /// then the two verdicts.
    ///
    /// Single source for five surfaces: `threads list` / `count` status filters,
    /// CLI help and error text, the `threads` LLM tool schema, the cross-validation
    /// fixture (`thread_lifecycle_tests::contract`), and the generated TS union.
    ///
    /// **A variant omitted here is omitted from all five.** No test catches that
    /// because every test enumerates this array, and its length is fixed. `as_str`
    /// below is where the compiler stops you, so the reminder repeats there.
    pub const ALL: [Self; 6] = [
        Self::Idle,
        Self::Running,
        Self::Waiting,
        Self::WaitingForUserAnswer,
        Self::Paused,
        Self::Failed,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::WaitingForUserAnswer => "waiting_for_user_answer",
            Self::Paused => "paused",
            Self::Failed => "failed",
        }
    }

    pub fn try_parse(s: &str) -> Option<Self> {
        let normalized = s.trim().to_ascii_lowercase().replace('-', "_");
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == normalized)
    }

    pub fn parse(s: &str) -> Self {
        Self::try_parse(s).unwrap_or(Self::Idle)
    }

    pub const fn sql_literal(self) -> &'static str {
        match self {
            Self::Idle => "'idle'",
            Self::Running => "'running'",
            Self::Waiting => "'waiting'",
            Self::WaitingForUserAnswer => "'waiting_for_user_answer'",
            Self::Paused => "'paused'",
            Self::Failed => "'failed'",
        }
    }
}

impl sqlx::Type<sqlx::Postgres> for ThreadStatus {
    fn type_info() -> sqlx::postgres::PgTypeInfo {
        <&str as sqlx::Type<sqlx::Postgres>>::type_info()
    }

    fn compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
        <&str as sqlx::Type<sqlx::Postgres>>::compatible(ty)
    }
}

impl<'r> sqlx::Decode<'r, sqlx::Postgres> for ThreadStatus {
    fn decode(value: sqlx::postgres::PgValueRef<'r>) -> Result<Self, sqlx::error::BoxDynError> {
        Ok(Self::parse(<&str as sqlx::Decode<sqlx::Postgres>>::decode(
            value,
        )?))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventClass {
    Metadata,
    Start,
    Activity,
    Terminal,
    ActionRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadAction {
    DiscardDraft,
    Discard,
    Apply,
    Hold,
    ApplyWhenSettled,
    Archive,
    Save,
    Unsave,
}

pub fn classify_event(event_type: &str) -> Option<EventClass> {
    Some(match event_type {
        "ThreadTitleGenerated" | "ThreadTitleRenamed" => EventClass::Metadata,
        "ThreadSaved" | "ThreadUnsaved" | "ThreadMovedToFolder" => EventClass::Metadata,
        "TriggerRunInterrupted" | "ScriptTriggerRetryFinished" => EventClass::Metadata,
        "ThreadArchiveRequested" => EventClass::Metadata,
        "ThreadUnarchived" => EventClass::Metadata,
        "ThreadTriageProposed" => EventClass::Metadata,
        "WorkItemDriverTaken"
        | "RootThreadDriverTaken"
        | "WorkItemDriverReleased"
        | "RootThreadDriverReleased"
        | "WorkItemGateEscalated"
        | "RootThreadGateEscalated"
        | "WorkItemWatched"
        | "RootThreadWatched"
        | "WorkItemUnwatched"
        | "RootThreadUnwatched" => EventClass::Metadata,
        "UserOnlyMessagePosted" | "AgentPaused" | "AgentResumed" => EventClass::Metadata,
        "AutomationPaused" | "AutomationUnpaused" | "ThreadHoldPlaced" | "ThreadHoldLifted" => {
            EventClass::Metadata
        }
        "PermissionGranted"
        | "PermissionSpent"
        | "PermissionRestored"
        | "PermissionRevoked"
        | "PermissionRequestPrepared"
        | "QuestionCardPrepared"
        | "CommandJudgeRechecked"
        | "BatchItemRan" => EventClass::Metadata,
        "ThreadReadRequested" | "ThreadReadNotRequested" | "ThreadReplySeen" => {
            EventClass::Metadata
        }
        "ParentWakeRequested" | "ParentWakeNotRequested" => EventClass::Metadata,
        "ChangeApplyRequested" | "ChangeApplyAnswered" | "ApplyNowStarted" | "ApplyNowEnded" => {
            EventClass::Metadata
        }
        "ReactionAdded"
        | "ReactionJoined"
        | "ReactionRemoved"
        | "ReactionWakeFolded"
        | "ReactionContextAttached"
        | "QueuedMessageRemoved" => EventClass::Metadata,
        "MessageHeld" | "HeldMessageReleased" => EventClass::Metadata,
        // INVARIANT: A read acknowledges an input already recorded, so it opens no
        // exchange. One that started a turn after a Stop still sets running:
        // see its row in `status_transitions`.
        "CodingAgentInputRead" => EventClass::Metadata,
        "CodingAgentInputDiscarded" => EventClass::Metadata,
        "ChildReportTakeOffered" => EventClass::Metadata,
        "ChildReportTaken" => EventClass::Metadata,
        "ThreadStarted" | "ThreadDiscarded" | "HomeThreadCreated" => EventClass::Metadata,
        "ImageUploaded" | "HookStartParked" => EventClass::Metadata,
        "MessageReceived" | "TriggerStarted" => EventClass::Start,
        "CodingAgentUserMessageSent" | "PromptInjected" => EventClass::Start,
        "SessionStarted"
        | "ContinuationStarted"
        | "CodingAgentSettingsChanged"
        | "CodingAgentBillingObserved"
        | "ChatSettingsChanged"
        | "ChatTurnSettingsResolved"
        | "CodingAgentCompacted"
        | "CodingAgentModelSubstituted"
        | "CodingAgentAutoCommitFailed"
        | "SuccessorThreadSpawned"
        | "SessionHandedOff"
        | "PlanProposed"
        | "PlanApproved"
        | "PlanStarted"
        | "HandoffCheckpointReached"
        | "SuccessorOfferDeclined"
        | "SuccessorRequested"
        | "ContextCeilingSet"
        | "ContextCeilingReached"
        | "SessionHandoffWithdrawn" => EventClass::Metadata,
        "VoiceSessionStarted" | "VoiceSessionEnded" => EventClass::Metadata,
        // INVARIANT: A spoken reply, for the same reason. The talker authors it mid-call,
        // often while the doer's own turn is still running. Classifying it
        // as a response would settle a turn it has no part in.
        "SpokenReplyGenerated" => EventClass::Metadata,
        // INVARIANT: What the caller said. Metadata, because it starts nothing: the
        // talker decides whether the doer is wanted, and Start here would
        // leave the thread waiting on a turn that never runs.
        "SpokenMessageReceived" => EventClass::Metadata,
        "SideQuestionAsked"
        | "SideQuestionAnswered"
        | "SideQuestionFailed"
        | "SideQuestionDismissed" => EventClass::Metadata,
        "WorkDelegated" => EventClass::Start,
        "MergeConflictDetected" | "MissingHardeningDetected" => EventClass::Start,
        "TextStreamed" | "ThoughtStreamed" | "MemoryRecalled" => EventClass::Activity,
        "ContextCaptured" | "ModelCallFailed" => EventClass::Metadata,
        "ToolCalled" | "ToolResult" => EventClass::Activity,
        "TodoListWritten" => EventClass::Activity,
        "BackgroundBashStarted" | "BackgroundBashCompleted" | "ConfinementRunStarted" => {
            EventClass::Metadata
        }
        "OwnerApprovalRequested" | "OwnerApprovalSpent" => EventClass::Metadata,
        "MachineMadeWorkspaceChanged" => EventClass::Metadata,
        "CommandCheckpointed" | "CommandCheckpointReverted" => EventClass::Metadata,
        "WidgetShown" | "WidgetPinned" | "WidgetUnpinned" | "InlineWidgetSized" => {
            EventClass::Metadata
        }
        "ThreadMcpServerEnabled" | "ThreadMcpServerDisabled" => EventClass::Metadata,
        "HomeBoardArranged" => EventClass::Metadata,
        "CodingAgentTextStreamed"
        | "CodingAgentThoughtStreamed"
        | "CodingAgentToolCalled"
        | "CodingAgentToolResult" => EventClass::Activity,
        "CodingAgentPromptSent" => EventClass::Activity,
        "CredentialRequested" | "McpConsentRequested" => EventClass::Activity,
        // INVARIANT: Form requests arrive inside the turn that asked, like the tool step
        // they follow. The resolution usually lands after the turn ended, so it
        // is Metadata: an answered form must not read as the thread working.
        "PluginInstallRequested"
        | "PluginUninstallRequested"
        | "EmailConfirmRequested"
        | "OAuthAuthorizationRequested" => EventClass::Activity,
        "CodingAgentCommandReceived"
        | "CodingAgentCommandAnswered"
        | "CodingAgentMcpStatusesReported" => EventClass::Metadata,
        "AgentSignInNeeded" | "AgentSignInRequested" | "FormRequestResolved" => {
            EventClass::Metadata
        }
        "TerminalOpened" | "TerminalExited" | "TerminalCommandSuggested" => EventClass::Metadata,
        "UserQuestionQueued" => EventClass::Metadata,
        "ResponseGenerated" | "ResponseCanceled" | "ResponseAborted" => EventClass::Terminal,
        "SessionEnded" | "ThreadArchived" | "TriggerCompleted" => EventClass::Terminal,
        "ChangeApplied" | "ChangeDiscarded" | "ChangeReverted" | "ChangeApplyFailed" => {
            EventClass::Terminal
        }
        "ResponseFailed"
        | "CodingAgentIdled"
        | "ChangeProposed"
        | "UserQuestionAsked"
        | "CodingAgentPermissionRequest"
        | "CommandPermissionRequested"
        | "McpPermissionRequested" => EventClass::ActionRequired,
        "ContinuationRequested" => EventClass::Start,
        // INVARIANT: UserQuestionAnswered is a step inside the same exchange as the
        // question — Activity, not Start. The status transition still moves
        // to Running so the resumed CC turn shows as in-progress.
        "UserQuestionAnswered"
        | "CodingAgentPermissionResolved"
        | "CommandPermissionResolved"
        | "McpPermissionResolved" => EventClass::Activity,
        "WorktreeCleaned" => EventClass::Metadata,
        "ChangeHardened"
        | "ChangeSummarized"
        | "ChangeSetAside"
        | "ChangeBroughtBack"
        | "ChangeWithdrawn"
        | "ProposalWithheld"
        | "IntegrationCheckStarted"
        | "IntegrationReadyRecorded"
        | "ChangeQueued"
        | "ChangeHandoffStarted"
        | "ChangeUnqueued"
        | "MergeResolutionStarted"
        | "MergeResolutionCleared" => EventClass::Metadata,
        "ChildThreadCompleted" => EventClass::Start,
        "ChildThreadStopped" => EventClass::Metadata,
        "ChildReportFiled" => EventClass::Metadata,
        "ChildThreadDetached" => EventClass::Metadata,
        "ContextDismissed" | "ContextKeptOpen" => EventClass::Metadata,
        "WorkingUnderstandingWritten" => EventClass::Metadata,
        // INVARIANT: Engine-internal Flash enrichment of a prior MessageReceived's
        // attached images. That MessageReceived already moved the thread to Running.
        // This derived fact arrives later and must not disturb section or status state.
        "ImageDescribed" => EventClass::Metadata,
        "ConversationSummarized" => EventClass::Metadata,
        // INVARIANT: Event-wait lifecycle. Registration is Activity, not ActionRequired,
        // because the system delivers the event rather than the user. The three
        // resolutions are Activity like `UserQuestionAnswered`: none starts fresh work.
        // Delivery and expiry resume the parked turn; `PromptInjected` is the Start
        // event that opens the woken turn. Cancel resumes nothing.
        //
        // This class drives section and status machinery, not transcript grouping.
        // The frontend opens an exchange for `user_stop` cancels (`isExchangeStartEvent`)
        // so the user sees their action. Activity is still right because stop starts no work.
        "EventWaitStarted" | "EventWaitDelivered" | "EventWaitExpired" | "EventWaitCanceled" => {
            EventClass::Activity
        }
        "CacheKeepAliveStatusChanged" | "EventWaitTimingUpdated" => EventClass::Metadata,
        "CacheKeepAliveTurnedOff" | "CacheKeepAliveTurnedOn" => EventClass::Metadata,
        "WakeExpected" => EventClass::Metadata,
        _ => return None,
    })
}

pub fn all_persisted_event_types() -> Vec<&'static str> {
    vec![
        "MessageReceived",
        "ReactionAdded",
        "ReactionJoined",
        "ReactionRemoved",
        "ReactionWakeFolded",
        "ReactionContextAttached",
        "QueuedMessageRemoved",
        "MessageHeld",
        "HeldMessageReleased",
        "TextStreamed",
        "ThoughtStreamed",
        "ContextCaptured",
        "ModelCallFailed",
        "MemoryRecalled",
        "ToolCalled",
        "ToolResult",
        "TodoListWritten",
        "WorkingUnderstandingWritten",
        "ResponseGenerated",
        "ResponseCanceled",
        "ResponseAborted",
        "ResponseFailed",
        "SessionStarted",
        "ContinuationStarted",
        "SessionEnded",
        "CodingAgentTextStreamed",
        "CodingAgentThoughtStreamed",
        "CodingAgentToolCalled",
        "CodingAgentToolResult",
        "CodingAgentUserMessageSent",
        "CodingAgentPromptSent",
        "CodingAgentInputRead",
        "CodingAgentInputDiscarded",
        "ChildReportTakeOffered",
        "ChildReportTaken",
        "CodingAgentIdled",
        "ContinuationRequested",
        "MissingHardeningDetected",
        "ThreadTitleGenerated",
        "ThreadTitleRenamed",
        "ThreadSaved",
        "ThreadUnsaved",
        "ThreadMovedToFolder",
        "ThreadArchived",
        "ThreadArchiveRequested",
        "ThreadUnarchived",
        "ThreadReadRequested",
        "ThreadReadNotRequested",
        "ParentWakeRequested",
        "ParentWakeNotRequested",
        "ApplyNowStarted",
        "ChangeApplyRequested",
        "ChangeApplyAnswered",
        "ApplyNowEnded",
        "ThreadReplySeen",
        "ThreadTriageProposed",
        "RootThreadDriverTaken",
        "RootThreadDriverReleased",
        "RootThreadGateEscalated",
        "RootThreadWatched",
        "RootThreadUnwatched",
        "UserOnlyMessagePosted",
        "AgentPaused",
        "AgentResumed",
        "AutomationPaused",
        "AutomationUnpaused",
        "ThreadHoldPlaced",
        "ThreadHoldLifted",
        "PermissionGranted",
        "PermissionSpent",
        "PermissionRestored",
        "PermissionRevoked",
        "PermissionRequestPrepared",
        "QuestionCardPrepared",
        "CommandJudgeRechecked",
        "BatchItemRan",
        "ThreadStarted",
        "ThreadDiscarded",
        "HomeThreadCreated",
        "ImageUploaded",
        "HookStartParked",
        "TriggerStarted",
        "TriggerRunInterrupted",
        "ScriptTriggerRetryFinished",
        "TriggerCompleted",
        "ChangeProposed",
        "ChangeApplied",
        "ChangeDiscarded",
        "ChangeReverted",
        "ChangeSetAside",
        "ChangeBroughtBack",
        "ChangeWithdrawn",
        "ProposalWithheld",
        "IntegrationCheckStarted",
        "IntegrationReadyRecorded",
        "ChangeQueued",
        "ChangeHandoffStarted",
        "ChangeUnqueued",
        "ChangeApplyFailed",
        "ChangeHardened",
        "ChangeSummarized",
        "MergeConflictDetected",
        "MergeResolutionStarted",
        "MergeResolutionCleared",
        "PromptInjected",
        "CredentialRequested",
        "PluginInstallRequested",
        "PluginUninstallRequested",
        "EmailConfirmRequested",
        "CodingAgentCommandReceived",
        "CodingAgentCommandAnswered",
        "CodingAgentMcpStatusesReported",
        "AgentSignInNeeded",
        "TerminalOpened",
        "TerminalExited",
        "TerminalCommandSuggested",
        "AgentSignInRequested",
        "OAuthAuthorizationRequested",
        "FormRequestResolved",
        "McpConsentRequested",
        "CodingAgentSettingsChanged",
        "CodingAgentBillingObserved",
        "ChatSettingsChanged",
        "ChatTurnSettingsResolved",
        "CodingAgentCompacted",
        "CodingAgentModelSubstituted",
        "CodingAgentAutoCommitFailed",
        "SuccessorThreadSpawned",
        "SessionHandedOff",
        "PlanStarted",
        "PlanProposed",
        "PlanApproved",
        "HandoffCheckpointReached",
        "SuccessorOfferDeclined",
        "SuccessorRequested",
        "ContextCeilingSet",
        "ContextCeilingReached",
        "SessionHandoffWithdrawn",
        "UserQuestionAsked",
        "UserQuestionQueued",
        "UserQuestionAnswered",
        "CodingAgentPermissionRequest",
        "CodingAgentPermissionResolved",
        "CommandPermissionRequested",
        "CommandPermissionResolved",
        "McpPermissionRequested",
        "McpPermissionResolved",
        "WorktreeCleaned",
        "ChildThreadCompleted",
        "ChildReportFiled",
        "ChildThreadStopped",
        "ChildThreadDetached",
        "ContextDismissed",
        "ContextKeptOpen",
        "BackgroundBashStarted",
        "BackgroundBashCompleted",
        "ConfinementRunStarted",
        "OwnerApprovalRequested",
        "OwnerApprovalSpent",
        "MachineMadeWorkspaceChanged",
        "ImageDescribed",
        // INVARIANT: The cached older-turn summary. Persisted because the event IS the
        // cache: there is no table, and a later turn rebuilds it from here.
        "ConversationSummarized",
        "CommandCheckpointed",
        "CommandCheckpointReverted",
        // INVARIANT: Event-wait lifecycle. Persisted because the wait IS the event: there
        // is no table, and the dispatcher's live set is rebuilt from these.
        "EventWaitStarted",
        "EventWaitTimingUpdated",
        "EventWaitDelivered",
        "EventWaitExpired",
        "EventWaitCanceled",
        // INVARIANT: The keep-alive status and the per-thread switch. Persisted because
        // their columns project from them.
        "CacheKeepAliveStatusChanged",
        "CacheKeepAliveTurnedOff",
        "CacheKeepAliveTurnedOn",
        "WakeExpected",
        // INVARIANT: Voice-session lifecycle. Persisted because the pair IS the record:
        // there is no session table, and the boot sweep finds an unpaired
        // start by reading these back.
        "VoiceSessionStarted",
        "VoiceSessionEnded",
        // INVARIANT: What the caller actually heard. Persisted because the audio is not,
        // so this text is the only record of a spoken turn.
        "SpokenReplyGenerated",
        // INVARIANT: The other half of a call's transcript: an utterance the talker
        // answered alone, and the talker's own request for the doer. Persisted
        // for the same reason, since neither has a row anywhere else.
        "SpokenMessageReceived",
        "WorkDelegated",
        "SideQuestionAsked",
        "SideQuestionAnswered",
        "SideQuestionFailed",
        "SideQuestionDismissed",
        "WidgetShown",
        "WidgetPinned",
        "WidgetUnpinned",
        "InlineWidgetSized",
        "ThreadMcpServerEnabled",
        "ThreadMcpServerDisabled",
        "HomeBoardArranged",
    ]
}

pub const CHAT_LEGAL_SECTIONS: &[ArchiveState] = &[ArchiveState::Archived, ArchiveState::Inbox];
pub const CC_LEGAL_SECTIONS: &[ArchiveState] = &[ArchiveState::Archived, ArchiveState::Inbox];

pub fn is_section_legal(thread_type: ThreadType, section: ArchiveState) -> bool {
    match thread_type {
        ThreadType::Chat => CHAT_LEGAL_SECTIONS.contains(&section),
        ThreadType::CodingAgent => CC_LEGAL_SECTIONS.contains(&section),
    }
}

#[derive(Debug, Clone)]
pub struct LifecycleViolation {
    pub event_type: String,
    pub thread_type: ThreadType,
    pub current_section: ArchiveState,
    pub reason: String,
}

impl std::fmt::Display for LifecycleViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Thread lifecycle violation: '{}' is not valid for {:?} threads (section: {:?}). {}",
            self.event_type, self.thread_type, self.current_section, self.reason
        )
    }
}

impl std::error::Error for LifecycleViolation {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionResult {
    pub new_section: Option<ArchiveState>,
}

pub fn resolve_transition(
    event_type: &str,
    thread_type: ThreadType,
    current_section: ArchiveState,
    is_unattended: bool,
) -> Result<TransitionResult, LifecycleViolation> {
    let no_change = Ok(TransitionResult { new_section: None });
    let to_inbox = Ok(TransitionResult {
        new_section: Some(ArchiveState::Inbox),
    });
    let to_archived = Ok(TransitionResult {
        new_section: Some(ArchiveState::Archived),
    });
    let violation = |reason: &str| {
        Err(LifecycleViolation {
            event_type: event_type.to_string(),
            thread_type,
            current_section,
            reason: reason.to_string(),
        })
    };

    let result = match event_type {
        "ResponseGenerated" => match thread_type {
            ThreadType::Chat => to_inbox,
            ThreadType::CodingAgent => no_change,
        },
        "CodingAgentIdled" => match thread_type {
            ThreadType::CodingAgent => to_inbox,
            ThreadType::Chat => violation("CodingAgentIdled is CC-only"),
        },
        "ChangeApplied" | "ChangeDiscarded" => no_change,
        "ThreadArchived" => to_archived,
        "ThreadSaved" => to_inbox,
        "ThreadUnarchived" => to_inbox,
        "ContextCeilingSet" => no_change,
        "SessionStarted"
        | "SessionEnded"
        | "CodingAgentTextStreamed"
        | "CodingAgentThoughtStreamed"
        | "CodingAgentToolCalled"
        | "CodingAgentToolResult"
        | "CodingAgentUserMessageSent"
        | "CodingAgentPromptSent"
        | "CodingAgentInputRead"
        | "CodingAgentInputDiscarded"
        | "ChildReportTakeOffered"
        | "ChildReportTaken"
        | "MissingHardeningDetected"
        | "CodingAgentAutoCommitFailed"
        | "CodingAgentSettingsChanged"
        | "CodingAgentBillingObserved"
        | "CodingAgentCompacted"
        | "CodingAgentModelSubstituted"
        | "SuccessorThreadSpawned"
        | "SessionHandedOff"
        | "PlanProposed"
        | "PlanApproved"
        | "PlanStarted"
        | "HandoffCheckpointReached"
        | "SuccessorOfferDeclined"
        | "SuccessorRequested"
        | "ContextCeilingReached"
        | "SessionHandoffWithdrawn"
        | "ContinuationRequested" => match thread_type {
            ThreadType::CodingAgent => no_change,
            ThreadType::Chat => violation("coding-agent-specific event on Chat thread"),
        },
        // INVARIANT: User-attended terminals surface the thread in REVIEW so the user can
        // save or archive it. Without this, a cancel/abort on an already-
        // archived thread leaves it actionless: `available_thread_actions`
        // returns no close actions when stored_section != Inbox.
        "ResponseAborted" | "ResponseFailed" | "ResponseCanceled" => to_inbox,
        "TriggerRunInterrupted" => to_inbox,
        "ChangeProposed" => match thread_type {
            ThreadType::CodingAgent => to_inbox,
            ThreadType::Chat => violation("ChangeProposed is coding-agent-only"),
        },
        "ChangeBroughtBack" => match thread_type {
            ThreadType::CodingAgent => to_inbox,
            ThreadType::Chat => violation("ChangeBroughtBack is coding-agent-only"),
        },
        "ChangeWithdrawn" => match thread_type {
            ThreadType::CodingAgent => to_inbox,
            ThreadType::Chat => violation("ChangeWithdrawn is coding-agent-only"),
        },
        "IntegrationCheckStarted" | "IntegrationReadyRecorded" => match thread_type {
            ThreadType::CodingAgent => no_change,
            ThreadType::Chat => violation("integration checks are coding-agent-only"),
        },
        "ProposalWithheld" => match thread_type {
            ThreadType::CodingAgent => no_change,
            ThreadType::Chat => violation("ProposalWithheld is coding-agent-only"),
        },
        "ChangeQueued" | "ChangeHandoffStarted" | "ChangeUnqueued" => match thread_type {
            ThreadType::CodingAgent => no_change,
            ThreadType::Chat => violation("the landing lane is coding-agent-only"),
        },
        "UserQuestionAsked" => to_inbox,
        "UserQuestionAnswered" => no_change,
        "CodingAgentPermissionRequest" => match thread_type {
            ThreadType::CodingAgent => to_inbox,
            ThreadType::Chat => violation("CodingAgentPermissionRequest is CC-only"),
        },
        "CodingAgentPermissionResolved" => match thread_type {
            ThreadType::CodingAgent => no_change,
            ThreadType::Chat => violation("CodingAgentPermissionResolved is CC-only"),
        },
        "CommandPermissionRequested" => match thread_type {
            ThreadType::Chat => to_inbox,
            ThreadType::CodingAgent => violation("CommandPermissionRequested is chat-only"),
        },
        "CommandPermissionResolved" => match thread_type {
            ThreadType::Chat => no_change,
            ThreadType::CodingAgent => violation("CommandPermissionResolved is chat-only"),
        },
        "McpPermissionRequested" => match thread_type {
            ThreadType::Chat => to_inbox,
            ThreadType::CodingAgent => violation("McpPermissionRequested is chat-only"),
        },
        "McpPermissionResolved" => match thread_type {
            ThreadType::Chat => no_change,
            ThreadType::CodingAgent => violation("McpPermissionResolved is chat-only"),
        },
        "ChatSettingsChanged" | "ChatTurnSettingsResolved" => match thread_type {
            ThreadType::Chat => no_change,
            ThreadType::CodingAgent => violation("Chat settings events are chat-only"),
        },
        "MessageReceived"
        | "ReactionAdded"
        | "ReactionJoined"
        | "ReactionRemoved"
        | "ReactionWakeFolded"
        | "ReactionContextAttached"
        | "QueuedMessageRemoved"
        | "MessageHeld"
        | "HeldMessageReleased"
        | "TextStreamed"
        | "ThoughtStreamed"
        | "ContextCaptured"
        | "ModelCallFailed"
        | "MemoryRecalled"
        | "ToolCalled"
        | "ToolResult"
        | "TodoListWritten"
        | "WorkingUnderstandingWritten"
        | "ContinuationStarted"
        | "ThreadTitleGenerated"
        | "ThreadTitleRenamed"
        | "ThreadUnsaved"
        | "ThreadMovedToFolder"
        | "ThreadArchiveRequested"
        | "ThreadReadRequested"
        | "ThreadReadNotRequested"
        | "ParentWakeRequested"
        | "ParentWakeNotRequested"
        | "ApplyNowStarted"
        | "ChangeApplyRequested"
        | "ChangeApplyAnswered"
        | "ApplyNowEnded"
        | "ThreadReplySeen"
        | "ThreadTriageProposed"
        | "WorkItemDriverTaken"
        | "RootThreadDriverTaken"
        | "WorkItemDriverReleased"
        | "RootThreadDriverReleased"
        | "WorkItemGateEscalated"
        | "RootThreadGateEscalated"
        | "WorkItemWatched"
        | "RootThreadWatched"
        | "WorkItemUnwatched"
        | "RootThreadUnwatched"
        | "UserOnlyMessagePosted"
        | "AgentPaused"
        | "AgentResumed"
        | "AutomationPaused"
        | "AutomationUnpaused"
        | "ThreadHoldPlaced"
        | "ThreadHoldLifted"
        | "PermissionGranted"
        | "PermissionSpent"
        | "PermissionRestored"
        | "PermissionRevoked"
        | "PermissionRequestPrepared"
        | "QuestionCardPrepared"
        | "CommandJudgeRechecked"
        | "BatchItemRan"
        | "TriggerStarted"
        | "TriggerCompleted"
        | "ChangeReverted"
        | "ChangeSetAside"
        | "ChangeApplyFailed"
        | "ChangeHardened"
        | "ChangeSummarized"
        | "MergeConflictDetected"
        | "MergeResolutionStarted"
        | "MergeResolutionCleared"
        | "PromptInjected"
        | "CredentialRequested"
        | "PluginInstallRequested"
        | "PluginUninstallRequested"
        | "EmailConfirmRequested"
        | "OAuthAuthorizationRequested"
        | "CodingAgentCommandReceived"
        | "CodingAgentCommandAnswered"
        | "CodingAgentMcpStatusesReported"
        | "AgentSignInNeeded"
        | "TerminalOpened"
        | "TerminalExited"
        | "TerminalCommandSuggested"
        | "AgentSignInRequested"
        // INVARIANT: A form request resolves whenever the user answers, often long after
        // the turn, and in whatever section the thread sits by then.
        | "FormRequestResolved"
        | "UserQuestionQueued"
        | "McpConsentRequested"
        | "ThreadStarted"
        | "ThreadDiscarded"
        | "HomeThreadCreated"
        | "ImageUploaded"
        | "HookStartParked"
        | "WorktreeCleaned"
        // INVARIANT: Phase 4 fan-in events — typed callback emitted onto the parent
        // when a child thread completes, plus the two curation records: the
        // retired `dismiss_from_context` tool's, and the one a `[KEEP OPEN]`
        // heading in the working understanding produces. No
        // section transition here:
        // the parent's section was already moved by the child completion's
        // other side effects. Without this entry, the bus rejects the typed
        // emit and the wake-text path becomes a phantom-event reference (the
        // C2 bug).
        //
        // A completion that wakes its parent DOES move the status to
        // `running`. The parent's exchange then opens the way a user
        // message's does, rather than reading "Done" through the turn setup.
        // That write is `update_parent_after_child_terminal` in
        // `event_bus/parent_callback.rs`, under the same `should_callback`
        // gate that decides a card is owed. It is absent from
        // `status_transitions()` on purpose: that table mirrors
        // `update_thread_projection`, and this write is not in it.
        | "ChildThreadCompleted"
        | "ChildThreadStopped"
        | "ChildReportFiled"
        | "ChildThreadDetached"
        | "ContextDismissed"
        | "ContextKeptOpen"
        | "BackgroundBashStarted"
        | "BackgroundBashCompleted"
        | "ConfinementRunStarted"
        | "OwnerApprovalRequested"
        | "OwnerApprovalSpent"
        | "MachineMadeWorkspaceChanged"
        | "ImageDescribed"
        | "ConversationSummarized"
        | "CommandCheckpointed"
        | "CommandCheckpointReverted"
        | "EventWaitStarted"
        | "EventWaitTimingUpdated"
        | "EventWaitDelivered"
        | "EventWaitExpired"
        | "EventWaitCanceled"
        // INVARIANT: The keep-alive status reports what the engine does while the thread
        // waits. It moves nothing.
        | "CacheKeepAliveStatusChanged"
        | "CacheKeepAliveTurnedOff"
        | "CacheKeepAliveTurnedOn"
        | "WakeExpected"
        | "VoiceSessionStarted"
        | "VoiceSessionEnded"
        | "SpokenReplyGenerated"
        | "SpokenMessageReceived"
        | "WorkDelegated"
        | "SideQuestionAsked"
        | "SideQuestionAnswered"
        | "SideQuestionFailed"
        | "SideQuestionDismissed"
        | "ScriptTriggerRetryFinished"
        | "WidgetShown"
        | "WidgetPinned"
        | "WidgetUnpinned"
        | "InlineWidgetSized"
        | "ThreadMcpServerEnabled"
        | "ThreadMcpServerDisabled" => no_change,
        | "HomeBoardArranged" => no_change,
        _ => violation("Unknown event type"),
    }?;

    if is_unattended
        && thread_type != ThreadType::CodingAgent
        && result.new_section == Some(ArchiveState::Inbox)
        && !WAITING_FOR_USER_ANSWER_EVENTS.contains(&event_type)
        && event_type != "ThreadUnarchived"
        && event_type != "TriggerRunInterrupted"
    {
        return Ok(TransitionResult {
            new_section: Some(ArchiveState::Archived),
        });
    }

    Ok(result)
}

pub fn is_retention_legal(archive_state: ArchiveState, is_saved: bool) -> bool {
    !is_saved || archive_state == ArchiveState::Inbox
}

pub fn display_section(
    stored: ArchiveState,
    status: ThreadStatus,
    is_saved: bool,
    has_active_children: bool,
    has_pending_changes: bool,
    has_attention_descendants: bool,
    is_held: bool,
) -> DisplaySection {
    if is_saved {
        return DisplaySection::Saved;
    }
    if is_held {
        return DisplaySection::OnHold;
    }
    let demands_surface = status == ThreadStatus::Running
        || has_active_children
        || has_pending_changes
        || has_attention_descendants;
    if stored == ArchiveState::Archived && !demands_surface {
        return DisplaySection::Archive;
    }
    DisplaySection::Current
}

pub fn awaits_owner_answer(status: ThreadStatus, is_held: bool) -> bool {
    status == ThreadStatus::WaitingForUserAnswer && !is_held
}

/// SQL mirror of [`awaits_owner_answer`] against a `thread_summaries` row.
pub fn awaits_owner_answer_sql(alias: &str) -> String {
    let prefix = if alias.is_empty() {
        String::new()
    } else {
        format!("{alias}.")
    };
    format!(
        "({prefix}status = {} AND {prefix}hold IS NULL)",
        ThreadStatus::WaitingForUserAnswer.sql_literal()
    )
}

/// INVARIANT: A thread blocks iff archiving its ancestor would strand active work.
///
/// 1. Running or WaitingForUserAnswer always blocks, regardless of `archive_state`.
///    An *event wait* does not hold the turn, so an idle waiting thread does not block.
///    Archiving cancels its subscription via `EventWaitCancelCause::ThreadArchived`.
/// 2. Otherwise, `archive_state == Archived` does not block.
/// 3. An idle in-workspace CodingAgent thread with pending changes blocks until
///    Apply or Discard. External-repo CC swaps `[Discard, Apply]` for `[Archive]`
///    in `WaitingBanner.tsx` because Apply cannot merge outside the workspace.
///    The cascade handler emits `ChangeApplied` before `ThreadArchived` so rows close cleanly.
///
/// Source of truth for `descendants_block_archive` in `thread_summaries`.
/// Keep SQL mirrors in sync:
/// - `event_bus_projection_propagation.rs::BLOCKING_DESCENDANT_FILTER`
/// - `20260518132821_blocking_count_running_overrides_archived.sql` (new backfills must
///   inline the same WHERE clause).
pub fn is_blocking(
    thread_type: ThreadType,
    status: ThreadStatus,
    archive_state: ArchiveState,
    has_pending_changes: bool,
    is_external_repo: bool,
) -> bool {
    own_blocker(
        thread_type,
        status,
        archive_state,
        if has_pending_changes {
            ChangeWork::Proposed
        } else {
            ChangeWork::None
        },
        is_external_repo,
    )
    .is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeStateKind {
    None,
    Unproposed,
    Proposed,
}

impl ChangeStateKind {
    pub const ALL: [Self; 3] = [Self::None, Self::Unproposed, Self::Proposed];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Unproposed => "unproposed",
            Self::Proposed => "proposed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == value)
    }
}

impl sqlx::Type<sqlx::Postgres> for ChangeStateKind {
    fn type_info() -> sqlx::postgres::PgTypeInfo {
        <&str as sqlx::Type<sqlx::Postgres>>::type_info()
    }

    fn compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
        <&str as sqlx::Type<sqlx::Postgres>>::compatible(ty)
    }
}

impl<'r> sqlx::Decode<'r, sqlx::Postgres> for ChangeStateKind {
    fn decode(value: sqlx::postgres::PgValueRef<'r>) -> Result<Self, sqlx::error::BoxDynError> {
        let raw = <&str as sqlx::Decode<sqlx::Postgres>>::decode(value)?;
        Self::parse(raw).ok_or_else(|| format!("unknown change state {raw:?}").into())
    }
}

impl sqlx::Encode<'_, sqlx::Postgres> for ChangeStateKind {
    fn encode_by_ref(
        &self,
        buf: &mut sqlx::postgres::PgArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        <&str as sqlx::Encode<sqlx::Postgres>>::encode_by_ref(&self.as_str(), buf)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CodingAgentChangeState {
    None,
    Unproposed { reason: Option<UnproposedReason> },
    Proposed { requires_restart: bool },
}

impl CodingAgentChangeState {
    pub fn kind(self) -> ChangeStateKind {
        match self {
            Self::None => ChangeStateKind::None,
            Self::Unproposed { .. } => ChangeStateKind::Unproposed,
            Self::Proposed { .. } => ChangeStateKind::Proposed,
        }
    }

    pub fn is_proposed(self) -> bool {
        self.kind() == ChangeStateKind::Proposed
    }

    /// INVARIANT: From the three `thread_summaries` columns. Their `CHECK` constraints
    /// admit only legal rows, so an unreadable kind reads as unproposed work:
    /// the direction that never hides a branch's commits.
    pub fn from_columns(kind: &str, reason: Option<&str>, requires_restart: bool) -> Self {
        match ChangeStateKind::parse(kind) {
            Some(ChangeStateKind::None) => Self::None,
            Some(ChangeStateKind::Proposed) => Self::Proposed { requires_restart },
            Some(ChangeStateKind::Unproposed) => Self::Unproposed {
                reason: reason.and_then(UnproposedReason::parse),
            },
            None => {
                crate::warn_legacy!("[ThreadLifecycle] Unknown coding_agent_change_state {kind:?}");
                Self::Unproposed { reason: None }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeWork {
    None,
    Proposed,
    Held,
}

impl ChangeWork {
    pub const ALL: [Self; 3] = [Self::None, Self::Proposed, Self::Held];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Proposed => "proposed",
            Self::Held => "held",
        }
    }

    pub fn of(change: ChangeStateKind, holds_live_wait: bool) -> Self {
        match change {
            ChangeStateKind::Proposed => Self::Proposed,
            ChangeStateKind::Unproposed if holds_live_wait => Self::Held,
            _ => Self::None,
        }
    }
}

/// INVARIANT: Which of `is_blocking`'s clauses holds for one thread. Declaration order is
/// priority, so `min()` over a family picks the reason to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OwnBlocker {
    Running,
    Question,
    PendingChange,
    HeldProposal,
}

impl OwnBlocker {
    pub const ALL: [Self; 4] = [
        Self::Running,
        Self::Question,
        Self::PendingChange,
        Self::HeldProposal,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Question => "question",
            Self::PendingChange => "pending_change",
            Self::HeldProposal => "held_proposal",
        }
    }
}

pub fn own_blocker(
    thread_type: ThreadType,
    status: ThreadStatus,
    archive_state: ArchiveState,
    change: ChangeWork,
    is_external_repo: bool,
) -> Option<OwnBlocker> {
    match status {
        ThreadStatus::Running => return Some(OwnBlocker::Running),
        ThreadStatus::WaitingForUserAnswer => return Some(OwnBlocker::Question),
        _ => {}
    }
    if archive_state == ArchiveState::Archived
        || thread_type != ThreadType::CodingAgent
        || is_external_repo
    {
        return None;
    }
    match change {
        ChangeWork::None => None,
        ChangeWork::Proposed => Some(OwnBlocker::PendingChange),
        ChangeWork::Held => Some(OwnBlocker::HeldProposal),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocker {
    None,
    Home,
    Running,
    Question,
    PendingChange,
    HeldProposal,
    DescendantRunning,
    DescendantQuestion,
    DescendantPendingChange,
    DescendantHeldProposal,
}

impl Blocker {
    pub const ALL: [Self; 10] = [
        Self::None,
        Self::Home,
        Self::Running,
        Self::Question,
        Self::PendingChange,
        Self::HeldProposal,
        Self::DescendantRunning,
        Self::DescendantQuestion,
        Self::DescendantPendingChange,
        Self::DescendantHeldProposal,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Home => "home",
            Self::Running => "running",
            Self::Question => "question",
            Self::PendingChange => "pending_change",
            Self::HeldProposal => "held_proposal",
            Self::DescendantRunning => "descendant_running",
            Self::DescendantQuestion => "descendant_question",
            Self::DescendantPendingChange => "descendant_pending_change",
            Self::DescendantHeldProposal => "descendant_held_proposal",
        }
    }
}

pub fn action_blocker(
    own: Option<OwnBlocker>,
    is_home: bool,
    descendant: Option<OwnBlocker>,
) -> Blocker {
    if is_home {
        return Blocker::Home;
    }
    match (own, descendant) {
        (Some(OwnBlocker::Running), _) => Blocker::Running,
        (Some(OwnBlocker::Question), _) => Blocker::Question,
        (Some(OwnBlocker::PendingChange), _) => Blocker::PendingChange,
        (Some(OwnBlocker::HeldProposal), _) => Blocker::HeldProposal,
        (None, Some(OwnBlocker::Running)) => Blocker::DescendantRunning,
        (None, Some(OwnBlocker::Question)) => Blocker::DescendantQuestion,
        (None, Some(OwnBlocker::PendingChange)) => Blocker::DescendantPendingChange,
        (None, Some(OwnBlocker::HeldProposal)) => Blocker::DescendantHeldProposal,
        (None, None) => Blocker::None,
    }
}

pub fn check_archive_allowed(
    thread_type: ThreadType,
    current_section: ArchiveState,
    status: ThreadStatus,
    is_home: bool,
) -> Result<(), LifecycleViolation> {
    let reason = if is_home {
        "the home thread is never archived"
    } else if status == ThreadStatus::WaitingForUserAnswer {
        "the thread is waiting on the user; answer or stop it first"
    } else {
        return Ok(());
    };
    Err(LifecycleViolation {
        event_type: "ThreadArchived".to_string(),
        thread_type,
        current_section,
        reason: reason.to_string(),
    })
}

pub fn check_title_generated_allowed(
    thread_type: ThreadType,
    current_section: ArchiveState,
    is_home: bool,
) -> Result<(), LifecycleViolation> {
    if !is_home {
        return Ok(());
    }
    Err(LifecycleViolation {
        event_type: "ThreadTitleGenerated".to_string(),
        thread_type,
        current_section,
        reason: "the home thread is named only by the user".to_string(),
    })
}

pub fn is_attention_needing(
    thread_type: ThreadType,
    status: ThreadStatus,
    archive_state: ArchiveState,
    has_pending_changes: bool,
    is_external_repo: bool,
    is_stopped_child: bool,
    is_held: bool,
) -> bool {
    if awaits_owner_answer(status, is_held) {
        return true;
    }
    if archive_state == ArchiveState::Archived {
        return false;
    }
    if has_pending_changes && thread_type == ThreadType::CodingAgent && !is_external_repo {
        return true;
    }
    is_stopped_child && !is_held
}

#[allow(clippy::too_many_arguments)]
pub fn available_thread_actions(
    thread_type: ThreadType,
    status: ThreadStatus,
    stored_section: ArchiveState,
    has_pending_changes: bool,
    descendants_block_archive: bool,
    has_live_event_waits: bool,
    has_unsent_draft: bool,
    is_saved: bool,
) -> Vec<ThreadAction> {
    let mut actions = Vec::new();
    let live = status == ThreadStatus::Running || status == ThreadStatus::WaitingForUserAnswer;
    let coding_agent_pending = has_pending_changes && thread_type == ThreadType::CodingAgent;

    if has_unsent_draft {
        actions.push(ThreadAction::DiscardDraft);
    }
    if !live {
        if coding_agent_pending {
            if !has_live_event_waits {
                actions.push(ThreadAction::Discard);
                actions.push(ThreadAction::Apply);
                actions.push(ThreadAction::Hold);
            }
        } else if stored_section == ArchiveState::Inbox && !descendants_block_archive {
            actions.push(ThreadAction::Archive);
        }
    }
    if thread_type == ThreadType::CodingAgent
        && !actions.contains(&ThreadAction::Apply)
        && (stored_section != ArchiveState::Archived
            || live
            || has_live_event_waits
            || matches!(status, ThreadStatus::Paused | ThreadStatus::Failed))
    {
        actions.push(ThreadAction::ApplyWhenSettled);
    }
    if is_saved {
        actions.push(ThreadAction::Unsave);
    } else {
        actions.push(ThreadAction::Save);
    }
    actions
}

/// INVARIANT: Event types whose projection sets `last_activity = NOW()` in
/// `event_bus_projection_thread.rs`. Must match exactly the match arms in
/// `EventBus::update_thread_projection()`.
/// The frontend uses this to keep thread.meta.updatedAt in sync with the backend.
pub const LAST_ACTIVITY_EVENTS: &[&str] = &[
    "MessageReceived",
    "TriggerStarted",
    "ResponseGenerated",
    "ResponseAborted",
    "CodingAgentIdled",
    "ChangeApplied",
    "ChangeDiscarded",
    "CodingAgentUserMessageSent",
    "PromptInjected",
    "TriggerCompleted",
    "UserQuestionAsked",
    "UserQuestionAnswered",
    "CodingAgentPermissionRequest",
    "CodingAgentPermissionResolved",
    "CommandPermissionRequested",
    "CommandPermissionResolved",
    "McpPermissionRequested",
    "McpPermissionResolved",
    "ContinuationRequested",
    "ToolCalled",
    "ToolResult",
    "TextStreamed",
    "ThoughtStreamed",
    "MemoryRecalled",
    "CodingAgentTextStreamed",
    "CodingAgentThoughtStreamed",
    "CodingAgentToolCalled",
    "CodingAgentToolResult",
    "VoiceSessionStarted",
    "SpokenMessageReceived",
    "SpokenReplyGenerated",
    "UserOnlyMessagePosted",
];

/// INVARIANT: Event types that increment message_count in the thread_summaries projection.
/// Must match the events that do `message_count + 1` in
/// `event_bus_projection_thread.rs`.
pub const MESSAGE_COUNT_EVENTS: &[&str] = &[
    "MessageReceived",
    "TriggerStarted",
    "CodingAgentUserMessageSent",
    "PromptInjected",
];

pub const WAITING_FOR_USER_ANSWER_EVENTS: &[&str] = &[
    "UserQuestionAsked",
    "CodingAgentPermissionRequest",
    "CommandPermissionRequested",
    "McpPermissionRequested",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusRule {
    Set(ThreadStatus),
    NoChange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CcFlagRule {
    ClearAll,
    SetChanges,
    FromPayload,
    None,
}

pub struct StatusTransition {
    pub status: StatusRule,
    pub cc_flags: CcFlagRule,
}

pub fn status_transitions() -> Vec<(&'static str, StatusTransition)> {
    vec![
        (
            "MessageReceived",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "TriggerStarted",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "CodingAgentUserMessageSent",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        // INVARIANT: The projection keeps `WaitingForUserAnswer` under an open
        // question, and keeps the current status for an event-wait injection
        // held by Stop, Hold, or an open card. The coarse rule model cannot
        // express that, as with `preserving_verdict`.
        (
            "PromptInjected",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "CodingAgentPromptSent",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        // INVARIANT: Only a read with `started_turn` moves status; every other read
        // moves nothing. See event_bus_projection_thread.rs.
        (
            "CodingAgentInputRead",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "ContinuationRequested",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        // INVARIANT: Completed work → idle. Projection-only exception: eligible automatic
        // successors keep running across ResponseGenerated, CodingAgentIdled
        // and SessionEnded; the coarse table has no durable handoff axis.
        // A pending change shows through change state, never through status.
        (
            "ResponseGenerated",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Idle),
                cc_flags: CcFlagRule::None,
            },
        ),
        // INVARIANT: Projection-only exception: a redirect cancel (`CancelCause::is_redirect`)
        // leaves the status alone, and so do the `CodingAgentIdled` and
        // `SessionEnded` after it, until the next start event
        // (`keeping_status_across_redirect`). The coarse rule model has no
        // cause axis.
        (
            "ResponseCanceled",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Idle),
                cc_flags: CcFlagRule::None,
            },
        ),
        // INVARIANT: Exception: reason=StaleResume skips this transition (handled imperatively
        // in event_bus_projection_thread.rs and thread-events.ts) because the
        // user's message is still being processed in a fresh session.
        (
            "SessionEnded",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Idle),
                cc_flags: CcFlagRule::None,
            },
        ),
        // INVARIANT: System interruption. Approximate because this table has no cause
        // or actor axis; `AbortCause::status_sql()` splits three ways. `StaleSettle`
        // maps to `'idle'` (cleanup of a gone process). User *Switch to new version*
        // (`EngineShutdown` with a device actor) maps to `'paused'` for auto-resume.
        // This row covers every remaining unpromised interruption (`Failed`); the split
        // lives on `AbortCause::promises_auto_resume()`.
        //
        // Pending changes stay on change state; the frontend ranks them against the verdict.
        (
            "ResponseAborted",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Failed),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "ResponseFailed",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Failed),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "TriggerCompleted",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Idle),
                cc_flags: CcFlagRule::None,
            },
        ),
        // INVARIANT: CC lifecycle. The projection SQL also preserves a pre-existing
        // 'failed' status (`CASE WHEN status='failed' THEN 'failed' ELSE …`):
        // a failed CC turn emits `ResponseFailed` then this idle in the same
        // turn, and the idle must not downgrade the red error dot. The coarse
        // `StatusRule` model can't express verdict preservation or a pending
        // automatic successor that keeps running; see the
        // CodingAgentIdled arm in `event_bus_projection_thread.rs`.
        (
            "CodingAgentIdled",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Idle),
                cc_flags: CcFlagRule::FromPayload,
            },
        ),
        // INVARIANT: ChangeProposed only sets CC flags, not status. Status is already correct:
        // - If CC just idled → CodingAgentIdled already set 'idle'
        // - If CC is still running (mid-session commit) → stays 'running' (no premature buttons)
        (
            "ChangeProposed",
            StatusTransition {
                status: StatusRule::NoChange,
                cc_flags: CcFlagRule::SetChanges,
            },
        ),
        (
            "ChangeApplied",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Idle),
                cc_flags: CcFlagRule::ClearAll,
            },
        ),
        (
            "ChangeDiscarded",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Idle),
                cc_flags: CcFlagRule::ClearAll,
            },
        ),
        (
            "UserQuestionAsked",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::WaitingForUserAnswer),
                cc_flags: CcFlagRule::None,
            },
        ),
        // INVARIANT: A quiet answer (`quiet: true`) sets Idle instead: it wakes nothing.
        // The table keys on event type alone, so the projection owns that case.
        (
            "UserQuestionAnswered",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        // INVARIANT: CC permission prompt pauses the tool call and shows a PermissionCard.
        // Unlike UserQuestionAsked, the Claude Code subprocess stays alive while its
        // MCP stdio server blocks on HTTP. Resolution transitions back to Running so
        // the in-flight tool call completes.
        (
            "CodingAgentPermissionRequest",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::WaitingForUserAnswer),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "CodingAgentPermissionResolved",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "CommandPermissionRequested",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::WaitingForUserAnswer),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "CommandPermissionResolved",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "McpPermissionRequested",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::WaitingForUserAnswer),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "McpPermissionResolved",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        // INVARIANT: **No event-wait row sets a status.** A subscription does not hold
        // its thread's turn. Registration happens mid-turn, so the turn's own terminator
        // sets status. Resolutions can land on idle, busy, or question-parked threads.
        // Delivery sets Running via `PromptInjected` and leaves parked questions alone.
        // Cancel changes nothing.
        //
        // Adding a row here would misreport idle or running threads. All four
        // `EventWait*` types stay out of this table. See
        // `docs/plans/2026-08-06-every-event-wait-is-detached.md`.
        // Archive → idle, clear CC flags
        (
            "ThreadArchived",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Idle),
                cc_flags: CcFlagRule::ClearAll,
            },
        ),
        // INVARIANT: Activity events guard against premature-Idled drift.
        // `classify_result` emits `CodingAgentIdled` after a CC Result. Later activity
        // (such as a Skill turn or merged follow-ups) must re-bump status to Running.
        // On normal streaming this is a no-op. Must match the activity arm in
        // `event_bus_projection_thread.rs::update_thread_projection`.
        //
        // The projection skips this bump when `meta.actor` is `MessageOrigin::System`.
        // Live activity uses `EventMeta::NONE`; only recovery sweeps stamp System (e.g.
        // `recover_orphan_tool_calls`). Bumping System backfills would resurrect
        // terminated threads into Active forever. Covered by
        // `system_actor_activity_event_does_not_resurrect_terminated_thread`.
        (
            "TextStreamed",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "ThoughtStreamed",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "MemoryRecalled",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "ToolCalled",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "ToolResult",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "CodingAgentTextStreamed",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "CodingAgentThoughtStreamed",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "CodingAgentToolCalled",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
        (
            "CodingAgentToolResult",
            StatusTransition {
                status: StatusRule::Set(ThreadStatus::Running),
                cc_flags: CcFlagRule::None,
            },
        ),
    ]
}

#[path = "thread_lifecycle_codegen.rs"]
pub mod codegen;

#[cfg(test)]
#[path = "thread_lifecycle_tests/contract.rs"]
mod contract_tests;

#[cfg(test)]
#[path = "thread_lifecycle_tests/classification.rs"]
mod classification_tests;

#[cfg(test)]
#[path = "thread_lifecycle_tests/display_and_actions.rs"]
mod display_and_actions_tests;

#[cfg(test)]
#[path = "thread_lifecycle_tests/events.rs"]
mod events_tests;

#[cfg(test)]
#[path = "thread_lifecycle_tests/invariants.rs"]
mod invariants_tests;

#[cfg(test)]
#[path = "thread_lifecycle_tests/scenario_tests.rs"]
mod scenario_tests;
