use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use serde_json::json;

use super::*;
use crate::core::PreferenceStore;
use crate::engine::event_bus::{EventBus, ReplayScope};
use crate::engine::thread_events::queue::{ThreadQueueKind, ThreadQueueRequest};
use crate::scheduler::user_tasks::EVENT_TRIGGER_DEPTH;
use crate::test_support::{flood_past_bus_capacity, setup_test_db, teardown_test_db};
use crate::triggers::{find_matching_event_triggers, TriggerRun};

#[derive(Debug, Clone)]
struct Offer {
    dispatch: TriggerDispatch,
    source_event_id: Uuid,
    excluded: HashSet<String>,
}

struct Recorder {
    configs: TriggerConfigs,
    queue: Option<EventBus>,
    created_on_first_offer: Mutex<Option<TriggerConfig>>,
    offers: Mutex<Vec<Offer>>,
    backup_reloads: AtomicUsize,
    judge_rechecks: AtomicUsize,
}

impl Recorder {
    fn woken(&self, offer: &Offer) -> Vec<String> {
        let configs = self.configs.read().unwrap();
        find_matching_event_triggers(
            &configs,
            &offer.dispatch.event_type,
            &offer.dispatch.payload,
            offer.dispatch.emitting_trigger_id.as_deref(),
        )
        .into_iter()
        .map(|t| t.id)
        .filter(|id| !offer.excluded.contains(id))
        .collect()
    }

    fn offers_for(&self, source_event_id: Uuid) -> Vec<Offer> {
        self.offers
            .lock()
            .unwrap()
            .iter()
            .filter(|o| o.source_event_id == source_event_id)
            .cloned()
            .collect()
    }

    fn woken_for(&self, source_event_id: Uuid) -> Vec<String> {
        self.offers_for(source_event_id)
            .iter()
            .flat_map(|o| self.woken(o))
            .collect()
    }
}

#[async_trait]
impl SchedulerEffects for Arc<Recorder> {
    async fn apply_trigger_lifecycle(&self, _: &str, _: &str) {}

    async fn rearm_cron_after_lag(&self) {}

    async fn reload_backup_schedule(&self) {
        self.backup_reloads.fetch_add(1, Ordering::SeqCst);
    }

    async fn recheck_after_judge_change(&self) {
        self.judge_rechecks.fetch_add(1, Ordering::SeqCst);
    }

    async fn refresh_trigger_waiting(&self, _: Uuid, _: &str) {}

    async fn dispatch_trigger(
        &self,
        dispatch: &TriggerDispatch,
        source_event_id: Uuid,
        excluded: &HashSet<String>,
    ) {
        let offer = Offer {
            dispatch: dispatch.clone(),
            source_event_id,
            excluded: excluded.clone(),
        };
        if let Some(bus) = &self.queue {
            for trigger_id in self.woken(&offer) {
                record_fire(bus, &trigger_id, source_event_id).await;
            }
        }
        if let Some(created) = self.created_on_first_offer.lock().unwrap().take() {
            self.configs
                .write()
                .unwrap()
                .insert(created.id.clone(), created);
        }
        self.offers.lock().unwrap().push(offer);
    }
}

async fn record_fire(bus: &EventBus, trigger_id: &str, source_event_id: Uuid) {
    record_fire_with_retry(bus, trigger_id, source_event_id, None).await;
}

async fn record_fire_with_retry(
    bus: &EventBus,
    trigger_id: &str,
    source_event_id: Uuid,
    retry_of: Option<crate::engine::thread_events::RetryOf>,
) {
    let request = ThreadQueueRequest::EventTrigger {
        retry_of,
        trigger_id: trigger_id.to_string(),
        event_type: "BuildObserved".into(),
        event_payload: json!({}),
        depth: 1,
        origin_thread_id: None,
        source_event_id: Some(source_event_id),
    };
    bus.emit(BusEvent::System(SystemEvent::ThreadQueued {
        entry_id: Uuid::new_v4(),
        kind: ThreadQueueKind::EventTrigger,
        trigger_id: Some(trigger_id.to_string()),
        trigger_name: None,
        thread_id: None,
        summary: "fire".into(),
        request: serde_json::to_value(request).unwrap(),
        requeued: false,
        actor: None,
    }))
    .await
    .unwrap();
}

