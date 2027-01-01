//! Re-checks of trigger runs parked because the command judge failed.
//!
//! A sweep, not a timer per run: the attempts are `CommandJudgeRechecked`
//! events, so a restart neither repeats nor skips one.

use serde_json::Value;
use uuid::Uuid;

use crate::engine::command_guard::{
    self, CommandSite, SideEffectCategory, StaticVerdict, TrustedHeads,
};
use crate::engine::command_permission::{
    action_for_lane, clear_unproven_floor, trigger_denies_command, GuardAction,
};
use crate::engine::event_bus::BusEvent;
use crate::engine::thread_events::permission::batch::BatchItem;
use crate::engine::thread_events::permission::{JudgedCommand, RecheckOutcome};
use crate::engine::thread_events::{AnswerKind, EventChannel, EventMeta, ThreadEvent};
use crate::ports::guard::GuardHost;
use crate::scheduler::user_tasks::{BlockedRunAllow, TriggerGrantScope};

/// Minutes after the card each scheduled re-check runs.
pub const RECHECK_AFTER_MINUTES: [i64; 3] = [5, 15, 60];

/// One parked trigger run whose card waits on a failed judge.
#[derive(Debug, Clone, PartialEq)]
pub struct ParkedCommand {
    pub thread_id: Uuid,
    pub tool_use_id: String,
    pub command: JudgedCommand,
    pub item: BatchItem,
}

/// Why a parked command was asked again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecheckCause {
    /// Its next scheduled attempt fell due.
    Scheduled,
    /// The owner asked for it, or the judge changed.
    Now,
}

/// INVARIANT: Parked trigger runs whose card is open because the judge failed, and the
/// judge has not answered since. `Scheduled` keeps only those whose next attempt
/// is due; `Now` takes every one.
pub async fn parked_commands(
    pool: &sqlx::PgPool,
    cause: RecheckCause,
) -> Result<Vec<ParkedCommand>, sqlx::Error> {
    static SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
            "SELECT q.thread_id, q.payload->>'tool_use_id', \
                    q.payload->'permission_request'->'judge_failure'->'command', \
                    q.payload->'permission_request'->'batch'->'items'->0, \
                    EXTRACT(EPOCH FROM now() - q.created)::bigint, \
                    (SELECT count(*) FROM events r WHERE r.thread_id = q.thread_id \
                       AND r.event_type = 'CommandJudgeRechecked' \
                       AND r.payload->>'tool_use_id' = q.payload->>'tool_use_id'), \
                    (SELECT EXTRACT(EPOCH FROM now() - max(r.created))::bigint FROM events r \
                      WHERE r.thread_id = q.thread_id AND r.event_type = 'CommandJudgeRechecked' \
                        AND r.payload->>'tool_use_id' = q.payload->>'tool_use_id'), \
                    EXISTS (SELECT 1 FROM events r WHERE r.thread_id = q.thread_id \
                       AND r.event_type = 'CommandJudgeRechecked' \
                       AND r.payload->>'tool_use_id' = q.payload->>'tool_use_id' \
                       AND r.payload->'outcome'->>'kind' = 'judged') \
               FROM events q \
              WHERE q.event_type = 'UserQuestionAsked' \
                AND q.payload->'permission_request'->'judge_failure' ? 'command' \
                AND COALESCE((q.payload->'permission_request'->>'holds_a_turn')::boolean, false) \
                AND {open} \
                AND NOT EXISTS (SELECT 1 FROM events t WHERE t.thread_id = q.thread_id \
                                  AND t.sequence > q.sequence \
                                  AND t.event_type IN ('ResponseGenerated', 'ResponseCanceled', \
                                                       'ResponseAborted', 'ResponseFailed')) \
              ORDER BY q.sequence",
            open = crate::engine::question_park_sql::open_posted_card_sql("q", "q.thread_id"),
        )
    });
    type Row = (Uuid, String, Value, Value, i64, i64, Option<i64>, bool);
    let rows: Vec<Row> = sqlx::query_as(&SQL).fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .filter(|(_, _, _, _, age_secs, attempts, since_last, judged)| {
            !judged
                && match cause {
                    RecheckCause::Now => true,
                    RecheckCause::Scheduled => due(*age_secs, *attempts, *since_last),
                }
        })
        .filter_map(|(thread_id, tool_use_id, command, item, ..)| {
            let item: BatchItem = serde_json::from_value(item).ok()?;
            run_thread_of(&item).filter(|run| *run == thread_id)?;
            Some(ParkedCommand {
                thread_id,
                tool_use_id,
                command: serde_json::from_value(command).ok()?,
                item,
            })
        })
        .collect())
}

