use crate::engine::agent_session::runtime_helpers::RuntimeHelpersExt;
use uuid::Uuid;

use crate::engine::session_claim::SpawnClaim;

#[easy_ext::ext(SpawnClaimExt)]
pub(crate) impl crate::engine::LucidosEngine {
    async fn settle_canceled_startup(
        &self,
        claim: &SpawnClaim,
        request_id: Uuid,
        meta: &crate::engine::thread_events::EventMeta,
    ) -> crate::engine::types::ProcessResult {
        let thread_id = claim.thread_id;
        log_legacy!(
            "[AgentSession] A Stop cancelled the spawn for thread {} before its agent took a turn",
            thread_id
        );
        let shutting_down = claim
            .entry
            .shutting_down
            .load(std::sync::atomic::Ordering::Acquire);
        if !self.session_is_shutting_down(shutting_down) {
            let mut meta = meta.clone();
            let (session_actor, session_cause) = {
                let mut guard = self.agent_sessions.lock().await;
                match guard.get_mut(&thread_id) {
                    Some(s) => (s.cancel_actor.take(), s.redirect_cause.take()),
                    None => (None, None),
                }
            };
            let cancel_actor = session_actor.or_else(|| self.take_cancel_actor(thread_id));
            let cancel_cause = session_cause
                .or_else(|| self.take_cancel_cause(thread_id))
                .unwrap_or(crate::engine::thread_events::CancelCause::UserStop);
            if let Some(actor) = cancel_actor {
                meta.actor = Some(actor);
            }
            crate::engine::thread_events::emit_response_canceled(
                &self.event_bus,
                &self.pool,
                thread_id,
                cancel_cause,
                String::new(),
                vec![],
                None,
                None,
                meta,
                "[AgentSession] ResponseCanceled (stopped during startup)",
            )
            .await;
        }
        crate::engine::types::ProcessResult {
            response: String::new(),
            steps: vec![],
            images: vec![],
            request_id,
            thread_id,
            proposed_change: false,
            auto_apply: false,
            orphaned_injections: vec![],
        }
    }
}
#[cfg(test)]
#[path = "spawn_claim_tests.rs"]
mod tests;
