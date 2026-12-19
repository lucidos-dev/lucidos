use std::collections::HashMap;
use std::sync::RwLock;

use uuid::Uuid;

use super::{
    describe_spawn_refusal, record_spawn_refusal, spawn_provenance, spawn_verdict, RefusedOrigin,
    SpawnGateExt, SpawnRefusal, SpawnRoot,
};
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::thread_events::{
    ActorMode, EngineReason, EventChannel, EventMeta, MessageOrigin, SpawnVerdict, ThreadDirection,
    ThreadEvent,
};
use crate::test_support::{message_received, setup_test_db, teardown_test_db};
use crate::triggers::TriggerConfig;

const TRIGGER: &str = "trig-gate";

struct SpawnRefused {
    refusal: SpawnRefusal,
    notice: Option<crate::scheduler::user_tasks::TriggerNotification>,
}

async fn enforce_spawn_gate(
    bus: &EventBus,
    configs: &RwLock<HashMap<String, TriggerConfig>>,
    thread_id: Uuid,
    origin_id: Uuid,
) -> Result<(), SpawnRefused> {
    let provenance = spawn_provenance(bus.pool(), thread_id).await;
    let Some(refusal) = describe_spawn_refusal(bus.pool(), provenance, configs).await else {
        return Ok(());
    };
    let notice = record_spawn_refusal(bus, thread_id, origin_id, &refusal).await;
    Err(SpawnRefused { refusal, notice })
}

