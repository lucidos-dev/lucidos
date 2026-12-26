use std::time::Duration;

use super::*;
use crate::engine::agent_session::withdraw::finish_withdraw;
use crate::engine::thread_events::{CancelCause, MessageOrigin};
use crate::engine::types::AgentSession;
use crate::runtime::AgentInput;
use crate::test_support::{
    boot_mock_engine, seed_coding_thread, setup_test_db, start_cc_session, teardown_test_db,
};
use futures::StreamExt;

fn sent(text: &str) -> AgentInput {
    AgentInput {
        defer_on_steer_failure: false,
        text: text.into(),
        images: Vec::new(),
        uuid: Uuid::new_v4(),
    }
}

async fn count(pool: &sqlx::PgPool, thread_id: Uuid, event_type: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT payload::text FROM events WHERE thread_id = $1 AND event_type = $2")
        .bind(thread_id)
        .bind(event_type)
        .fetch_all(pool)
        .await
        .unwrap()
}

fn unused_pool() -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(50))
        .connect_lazy("postgres://unused@127.0.0.1:1/unused")
        .unwrap()
}

struct Session {
    bus: EventBus,
    pool: sqlx::PgPool,
    db_name: String,
    thread_id: Uuid,
    inputs: InputLedger,
    driver: mpsc::UnboundedSender<WithdrawRequest>,
    driver_rx: mpsc::UnboundedReceiver<WithdrawRequest>,
    loop_end: ChildReportsLoopEnd,
    pending: PendingWithdraws,
}

impl Session {
    async fn new() -> Self {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = seed_coding_thread(&bus, None).await;
        start_cc_session(&bus, thread_id, "work", None).await;
        let (driver, driver_rx) = mpsc::unbounded_channel();
        Self {
            bus,
            pool,
            db_name,
            thread_id,
            inputs: InputLedger::new(),
            driver,
            driver_rx,
            loop_end: child_reports_channel().1,
            pending: PendingWithdraws::new(),
        }
    }

    fn take(&mut self) -> oneshot::Receiver<Vec<ChildReport>> {
        let (reply, taken) = oneshot::channel();
        begin_take(
            &self.inputs,
            &self.driver,
            &self.loop_end,
            &self.pool,
            self.thread_id,
            TakeChildReportsRequest { actor: None, reply },
            &mut self.pending,
        );
        taken
    }

    async fn driver_answers(&mut self, expected: Uuid, outcome: InputWithdrawal) {
        let withdraw = self.driver_rx.recv().await.unwrap();
        assert_eq!(withdraw.input_uuid, expected);
        withdraw.reply.send(outcome).unwrap();
        let answered = self.pending.next().await.unwrap();
        finish_withdraw(&self.bus, self.thread_id, &mut self.inputs, answered).await;
    }

    async fn settle(&mut self) -> Vec<AgentUserInput> {
        let withdrawn =
            tokio::time::timeout(Duration::from_secs(10), self.loop_end.settled_rx.recv())
                .await
                .expect("settled within 10s")
                .expect("loop open");
        settle_take(
            &self.bus,
            self.thread_id,
            &mut self.inputs,
            &self.loop_end.expire_tx,
            withdrawn,
        )
        .await
    }

    async fn expire(&mut self) -> Vec<AgentUserInput> {
        assert!(self.loop_end.expire_rx.try_recv().is_err());
        tokio::time::pause();
        tokio::time::advance(ACK_DEADLINE).await;
        let batch = tokio::time::timeout(Duration::from_secs(1), self.loop_end.expire_rx.recv())
            .await
            .expect("the deadline fired")
            .unwrap();
        tokio::time::resume();
        self.inputs.expire_child_report_take(batch)
    }

    async fn ack(&mut self, card_ids: Vec<Uuid>) {
        ack_takes(&self.bus, self.thread_id, &mut self.inputs, card_ids)
            .await
            .unwrap();
    }

    async fn close(self) {
        self.pool.close().await;
        teardown_test_db(&self.db_name).await;
    }
}

