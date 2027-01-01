use super::lane_landing_restored_hook_tests::{setup_branch_with_two_snapshots, test_driver};
use super::*;
use crate::engine::agent_host::{NoAgentHost, RecordedEngineTurn};
use crate::engine::thread_events::CancelCause;
use crate::engine::thread_events::HoldLiftCause;
use crate::test_support::{boot_mock_engine_with_host, setup_test_db, teardown_test_db};
use tokio::sync::mpsc;

const REFUSED: &str = "API Error: Connection refused (ECONNREFUSED)";

struct OpenBatch {
    pool: sqlx::PgPool,
    db: String,
    _engine: Arc<crate::engine::LucidosEngine>,
    _dirs: (tempfile::TempDir, tempfile::TempDir),
    driver: Driver,
    lane_rx: mpsc::UnboundedReceiver<LaneMsg>,
    turns: mpsc::UnboundedReceiver<RecordedEngineTurn>,
    batch: ResolvingBatch,
    change_id: Uuid,
    _redecided: mpsc::UnboundedReceiver<(Uuid, String)>,
}

impl OpenBatch {
    async fn new(branch: &str) -> Self {
        let (pool, db) = setup_test_db().await;
        let (engine_turn_tx, turns) = mpsc::unbounded_channel();
        let (redecide_tx, redecided) = mpsc::unbounded_channel();
        let host = Arc::new(NoAgentHost {
            engine_turn_tx: Some(engine_turn_tx),
            redecide_tx: Some(redecide_tx),
            ..NoAgentHost::default()
        });
        let (engine, workspace) = boot_mock_engine_with_host(&db, host).await;
        let (tmp, repo, service, _, change_id, snapshot_sha, _) =
            setup_branch_with_two_snapshots(&pool, &engine, branch, true, false).await;
        let lane_rx = service.take_landing_lane_rx().expect("lane receiver");
        let base = branch_head_sha(&repo, "main").await.expect("main sha");
        let member = LaneMember {
            change_id,
            snapshot_sha,
            remote: None,
        };
        let batch = ResolvingBatch::new(Uuid::new_v4(), base, Uuid::new_v4(), vec![member]);
        let mut driver = test_driver(service, repo);
        driver.lane.open_batch(batch.clone());
        crate::test_support::start_cc_session(
            &driver.engine.event_bus,
            batch.lane_thread_id,
            &lane_branch(batch.batch_id),
            None,
        )
        .await;
        Self {
            pool,
            db,
            _engine: engine,
            _dirs: (tmp, workspace),
            driver,
            lane_rx,
            turns,
            batch,
            change_id,
            _redecided: redecided,
        }
    }

    async fn end(&mut self, end: LaneThreadEnd) {
        let (batch_id, thread_id) = (self.batch.batch_id, self.batch.lane_thread_id);
        self.driver
            .handle(LaneMsg::ThreadEnded {
                batch_id,
                thread_id,
                end,
            })
            .await;
    }

    async fn unreachable(&mut self) -> Uuid {
        self.end(LaneThreadEnd::ModelUnreachable(REFUSED.into()))
            .await;
        self.wait_id().expect("the batch waits")
    }

    async fn run_started(&mut self) {
        let batch_id = self.batch.batch_id;
        self.driver.handle(LaneMsg::RunStarted { batch_id }).await;
    }

    async fn retry_due(&mut self, wait: Uuid) {
        self.driver.handle(LaneMsg::ModelRetryDue(wait)).await;
    }

    async fn fail_to_start(&mut self, turn: RecordedEngineTurn, error: &str) {
        (turn.on_failure)(error);
        let message = self.lane_rx.recv().await.expect("the callback reports");
        assert!(matches!(message, LaneMsg::TurnFailed { .. }));
        self.driver.handle(message).await;
    }

    /// INVARIANT: Runs on paused time, so only an armed timer can end it.
    async fn retry_timer(&mut self, wait: Uuid) -> Duration {
        tokio::time::pause();
        let asked = tokio::time::Instant::now();
        loop {
            match self.lane_rx.recv().await.expect("lane channel") {
                LaneMsg::ModelRetryDue(due) if due == wait => break,
                _ => {}
            }
        }
        let waited = asked.elapsed();
        tokio::time::resume();
        waited
    }

    fn wait_id(&self) -> Option<Uuid> {
        self.driver.model_outage.wait_id()
    }

    fn line(&self) -> Option<String> {
        let service = &self.driver.engine;
        service.landing_lane_snapshot().waiting_for_model
    }

