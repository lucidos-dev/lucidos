use uuid::Uuid;

pub use lucidos_core::engine::in_place_merge::{
    decide_in_place_merge_claim_state, emit_apply_now_ended, end_interrupted_applies,
    ApplyNowClaims, ApplyNowGuard, InPlaceMergeClaim,
};

pub enum InPlaceMergeStart {
    NoLiveSession,
    Claimed(crate::engine::types::ChangeClaim),
    SessionStopping,
    Ready(crate::engine::change_ops::LiveSessionInfo),
}

pub fn decide_in_place_merge_claim(
    session: Option<&crate::engine::AgentSession>,
) -> InPlaceMergeClaim {
    let Some(s) = session else {
        return InPlaceMergeClaim::NoLiveSession;
    };
    decide_in_place_merge_claim_state(
        s.is_live() && s.worktree_path.is_some(),
        s.change_claim,
        s.pending_stop.is_some(),
    )
}

impl super::LucidosEngine {
    /// INVARIANT: Atomically claim a thread's live session for an in-place merge.
    ///
    /// Check for a live session and claim the apply under one lock. This
    /// excludes concurrent in-place merges that could both send prompts into
    /// the same session. `Ready` carries the claim. The caller clears it on
    /// completion.
    pub async fn begin_in_place_merge(&self, thread_id: Uuid) -> InPlaceMergeStart {
        let mut guard = self.agent_sessions.lock().await;
        match decide_in_place_merge_claim(guard.get(&thread_id)) {
            InPlaceMergeClaim::NoLiveSession => InPlaceMergeStart::NoLiveSession,
            InPlaceMergeClaim::Claimed(holder) => InPlaceMergeStart::Claimed(holder),
            InPlaceMergeClaim::SessionStopping => InPlaceMergeStart::SessionStopping,
            InPlaceMergeClaim::Claim => {
                let s = guard
                    .get_mut(&thread_id)
                    .expect("session present (checked under lock)");
                s.change_claim = Some(crate::engine::types::ChangeClaim::Apply);
                InPlaceMergeStart::Ready(crate::engine::change_ops::LiveSessionInfo {
                    worktree_path: s
                        .worktree_path
                        .clone()
                        .expect("worktree present (checked under lock)"),
                    msg_tx: s.msg_tx.clone(),
                    last_event_at: s.last_event_at.clone(),
                })
            }
        }
    }
}