#[tokio::test]
async fn a_take_hands_back_only_the_reports_the_driver_dropped() {
    let mut s = Session::new().await;
    let (message, card_a, card_b) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (follow_up, report_a, report_b) = (sent("also"), sent("[a]"), sent("[b]"));
    s.inputs.forwarded(vec![message], &follow_up, None);
    s.inputs
        .forwarded_child_report(card_a, &report_a, None, "report a".into());
    s.inputs
        .forwarded_child_report(card_b, &report_b, None, "report b".into());

    let taken = s.take();
    s.driver_answers(report_a.uuid, InputWithdrawal::Withdrawn)
        .await;
    s.driver_answers(report_b.uuid, InputWithdrawal::AlreadyRead)
        .await;
    assert!(
        s.driver_rx.try_recv().is_err(),
        "only reports are taken, never the follow-up"
    );
    assert!(
        s.inputs.owes(report_a.uuid),
        "a withdrawn report stays owed until acknowledged"
    );
    assert!(
        s.settle().await.is_empty(),
        "a received take resends nothing"
    );

    assert_eq!(
        taken.await.unwrap(),
        vec![ChildReport {
            card_id: card_a,
            text: "report a".into(),
        }]
    );
    assert!(s.inputs.owes(report_a.uuid));
    s.ack(vec![card_b, card_a, card_a]).await;
    assert!(
        s.expire().await.is_empty(),
        "acknowledged reports do not expire"
    );
    assert!(s.inputs.owes(follow_up.uuid));
    assert!(
        s.inputs.owes(report_b.uuid),
        "a report not taken cannot be acknowledged"
    );
    assert!(!s.inputs.owes(report_a.uuid));
    let recorded = count(&s.pool, s.thread_id, "ChildReportTaken").await;
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0].contains(&card_a.to_string()));
    assert!(count(&s.pool, s.thread_id, "QueuedMessageRemoved")
        .await
        .is_empty());
    s.close().await;
}

#[tokio::test]
async fn a_take_handed_to_http_but_not_acknowledged_is_not_recorded() {
    let mut s = Session::new().await;
    let card = Uuid::new_v4();
    let report = sent("[a]");
    s.inputs
        .forwarded_child_report(card, &report, None, "report a".into());

    let taken = s.take();
    s.driver_answers(report.uuid, InputWithdrawal::Withdrawn)
        .await;
    s.settle().await;
    let offered = count(&s.pool, s.thread_id, "ChildReportTakeOffered").await;
    assert_eq!(offered.len(), 1);
    assert!(offered[0].contains(&card.to_string()));
    assert_eq!(taken.await.unwrap()[0].card_id, card);

    assert!(
        count(&s.pool, s.thread_id, "ChildReportTaken")
            .await
            .is_empty(),
        "the HTTP receiver is not proof that the agent saw the report"
    );
    assert_eq!(s.inputs.owed(), 1, "an unacknowledged report stays owed");
    assert!(
        s.inputs.child_reports().is_empty(),
        "a pending report cannot be taken again"
    );
    let mut retry = only_retry(s.expire().await, card);
    assert!(!s.inputs.owes(report.uuid));
    assert!(!s.inputs.forwarded_here(card));
    s.ack(vec![card]).await;
    assert!(
        !drop_duplicate_child_report(&s.pool, s.thread_id, &s.inputs, card, &mut retry).await,
        "a late ack does not suppress the queued retry"
    );
    assert!(count(&s.pool, s.thread_id, "ChildReportTaken")
        .await
        .is_empty());
    s.close().await;
}

#[tokio::test]
async fn duplicate_reentry_is_answered_for_pending_and_persisted_child_report_takes() {
    let mut s = Session::new().await;
    let card = crate::test_support::seed_thread_event(
        &s.bus,
        s.thread_id,
        ThreadEvent::ChildThreadCompleted {
            never_started: false,
            child_terminal_event_id: None,
            child_thread_id: Uuid::new_v4(),
            child_thread_title: None,
            status: crate::engine::thread_events::ChildCompletionStatus::Success,
            summary: "child finished".into(),
            pending_change_ids: vec![],
            sub_thread_pending_changes: vec![],
            integrated_branch: None,
        },
    )
    .await;
    let report = sent("[a]");
    s.inputs
        .forwarded_child_report(card, &report, None, "report a".into());
    let taken = s.take();
    s.driver_answers(report.uuid, InputWithdrawal::Withdrawn)
        .await;
    s.settle().await;
    assert_eq!(taken.await.unwrap()[0].card_id, card);

    for acknowledged in [false, true] {
        if acknowledged {
            s.ack(vec![card]).await;
            s.inputs = InputLedger::new();
        }
        let (completion, answered) = oneshot::channel();
        let mut reentry = AgentUserInput {
            text: "[a]".into(),
            images: None,
            origin_event_id: Some(card),
            kind: crate::engine::AgentInputKind::ReentryFromEngine,
            completion: Some(completion),
        };
        assert!(
            drop_duplicate_child_report(&s.pool, s.thread_id, &s.inputs, card, &mut reentry).await
        );
        assert!(reentry.completion.is_none());
        assert_eq!(answered.await.unwrap(), InputAnswered::TurnEnded);
    }
    s.close().await;
}