    async fn retries(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE thread_id = $1 \
             AND event_type = 'ContinuationRequested' AND payload->>'reason' = $2",
        )
        .bind(self.batch.lane_thread_id)
        .bind(LANE_MODEL_RETRY_REASON)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    fn send_turn(&mut self) -> RecordedEngineTurn {
        let (batch_id, thread_id) = (self.batch.batch_id, self.batch.lane_thread_id);
        self.driver
            .send_lane_turn(batch_id, thread_id, "Merge main.".into());
        self.turns.try_recv().expect("the turn is sent")
    }

    fn is_open(&self) -> bool {
        self.driver
            .lane
            .resolving_batch(self.batch.batch_id)
            .is_some()
    }

    /// INVARIANT: Sent as the owner's device. A Stop from anyone else is no Stop.
    async fn owner_event(&self, event: ThreadEvent) {
        self.driver
            .engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id: self.batch.lane_thread_id,
                event,
                meta: EventMeta::with_actor(Some(MessageOrigin::Device {
                    device_id: "test-device".into(),
                })),
            })
            .await
            .unwrap();
    }

    async fn notifications(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM notifications WHERE title = $1")
            .bind(MODEL_WAIT_TITLE)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn failure(&self) -> Option<String> {
        sqlx::query_scalar(
            "SELECT payload->'data'->>'reason' FROM events WHERE event_type = 'LaneBatchFailed'",
        )
        .fetch_optional(&self.pool)
        .await
        .unwrap()
    }

    async fn change_is_pending(&self) -> bool {
        let changes = self.driver.engine.changes();
        let change = changes.get_by_id(self.change_id).await.unwrap();
        change.expect("change").status() == ChangeStatus::Pending
    }

    async fn close(self) {
        teardown_test_db(&self.db).await;
    }
}

