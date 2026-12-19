use super::*;
use crate::engine::agent_session::input_ledger::{ReadInput, Settled};
use crate::runtime::{AgentInput, CodingAgent};
use crate::test_support::{setup_test_db, teardown_test_db};
use futures::{FutureExt, StreamExt};

fn sent(text: &str) -> AgentInput {
    AgentInput {
        defer_on_steer_failure: false,
        text: text.into(),
        images: Vec::new(),
        uuid: Uuid::new_v4(),
    }
}

fn unused_driver() -> mpsc::UnboundedSender<WithdrawRequest> {
    mpsc::unbounded_channel().0
}

fn request(input_event_id: Uuid) -> (WithdrawInputRequest, oneshot::Receiver<InputWithdrawal>) {
    let (reply, answer) = oneshot::channel();
    let request = WithdrawInputRequest {
        input_event_id,
        actor: None,
        purpose: WithdrawPurpose::Remove,
        reply,
    };
    (request, answer)
}

fn unused_pool() -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused@127.0.0.1:1/unused")
        .unwrap()
}

async fn reads(pool: &sqlx::PgPool, thread_id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM events \
         WHERE thread_id = $1 AND event_type = 'CodingAgentInputRead'",
    )
    .bind(thread_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn tombstones(pool: &sqlx::PgPool, thread_id: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT payload->>'removed_message_id' FROM events \
         WHERE thread_id = $1 AND event_type = 'QueuedMessageRemoved'",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn an_input_this_session_read_is_already_read() {
    let id = Uuid::new_v4();
    let queued = sent("queued");
    let mut inputs = InputLedger::new();
    inputs.forwarded(vec![id], &queued, None);
    inputs.observe(&crate::runtime::AgentEvent::InputRead { input: queued.uuid });
    let (driver, mut driver_rx) = mpsc::unbounded_channel();
    let mut pending = PendingWithdraws::new();
    let (withdraw, answer) = request(id);
    begin_withdraw(
        &inputs,
        &driver,
        &unused_pool(),
        Uuid::new_v4(),
        withdraw,
        &mut pending,
    );
    assert_eq!(answer.await.unwrap(), InputWithdrawal::AlreadyRead);
    assert!(driver_rx.try_recv().is_err(), "Claude Code is never asked");
    assert!(pending.is_empty());
}

#[tokio::test]
async fn an_unread_input_this_session_never_forwarded_is_withdrawn() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let id = Uuid::new_v4();
    forwarded_in_the_store(&bus, thread_id, id).await;
    let mut inputs = InputLedger::new();
    let (driver, mut driver_rx) = mpsc::unbounded_channel();
    let mut pending = PendingWithdraws::new();
    let (withdraw, answer) = request(id);
    begin_withdraw(&inputs, &driver, &pool, thread_id, withdraw, &mut pending);
    let back = pending.next().await.expect("the store answers");
    finish_withdraw(&bus, thread_id, &mut inputs, back).await;

    assert_eq!(answer.await.unwrap(), InputWithdrawal::Withdrawn);
    assert!(driver_rx.try_recv().is_err(), "Claude Code is never asked");
    assert_eq!(tombstones(&pool, thread_id).await, [id.to_string()]);
    assert_eq!(reads(&pool, thread_id).await, 0);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_input_an_earlier_session_read_is_already_read() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let id = Uuid::new_v4();
    read_in_the_store(&bus, thread_id, id).await;
    let mut inputs = InputLedger::new();
    let mut pending = PendingWithdraws::new();
    let (withdraw, answer) = request(id);
    begin_withdraw(
        &inputs,
        &unused_driver(),
        &pool,
        thread_id,
        withdraw,
        &mut pending,
    );
    let back = pending.next().await.expect("the store answers");
    finish_withdraw(&bus, thread_id, &mut inputs, back).await;

    assert_eq!(answer.await.unwrap(), InputWithdrawal::AlreadyRead);
    assert!(tombstones(&pool, thread_id).await.is_empty());

    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn read_in_the_store(bus: &EventBus, thread_id: Uuid, id: Uuid) {
    forwarded_in_the_store(bus, thread_id, id).await;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::CodingAgentInputRead {
            input_event_id: id,
            started_turn: false,
            verbatim: false,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
}

async fn forwarded_in_the_store(bus: &EventBus, thread_id: Uuid, id: Uuid) {
    crate::test_support::start_cc_session(bus, thread_id, "work", None).await;
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::CodingAgentPromptSent {
            text: "forwarded".into(),
            coding_agent: CodingAgent::ClaudeCode,
            origin: None,
            input_event_id: Some(id),
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_driver_that_ended_refuses() {
    let id = Uuid::new_v4();
    let mut inputs = InputLedger::new();
    inputs.forwarded(vec![id], &sent("queued"), None);
    let (driver, driver_rx) = mpsc::unbounded_channel();
    drop(driver_rx);
    let mut pending = PendingWithdraws::new();
    let (withdraw, _answer) = request(id);
    begin_withdraw(
        &inputs,
        &driver,
        &unused_pool(),
        Uuid::new_v4(),
        withdraw,
        &mut pending,
    );
    let back = pending.next().await.expect("the answer lands");
    assert_eq!(
        back.outcome,
        InputWithdrawal::Refused(NO_LIVE_SESSION.to_string())
    );
}

#[tokio::test]
async fn a_withdrawn_input_leaves_the_ledger_and_records_its_tombstone() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let id = Uuid::new_v4();
    let queued = sent("never mind");
    let mut inputs = InputLedger::new();
    inputs.forwarded(vec![id], &queued, None);

    let (driver, mut driver_rx) = mpsc::unbounded_channel();
    let mut pending = PendingWithdraws::new();
    let (withdraw, answer) = request(id);
    begin_withdraw(&inputs, &driver, &pool, thread_id, withdraw, &mut pending);
    let asked: WithdrawRequest = driver_rx.recv().await.expect("Claude Code is asked");
    assert_eq!(asked.input_uuid, queued.uuid);
    asked.reply.send(InputWithdrawal::Withdrawn).unwrap();

    settle_answered_withdraws(&bus, thread_id, &mut inputs, &mut pending).await;
    assert_eq!(answer.await.unwrap(), InputWithdrawal::Withdrawn);
    assert_eq!(inputs.owed(), 0);
    assert_eq!(tombstones(&pool, thread_id).await, [id.to_string()]);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_refused_withdraw_records_nothing() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let id = Uuid::new_v4();
    let mut inputs = InputLedger::new();
    inputs.forwarded(vec![id], &sent("queued"), None);

    for outcome in [
        InputWithdrawal::AlreadyRead,
        InputWithdrawal::Refused("no".into()),
    ] {
        let (withdraw, answer) = request(id);
        let back = WithdrawAnswered {
            request: withdraw,
            outcome: outcome.clone(),
        };
        finish_withdraw(&bus, thread_id, &mut inputs, back).await;
        assert_eq!(answer.await.unwrap(), outcome);
    }
    assert_eq!(inputs.owed(), 1);
    assert!(tombstones(&pool, thread_id).await.is_empty());

    pool.close().await;
    teardown_test_db(&db_name).await;
}

fn sessions_with(
    session: AgentSession,
    thread_id: Uuid,
) -> std::sync::Arc<Mutex<HashMap<Uuid, AgentSession>>> {
    std::sync::Arc::new(Mutex::new(HashMap::from([(thread_id, session)])))
}

fn unused_bus() -> EventBus {
    EventBus::new(unused_pool()).0
}

const QUICK: Duration = Duration::from_secs(5);

#[tokio::test]
async fn a_thread_without_a_live_session_has_no_run_loop_to_ask() {
    let bus = unused_bus();
    let outcome = withdraw_from_session(
        &bus,
        &std::sync::Arc::new(Mutex::new(HashMap::new())),
        Uuid::new_v4(),
        Uuid::new_v4(),
        None,
        QUICK,
    )
    .await;
    assert_eq!(outcome, None);
}

#[tokio::test]
async fn a_session_answers_through_its_run_loop() {
    let bus = unused_bus();
    for coding_agent in [CodingAgent::ClaudeCode, CodingAgent::Codex] {
        let thread_id = Uuid::new_v4();
        let message = Uuid::new_v4();
        let (mut session, _msg_rx) = AgentSession::for_test();
        session.coding_agent = coding_agent;
        let (withdraw_tx, mut withdraw_rx) = mpsc::unbounded_channel();
        session.withdraw_tx = withdraw_tx;
        let run_loop = tokio::spawn(async move {
            let request: WithdrawInputRequest = withdraw_rx.recv().await.unwrap();
            assert_eq!(request.input_event_id, message);
            request.reply.send(InputWithdrawal::Withdrawn).unwrap();
        });
        let outcome = withdraw_from_session(
            &bus,
            &sessions_with(session, thread_id),
            thread_id,
            message,
            None,
            QUICK,
        )
        .await;
        assert_eq!(
            outcome,
            Some(InputWithdrawal::Withdrawn),
            "{coding_agent:?}"
        );
        run_loop.await.unwrap();
    }
}

#[tokio::test]
async fn a_run_loop_that_ends_first_leaves_it_to_the_claim() {
    let bus = unused_bus();
    let thread_id = Uuid::new_v4();
    let (mut session, _msg_rx) = AgentSession::for_test();
    let (withdraw_tx, mut withdraw_rx) = mpsc::unbounded_channel::<WithdrawInputRequest>();
    session.withdraw_tx = withdraw_tx;
    let run_loop = tokio::spawn(async move { drop(withdraw_rx.recv().await) });
    let outcome = withdraw_from_session(
        &bus,
        &sessions_with(session, thread_id),
        thread_id,
        Uuid::new_v4(),
        None,
        QUICK,
    )
    .await;
    assert_eq!(outcome, None);
    run_loop.await.unwrap();
}

#[tokio::test]
async fn an_unforwarded_input_is_withdrawn_immediately_even_while_starting() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let message = Uuid::new_v4();
    let (mut session, _msg_rx) = AgentSession::for_test();
    session.coding_agent = CodingAgent::Pi;
    session.phase = crate::engine::SessionPhase::Starting {
        startup_cancel: tokio_util::sync::CancellationToken::new(),
    };
    let (withdraw_tx, mut withdraw_rx) = mpsc::unbounded_channel();
    session.withdraw_tx = withdraw_tx;
    session.unforwarded_inputs.insert(message);
    let sessions = sessions_with(session, thread_id);

    // Nobody is polling `withdraw_rx` (simulating a slow startup), yet the
    // unforwarded input must withdraw immediately without timing out.
    let outcome = withdraw_from_session(
        &bus,
        &sessions,
        thread_id,
        message,
        None,
        Duration::from_millis(50),
    )
    .await;
    assert_eq!(outcome, Some(InputWithdrawal::Withdrawn));
    assert!(
        withdraw_rx.try_recv().is_err(),
        "run loop must not be asked for an unforwarded input"
    );
    {
        let guard = sessions.lock().await;
        let session = guard.get(&thread_id).unwrap();
        assert!(!session.unforwarded_inputs.contains(&message));
        assert!(session.unforwarded_withdraws.is_withdrawn(message));
    }
    assert_eq!(tombstones(&pool, thread_id).await, [message.to_string()]);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_failed_tombstone_write_rolls_back_and_retries_cleanly() {
    let (pool, db_name) = setup_test_db().await;
    let (bad_bus, _bad_rx) = EventBus::new(unused_pool());
    let (good_bus, _good_rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let message = Uuid::new_v4();
    let (mut session, _msg_rx) = AgentSession::for_test();
    let (withdraw_tx, mut withdraw_rx) = mpsc::unbounded_channel();
    session.withdraw_tx = withdraw_tx;
    session.unforwarded_inputs.insert(message);
    let sessions = sessions_with(session, thread_id);

    let first = withdraw_from_session(&bad_bus, &sessions, thread_id, message, None, QUICK).await;
    match first {
        Some(InputWithdrawal::Refused(reason)) => {
            assert!(
                !reason.contains("dropped the message"),
                "failed unforwarded withdraw must not claim the agent dropped the message: {reason}"
            );
            assert!(
                reason.contains("may still be delivered"),
                "failed unforwarded withdraw must warn that delivery may still occur: {reason}"
            );
        }
        other => panic!("expected Refused on failed tombstone write, got {other:?}"),
    }
    {
        let guard = sessions.lock().await;
        let session = guard.get(&thread_id).unwrap();
        assert!(
            session.unforwarded_inputs.contains(&message),
            "failed tombstone must leave the input unforwarded rather than silently dropping it"
        );
        assert!(!session
            .unforwarded_withdraws
            .is_withdrawn_or_pending(message));
    }

    let retry = withdraw_from_session(&good_bus, &sessions, thread_id, message, None, QUICK).await;
    assert_eq!(retry, Some(InputWithdrawal::Withdrawn));
    assert!(withdraw_rx.try_recv().is_err());
    {
        let guard = sessions.lock().await;
        let session = guard.get(&thread_id).unwrap();
        assert!(!session.unforwarded_inputs.contains(&message));
        assert!(session.unforwarded_withdraws.is_withdrawn(message));
    }
    assert_eq!(tombstones(&pool, thread_id).await, [message.to_string()]);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn cancelling_unforwarded_withdraw_does_not_roll_back_durable_removal() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let message = Uuid::new_v4();
    let (mut session, _msg_rx) = AgentSession::for_test();
    session.unforwarded_inputs.insert(message);
    let withdraws = session.unforwarded_withdraws.clone();
    let sessions = sessions_with(session, thread_id);

    // Poll until the spawned withdrawal claims the pending slot, then drop
    // the caller future to simulate a disconnected HTTP request.
    let mut fut = Box::pin(withdraw_from_session(
        &bus, &sessions, thread_id, message, None, QUICK,
    ));
    let waker = futures::task::noop_waker();
    let mut cx = std::task::Context::from_waker(&waker);
    let _ = fut.as_mut().poll(&mut cx);
    drop(fut);

    assert!(
        withdraws.wait_and_is_withdrawn(message).await,
        "detached settlement must still commit the withdrawal after caller drop"
    );
    assert_eq!(tombstones(&pool, thread_id).await, [message.to_string()]);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn unforwarded_withdraw_status_transitions_atomically() {
    use crate::engine::types::{UnforwardedWithdrawStatus, UnforwardedWithdraws};
    let withdraws = std::sync::Arc::new(UnforwardedWithdraws::default());
    let committed = Uuid::new_v4();
    let rolled_back = Uuid::new_v4();

    assert!(matches!(
        withdraws.status(committed),
        UnforwardedWithdrawStatus::None
    ));
    let guard = withdraws.begin(committed).expect("begin committed");
    assert!(matches!(
        withdraws.status(committed),
        UnforwardedWithdrawStatus::Pending(_)
    ));
    guard.commit();
    assert!(matches!(
        withdraws.status(committed),
        UnforwardedWithdrawStatus::Withdrawn
    ));

    let guard = withdraws.begin(rolled_back).expect("begin rolled_back");
    assert!(matches!(
        withdraws.status(rolled_back),
        UnforwardedWithdrawStatus::Pending(_)
    ));
    drop(guard);
    assert!(matches!(
        withdraws.status(rolled_back),
        UnforwardedWithdrawStatus::None
    ));
}

#[tokio::test]
async fn pending_unforwarded_withdraw_blocks_orphan_replay_until_settled() {
    let withdraws = std::sync::Arc::new(crate::engine::types::UnforwardedWithdraws::default());
    let committed_id = Uuid::new_v4();
    let rolled_back_id = Uuid::new_v4();
    let untouched_id = Uuid::new_v4();

    let committed_guard = withdraws.begin(committed_id).expect("first claim");
    let rolled_back_guard = withdraws.begin(rolled_back_id).expect("second claim");

    let orphan = |id: Uuid, text: &str| crate::engine::InjectedPrompt {
        text: text.to_string(),
        images: None,
        event_id: Some(id),
        mode: crate::engine::thread_events::ActorMode::Human,
        origin: None,
        spawning_event_id: None,
        kind: crate::engine::InjectedPromptKind::UserText,
    };
    let orphans = vec![
        orphan(committed_id, "withdraw me"),
        orphan(rolled_back_id, "db failed"),
        orphan(untouched_id, "keep me"),
    ];

    let tracker = withdraws.clone();
    let mut filter_task = tokio::spawn(async move { tracker.filter_orphans(orphans).await });
    tokio::task::yield_now().await;
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut filter_task)
            .await
            .is_err(),
        "orphan replay must wait for pending unforwarded withdraws to settle"
    );

    committed_guard.commit();
    drop(rolled_back_guard);

    let kept = filter_task.await.unwrap();
    let kept_ids: Vec<Option<Uuid>> = kept.into_iter().map(|p| p.event_id).collect();
    assert_eq!(kept_ids, vec![Some(rolled_back_id), Some(untouched_id)]);
}

#[tokio::test]
async fn a_timed_out_withdraw_request_is_dropped_before_asking_the_driver() {
    let id = Uuid::new_v4();
    let mut inputs = InputLedger::new();
    inputs.forwarded(vec![id], &sent("queued"), None);
    let (driver, mut driver_rx) = mpsc::unbounded_channel();
    let mut pending = PendingWithdraws::new();
    let (withdraw, answer) = request(id);
    // Simulate the HTTP caller timing out before `run_session` reaches `begin_withdraw`.
    drop(answer);
    begin_withdraw(
        &inputs,
        &driver,
        &unused_pool(),
        Uuid::new_v4(),
        withdraw,
        &mut pending,
    );
    assert!(
        driver_rx.try_recv().is_err(),
        "a timed-out withdraw must not ask the driver"
    );
    assert!(pending.is_empty());
}

fn claim(
    sessions: &mut HashMap<Uuid, AgentSession>,
    thread_id: Uuid,
) -> std::future::Ready<Result<Option<crate::engine::session_claim::ClaimedEntry>, String>> {
    let claimed = crate::engine::session_claim::claim_thread_for(
        sessions,
        thread_id,
        CodingAgent::ClaudeCode,
        crate::engine::session_claim::ClaimFor::Run,
    );
    std::future::ready(Ok(claimed.ok()))
}

#[tokio::test]
async fn an_idle_thread_records_the_tombstone_under_the_claim() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let id = Uuid::new_v4();
    forwarded_in_the_store(&bus, thread_id, id).await;
    let mut sessions = HashMap::new();
    let outcome =
        withdraw_while_claimed(claim(&mut sessions, thread_id), &bus, thread_id, id, None).await;
    assert_eq!(outcome, Some(InputWithdrawal::Withdrawn));
    assert_eq!(tombstones(&pool, thread_id).await, [id.to_string()]);
    assert_eq!(reads(&pool, thread_id).await, 0);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_idle_thread_keeps_a_message_its_agent_read() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let id = Uuid::new_v4();
    read_in_the_store(&bus, thread_id, id).await;
    let mut sessions = HashMap::new();
    let outcome =
        withdraw_while_claimed(claim(&mut sessions, thread_id), &bus, thread_id, id, None).await;
    assert_eq!(outcome, Some(InputWithdrawal::AlreadyRead));
    assert!(tombstones(&pool, thread_id).await.is_empty());

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_message_no_session_forwarded_is_not_taken_back() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let id = Uuid::new_v4();
    let mut sessions = HashMap::new();
    let outcome =
        withdraw_while_claimed(claim(&mut sessions, thread_id), &bus, thread_id, id, None).await;
    assert_eq!(
        outcome,
        Some(InputWithdrawal::Refused(NOT_YET_FORWARDED.to_string()))
    );
    assert!(tombstones(&pool, thread_id).await.is_empty());

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_held_claim_leaves_the_remove_to_the_run_loop() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let id = Uuid::new_v4();
    let mut sessions = HashMap::new();
    let _run = claim(&mut sessions, thread_id)
        .into_inner()
        .unwrap()
        .expect("the run claims");
    let outcome =
        withdraw_while_claimed(claim(&mut sessions, thread_id), &bus, thread_id, id, None).await;
    assert_eq!(outcome, None);
    assert!(tombstones(&pool, thread_id).await.is_empty());

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_withdrawal_whose_tombstone_failed_records_it_on_retry() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let id = Uuid::new_v4();
    let mut inputs = InputLedger::new();
    inputs.forwarded(vec![id], &sent("queued"), None);
    inputs.withdrawn(id);

    let (driver, mut driver_rx) = mpsc::unbounded_channel();
    let mut pending = PendingWithdraws::new();
    let (withdraw, answer) = request(id);
    begin_withdraw(&inputs, &driver, &pool, thread_id, withdraw, &mut pending);
    assert!(
        driver_rx.try_recv().is_err(),
        "Claude Code is not asked again"
    );
    settle_answered_withdraws(&bus, thread_id, &mut inputs, &mut pending).await;
    assert_eq!(answer.await.unwrap(), InputWithdrawal::Withdrawn);
    assert!(!inputs.awaits_tombstone(id));
    assert_eq!(tombstones(&pool, thread_id).await, [id.to_string()]);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_read_after_a_drop_settles_the_input_it_names() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    let [a, b] = [Uuid::new_v4(), Uuid::new_v4()];
    let mut inputs = InputLedger::new();
    inputs.forwarded(vec![a], &sent("never mind"), None);
    let b_input = sent("check the totals");
    let b_uuid = b_input.uuid;
    inputs.forwarded(vec![b], &b_input, None);

    let (driver, mut driver_rx) = mpsc::unbounded_channel();
    let mut pending = PendingWithdraws::new();
    let (withdraw, _answer) = request(a);
    begin_withdraw(&inputs, &driver, &pool, thread_id, withdraw, &mut pending);
    assert!(pending.next().now_or_never().is_none());
    let asked: WithdrawRequest = driver_rx.recv().await.unwrap();
    asked.reply.send(InputWithdrawal::Withdrawn).unwrap();

    settle_answered_withdraws(&bus, thread_id, &mut inputs, &mut pending).await;
    let replay = crate::runtime::AgentEvent::InputRead { input: b_uuid };
    assert_eq!(
        inputs.observe(&replay),
        Settled::Read(vec![ReadInput {
            event_id: b,
            verbatim: false
        }])
    );
    assert_eq!(tombstones(&pool, thread_id).await, [a.to_string()]);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn the_run_loop_settles_answered_withdraws_before_it_observes_an_agent_event() {
    const RUN_SRC: &str = include_str!("run_session/run.rs");
    assert_eq!(RUN_SRC.matches("inputs.observe(&ev)").count(), 1);
    assert_eq!(RUN_SRC.matches("settle_answered_withdraws(").count(), 1);
    let settle = RUN_SRC
        .find("settle_answered_withdraws(&self.event_bus")
        .expect("the run loop settles answered withdraws");
    let observe = RUN_SRC.find("inputs.observe(&ev)").unwrap();
    assert!(settle < observe, "the ledger must see stdout order");
}