#[tokio::test]
async fn a_report_taken_after_its_caller_left_goes_back_to_the_agent() {
    let mut s = Session::new().await;
    let card = Uuid::new_v4();
    let report = sent("[a]");
    s.inputs
        .forwarded_child_report(card, &report, None, "report a".into());

    drop(s.take());
    s.driver_answers(report.uuid, InputWithdrawal::Withdrawn)
        .await;
    only_retry(s.settle().await, card);
    assert!(!s.inputs.owes(report.uuid));
    assert!(!s.inputs.forwarded_here(card));
    assert!(count(&s.pool, s.thread_id, "ChildReportTaken")
        .await
        .is_empty());
    s.close().await;
}

fn only_retry(inputs: Vec<AgentUserInput>, card: Uuid) -> AgentUserInput {
    assert_eq!(inputs.len(), 1, "one report goes back to input admission");
    let input = inputs.into_iter().next().unwrap();
    assert_eq!(input.text, "report a");
    assert_eq!(input.origin_event_id, Some(card));
    assert!(crate::engine::thread_stop::is_automatic_input(input.kind));
    input
}

#[tokio::test]
async fn a_child_report_retry_queues_as_automatic_input_when_its_parent_is_stopped() {
    let mut s = Session::new().await;
    let card = Uuid::new_v4();
    let report = sent("[a]");
    s.inputs
        .forwarded_child_report(card, &report, None, "report a".into());
    let taken = s.take();
    s.driver_answers(report.uuid, InputWithdrawal::Withdrawn)
        .await;
    s.settle().await;
    assert_eq!(taken.await.unwrap()[0].card_id, card);
    crate::engine::thread_events::emit_response_canceled(
        &s.bus,
        &s.pool,
        s.thread_id,
        CancelCause::UserStop,
        String::new(),
        vec![],
        None,
        None,
        EventMeta::with_actor(Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        })),
        "[ChildReportsTest] Stop",
    )
    .await;
    let retries = s.expire().await;

    let (engine, _workspace) = boot_mock_engine(&s.db_name).await;
    let (session, mut msg_rx) = AgentSession::for_test();
    engine
        .agent_sessions
        .lock()
        .await
        .insert(s.thread_id, session);
    queue_child_report_retries(&engine, s.thread_id, retries).await;
    only_retry(
        vec![msg_rx
            .try_recv()
            .expect("the retry reaches input admission")],
        card,
    );
    assert!(!crate::engine::thread_hold::may_start_turn(&s.pool, s.thread_id).await);
    assert!(count(&s.pool, s.thread_id, "ChildReportTaken")
        .await
        .is_empty());
    engine.pool().close().await;
    s.close().await;
}

#[tokio::test]
async fn a_take_with_nothing_waiting_answers_empty() {
    let inputs = InputLedger::new();
    let (driver, mut driver_rx) = mpsc::unbounded_channel::<WithdrawRequest>();
    let mut loop_end = child_reports_channel().1;
    let mut pending = PendingWithdraws::new();
    let (reply, taken) = oneshot::channel();
    begin_take(
        &inputs,
        &driver,
        &loop_end,
        &unused_pool(),
        Uuid::new_v4(),
        TakeChildReportsRequest { actor: None, reply },
        &mut pending,
    );
    let withdrawn = loop_end.settled_rx.recv().await.unwrap();
    assert!(withdrawn.reports.is_empty());
    withdrawn.request.reply.send(withdrawn.reports).unwrap();
    assert!(taken.await.unwrap().is_empty());
    assert!(driver_rx.try_recv().is_err());
    assert!(pending.is_empty());
}

