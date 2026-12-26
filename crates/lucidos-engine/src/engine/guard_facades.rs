//! Thin facade modules over `lucidos_core::ports::guard` and
//! `LucidosEngine::guard_service()` so callers inside `lucidos-engine` and
//! `lucidos-api` keep their module paths without depending on
//! `lucidos-guard`.

pub mod command_guard {
    pub use lucidos_core::ports::guard::{
        Catastrophe, CommandSite, GuardDecision, JudgeInput, JudgedClassification,
        PendingCheckpoint, RiskLane, ScriptSource, SideEffectCategory, StaticVerdict, TrustedHeads,
        BENIGN_PREFIX_WORDS, CODE_RUNNING_BUILTINS, EXEC_WRAPPER_HEADS,
        EXEC_WRAPPER_HEADS_WITH_OPERAND, GRANTS_NOTHING_HEADS, GUARD_SHELLS, MAX_SHELL_LAYERS,
        SECRET_READ_STEER, UNIVERSAL_PROTECTED_PATH_MARKERS,
    };
    pub use lucidos_core::ports::scheduler::TriggerCommandBlocked;

    use crate::engine::LucidosEngine;
    use serde_json::Value;
    use std::path::Path;

    pub fn review_side_effect_refusal(
        engine: &LucidosEngine,
        command: &str,
    ) -> Option<&'static str> {
        match engine.guard_service() {
            Some(s) => s.review_side_effect_refusal(command),
            None => Some("Guard service is not registered"),
        }
    }

    pub fn catastrophic_reason_for_command_at(
        engine: &LucidosEngine,
        command: &str,
        cwd: Option<&Path>,
    ) -> Option<Catastrophe> {
        match engine.guard_service() {
            Some(s) => s.catastrophic_reason_for_command_at(command, cwd),
            None => Some(Catastrophe::Proven("Guard service is not registered")),
        }
    }

    pub async fn command_reads_secret(engine: &LucidosEngine, command: &str) -> bool {
        match engine.guard_service() {
            Some(s) => s.command_reads_secret(command).await,
            None => true,
        }
    }

    pub async fn tool_reads_secret(
        engine: &LucidosEngine,
        sandbox: Option<&crate::core::agent_sandbox::Sandbox>,
        tool_name: &str,
        args: &Value,
    ) -> bool {
        match engine.guard_service() {
            Some(s) => {
                s.tool_reads_secret(sandbox, engine.workspace_path(), tool_name, args)
                    .await
            }
            None => true,
        }
    }

    pub fn static_classify(
        engine: &LucidosEngine,
        tool_name: &str,
        args: &Value,
        site: CommandSite<'_>,
    ) -> StaticVerdict {
        match engine.guard_service() {
            Some(s) => s.static_classify(tool_name, args, site),
            None => StaticVerdict::Settled(RiskLane::Catastrophic),
        }
    }

    pub fn command_text<'a>(tool_name: &str, args: &'a Value) -> Option<&'a str> {
        use crate::llm::tool_names as tn;
        match tool_name {
            tn::RUN_BASH | tn::RUN_BASH_BACKGROUND => args.get("command")?.as_str(),
            tn::RUN_PYTHON | tn::RUN_PYTHON_BACKGROUND => args.get("code")?.as_str(),
            _ => None,
        }
    }
}

pub mod command_permission {
    pub use lucidos_core::ports::guard::{
        command_checkpoint_origin, emit_command_permission_resolved,
        resolve_pending_command_permissions_as_superseded, CommandCheckpointOrigin,
        CommandGuardCtx, CANCELED_REASON, DENIAL_REASON, MCP_SETUP_SUMMARY, MCP_START_SUMMARY,
        SUPERSEDED_REASON,
    };

    use crate::engine::permission::tool_grants::AnsweredBy;
    use crate::engine::thread_events::AllowScope;
    use crate::engine::LucidosEngine;

    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_command_permission(
        engine: &LucidosEngine,
        request_id: String,
        allowed: bool,
        persist_scope: Option<AllowScope>,
        always_deny: bool,
        answered_by: AnsweredBy,
        log_context: &str,
    ) -> Result<bool, String> {
        let Some(service) = engine.guard_service() else {
            return Err("Guard service is not registered".into());
        };
        service
            .resolve_command_permission(
                request_id,
                allowed,
                persist_scope,
                always_deny,
                answered_by,
                log_context,
            )
            .await
    }
}

