use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use uuid::Uuid;

use crate::engine::agent_session::input_ledger::{InputLedger, PendingTake};
use crate::engine::agent_session::withdraw::{begin_withdraw, PendingWithdraws};
#[cfg(test)]
use crate::engine::child_report_channel::{child_reports_channel, ChildReport};
use crate::engine::child_report_channel::{
    ChildReportsAckResult, ChildReportsLoopEnd, TakeChildReportsRequest, WithdrawnReports,
};
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::thread_events::{EventMeta, ThreadEvent};
use crate::engine::thread_stop::{child_report_is_settled, queue_held_inputs};
use crate::engine::types::{AgentUserInput, InputAnswered, WithdrawInputRequest, WithdrawPurpose};
use crate::engine::LucidosEngine;
use crate::runtime::{InputWithdrawal, WithdrawRequest};

pub(crate) fn begin_take(
    inputs: &InputLedger,
    driver: &mpsc::UnboundedSender<WithdrawRequest>,
    loop_end: &ChildReportsLoopEnd,
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    request: TakeChildReportsRequest,
    pending: &mut PendingWithdraws,
) {
    if request.reply.is_closed() {
        return;
    }
    let mut answers = Vec::new();
    for report in inputs.child_reports() {
        let (reply, answer) = oneshot::channel();
        let withdraw = WithdrawInputRequest {
            input_event_id: report.card_id,
            actor: request.actor.clone(),
            purpose: WithdrawPurpose::TakeChildReport,
            reply,
        };
        begin_withdraw(inputs, driver, pool, thread_id, withdraw, pending);
        answers.push((report, answer));
    }
    let settled_tx = loop_end.settled_tx.clone();
    tokio::spawn(async move {
        let mut reports = Vec::new();
        for (report, answer) in answers {
            if answer.await == Ok(InputWithdrawal::Withdrawn) {
                reports.push(report);
            }
        }
        if let Err(unsettled) = settled_tx.send(WithdrawnReports { request, reports }) {
            crate::log_legacy!(
                "[ChildReports] session ended before it settled a take of {:?}",
                unsettled
                    .0
                    .reports
                    .iter()
                    .map(|report| report.card_id)
                    .collect::<Vec<_>>()
            );
        }
    });
}

const ACK_DEADLINE: Duration = Duration::from_secs(30);

pub(crate) async fn settle_take(
    bus: &EventBus,
    thread_id: Uuid,
    inputs: &mut InputLedger,
    expire_tx: &mpsc::UnboundedSender<Uuid>,
    WithdrawnReports { request, reports }: WithdrawnReports,
) -> Vec<AgentUserInput> {
    let batch = Uuid::new_v4();
    let mut offered = Vec::with_capacity(reports.len());
    let mut retries = Vec::new();
    for report in reports {
        if !inputs.pend_child_report(
            report.card_id,
            PendingTake {
                batch,
                actor: request.actor.clone(),
            },
        ) {
            continue;
        }
        let persisted = bus
            .emit(BusEvent::Thread {
                thread_id,
                event: ThreadEvent::ChildReportTakeOffered {
                    input_event_id: report.card_id,
                },
                meta: EventMeta::with_actor(request.actor.clone()),
            })
            .await;
        match persisted {
            Ok(Some(_)) => offered.push(report),
            Ok(None) => {
                crate::log_legacy!(
                    "[ChildReports] Could not record ChildReportTakeOffered for {}; retrying delivery",
                    report.card_id
                );
                if let Some(retry) = inputs.expire_one_child_report_take(report.card_id) {
                    retries.push(retry);
                }
            }
            Err(error) => {
                crate::log_legacy!(
                    "[ChildReports] Failed to record ChildReportTakeOffered for {}: {}; retrying delivery",
                    report.card_id,
                    error
                );
                if let Some(retry) = inputs.expire_one_child_report_take(report.card_id) {
                    retries.push(retry);
                }
            }
        }
    }
    let has_reports = !offered.is_empty();
    let deadline = Instant::now() + ACK_DEADLINE;
    if request.reply.send(offered).is_err() {
        retries.extend(inputs.expire_child_report_take(batch));
        return retries;
    }
    if has_reports {
        let expire_tx = expire_tx.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => { let _ = expire_tx.send(batch); }
                _ = expire_tx.closed() => {}
            }
        });
    }
    retries
}

pub(crate) async fn queue_child_report_retries(
    engine: &LucidosEngine,
    thread_id: Uuid,
    retries: Vec<AgentUserInput>,
) {
    if retries.is_empty() {
        return;
    }
    if let Some(session) = engine.agent_sessions.lock().await.get_mut(&thread_id) {
        queue_held_inputs(session, retries, |_| false);
    }
}

pub(crate) async fn ack_takes(
    bus: &EventBus,
    thread_id: Uuid,
    inputs: &mut InputLedger,
    card_ids: Vec<Uuid>,
) -> ChildReportsAckResult {
    for card_id in card_ids {
        let Some(take) = inputs.pending_take(card_id) else {
            continue;
        };
        bus.emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ChildReportTaken {
                input_event_id: card_id,
            },
            meta: EventMeta::with_actor(take.actor.clone()),
        })
        .await?
        .ok_or("The engine did not record ChildReportTaken")?;
        inputs.child_report_taken(card_id);
    }
    Ok(())
}

pub(crate) async fn drop_duplicate_child_report(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    inputs: &InputLedger,
    card_id: Uuid,
    reentry: &mut AgentUserInput,
) -> bool {
    if !inputs.forwarded_here(card_id) && !child_report_is_settled(pool, thread_id, card_id).await {
        return false;
    }
    if let Some(completion) = reentry.completion.take() {
        let _ = completion.send(InputAnswered::TurnEnded);
    }
    true
}

#[cfg(test)]
#[path = "child_reports_tests.rs"]
mod tests;
