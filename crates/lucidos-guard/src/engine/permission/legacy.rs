pub use lucidos_core::engine::permission::legacy::*;

use crate::ports::guard::GuardHost;

pub async fn resolve_pick(
    host: &dyn GuardHost,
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
                host,
                request_id,
                allowed,
                scope,
                // INVARIANT: Words and batches pick Deny, never Always deny: only a tap
                // on the card sets a standing rule.
                false,
                answered_by,
                log_context,
            )
            .await
            .unwrap_or(false)
        }
        LegacyLane::CodingAgent => {
            crate::engine::agent_permission::resolve_coding_agent_permission(
                host,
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
                host,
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