fn event_trigger(id: &str, event_type: &str) -> TriggerConfig {
    TriggerConfig {
        provider: None,
        id: id.to_string(),
        name: format!("Trigger {id}"),
        slug: format!("trigger-{id}"),
        schedule: vec![],
        timezone: "UTC".to_string(),
        run: TriggerRun::Script {
            path: "scripts/run.py".to_string(),
        },
        on: vec![crate::core::event_subscription::EventSubscription {
            event_type: event_type.to_string(),
            condition: None,
        }],
        paused: false,
        last_run: None,
        last_run_status: None,
        app_id: None,
        go_to_review: false,
        group_id: None,
        side_effect_grant: vec![],
        program_grants: vec![],
        folder_grants: vec![],
        program_denies: vec![],
        folder_denies: vec![],
        coding_agent_grant: false,
        context_ceiling: None,
        mcp_servers: vec![],
        plugin_id: None,
        model: None,
        reasoning_effort: None,
        continue_key: None,
        actor: None,
    }
}

struct Harness {
    bus: EventBus,
    pool: PgPool,
    rx: tokio::sync::broadcast::Receiver<EmittedEvent>,
    recorder: Arc<Recorder>,
    groups: TriggerGroups,
    subscriber: BusSubscriber<Arc<Recorder>>,
}

impl Harness {
    async fn new(pool: &PgPool, triggers: Vec<TriggerConfig>) -> Self {
        Self::build(pool, triggers, false).await
    }

    async fn with_queue(pool: &PgPool, triggers: Vec<TriggerConfig>) -> Self {
        Self::build(pool, triggers, true).await
    }

    async fn build(pool: &PgPool, triggers: Vec<TriggerConfig>, queue: bool) -> Self {
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        let (rx, lag_replay) = LagReplay::subscribe(&bus, ReplayScope::Workspace, None);
        let configs: TriggerConfigs = Arc::new(std::sync::RwLock::new(
            triggers.into_iter().map(|t| (t.id.clone(), t)).collect(),
        ));
        let recorder = Arc::new(Recorder {
            configs: configs.clone(),
            queue: queue.then(|| bus.clone()),
            created_on_first_offer: Mutex::default(),
            offers: Mutex::default(),
            backup_reloads: AtomicUsize::default(),
            judge_rechecks: AtomicUsize::default(),
        });
        let groups: TriggerGroups = Arc::default();
        let subscriber = BusSubscriber::new(
            recorder.clone(),
            bus.clone(),
            configs,
            groups.clone(),
            lag_replay,
        );
        Self {
            bus,
            pool: pool.clone(),
            rx,
            recorder,
            groups,
            subscriber,
        }
    }

    async fn lag(&mut self) {
        flood_past_bus_capacity(&self.bus);
        let received = self.rx.recv().await;
        assert!(
            matches!(received, Err(RecvError::Lagged(_))),
            "the flood must overrun the buffer"
        );
        assert!(self.subscriber.step(received).await.is_continue());
    }

    async fn step_through(&mut self, event_id: Uuid) {
        loop {
            let received = self.rx.recv().await;
            let found = matches!(&received, Ok(frame) if frame.event_id == event_id);
            assert!(self.subscriber.step(received).await.is_continue());
            if found {
                return;
            }
        }
    }
}

fn build_observed(depth: u32) -> BusEvent {
    BusEvent::System(SystemEvent::DomainEvent {
        event_type: "BuildObserved".to_string(),
        payload: json!({"summary": "green"}),
        depth,
        transient: false,
        actor: None,
    })
}