#[tokio::test]
async fn a_failed_run_pauses_with_its_branch_and_duty_through_recovery() {
    use lucidos_engine::engine::ports::landing::unanswered_run_end;
    let mut lane = OpenBatch::new("pause").await;
    let batch_id = lane.batch.batch_id;
    let thread_id = lane.batch.lane_thread_id;
    let tree = LaneWorktree::of(&lane.driver.workspace, batch_id);
    ensure_lane_worktree(
        &lane.driver.repo_root,
        &lane.driver.workspace,
        &tree,
        &lane.batch.base_sha,
        None,
    )
    .await
    .unwrap();
    let bus = &lane.driver.engine.event_bus;
    bus.emit(BusEvent::System(SystemEvent::LaneBatchStarted {
        batch_id,
        lane_thread_id: thread_id,
        base_sha: lane.batch.base_sha.clone(),
        members: lane.batch.members().cloned().collect(),
    }))
    .await
    .unwrap();
    let error = "API Error: 401";
    let failure = bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ResponseFailed {
                error: error.into(),
                agent_exit: None,
                provider_error: None,
                spend_cap: None,
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap()
        .unwrap();
    lane.end(unanswered_run_end(Err(error), false).unwrap())
        .await;
    assert_eq!(lane.failure().await, None);
    assert!(lane.is_open() && lane.wait_id().is_none() && lane.turns.is_empty());
    let new_turn: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM events WHERE thread_id=$1 AND event_type IN ('MessageReceived','ContinuationRequested') AND sequence > (SELECT sequence FROM events WHERE id=$2))")
        .bind(thread_id).bind(failure.event_id).fetch_one(&lane.pool).await.unwrap();
    assert!(!new_turn);
    let state = lane_thread_state(&lane.pool, thread_id, &tree.branch)
        .await
        .unwrap();
    assert!(matches!(
        batch_recovery(state),
        BatchRecovery::AwaitLaneThread
    ));
    let duty = super::super::lane_duty_for_run(
        &lane.pool,
        &lane.driver.workspace,
        &lane.driver.repo_root,
        thread_id,
        Uuid::new_v4(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(duty.batch_id, batch_id);
    assert_eq!(
        branch_head_sha(&lane.driver.repo_root, &tree.branch)
            .await
            .unwrap(),
        lane.batch.base_sha
    );
    lane.close().await;
}

#[tokio::test]
async fn a_missing_base_fails_the_first_worktree_creation() {
    let mut lane = OpenBatch::new("missing-base").await;
    lane.batch.base_sha = "no-such-revision".into();
    lane.driver.open_lane_thread(&lane.batch);
    let answer = tokio::time::timeout(Duration::from_secs(30), lane.lane_rx.recv())
        .await
        .unwrap()
        .unwrap();
    lane.driver.handle(answer).await;
    assert!(lane
        .failure()
        .await
        .unwrap()
        .contains("could not create its worktree"));
    assert!(!lane.is_open());
    lane.close().await;
}

fn minutes(count: u64) -> std::ops::Range<Duration> {
    Duration::from_secs(count * 60 - 5)..Duration::from_secs(count * 60 + 5)
}

#[tokio::test]
async fn an_unreachable_model_keeps_the_batch_open_and_retries_with_growing_pauses() {
    let mut lane = OpenBatch::new("wait-retry").await;
    let first = lane.unreachable().await;
    assert!(lane.is_open());
    assert_eq!(lane.failure().await, None);
    assert_eq!(lane.line().as_deref(), Some(REFUSED));
    assert_eq!(lane.notifications().await, 1);
    assert_eq!(lane.retries().await, 0, "nothing before the pause ends");
    assert!(minutes(1).contains(&lane.retry_timer(first).await));

    lane.retry_due(first).await;
    assert_eq!(lane.retries().await, 1);
    assert!(lane.turns.try_recv().is_err(), "a retry stores no message");
    assert_eq!(lane.line().as_deref(), Some(REFUSED), "no run yet");
    assert!(minutes(1).contains(&lane.retry_timer(first).await));
    lane.retry_due(first).await;
    assert_eq!(
        lane.retries().await,
        2,
        "a retry no run took is asked again"
    );

    lane.run_started().await;
    assert_eq!(lane.line(), None, "the line goes as the run starts");
    lane.retry_due(first).await;
    assert_eq!(lane.retries().await, 2, "a run makes the timer stale");
    let second = lane.unreachable().await;
    assert!(minutes(2).contains(&lane.retry_timer(second).await));
    assert_eq!(lane.notifications().await, 1, "one outage notifies once");

    lane.run_started().await;
    lane.end(LaneThreadEnd::Stopped).await;
    lane.run_started().await;
    let fresh = lane.unreachable().await;
    assert!(minutes(1).contains(&lane.retry_timer(fresh).await));
    assert_eq!(lane.notifications().await, 2);
    lane.close().await;
}

#[tokio::test]
async fn the_notification_opens_the_lane_thread() {
    let mut lane = OpenBatch::new("wait-tap").await;
    lane.unreachable().await;
    let tap: serde_json::Value =
        sqlx::query_scalar("SELECT tap FROM notifications WHERE title = $1")
            .bind(MODEL_WAIT_TITLE)
            .fetch_one(&lane.pool)
            .await
            .unwrap();
    let thread_id = lane.batch.lane_thread_id.to_string();
    assert_eq!(tap["to"]["target"], "thread", "{tap}");
    assert_eq!(tap["to"]["id"], thread_id.as_str(), "{tap}");
    lane.close().await;
}

#[tokio::test]
async fn entering_the_wait_drops_every_earlier_landing_decision() {
    let mut lane = OpenBatch::new("wait-decisions").await;
    let decision = Some((lane.batch.batch_id, lane.batch.lane_thread_id));
    lane.driver.deferred_landing = decision;
    lane.driver.batch_waiting_for_origin = decision;
    lane.driver.landing = Some(lane.batch.batch_id);
    lane.unreachable().await;

    lane.driver.handle(LaneMsg::ThreadSettleChanged(None)).await;
    lane.driver.land_batch_waiting_for_origin().await;
    assert_eq!(lane.driver.landing, None);
    assert_eq!(lane.driver.deferred_landing, None);
    assert_eq!(lane.driver.batch_waiting_for_origin, None);
    assert!(lane.wait_id().is_some());
    assert_eq!(lane.retries().await, 0);
    lane.close().await;
}

#[tokio::test]
async fn one_failed_turn_counts_once() {
    let mut lane = OpenBatch::new("wait-once").await;
    lane.unreachable().await;
    let answered = lane.send_turn();
    lane.run_started().await;
    let wait = lane.unreachable().await;
    lane.fail_to_start(answered, REFUSED).await;
    assert_eq!(lane.wait_id(), Some(wait), "the run answered for itself");

    let superseded = lane.send_turn();
    lane.run_started().await;
    lane.fail_to_start(superseded, "disk full").await;
    assert!(lane.is_open(), "a newer run answers for the batch");

    lane.unreachable().await;
    let no_run = lane.send_turn();
    lane.fail_to_start(no_run, REFUSED).await;
    assert!(
        lane.wait_id().is_some(),
        "a turn with no run is classified too"
    );
    assert_eq!(lane.notifications().await, 1);

    let no_run = lane.send_turn();
    lane.fail_to_start(no_run, "disk full").await;
    assert_eq!(
        lane.failure().await.as_deref(),
        Some("The lane thread's turn could not start: disk full")
    );
    assert!(lane.change_is_pending().await);
    lane.close().await;
}

#[tokio::test]
async fn a_run_the_user_starts_ends_the_wait() {
    let mut lane = OpenBatch::new("wait-continue").await;
    let wait = lane.unreachable().await;
    lane.run_started().await;
    assert_eq!(lane.line(), None);
    lane.retry_due(wait).await;
    assert_eq!(lane.retries().await, 0, "the old deadline sends nothing");

    let next = lane.unreachable().await;
    assert_eq!(lane.line().as_deref(), Some(REFUSED));
    lane.retry_due(next).await;
    assert_eq!(lane.retries().await, 1, "the newer wait still retries");
    lane.close().await;
}

#[tokio::test]
async fn a_hold_blocks_a_due_retry_and_the_wait_tries_again() {
    let mut lane = OpenBatch::new("wait-hold").await;
    let hold_id = Uuid::new_v4();
    let root_thread_id = lane.batch.lane_thread_id;
    lane.owner_event(ThreadEvent::ThreadHoldPlaced {
        hold_id,
        root_thread_id,
        reason: "owner paused".into(),
    })
    .await;
    let wait = lane.unreachable().await;
    lane.retry_timer(wait).await;
    lane.retry_due(wait).await;
    assert_eq!(lane.retries().await, 0);
    assert_eq!(lane.line().as_deref(), Some(REFUSED));
    assert!(minutes(1).contains(&lane.retry_timer(wait).await));

    lane.owner_event(ThreadEvent::ThreadHoldLifted {
        hold_id,
        cause: HoldLiftCause::Resume,
    })
    .await;
    lane.retry_due(wait).await;
    assert_eq!(lane.retries().await, 1);
    lane.close().await;
}

#[tokio::test]
async fn a_stop_ends_the_wait_and_keeps_the_batch() {
    let mut lane = OpenBatch::new("wait-stop").await;
    let wait = lane.unreachable().await;
    lane.owner_event(ThreadEvent::ResponseCanceled {
        text: String::new(),
        images: Vec::new(),
        model: None,
        reasoning_effort: None,
        cause: CancelCause::UserStop,
    })
    .await;
    lane.retry_due(wait).await;
    assert_eq!(lane.retries().await, 0);
    assert!(lane.is_open());
    assert_eq!((lane.wait_id(), lane.line()), (None, None));
    lane.close().await;
}

#[tokio::test]
async fn cancel_and_a_closed_lane_thread_end_the_wait() {
    for close_thread in [false, true] {
        let mut lane = OpenBatch::new("wait-cancel").await;
        let wait = lane.unreachable().await;
        let (reply, _answer) = oneshot::channel();
        let message = if close_thread {
            LaneMsg::ThreadClosed {
                thread_id: lane.batch.lane_thread_id,
                actor: None,
            }
        } else {
            LaneMsg::Cancel {
                batch_id: lane.batch.batch_id,
                actor: None,
                reply,
            }
        };
        lane.driver.handle(message).await;
        assert!(lane.failure().await.is_some());
        assert_eq!(lane.line(), None);
        assert!(lane.change_is_pending().await);
        lane.retry_due(wait).await;
        assert_eq!(lane.retries().await, 0, "a stale timer does nothing");
        lane.close().await;
    }
}

#[tokio::test]
async fn a_restart_arms_the_wait_again_without_a_second_notification() {
    let mut lane = OpenBatch::new("wait-restart").await;
    let thread_id = lane.batch.lane_thread_id;
    let bus = &lane.driver.engine.event_bus;
    let request = bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::ContinuationRequested {
                reason: "user_clicked_continue".into(),
            },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap()
        .expect("persisted");
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ResponseFailed {
            error: REFUSED.into(),
            spend_cap: None,
            agent_exit: None,
            provider_error: None,
        },
        meta: EventMeta {
            request_event_id: Some(request.event_id),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();

    lane.driver.restore_batch(lane.batch.clone()).await;
    lane.driver.publish();
    assert!(lane.is_open());
    assert_eq!(lane.line().as_deref(), Some(REFUSED));
    assert_eq!(lane.notifications().await, 0);
    let wait = lane.wait_id().expect("the wait is armed again");
    assert!(minutes(1).contains(&lane.retry_timer(wait).await));
    lane.retry_due(wait).await;
    assert_eq!(lane.retries().await, 1);
    lane.close().await;
}