/// INVARIANT: True when the attempt after `attempts` is due. It waits for its minute
/// since the card, and for its own gap since the last attempt. So a restart after
/// an outage runs one missed attempt, not all of them at once.
pub fn due(age_secs: i64, attempts: i64, since_last_secs: Option<i64>) -> bool {
    let Ok(at) = usize::try_from(attempts) else {
        return false;
    };
    let Some(minutes) = RECHECK_AFTER_MINUTES.get(at) else {
        return false;
    };
    let gap = minutes
        - at.checked_sub(1)
            .map_or(0, |prev| RECHECK_AFTER_MINUTES[prev]);
    age_secs >= minutes * 60 && since_last_secs.is_none_or(|since| since >= gap * 60)
}

pub(crate) fn run_thread_of(item: &BatchItem) -> Option<Uuid> {
    match item {
        BatchItem::TriggerProgramGrant {
            queue_entry_id: None,
            run_thread_id,
            ..
        }
        | BatchItem::TriggerCommandGrant { run_thread_id, .. } => Some(*run_thread_id),
        _ => None,
    }
}

/// INVARIANT: Ask the judge again about every parked command `cause` selects. A
/// verdict that lets the command run resolves the card as a judge clearance and
/// resumes the run. Nothing else answers the card.
pub async fn recheck_parked_commands(host: &dyn GuardHost, cause: RecheckCause) {
    if !judge_policy_allows(host.pool()).await {
        return;
    }
    let parked = match parked_commands(host.pool(), cause).await {
        Ok(parked) => parked,
        Err(error) => {
            crate::log_legacy!("[CommandJudge] The parked commands are unreadable: {error}");
            return;
        }
    };
    for run in parked {
        recheck(host, &run).await;
    }
}

/// INVARIANT: The guard and its judge are both on. A run parked under a policy that has
/// changed since stays with the owner.
pub(crate) async fn judge_policy_allows(pool: &sqlx::PgPool) -> bool {
    let read = async {
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
            crate::core::prefs::COMMAND_GUARD.try_read(pool).await?
                && crate::core::prefs::COMMAND_GUARD_JUDGE
                    .try_read(pool)
                    .await?,
        )
    };
    read.await.unwrap_or_else(|error| {
        crate::log_legacy!("[CommandJudge] The guard settings are unreadable: {error}");
        false
    })
}

async fn recheck(host: &dyn GuardHost, run: &ParkedCommand) {
    let JudgedCommand { tool_name, input } = &run.command;
    let Some(command) = command_guard::command_text(tool_name, input) else {
        return;
    };
    if !trigger_still_waits_for(host, run) {
        return;
    }
    let classify = |paths: &command_guard::SecretPaths| {
        command_guard::static_classify_with_paths(
            tool_name,
            input,
            CommandSite::Workspace(host.workspace_path()),
            &TrustedHeads::NONE,
            paths,
        )
    };
    let conservative = command_guard::SecretPaths::conservative();
    let mut verdict = classify(&conservative);
    // INVARIANT: A run the floor judge cleared before its lane judge failed parks with
    // an `Unproven` floor. Ask the floor judge again, so the recheck reaches the lane.
    if verdict
        == StaticVerdict::SettledIrreversible(SideEffectCategory::UnprovenWorkspaceDestruction)
    {
        let Some(cleared) =
            clear_unproven_floor(host, tool_name, input, &conservative, run.thread_id).await
        else {
            let reason = "The command guard still can't rule out that this deletes a Lucidos \
                          workspace or its database."
                .to_string();
            record_recheck(host, run, RecheckOutcome::StillFailing { reason }).await;
            return;
        };
        verdict = classify(&cleared);
    }
    let StaticVerdict::NeedsJudge(judge_input) = verdict else {
        return;
    };
    let verdict =
        crate::engine::command_judge::judge_command(host, &judge_input, run.thread_id).await;
    let outcome = match (verdict.judge_failure, verdict.judged_by) {
        (Some(failure), _) => RecheckOutcome::StillFailing {
            reason: failure.reason,
        },
        (None, None) => return,
        (None, Some(judge)) => {
            match action_for_lane(verdict.lane, Some(EventChannel::Trigger), verdict.category) {
                GuardAction::FailTrigger(_) | GuardAction::Refuse => {
                    RecheckOutcome::Judged { judge }
                }
                GuardAction::Proceed | GuardAction::Checkpoint | GuardAction::Ask => {
                    RecheckOutcome::Cleared {
                        judge,
                        command: command.to_string(),
                    }
                }
            }
        }
    };
    record_recheck(host, run, outcome).await;
}