#[tokio::test]
async fn trigger_group_delayed_frames_and_stale_reload_preserve_inline_writes() {
    use crate::ports::scheduler::trigger_group_writes::{
        create_trigger_group_locked, emit_and_apply_group_event, rename_trigger_group_locked,
    };

    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![]).await;
    let lock = tokio::sync::Mutex::new(());
    let created =
        create_trigger_group_locked(&h.groups, &h.bus, &lock, "Original", Some(100), None)
            .await
            .unwrap();
    let snapshot = load_trigger_groups(&pool).await.unwrap();
    rename_trigger_group_locked(&h.groups, &h.bus, &lock, &created.group_id, "Renamed", None)
        .await
        .unwrap();
    emit_and_apply_group_event(
        &h.groups,
        &h.bus,
        SystemEvent::TriggerGroupReordered {
            group_id: created.group_id.clone(),
            payload: json!({"group_id":created.group_id,"order":200}),
            actor: None,
        },
    )
    .await
    .unwrap();

    for _ in 0..3 {
        let received = h.rx.recv().await;
        assert!(h.subscriber.step(received).await.is_continue());
        let groups = h.groups.read().unwrap();
        assert_eq!(groups[&created.group_id].name, "Renamed");
        assert_eq!(groups[&created.group_id].order, 200);
    }
    h.groups.write().unwrap().merge(snapshot.clone());
    assert_eq!(h.groups.read().unwrap()[&created.group_id].order, 200);

    emit_and_apply_group_event(
        &h.groups,
        &h.bus,
        SystemEvent::TriggerGroupDeleted {
            group_id: created.group_id.clone(),
            payload: json!({"group_id":created.group_id}),
            actor: None,
        },
    )
    .await
    .unwrap();
    h.groups.write().unwrap().merge(snapshot);
    assert!(!h.groups.read().unwrap().contains_key(&created.group_id));
    h.lag().await;
    assert!(!h.groups.read().unwrap().contains_key(&created.group_id));
    let mut rebooted = load_trigger_groups(&pool).await.unwrap();
    let stale_frame = crate::triggers::TriggerGroupEventRow {
        seq: 1,
        event_type: "TriggerGroupCreated".into(),
        payload: json!({"group_id":created.group_id,"name":"Original","order":100}),
        created: created.created,
    };
    rebooted.apply(&stale_frame);
    assert!(!rebooted.contains_key(&created.group_id));
    drop(h);
    teardown_test_db(&db).await;
}

async fn emit_build_observed(bus: &EventBus) -> Uuid {
    bus.emit(build_observed(0))
        .await
        .unwrap()
        .expect("a domain event is persisted")
        .event_id
}