pub mod mcp_permission {
    pub use lucidos_core::ports::guard::{
        emit_mcp_permission_resolved, mcp_gate, resolve_pending_mcp_permissions_as_superseded,
        unlisted_trigger_refusal, McpAsk, McpGate, CANCELED_REASON, DENIAL_REASON,
        SUPERSEDED_REASON,
    };

    use crate::engine::permission::tool_grants::AnsweredBy;
    use crate::engine::thread_events::AllowScope;
    use crate::engine::LucidosEngine;
    use uuid::Uuid;

    pub async fn resolve_mcp_permission(
        engine: &LucidosEngine,
        request_id: String,
        allowed: bool,
        persist_scope: Option<AllowScope>,
        answered_by: AnsweredBy,
        log_context: &str,
    ) -> bool {
        let Some(service) = engine.guard_service() else {
            return false;
        };
        service
            .resolve_mcp_permission(request_id, allowed, persist_scope, answered_by, log_context)
            .await
    }

    pub async fn trigger_of_thread(
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> Option<crate::triggers::TriggerConfig> {
        let service = engine.guard_service()?;
        service.trigger_of_thread(thread_id).await
    }

    pub async fn notify_unlisted_trigger_mcp_call(
        engine: &LucidosEngine,
        thread_id: Uuid,
        trigger: Option<&crate::triggers::TriggerConfig>,
        server_name: &str,
    ) {
        if let Some(service) = engine.guard_service() {
            service
                .notify_unlisted_trigger_mcp_call(thread_id, trigger, server_name)
                .await;
        }
    }
}

pub mod agent_permission {
    pub use lucidos_core::ports::guard::{
        coding_agent_permission_resolved, emit_coding_agent_permission_resolved,
        has_pending_permission_card, open_question_refusal,
        resolve_pending_permissions_as_session_ended, resolve_pending_permissions_as_superseded,
        CodingAgentPermissionInput, DedupKey, PermissionAnswer, PermissionEntry,
        PermissionPromptOutcome, PermissionState, COMMAND_GUARD_ALLOW_REASON, DENIAL_REASON,
        PERSISTED_ALLOW_REASON, RESTART_CLOSED_REASON, RESTART_INTERRUPT_REASON,
        SESSION_ALLOW_REASON, SESSION_ENDED_REASON, SUPERSEDED_REASON, WORKTREE_WRITE_ALLOW_REASON,
    };

    use crate::engine::permission::tool_grants::AnsweredBy;
    use crate::engine::thread_events::AllowScope;
    use crate::engine::LucidosEngine;
    use std::collections::HashMap;
    use std::path::Path;
    use uuid::Uuid;

    pub async fn lookup_session_worktree(
        agent_sessions: &tokio::sync::Mutex<HashMap<Uuid, crate::engine::types::AgentSession>>,
        thread_id: Uuid,
    ) -> Option<std::path::PathBuf> {
        let sessions = agent_sessions.lock().await;
        sessions.get(&thread_id)?.worktree_path.clone()
    }

    pub async fn prompt_coding_agent_permission(
        engine: &LucidosEngine,
        worktree_path: Option<&Path>,
        request: CodingAgentPermissionInput,
    ) -> PermissionPromptOutcome {
        let Some(service) = engine.guard_service() else {
            return PermissionPromptOutcome {
                allowed: false,
                reason: Some("Guard service is not registered".into()),
            };
        };
        service
            .prompt_coding_agent_permission(worktree_path, request)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_coding_agent_permission(
        engine: &LucidosEngine,
        request_id: String,
        allowed: bool,
        persist_scope: Option<AllowScope>,
        always_deny: bool,
        answered_by: AnsweredBy,
        log_context: &str,
    ) -> Result<bool, String> {
        let Some(service) = engine.guard_service() else {
            return Err("Guard service is not registered".into());
        };
        service
            .resolve_coding_agent_permission(
                request_id,
                allowed,
                persist_scope,
                always_deny,
                answered_by,
                log_context,
            )
            .await
    }
}

pub mod permission {
    pub use lucidos_core::engine::permission::{
        action_wire, card_request, device_session, engine_card_sql, inline_code, list,
        live_permission, menu, metered_billing, one_line, parsed_options, permission_row, prepare,
        raise_request, raise_turn_holding_request, remote_start, resolve_answer, revoke, spend,
        tappable_request, thread_user, tool_grants, Action, GrantBreadth, Holder, Lifetime,
        PermissionCardText, PermissionChoice, PermissionRequest, PermissionRow, PermissionUser,
        PickedBy, PreparedCard, PreparedOption, RequestCard, RequestOption, Resolution,
        RevokeOutcome, LIVE_SQL, REASON_HEADING,
    };

