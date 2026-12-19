//! Waiting gates a judge change may answer (decision 10 of
//! `docs/plans/2026-12-18-command-judge-failures-never-break-work.md`).
//!
//! Only gates open because the judge failed take part. Each first reads the
//! current policy, and a settling verdict resolves it as a judge clearance.

use crate::engine::agent_permission::clear_judged_agent_card;
use crate::engine::command_permission::clear_judged_command_card;
use crate::engine::command_recheck::{judge_policy_allows, recheck_parked_commands, RecheckCause};
use crate::ports::guard::GuardHost;

/// INVARIANT: Ask the new judge about every waiting gate it may answer. Runs only
/// from `CommandJudgeChanged`, which follows the committed write.
///
/// Trigger runs and chat cards need the guard and its judge on. A coding-agent
/// card's consent is auto-answer instead, which its own re-check reads.
pub async fn recheck_after_judge_change(host: &dyn GuardHost) {
    if judge_policy_allows(host.pool()).await {
        recheck_parked_commands(host, RecheckCause::Now).await;
        let chat = host
            .pending_command_permission()
            .lock()
            .unwrap()
            .judge_rechecks();
        for (request_id, _, recheck) in chat {
            if let Some(judge) = recheck(host).await {
                clear_judged_command_card(host, &request_id, &judge).await;
            }
        }
    }
    let agent = host
        .pending_agent_permission()
        .lock()
        .unwrap()
        .judge_rechecks();
    for (request_id, _, recheck) in agent {
        if let Some(judge) = recheck(host).await {
            clear_judged_agent_card(host, &request_id, &judge).await;
        }
    }
}