#[tokio::test]
async fn trigger_group_failed_lag_reload_retains_current_projection() {
    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![]).await;
    let created = crate::ports::scheduler::trigger_group_writes::create_trigger_group_locked(
        &h.groups,
        &h.bus,
        &tokio::sync::Mutex::new(()),
        "Retained",
        Some(100),
        None,
    )
    .await
    .unwrap();
    pool.close().await;
    h.lag().await;
    assert_eq!(h.groups.read().unwrap()[&created.group_id].name, "Retained");
    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_lag_replays_a_renamed_role_event_for_a_legacy_subscription() {
    use crate::engine::thread_events::{EventMeta, ThreadEvent};

    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![event_trigger("t-watch", "WorkItemWatched")]).await;
    let thread_id = crate::test_support::seed_coding_thread(&h.bus, None).await;
    let event = h
        .bus
        .emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::RootThreadWatched { user_id: None },
            meta: EventMeta::NONE,
        })
        .await
        .unwrap()
        .unwrap();
    h.lag().await;

    assert_eq!(h.recorder.woken_for(event.event_id), ["t-watch"]);
    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_judge_change_or_a_lag_rechecks_the_waiting_gates() {
    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![]).await;
    let changed = h
        .bus
        .emit(BusEvent::System(SystemEvent::CommandJudgeChanged {
            model: Some("gpt-6-luna".into()),
            reasoning: None,
            actor: None,
        }))
        .await
        .unwrap()
        .unwrap();
    h.step_through(changed.event_id).await;
    assert_eq!(h.recorder.judge_rechecks.load(Ordering::SeqCst), 1);

    h.lag().await;
    assert_eq!(
        h.recorder.judge_rechecks.load(Ordering::SeqCst),
        2,
        "a lag may have swallowed a judge change"
    );
    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_lag_still_reloads_the_backup_schedule() {
    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![]).await;

    PreferenceStore::set(
        &h.pool,
        &h.bus,
        prefs::BACKUP_SCHEDULE.key(),
        "0 0 3 * * *",
        None,
    )
    .await
    .unwrap();
    h.lag().await;

    assert_eq!(h.recorder.backup_reloads.load(Ordering::SeqCst), 1);

    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_lag_still_applies_a_dropped_group_change() {
    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![]).await;

    h.bus
        .emit(BusEvent::System(SystemEvent::TriggerGroupCreated {
            group_id: "g-morning".into(),
            payload: json!({"group_id": "g-morning", "name": "Morning"}),
            actor: None,
        }))
        .await
        .unwrap();
    h.lag().await;

    let name = h
        .groups
        .read()
        .unwrap()
        .get("g-morning")
        .map(|g| g.name.clone());
    assert_eq!(name.as_deref(), Some("Morning"));

    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_frame_fired_live_is_not_fired_again_by_the_replay() {
    let (pool, db) = setup_test_db().await;
    let mut h = Harness::with_queue(&pool, vec![event_trigger("t-build", "BuildObserved")]).await;

    let event_id = emit_build_observed(&h.bus).await;
    h.step_through(event_id).await;
    h.lag().await;

    assert_eq!(
        h.recorder.woken_for(event_id),
        vec!["t-build".to_string()],
        "one fire in total, live"
    );
    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_recorded_fire_excludes_its_trigger_from_the_replay() {
    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![event_trigger("t-build", "BuildObserved")]).await;

    let event_id = emit_build_observed(&h.bus).await;
    record_fire(&h.bus, "t-build", event_id).await;
    h.lag().await;

    assert!(h.recorder.woken_for(event_id).is_empty());
    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn deleting_a_source_event_with_its_fire_record_never_fires_the_trigger_again() {
    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![event_trigger("t-build", "BuildObserved")]).await;

    let event_id = emit_build_observed(&h.bus).await;
    record_fire(&h.bus, "t-build", event_id).await;
    sqlx::query(
        "DELETE FROM events WHERE id = $1 \
         OR payload->'data'->'request'->>'source_event_id' = $1::text",
    )
    .bind(event_id)
    .execute(&pool)
    .await
    .unwrap();
    h.lag().await;

    assert!(h.recorder.woken_for(event_id).is_empty());
    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_interrupted_fire_retry_keeps_its_source_event_excluded_from_replay() {
    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![event_trigger("t-build", "BuildObserved")]).await;
    let event_id = emit_build_observed(&h.bus).await;
    let deadline: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT now() + make_interval(secs => $1)")
            .bind(crate::scheduler::cut_fires::FIRE_RETRY_WINDOW_SECS as f64)
            .fetch_one(&pool)
            .await
            .unwrap();
    record_fire_with_retry(
        &h.bus,
        "t-build",
        event_id,
        Some(crate::engine::thread_events::RetryOf {
            thread_id: Uuid::new_v4(),
            deadline,
        }),
    )
    .await;
    h.lag().await;
    assert!(h.recorder.woken_for(event_id).is_empty());
    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_late_buffered_frame_the_replay_covered_is_skipped() {
    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![event_trigger("t-build", "BuildObserved")]).await;

    flood_past_bus_capacity(&h.bus);
    let late = emit_build_observed(&h.bus).await;
    let received = h.rx.recv().await;
    assert!(matches!(received, Err(RecvError::Lagged(_))));
    assert!(h.subscriber.step(received).await.is_continue());
    h.step_through(late).await;

    assert_eq!(h.recorder.offers_for(late).len(), 1);
    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_replay_never_wakes_a_trigger_with_its_own_fire() {
    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![event_trigger("t-build", "BuildObserved")]).await;

    let event_id = h
        .bus
        .emit_as_trigger(build_observed(1), Some("t-build".into()))
        .await
        .unwrap()
        .expect("persisted")
        .event_id;
    h.lag().await;

    let offered = h.recorder.offers_for(event_id);
    assert_eq!(offered.len(), 1);
    assert_eq!(
        offered[0].dispatch.emitting_trigger_id.as_deref(),
        Some("t-build")
    );
    assert!(h.recorder.woken_for(event_id).is_empty());
    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn factory_ignores_its_verdict_but_wakes_on_the_repair_landing() {
    use crate::engine::thread_events::{EventMeta, MessageOrigin, ThreadEvent};
    use crate::scheduler::user_tasks::{forget_chain_depth, register_chain_depth};

    let (pool, db) = setup_test_db().await;
    let trigger_id = "factory-main-check";
    let mut trigger = event_trigger(trigger_id, "FactoryMainCheckFailed");
    trigger
        .on
        .push(event_trigger(trigger_id, "ChangeApplied").on.remove(0));
    let mut h = Harness::new(&pool, vec![trigger]).await;
    let owner = Uuid::new_v4();
    let check_id = Uuid::new_v4();
    let verdict = EVENT_TRIGGER_DEPTH
        .scope(
            1,
            h.bus.emit_factory_main_check_event(
                "FactoryMainCheckFailed",
                json!({"check_id": check_id, "fix_thread_id": owner, "summary": "red"}),
                MessageOrigin::Api {
                    user_agent: None,
                    source_thread_id: None,
                    mode: crate::engine::thread_events::ActorMode::Agent,
                    emitting_trigger_id: Some(trigger_id.into()),
                },
                trigger_id.into(),
            ),
        )
        .await
        .unwrap()
        .unwrap()
        .event_id;
    h.step_through(verdict).await;
    assert_eq!(h.recorder.offers_for(verdict)[0].dispatch.depth, 1);
    assert!(h.recorder.woken_for(verdict).is_empty());

    let queue_entry = Uuid::new_v4();
    register_chain_depth(owner, queue_entry, 1);
    let result = h
        .bus
        .emit(BusEvent::Thread {
            thread_id: owner,
            event: ThreadEvent::ChangeApplied {
                content: Default::default(),
                change_id: Uuid::new_v4().to_string(),
                requires_restart: false,
                client_update: false,
                commits: vec!["c".into()],
                thread_title: None,
                actor: None,
                pre_merge_sha: Some("b".into()),
                post_merge_sha: Some("c".into()),
                landing_merge_sha: Some("c".into()),
                path: String::new(),
            },
            meta: EventMeta::NONE,
        })
        .await;
    forget_chain_depth(owner, queue_entry);
    let landing = result.unwrap().unwrap().event_id;
    h.lag().await;
    let offers = h.recorder.offers_for(landing);
    assert_eq!(offers.len(), 1);
    assert_eq!(offers[0].dispatch.origin_thread_id, Some(owner));
    assert_eq!(offers[0].dispatch.depth, 1);
    assert_eq!(offers[0].dispatch.emitting_trigger_id, None);
    assert_eq!(h.recorder.woken_for(landing), vec![trigger_id]);
    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_replay_dispatches_at_the_live_depth() {
    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![event_trigger("t-build", "BuildObserved")]).await;

    let event_id = h
        .bus
        .emit(build_observed(3))
        .await
        .unwrap()
        .expect("persisted")
        .event_id;
    h.lag().await;

    let offered = h.recorder.offers_for(event_id);
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0].dispatch.depth, 3);
    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_replay_never_wakes_a_trigger_created_after_the_event() {
    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![event_trigger("t-new", "BuildObserved")]).await;

    let event_id = emit_build_observed(&h.bus).await;
    h.bus
        .emit(BusEvent::System(SystemEvent::TriggerCreated {
            trigger_id: "t-new".into(),
            payload: json!({"id": "t-new"}),
            actor: None,
        }))
        .await
        .unwrap();
    h.lag().await;

    let offered = h.recorder.offers_for(event_id);
    assert_eq!(offered.len(), 1);
    assert!(offered[0].excluded.contains("t-new"));
    assert!(h.recorder.woken_for(event_id).is_empty());
    drop(h);
    teardown_test_db(&db).await;
}