    pub mod legacy {
        pub use lucidos_core::engine::permission::legacy::*;

        use crate::engine::LucidosEngine;

        pub async fn resolve_pick(
            engine: &LucidosEngine,
            lane: LegacyLane,
            request_id: String,
            pick: LegacyPick,
            answered_by: AnsweredBy,
            log_context: &str,
        ) -> bool {
            let (allowed, scope) = (pick.allowed(), pick.scope());
            match lane {
                LegacyLane::Command => {
                    crate::engine::command_permission::resolve_command_permission(
                        engine,
                        request_id,
                        allowed,
                        scope,
                        false,
                        answered_by,
                        log_context,
                    )
                    .await
                    .unwrap_or(false)
                }
                LegacyLane::CodingAgent => {
                    crate::engine::agent_permission::resolve_coding_agent_permission(
                        engine,
                        request_id,
                        allowed,
                        scope,
                        false,
                        answered_by,
                        log_context,
                    )
                    .await
                    .unwrap_or(false)
                }
                LegacyLane::Mcp => {
                    crate::engine::mcp_permission::resolve_mcp_permission(
                        engine,
                        request_id,
                        allowed,
                        scope,
                        answered_by,
                        log_context,
                    )
                    .await
                }
            }
        }
    }

    pub mod batch {
        pub use crate::engine::thread_events::permission::batch::{
            items_digest, Batch, BatchItem, BatchItemOutcome, ClassifiedOrigin,
        };
        pub use lucidos_core::ports::guard::{BatchError, BatchItemRequest};

        use crate::engine::permission::{PermissionRequest, Resolution};
        use crate::engine::thread_events::MessageOrigin;
        use crate::engine::LucidosEngine;
        use uuid::Uuid;

        pub async fn raise_batch(
            engine: &LucidosEngine,
            raiser: Uuid,
            requests: &[BatchItemRequest],
        ) -> Result<String, BatchError> {
            let Some(service) = engine.guard_service() else {
                return Err(BatchError::Unreadable(
                    "Guard service is not registered".into(),
                ));
            };
            service.raise_batch(raiser, requests).await
        }

        pub fn run_batch(
            engine: &LucidosEngine,
            raiser: Uuid,
            request: PermissionRequest,
            resolution: Resolution,
            actor: Option<MessageOrigin>,
        ) -> futures::future::BoxFuture<'static, ()> {
            match engine.guard_service() {
                Some(service) => service.run_batch(raiser, request, resolution, actor),
                None => Box::pin(async {}),
            }
        }
    }

    pub mod standing_deny {
        pub use lucidos_core::ports::guard::CommandKind;

        use crate::engine::permission::tool_grants::AnsweredBy;
        use crate::engine::LucidosEngine;
        use uuid::Uuid;

        pub async fn refusal_for(
            engine: &LucidosEngine,
            kind: CommandKind,
            command: &str,
        ) -> Option<String> {
            let service = engine.guard_service()?;
            service.standing_deny_refusal_for(kind, command).await
        }

        pub async fn record(
            engine: &LucidosEngine,
            thread_id: Uuid,
            pattern: String,
            by: AnsweredBy,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let Some(service) = engine.guard_service() else {
                return Err("Guard service is not registered".into());
            };
            service.standing_deny_record(thread_id, pattern, by).await
        }
    }
}