/// INVARIANT: The card's trigger still exists with the definition it parked
/// under, and denies no program in the command. Otherwise only the owner
/// answers the card.
pub fn trigger_still_waits_for(host: &dyn GuardHost, run: &ParkedCommand) -> bool {
    let JudgedCommand { tool_name, input } = &run.command;
    let Some(command) = command_guard::command_text(tool_name, input) else {
        return false;
    };
    let (BatchItem::TriggerProgramGrant {
        trigger_id,
        definition_digest,
        ..
    }
    | BatchItem::TriggerCommandGrant {
        trigger_id,
        definition_digest,
        ..
    }) = &run.item
    else {
        return false;
    };
    let configs = host
        .trigger_configs()
        .read()
        .unwrap_or_else(|e| e.into_inner());
    configs.get(trigger_id).is_some_and(|config| {
        config.definition_digest() == *definition_digest
            && !trigger_denies_command(config, tool_name, command)
    })
}

/// INVARIANT: Record one re-check. A clearance also resolves the card and resumes the run.
/// The owner may edit the trigger while the judge answers, so a clearance first
/// checks again that the trigger still waits. Otherwise the card stays with the owner.
pub async fn record_recheck(host: &dyn GuardHost, run: &ParkedCommand, outcome: RecheckOutcome) {
    if matches!(outcome, RecheckOutcome::Cleared { .. }) && !trigger_still_waits_for(host, run) {
        return;
    }
    let meta = EventMeta {
        channel: Some(EventChannel::Trigger),
        ..EventMeta::NONE
    };
    let rechecked = ThreadEvent::CommandJudgeRechecked {
        tool_use_id: run.tool_use_id.clone(),
        outcome: outcome.clone(),
    };
    let RecheckOutcome::Cleared { judge, .. } = outcome else {
        host.event_bus()
            .emit_or_log(
                BusEvent::Thread {
                    thread_id: run.thread_id,
                    event: rechecked,
                    meta,
                },
                "[CommandJudge] CommandJudgeRechecked",
            )
            .await;
        return;
    };
    let answer = ThreadEvent::UserQuestionAnswered {
        compose: None,
        tool_use_id: run.tool_use_id.clone(),
        answer: AnswerKind::JudgeCleared { judge },
        quiet: false,
    };
    match host
        .event_bus()
        .emit_judge_clearance(run.thread_id, rechecked, answer, meta)
        .await
    {
        Ok(true) => resume_parked_run(host, &run.item, run.thread_id).await,
        Ok(false) => {}
        Err(error) => crate::log_legacy!(
            "[CommandJudge] The clearance on thread {} was not recorded: {error}",
            run.thread_id
        ),
    }
}

/// INVARIANT: Resume a run whose card the engine resolved. It holds a once
/// grant for the card's item and widens nothing the trigger keeps.
pub(crate) async fn resume_parked_run(host: &dyn GuardHost, item: &BatchItem, run_thread_id: Uuid) {
    let (trigger_id, definition_digest, scope) = match item {
        BatchItem::TriggerProgramGrant {
            trigger_id,
            definition_digest,
            pattern,
            ..
        } => (
            trigger_id,
            definition_digest,
            TriggerGrantScope::Program(pattern),
        ),
        BatchItem::TriggerCommandGrant {
            trigger_id,
            definition_digest,
            covering,
            ..
        } => (
            trigger_id,
            definition_digest,
            TriggerGrantScope::Command { covering },
        ),
        _ => return,
    };
    let allow = BlockedRunAllow {
        trigger_id,
        definition_digest,
        scope,
        queue_entry_id: None,
        run_thread_id,
        lasting: false,
    };
    if let Err(error) = host.allow_blocked_run(allow, None).await {
        crate::log_legacy!(
            "[CommandGuard] The run on thread {run_thread_id} did not resume: {error}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_attempt_falls_due_at_its_own_minute() {
        assert!(!due(4 * 60 + 59, 0, None));
        assert!(due(5 * 60, 0, None));
        assert!(!due(14 * 60, 1, Some(9 * 60)));
        assert!(due(15 * 60, 1, Some(10 * 60)));
        assert!(!due(59 * 60, 2, Some(44 * 60)));
        assert!(due(60 * 60, 2, Some(45 * 60)));
        assert!(
            !due(24 * 60 * 60, 3, Some(60 * 60)),
            "three attempts, then the owner alone"
        );
    }

    #[test]
    fn a_restart_runs_one_missed_attempt_and_spaces_the_rest() {
        assert!(due(90 * 60, 0, None));
        assert!(!due(91 * 60, 1, Some(60)));
        assert!(due(100 * 60, 1, Some(10 * 60)));
    }
}