async fn stored_row(pool: &PgPool, event_id: Uuid) -> StoredTriggerCarrier {
    sqlx::query_as(
        "SELECT id, sequence, event_type, payload, thread_id, trigger_chain_depth, \
                emitting_trigger_id \
         FROM events WHERE id = $1",
    )
    .bind(event_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_stored_row_dispatches_exactly_like_its_live_frame() {
    use crate::engine::thread_events::{
        ActorMode, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
    };

    let (pool, db) = setup_test_db().await;
    let (bus, _callback_rx) = EventBus::new(pool.clone());
    let mut rx = bus.subscribe();

    let carriers = [
        BusEvent::Thread {
            thread_id: Uuid::new_v4(),
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "fired".into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                mode: ActorMode::Human,
                model: None,
                reasoning_effort: None,
                origin: None,
            },
            meta: EventMeta {
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        },
        BusEvent::System(SystemEvent::TriggerExecuted {
            trigger_id: "t-1".into(),
            payload: json!({"last_run": "now"}),
        }),
        BusEvent::System(SystemEvent::DomainEvent {
            event_type: "BuildObserved".into(),
            payload: json!({"summary": "green"}),
            depth: 2,
            transient: false,
            actor: Some(MessageOrigin::Device {
                device_id: "device-1".into(),
            }),
        }),
    ];

    for carrier in carriers {
        let event_id = EVENT_TRIGGER_DEPTH
            .scope(2, bus.emit_as_trigger(carrier, Some("t-1".into())))
            .await
            .unwrap()
            .expect("persisted")
            .event_id;
        let live = loop {
            let frame = rx.recv().await.unwrap();
            if frame.event_id == event_id {
                break frame;
            }
        };
        let live = trigger_dispatch(&live).expect("a trigger carrier");
        let stored = stored_trigger_dispatch(&stored_row(&pool, event_id).await)
            .expect("the stored row is a trigger carrier too");
        assert_eq!(stored, live, "{} differs on replay", live.event_type);
        assert_eq!(stored.depth, 2);
        assert_eq!(stored.emitting_trigger_id.as_deref(), Some("t-1"));
    }

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_replay_never_redecides_a_frame_seen_live() {
    let (pool, db) = setup_test_db().await;
    let mut paused = event_trigger("t-build", "BuildObserved");
    paused.paused = true;
    let mut h = Harness::new(&pool, vec![paused]).await;

    let event_id = emit_build_observed(&h.bus).await;
    h.step_through(event_id).await;
    assert_eq!(
        h.recorder.offers_for(event_id).len(),
        1,
        "the live offer, decided while the trigger was paused"
    );
    h.recorder
        .configs
        .write()
        .unwrap()
        .get_mut("t-build")
        .unwrap()
        .paused = false;
    h.lag().await;

    assert_eq!(
        h.recorder.offers_for(event_id).len(),
        1,
        "the replay offered the frame seen live a second time"
    );
    drop(h);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_replay_never_wakes_a_trigger_created_while_it_runs() {
    let (pool, db) = setup_test_db().await;
    let mut h = Harness::new(&pool, vec![event_trigger("t-build", "BuildObserved")]).await;
    *h.recorder.created_on_first_offer.lock().unwrap() =
        Some(event_trigger("t-new", "BuildObserved"));

    emit_build_observed(&h.bus).await;
    let second = emit_build_observed(&h.bus).await;
    h.lag().await;

    assert_eq!(h.recorder.woken_for(second), vec!["t-build".to_string()]);
    drop(h);
    teardown_test_db(&db).await;
}