#[tokio::test]
async fn saved_draft_first_send_keeps_its_submitting_trigger_provenance() {
    let (pool, db) = setup_test_db().await;
    let caller = Uuid::new_v4();
    insert_origin(&pool, caller, "TriggerStarted", &scheduler(TRIGGER), None).await;
    let target = Uuid::new_v4();
    insert_origin(
        &pool,
        target,
        "MessageReceived",
        &MessageOrigin::SavedDraft {
            submission_event_id: Uuid::new_v4(),
            submitted_by_thread_id: caller,
        },
        None,
    )
    .await;
    assert!(
        matches!(spawn_root(&pool,target).await, SpawnRoot::Trigger {trigger_id,..} if trigger_id==TRIGGER)
    );
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn saved_draft_feeding_an_owner_thread_keeps_the_submitting_trigger_grant_gate() {
    let (pool, db) = setup_test_db().await;
    let caller = Uuid::new_v4();
    insert_origin(&pool, caller, "TriggerStarted", &scheduler(TRIGGER), None).await;
    let target = Uuid::new_v4();
    insert_origin(
        &pool,
        target,
        "MessageReceived",
        &MessageOrigin::Device {
            device_id: "test-owner".into(),
        },
        None,
    )
    .await;
    insert_origin(
        &pool,
        target,
        "MessageReceived",
        &MessageOrigin::SavedDraft {
            submission_event_id: Uuid::new_v4(),
            submitted_by_thread_id: caller,
        },
        None,
    )
    .await;
    let provenance = spawn_provenance(&pool, target).await;
    assert_eq!(provenance.root, SpawnRoot::Owner);
    assert!(provenance
        .fired_triggers
        .iter()
        .any(|(id, _)| id == TRIGGER));
    assert!(matches!(
        super::describe_spawn_refusal(&pool, provenance, &RwLock::new(HashMap::new())).await,
        Some(SpawnRefusal::DeletedTrigger { .. })
    ));
    pool.close().await;
    teardown_test_db(&db).await;
}

async fn fed_by_submitter(
    pool: &sqlx::PgPool,
    first: &MessageOrigin,
    submitter: &MessageOrigin,
) -> Uuid {
    let caller = Uuid::new_v4();
    insert_origin(pool, caller, "MessageReceived", submitter, None).await;
    let target = Uuid::new_v4();
    insert_origin(pool, target, "MessageReceived", first, None).await;
    insert_origin(
        pool,
        target,
        "MessageReceived",
        &MessageOrigin::SavedDraft {
            submission_event_id: Uuid::new_v4(),
            submitted_by_thread_id: caller,
        },
        None,
    )
    .await;
    target
}

#[tokio::test]
async fn saved_draft_from_an_unattested_submitter_keeps_its_origin() {
    let (pool, db) = setup_test_db().await;
    let owner = MessageOrigin::Device {
        device_id: "test-owner".into(),
    };
    let target = fed_by_submitter(&pool, &owner, &typed_device_caller()).await;
    assert_eq!(
        spawn_root(&pool, target).await,
        SpawnRoot::Unattested(typed_device_caller())
    );
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn saved_draft_from_a_refused_workspace_call_stays_refused() {
    let (pool, db) = setup_test_db().await;
    let owner = MessageOrigin::Device {
        device_id: "test-owner".into(),
    };
    let refused = stamped_caller(SpawnVerdict::Refused {
        reason: "no grant".into(),
    });
    let target = fed_by_submitter(&pool, &owner, &refused).await;
    assert!(matches!(
        spawn_root(&pool, target).await,
        SpawnRoot::RefusedByCaller { reason, .. } if reason == "no grant"
    ));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn saved_draft_from_an_unattested_submitter_keeps_the_trigger_root_gated() {
    let (pool, db) = setup_test_db().await;
    let target = fed_by_submitter(&pool, &scheduler(TRIGGER), &typed_device_caller()).await;
    let provenance = spawn_provenance(&pool, target).await;
    assert_eq!(
        provenance.root,
        SpawnRoot::Unattested(typed_device_caller())
    );
    assert!(provenance
        .fired_triggers
        .iter()
        .any(|(id, _)| id == TRIGGER));
    assert!(matches!(
        super::describe_spawn_refusal(&pool, provenance, &RwLock::new(HashMap::new())).await,
        Some(SpawnRefusal::DeletedTrigger { .. })
    ));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_missing_saved_draft_submitter_is_untraceable_instead_of_owner() {
    let (pool, db) = setup_test_db().await;
    let target = Uuid::new_v4();
    insert_origin(
        &pool,
        target,
        "MessageReceived",
        &MessageOrigin::SavedDraft {
            submission_event_id: Uuid::new_v4(),
            submitted_by_thread_id: Uuid::new_v4(),
        },
        None,
    )
    .await;
    assert_eq!(
        spawn_root(&pool, target).await,
        SpawnRoot::Refused(RefusedOrigin::Untraceable)
    );
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_saved_draft_on_an_owner_thread_never_defaults_a_lost_submitter_to_owner() {
    let (pool, db) = setup_test_db().await;
    let owner = MessageOrigin::Device {
        device_id: "test-owner".into(),
    };
    let saved = |submitter: Uuid| MessageOrigin::SavedDraft {
        submission_event_id: Uuid::new_v4(),
        submitted_by_thread_id: submitter,
    };

    let no_submitter_events = Uuid::new_v4();
    let lost_submitter = Uuid::new_v4();
    let lost_cause = Uuid::new_v4();
    let submitter_of_lost_cause = Uuid::new_v4();
    insert_origin(
        &pool,
        submitter_of_lost_cause,
        "MessageReceived",
        &link(Uuid::new_v4()),
        None,
    )
    .await;
    for (target, submitter) in [
        (lost_submitter, no_submitter_events),
        (lost_cause, submitter_of_lost_cause),
    ] {
        insert_origin(&pool, target, "MessageReceived", &owner, None).await;
        insert_origin(&pool, target, "MessageReceived", &saved(submitter), None).await;
    }
    for target in [lost_submitter, lost_cause] {
        assert_eq!(
            spawn_root(&pool, target).await,
            SpawnRoot::Refused(RefusedOrigin::Untraceable),
            "{target}"
        );
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

async fn spawn_root(pool: &sqlx::PgPool, thread_id: Uuid) -> SpawnRoot {
    spawn_provenance(pool, thread_id).await.root
}

async fn insert_origin(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    event_type: &str,
    origin: &MessageOrigin,
    parent: Option<Uuid>,
) {
    let mut payload = serde_json::json!({ "origin": origin });
    if let Some(parent) = parent {
        payload["parent_thread_id"] = serde_json::json!(parent);
    }
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, created, thread_id) \
         VALUES ($1, 'thread', $2, $3, $4, NOW(), $2::uuid)",
    )
    .bind(Uuid::new_v4())
    .bind(thread_id.to_string())
    .bind(event_type)
    .bind(payload)
    .execute(pool)
    .await
    .expect("insert origin event");
}

fn scheduler(trigger_id: &str) -> MessageOrigin {
    MessageOrigin::engine(EngineReason::Scheduler {
        trigger_id: trigger_id.to_string(),
        trigger_name: Some("Nightly fix".into()),
        actor_email: None,
    })
}

fn link(parent: Uuid) -> MessageOrigin {
    MessageOrigin::ThreadLink {
        thread_id: parent,
        title: None,
        spawning_event_id: None,
        mode: ActorMode::Agent,
        direction: ThreadDirection::Parent,
    }
}

fn device() -> MessageOrigin {
    MessageOrigin::Device {
        device_id: "d1".into(),
    }
}

fn cli_caller(thread_id: Option<Uuid>) -> MessageOrigin {
    MessageOrigin::Workspace {
        workspace: "myws".into(),
        caller_gateway: None,
        routing_gateway: None,
        thread_id,
        event_id: None,
        user_agent: None,
        mode: ActorMode::Agent,
        remote_start: None,
        verdict: None,
    }
}

fn stamped_caller(verdict: SpawnVerdict) -> MessageOrigin {
    MessageOrigin::Workspace {
        workspace: "myws".into(),
        caller_gateway: None,
        routing_gateway: None,
        thread_id: Some(Uuid::new_v4()),
        event_id: None,
        user_agent: None,
        mode: ActorMode::Agent,
        remote_start: None,
        verdict: Some(verdict),
    }
}

fn trigger_root() -> SpawnRoot {
    SpawnRoot::Trigger {
        trigger_id: TRIGGER.into(),
        trigger_name: Some("Nightly fix".into()),
    }
}

async fn seed_trigger_run(pool: &sqlx::PgPool) -> Uuid {
    let root = Uuid::new_v4();
    insert_origin(pool, root, "TriggerStarted", &scheduler(TRIGGER), None).await;
    root
}

#[tokio::test]
async fn the_root_is_the_cause_of_the_work() {
    let (pool, db_name) = setup_test_db().await;
    let trigger_run = seed_trigger_run(&pool).await;

    let child = Uuid::new_v4();
    insert_origin(
        &pool,
        child,
        "MessageReceived",
        &link(trigger_run),
        Some(trigger_run),
    )
    .await;
    let grandchild = Uuid::new_v4();
    insert_origin(
        &pool,
        grandchild,
        "MessageReceived",
        &link(child),
        Some(child),
    )
    .await;
    let top_spawn = Uuid::new_v4();
    insert_origin(
        &pool,
        top_spawn,
        "MessageReceived",
        &link(trigger_run),
        None,
    )
    .await;
    let cli_spawn = Uuid::new_v4();
    insert_origin(
        &pool,
        cli_spawn,
        "MessageReceived",
        &cli_caller(Some(trigger_run)),
        None,
    )
    .await;
    let api_spawn = Uuid::new_v4();
    let api_agent = MessageOrigin::Api {
        user_agent: None,
        mode: ActorMode::Agent,
        source_thread_id: Some(trigger_run),
        emitting_trigger_id: None,
    };
    insert_origin(&pool, api_spawn, "MessageReceived", &api_agent, None).await;
    for thread in [
        trigger_run,
        child,
        grandchild,
        top_spawn,
        cli_spawn,
        api_spawn,
    ] {
        assert_eq!(spawn_root(&pool, thread).await, trigger_root(), "{thread}");
    }
    let script_spawn = Uuid::new_v4();
    let script = MessageOrigin::Api {
        user_agent: None,
        mode: ActorMode::Agent,
        source_thread_id: None,
        emitting_trigger_id: Some(TRIGGER.into()),
    };
    insert_origin(&pool, script_spawn, "MessageReceived", &script, None).await;
    assert_eq!(
        spawn_root(&pool, script_spawn).await,
        SpawnRoot::Trigger {
            trigger_id: TRIGGER.into(),
            trigger_name: None,
        }
    );

    let owned = Uuid::new_v4();
    insert_origin(&pool, owned, "MessageReceived", &device(), None).await;
    let owned_child = Uuid::new_v4();
    insert_origin(
        &pool,
        owned_child,
        "MessageReceived",
        &link(owned),
        Some(owned),
    )
    .await;
    let main_check = Uuid::new_v4();
    let main_check_red = MessageOrigin::engine(EngineReason::MainCheckRed);
    insert_origin(&pool, main_check, "MessageReceived", &main_check_red, None).await;
    let from_elsewhere = Uuid::new_v4();
    let elsewhere = cli_caller(Some(Uuid::new_v4()));
    insert_origin(&pool, from_elsewhere, "MessageReceived", &elsewhere, None).await;
    let legacy = Uuid::new_v4();
    for thread in [owned, owned_child, main_check, from_elsewhere, legacy] {
        assert_eq!(
            spawn_root(&pool, thread).await,
            SpawnRoot::Owner,
            "{thread}"
        );
    }

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn webhook_system_and_untraced_agent_roots_are_refused() {
    let (pool, db_name) = setup_test_db().await;
    let cases = [
        (
            MessageOrigin::Webhook {
                webhook_id: "w1".into(),
                name: "Inbound".into(),
            },
            RefusedOrigin::Webhook,
        ),
        (MessageOrigin::System, RefusedOrigin::System),
        (
            MessageOrigin::Agent {
                agent: Default::default(),
            },
            RefusedOrigin::Agent,
        ),
        (
            MessageOrigin::Api {
                user_agent: None,
                mode: ActorMode::Agent,
                source_thread_id: None,
                emitting_trigger_id: None,
            },
            RefusedOrigin::Agent,
        ),
    ];
    for (origin, refused) in cases {
        let root = Uuid::new_v4();
        insert_origin(&pool, root, "MessageReceived", &origin, None).await;
        let child = Uuid::new_v4();
        insert_origin(&pool, child, "MessageReceived", &link(root), Some(root)).await;
        for thread in [root, child] {
            assert_eq!(
                spawn_root(&pool, thread).await,
                SpawnRoot::Refused(refused),
                "{origin:?}"
            );
        }
    }

    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    insert_origin(&pool, a, "MessageReceived", &link(b), Some(b)).await;
    insert_origin(&pool, b, "MessageReceived", &link(a), Some(a)).await;
    assert_eq!(
        spawn_root(&pool, a).await,
        SpawnRoot::Refused(RefusedOrigin::Untraceable)
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn later_human_acts_never_change_the_root() {
    let (pool, db_name) = setup_test_db().await;
    let trigger_run = seed_trigger_run(&pool).await;
    insert_origin(&pool, trigger_run, "MessageReceived", &device(), None).await;
    let child = Uuid::new_v4();
    insert_origin(
        &pool,
        child,
        "MessageReceived",
        &link(trigger_run),
        Some(trigger_run),
    )
    .await;
    insert_origin(&pool, child, "MessageReceived", &device(), None).await;
    let continued = MessageOrigin::engine(EngineReason::ContinuationStarted);
    insert_origin(&pool, child, "MessageReceived", &continued, None).await;

    assert_eq!(spawn_root(&pool, child).await, trigger_root());

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_unreadable_provenance_is_refused() {
    let (pool, db_name) = setup_test_db().await;
    let garbled = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, created, thread_id) \
         VALUES ($1, 'thread', $2, 'MessageReceived', '{\"origin\": {\"kind\": \"bogus\"}}', NOW(), $2::uuid)",
    )
    .bind(Uuid::new_v4())
    .bind(garbled.to_string())
    .execute(&pool)
    .await
    .expect("insert a garbled origin");
    assert_eq!(
        spawn_root(&pool, garbled).await,
        SpawnRoot::Refused(RefusedOrigin::Untraceable)
    );

    let trigger_run = seed_trigger_run(&pool).await;
    pool.close().await;

    assert_eq!(
        spawn_root(&pool, trigger_run).await,
        SpawnRoot::Refused(RefusedOrigin::Untraceable)
    );

    teardown_test_db(&db_name).await;
}

fn registry(grant: Option<bool>) -> RwLock<HashMap<String, TriggerConfig>> {
    let Some(grant) = grant else {
        return RwLock::new(HashMap::new());
    };
    let config = TriggerConfig::from_created_payload(&serde_json::json!({
        "trigger_id": TRIGGER,
        "name": "Nightly fix",
        "schedule": ["0 0 3 * * *"],
        "run": { "type": "intent", "intent": "fix what broke" },
        "coding_agent_grant": grant,
    }))
    .expect("build TriggerConfig");
    RwLock::new(HashMap::from([(TRIGGER.to_string(), config)]))
}

async fn seed_coding_turn(bus: &EventBus, origin: MessageOrigin) -> (Uuid, Uuid) {
    let thread_id = Uuid::new_v4();
    let mut event = message_received("work");
    if let ThreadEvent::MessageReceived {
        origin: slot, mode, ..
    } = &mut event
    {
        *mode = origin.mode();
        *slot = Some(origin);
    }
    let origin_id = bus
        .emit(BusEvent::Thread {
            thread_id,
            event,
            meta: EventMeta {
                channel: Some(EventChannel::CodingAgent),
                ..EventMeta::NONE
            },
        })
        .await
        .expect("emit the spawn message")
        .expect("persisted")
        .event_id;
    (thread_id, origin_id)
}

async fn failures(pool: &sqlx::PgPool, thread_id: Uuid) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        "SELECT payload FROM events WHERE thread_id = $1 AND event_type = 'ResponseFailed'",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn notifications(pool: &sqlx::PgPool, thread_id: Uuid) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        "SELECT payload->'data' FROM events WHERE event_type = 'NotificationCreated' \
         AND payload->'data'->>'thread_id' = $1",
    )
    .bind(thread_id.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_deleted_trigger_run_fails_loudly() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let trigger_run = seed_trigger_run(&pool).await;

    let deleted = SpawnRefusal::DeletedTrigger {
        trigger_id: TRIGGER.into(),
        trigger_name: Some("Nightly fix".into()),
    };
    let (thread_id, origin_id) = seed_coding_turn(&bus, cli_caller(Some(trigger_run))).await;
    let refused = enforce_spawn_gate(&bus, &registry(None), thread_id, origin_id)
        .await
        .expect_err("a deleted trigger never starts a coding agent");
    assert_eq!(refused.refusal, deleted);
    assert!(refused.notice.is_some(), "the caller pushes the notice");

    let failures = failures(&pool, thread_id).await;
    assert_eq!(failures.len(), 1);
    let error = failures[0]["error"].as_str().unwrap();
    assert!(error.contains("Nightly fix"), "{error}");
    assert!(
        error.contains("start the work again in a new thread"),
        "{error}"
    );
    assert_eq!(failures[0]["request_event_id"], origin_id.to_string());
    let notifications = notifications(&pool, thread_id).await;
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0]["task_id"], TRIGGER);
    assert_eq!(notifications[0]["title"], "Nightly fix failed");
    assert_eq!(notifications[0]["message"], error);
    assert!(!error.contains("Archive"));

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn deleted_trigger_notice_uses_history_or_generic_text() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    crate::scheduler::user_tasks::record_trigger_completed(
        &bus,
        TRIGGER,
        "Recorded name",
        "Done",
        None,
    )
    .await
    .unwrap();
    let missing = Uuid::new_v4().to_string();
    for (id, cause, title) in [
        (
            TRIGGER,
            "the deleted trigger \"Recorded name\"",
            "Recorded name failed",
        ),
        (
            &missing,
            "a trigger that was since deleted",
            "Deleted trigger failed",
        ),
    ] {
        let caller = MessageOrigin::Api {
            user_agent: None,
            mode: ActorMode::Agent,
            source_thread_id: None,
            emitting_trigger_id: Some(id.into()),
        };
        let (thread, origin) = seed_coding_turn(&bus, caller.clone()).await;
        let configs = registry(None);
        let refused = enforce_spawn_gate(&bus, &configs, thread, origin)
            .await
            .expect_err("deleted trigger");
        let rows = failures(&pool, thread).await;
        let error = rows[0]["error"].as_str().unwrap();
        assert!(error.contains(cause), "{error}");
        assert!(
            error.contains("start the work again in a new thread"),
            "{error}"
        );
        assert!(!error.contains(id), "{error}");
        let notice = refused.notice.unwrap();
        assert_eq!(notice.title, title);
        assert_eq!(notice.message, error);
        assert_eq!(notifications(&pool, thread).await[0]["message"], error);
        assert_eq!(
            spawn_verdict(&pool, &configs, caller).await,
            SpawnVerdict::Refused {
                reason: error.into()
            }
        );
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn a_start_waits_for_the_trigger_registry() {
    crate::test_support::run_on_engine_runtime(
        "engine::agent_session::spawn_gate::tests::a_start_waits_for_the_trigger_registry",
        || async {
            let (pool, db) = setup_test_db().await;
            let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
            let trigger_run = seed_trigger_run(&pool).await;
            let (thread, origin) =
                seed_coding_turn(&engine.event_bus, cli_caller(Some(trigger_run))).await;
            engine.session_spawn_gate.hold();
            let start = engine.gate_coding_agent_spawn(thread, origin);
            tokio::pin!(start);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(250), &mut start)
                    .await
                    .is_err()
            );
            *engine.trigger_configs.write().unwrap() = registry(Some(true)).into_inner().unwrap();
            engine.session_spawn_gate.open();
            tokio::time::timeout(std::time::Duration::from_secs(5), start)
                .await
                .unwrap()
                .unwrap();
            assert!(failures(&pool, thread).await.is_empty());
            assert!(notifications(&pool, thread).await.is_empty());
            engine.pool().close().await;
            pool.close().await;
            teardown_test_db(&db).await;
        },
    );
}

#[tokio::test]
async fn a_granted_trigger_and_an_owner_run_start() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let trigger_run = seed_trigger_run(&pool).await;
    let granted = registry(Some(true));
    for origin in [
        cli_caller(Some(trigger_run)),
        device(),
        MessageOrigin::engine(EngineReason::MainCheckRed),
    ] {
        let (thread_id, origin_id) = seed_coding_turn(&bus, origin.clone()).await;
        assert!(
            enforce_spawn_gate(&bus, &granted, thread_id, origin_id)
                .await
                .is_ok(),
            "{origin:?}"
        );
        assert!(failures(&pool, thread_id).await.is_empty());
        assert!(notifications(&pool, thread_id).await.is_empty());
    }

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_trigger_that_fed_the_thread_needs_its_grant_too() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let trigger_run = seed_trigger_run(&pool).await;
    let fed_by = "trig-other";
    insert_origin(
        &pool,
        trigger_run,
        "MessageReceived",
        &scheduler(fed_by),
        None,
    )
    .await;

    let (thread_id, origin_id) = seed_coding_turn(&bus, link(trigger_run)).await;
    let refused = enforce_spawn_gate(&bus, &registry(Some(true)), thread_id, origin_id)
        .await
        .expect_err("an ungranted trigger's input never steers a coding agent");
    assert_eq!(
        refused.refusal,
        SpawnRefusal::DeletedTrigger {
            trigger_id: fed_by.into(),
            trigger_name: Some("Nightly fix".into()),
        }
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_webhook_rooted_run_fails_without_a_trigger_notice() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let webhook = MessageOrigin::Webhook {
        webhook_id: "w1".into(),
        name: "Inbound".into(),
    };
    let (thread_id, origin_id) = seed_coding_turn(&bus, webhook).await;

    let refused = enforce_spawn_gate(&bus, &registry(Some(true)), thread_id, origin_id)
        .await
        .expect_err("a webhook never starts a coding agent");
    assert_eq!(
        refused.refusal,
        SpawnRefusal::Origin(RefusedOrigin::Webhook)
    );
    assert!(refused.notice.is_none());
    assert_eq!(failures(&pool, thread_id).await.len(), 1);
    assert!(notifications(&pool, thread_id).await.is_empty());

    pool.close().await;
    teardown_test_db(&db_name).await;
}

fn typed_device_caller() -> MessageOrigin {
    MessageOrigin::UnattestedCaller {
        mode: ActorMode::Human,
        user_agent: None,
        claimed_device_id: Some("typed-device".into()),
        claimed_local_token: false,
        claimed_workspace: None,
        claimed_thread_id: None,
    }
}

#[tokio::test]
async fn unattested_roots_stay_unattested() {
    let (pool, db_name) = setup_test_db().await;
    for origin in [
        typed_device_caller(),
        crate::api_shared::local_auth::local_process_origin(None),
    ] {
        let root = Uuid::new_v4();
        insert_origin(&pool, root, "MessageReceived", &origin, None).await;
        let child = Uuid::new_v4();
        insert_origin(&pool, child, "MessageReceived", &link(root), Some(root)).await;
        for thread in [root, child] {
            assert_eq!(
                spawn_root(&pool, thread).await,
                SpawnRoot::Unattested(origin.clone()),
                "{origin:?}"
            );
        }
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn start_cards(pool: &sqlx::PgPool, thread_id: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT payload->>'tool_use_id' FROM events WHERE thread_id = $1 \
         AND event_type = 'UserQuestionAsked'",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn terminators(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Vec<(String, Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT event_type, payload->>'cause', payload->>'request_event_id' FROM events \
         WHERE thread_id = $1 AND event_type = ANY($2) ORDER BY sequence",
    )
    .bind(thread_id)
    .bind(ThreadEvent::TERMINATOR_EVENT_TYPES)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn an_unattested_run_fails_without_a_card() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (thread_id, origin_id) = seed_coding_turn(&bus, typed_device_caller()).await;

    let refused = enforce_spawn_gate(&bus, &registry(Some(true)), thread_id, origin_id)
        .await
        .expect_err("an unattested caller cannot start a coding agent");
    assert!(matches!(refused.refusal, SpawnRefusal::Unattested(_)));
    assert!(refused.notice.is_none());
    assert!(start_cards(&pool, thread_id).await.is_empty());
    assert_eq!(
        terminators(&pool, thread_id).await,
        vec![("ResponseFailed".into(), None, Some(origin_id.to_string()))],
    );
    assert_eq!(
        failures(&pool, thread_id).await[0]["error"],
        crate::api_shared::actor::NOT_ATTESTED_AS_OWNER,
    );

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_verified_start_passes_with_no_card() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for origin in [device(), stamped_caller(SpawnVerdict::Allowed)] {
        let (thread_id, origin_id) = seed_coding_turn(&bus, origin.clone()).await;
        assert!(
            enforce_spawn_gate(&bus, &registry(Some(true)), thread_id, origin_id)
                .await
                .is_ok(),
            "{origin:?}"
        );
        assert!(start_cards(&pool, thread_id).await.is_empty(), "{origin:?}");
        assert!(terminators(&pool, thread_id).await.is_empty(), "{origin:?}");
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn a_coding_agent_parked_by_a_feeding_trigger_posts_one_card() {
    crate::test_support::run_on_engine_runtime(
        "engine::agent_session::spawn_gate::tests::a_coding_agent_parked_by_a_feeding_trigger_posts_one_card",
        || async {
            let (pool, db_name) = setup_test_db().await;
            let (engine, _workspace) = crate::test_support::boot_mock_engine(&db_name).await;
            *engine.trigger_configs.write().unwrap() = registry(Some(false)).into_inner().unwrap();
            let (thread_id, origin_id) =
                seed_coding_turn(&engine.event_bus, device()).await;
            insert_origin(&pool, thread_id, "PromptInjected", &scheduler(TRIGGER), None).await;

            for _ in 0..2 {
                let error = engine.gate_coding_agent_spawn(thread_id, origin_id)
                    .await.expect_err("the fed trigger has no grant");
                assert!(crate::engine::start_failure::awaits_owner(error.as_ref()));
            }
            assert_eq!(start_cards(&pool, thread_id).await.len(), 1);
            assert!(failures(&pool, thread_id).await.is_empty());
            assert!(notifications(&pool, thread_id).await.is_empty());

            engine.pool().close().await;
            pool.close().await;
            teardown_test_db(&db_name).await;
        },
    );
}

#[test]
fn every_run_passes_the_gate_before_it_starts() {
    let source = include_str!("run_session/run.rs");
    let session = source
        .find("async fn run_agent_session(")
        .expect("run_agent_session is defined in run_session/run.rs");
    let body = &source[session..];
    let gate = body
        .find("self.gate_coding_agent_spawn(thread_id, origin_id).await?;")
        .expect("run_agent_session calls the spawn gate");
    let first_other_await = body[..gate].matches(".await").count();
    assert_eq!(
        first_other_await, 0,
        "the gate is the session's first await"
    );
    let direct = source
        .find("async fn run_direct_agent(")
        .expect("run_direct_agent is defined");
    assert!(
        source[direct..session].contains(".run_agent_session("),
        "run_direct_agent runs every session through run_agent_session"
    );
}

#[tokio::test]
async fn a_stamped_call_roots_at_the_callers_verdict() {
    let (pool, db_name) = setup_test_db().await;
    let refused = SpawnVerdict::Refused {
        reason: "The trigger has no grant.".into(),
    };
    let unattested = stamped_caller(SpawnVerdict::Unattested);
    let cases = [
        (stamped_caller(SpawnVerdict::Allowed), SpawnRoot::Owner),
        (
            stamped_caller(refused),
            SpawnRoot::RefusedByCaller {
                workspace: "myws".into(),
                reason: "The trigger has no grant.".into(),
            },
        ),
        (unattested.clone(), SpawnRoot::Unattested(unattested)),
    ];
    for (origin, expected) in cases {
        let thread = Uuid::new_v4();
        insert_origin(&pool, thread, "MessageReceived", &origin, None).await;
        assert_eq!(spawn_root(&pool, thread).await, expected, "{origin:?}");
    }
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_refused_call_fails_naming_the_caller_and_its_reason() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let reason = "The trigger \"Nightly fix\" has no coding-agent grant.";
    let (thread, origin_id) = seed_coding_turn(
        &bus,
        stamped_caller(SpawnVerdict::Refused {
            reason: reason.into(),
        }),
    )
    .await;
    let refused = enforce_spawn_gate(&bus, &registry(Some(true)), thread, origin_id)
        .await
        .expect_err("a refused caller never starts a run");
    assert_eq!(
        refused.refusal,
        SpawnRefusal::CallerWorkspace {
            workspace: "myws".into(),
            reason: reason.into(),
        }
    );
    let error = failures(&pool, thread).await[0]["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        error.contains("\"myws\"") && error.contains(reason),
        "{error}"
    );
    assert!(start_cards(&pool, thread).await.is_empty());
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_trigger_start_grant_covers_its_thread_and_descendants_only() {
    use crate::engine::permission::{Action, Holder, Lifetime, PickedBy};
    use crate::engine::ports::agent_session::{thread_spawn_verdict, trigger_start_card};
    use crate::engine::thread_events::permission::request::raise_request_for_turn;

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (calling, origin_id) = seed_coding_turn(&bus, scheduler(TRIGGER)).await;
    let unrelated = seed_trigger_run(&pool).await;
    let child = Uuid::new_v4();
    insert_origin(
        &pool,
        child,
        "MessageReceived",
        &link(calling),
        Some(calling),
    )
    .await;
    let configs = registry(Some(false));
    let card = trigger_start_card(&configs, calling, TRIGGER, false).unwrap();
    let tool_use_id =
        raise_request_for_turn(&bus, calling, card, EventChannel::CODING_AGENT, origin_id)
            .await
            .unwrap();
    bus.emit(BusEvent::Thread {
        thread_id: calling,
        event: ThreadEvent::PermissionGranted {
            permission_id: Uuid::new_v4(),
            action: Action::StartTriggerCodingAgent,
            breadth: Some(TRIGGER.into()),
            lifetime: Lifetime::ThisThread,
            holder: Holder::Thread { thread_id: calling },
            request_tool_use_id: tool_use_id,
            picked_by: PickedBy::Tap,
            pattern: None,
        },
        meta: EventMeta::with_actor(Some(device())),
    })
    .await
    .unwrap();

    for thread in [calling, child] {
        assert_eq!(
            thread_spawn_verdict(&pool, &configs, thread).await,
            SpawnVerdict::Allowed,
            "the grant should cover {thread} through {calling}"
        );
    }
    assert!(matches!(
        thread_spawn_verdict(&pool, &configs, unrelated).await,
        SpawnVerdict::Refused { .. }
    ));
    assert!(!configs.read().unwrap()[TRIGGER].coding_agent_grant);
    let mut changed = configs.read().unwrap()[TRIGGER].to_created_payload();
    changed["run"]["intent"] = serde_json::json!("review today's results");
    configs.write().unwrap().insert(
        TRIGGER.into(),
        TriggerConfig::from_created_payload(&changed).unwrap(),
    );
    assert!(matches!(
        thread_spawn_verdict(&pool, &configs, child).await,
        SpawnVerdict::Refused { .. }
    ));
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_threads_verdict_is_what_its_own_gate_says() {
    let (pool, db_name) = setup_test_db().await;
    let subprocess_of = |thread: Uuid| MessageOrigin::Api {
        user_agent: None,
        mode: ActorMode::Agent,
        source_thread_id: Some(thread),
        emitting_trigger_id: None,
    };
    let owned = Uuid::new_v4();
    insert_origin(&pool, owned, "MessageReceived", &device(), None).await;
    let trigger_run = seed_trigger_run(&pool).await;
    let unattested = Uuid::new_v4();
    insert_origin(
        &pool,
        unattested,
        "MessageReceived",
        &typed_device_caller(),
        None,
    )
    .await;

    let granted = registry(Some(true));
    let ungranted = registry(Some(false));
    assert_eq!(
        spawn_verdict(&pool, &ungranted, subprocess_of(owned)).await,
        SpawnVerdict::Allowed
    );
    assert_eq!(
        spawn_verdict(&pool, &granted, subprocess_of(trigger_run)).await,
        SpawnVerdict::Allowed
    );
    let SpawnVerdict::Refused { reason } =
        spawn_verdict(&pool, &ungranted, subprocess_of(trigger_run)).await
    else {
        panic!("an ungranted trigger's thread is refused");
    };
    assert!(reason.contains("Nightly fix"), "{reason}");
    assert_eq!(
        spawn_verdict(&pool, &granted, subprocess_of(unattested)).await,
        SpawnVerdict::Unattested
    );
    let script = MessageOrigin::Api {
        user_agent: None,
        mode: ActorMode::Agent,
        source_thread_id: None,
        emitting_trigger_id: Some(TRIGGER.into()),
    };
    assert!(matches!(
        spawn_verdict(&pool, &ungranted, script).await,
        SpawnVerdict::Refused { .. }
    ));
    pool.close().await;
    teardown_test_db(&db_name).await;
}