#[tokio::test]
async fn a_take_nobody_waits_for_withdraws_nothing() {
    let mut inputs = InputLedger::new();
    let card = Uuid::new_v4();
    inputs.forwarded_child_report(card, &sent("[a]"), None, "report".into());
    let (driver, mut driver_rx) = mpsc::unbounded_channel::<WithdrawRequest>();
    let loop_end = child_reports_channel().1;
    let mut pending = PendingWithdraws::new();
    let (reply, taken) = oneshot::channel();
    drop(taken);
    begin_take(
        &inputs,
        &driver,
        &loop_end,
        &unused_pool(),
        Uuid::new_v4(),
        TakeChildReportsRequest { actor: None, reply },
        &mut pending,
    );
    assert!(driver_rx.try_recv().is_err());
    assert!(pending.is_empty());
    assert_eq!(
        inputs.takeable_child_reports(),
        1,
        "the report stays queued"
    );
}

#[test]
fn publish_tracks_the_takeable_reports() {
    let (handle, loop_end) = child_reports_channel();
    let mut inputs = InputLedger::new();
    let card = Uuid::new_v4();
    let report = sent("[a]");
    inputs.forwarded_child_report(card, &report, None, "report".into());
    loop_end.publish(inputs.takeable_child_reports());
    assert_eq!(*handle.waiting_rx.borrow(), 1);
    assert!(inputs.pend_child_report(
        card,
        PendingTake {
            batch: Uuid::new_v4(),
            actor: None
        }
    ));
    loop_end.publish(inputs.takeable_child_reports());
    assert_eq!(*handle.waiting_rx.borrow(), 0);
}

#[tokio::test]
async fn a_take_whose_offer_cannot_be_persisted_is_not_handed_to_http_and_retries() {
    let mut inputs = InputLedger::new();
    let card = Uuid::new_v4();
    let report = sent("[a]");
    inputs.forwarded_child_report(card, &report, None, "report a".into());
    let (bus, _rx) = EventBus::new(unused_pool());
    let loop_end = child_reports_channel().1;
    let (reply, taken) = oneshot::channel();
    let withdrawn = WithdrawnReports {
        request: TakeChildReportsRequest { actor: None, reply },
        reports: vec![ChildReport {
            card_id: card,
            text: "report a".into(),
        }],
    };
    let retries = settle_take(
        &bus,
        Uuid::new_v4(),
        &mut inputs,
        &loop_end.expire_tx,
        withdrawn,
    )
    .await;
    assert!(
        taken.await.unwrap().is_empty(),
        "an unpersisted offer must never be handed to HTTP"
    );
    only_retry(retries, card);
    assert!(!inputs.owes(report.uuid));
    assert!(!inputs.forwarded_here(card));
}

#[tokio::test]
async fn duplicate_reentry_is_dropped_after_coding_agent_input_read() {
    let s = Session::new().await;
    let card = crate::test_support::seed_thread_event(
        &s.bus,
        s.thread_id,
        ThreadEvent::ChildThreadCompleted {
            never_started: false,
            child_terminal_event_id: None,
            child_thread_id: Uuid::new_v4(),
            child_thread_title: None,
            status: crate::engine::thread_events::ChildCompletionStatus::Success,
            summary: "child finished".into(),
            pending_change_ids: vec![],
            sub_thread_pending_changes: vec![],
            integrated_branch: None,
        },
    )
    .await;
    crate::test_support::seed_thread_event(
        &s.bus,
        s.thread_id,
        ThreadEvent::CodingAgentInputRead {
            input_event_id: card,
            started_turn: false,
            verbatim: false,
        },
    )
    .await;
    let (completion, answered) = oneshot::channel();
    let mut reentry = AgentUserInput {
        text: "[a]".into(),
        images: None,
        origin_event_id: Some(card),
        kind: crate::engine::AgentInputKind::ReentryFromEngine,
        completion: Some(completion),
    };
    assert!(drop_duplicate_child_report(&s.pool, s.thread_id, &s.inputs, card, &mut reentry).await);
    assert!(reentry.completion.is_none());
    assert_eq!(answered.await.unwrap(), InputAnswered::TurnEnded);
    s.close().await;
}
