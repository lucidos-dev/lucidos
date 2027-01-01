//! Cross-crate draft submission permission tests spanning `lucidos-agent-loop`
//! (`DraftSubmissionService`), `lucidos-engine` (`EventBus::accept_saved_draft`),
//! and `lucidos-api` (`permission_requests`).

use lucidos_agent_loop::engine::draft_submission::DraftSubmissionService;
use lucidos_api::test_support::grant_submit_draft_permission_for_test;
use lucidos_engine::core::draft_submission::{
    DraftSubmissionAuthority, DraftSubmissionReceipt, SavedDraftRow, SavedDraftSnapshot,
    SubmitDraftRequest, SAVED_DRAFT_COLS,
};
use lucidos_engine::core::ModelDefaults;
use lucidos_engine::engine::event_bus::{BusEvent, EventBus, PreparedDraftSubmission};
use lucidos_engine::engine::thread_events::{
    agent_thread_actor, ActorMode, AnswerKind, EventChannel, EventMeta, MessageOrigin,
    OwnerApproval, ThreadEvent,
};
use lucidos_engine::engine::thread_queue::ThreadQueueRequest;
use lucidos_engine::llm::model_registry::{empty, ModelRegistry, ModelRouting, ProviderKind};
use lucidos_engine::test_support::teardown_test_db;
use serde_json::json;
use uuid::Uuid;

use crate::setup_test_db;

type DefaultTriggerConfigs =
    std::sync::RwLock<std::collections::HashMap<String, lucidos_engine::triggers::TriggerConfig>>;

struct Bench {
    pool: sqlx::PgPool,
    db: String,
    bus: EventBus,
    workspace: tempfile::TempDir,
    registry: ModelRegistry,
    trigger_configs: DefaultTriggerConfigs,
}

impl Bench {
    async fn new() -> Self {
        let (pool, db) = setup_test_db().await;
        let bus = EventBus::new(pool.clone()).0;
        let registry = empty();
        registry.write().unwrap().insert(
            "test-model".into(),
            ModelRouting::single(ProviderKind::OpenAi, "gpt-5"),
        );
        Self {
            pool,
            db,
            bus,
            workspace: tempfile::tempdir().unwrap(),
            registry,
            trigger_configs: Default::default(),
        }
    }

    fn service(&self) -> DraftSubmissionService<'_> {
        DraftSubmissionService {
            bus: &self.bus,
            pool: &self.pool,
            trigger_configs: &self.trigger_configs,
            workspace: self.workspace.path(),
            defaults: ModelDefaults {
                registry: &self.registry,
                fallback_model: "test-model",
            },
            configured: &[ProviderKind::OpenAi],
        }
    }

    async fn close(self) {
        self.pool.close().await;
        teardown_test_db(&self.db).await;
    }

    async fn draft(&self, parent: Option<Uuid>) -> SubmitDraftRequest {
        let thread = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO thread_summaries (thread_id,title,source,message_count,last_activity,\
             has_response,compose_text,state,compose_mode,parent_thread_id) \
             VALUES ($1,'Saved draft','chat',0,now(),false,'saved text','composing','lucidos',$2)",
        )
        .bind(thread)
        .bind(parent)
        .execute(&self.pool)
        .await
        .unwrap();
        let snapshot = self.snapshot(thread).await;
        SubmitDraftRequest {
            thread_id: thread,
            expected_revision: snapshot.draft_revision(),
            expected_epoch: snapshot.report().compose_epoch,
            retry_key: Uuid::new_v4(),
        }
    }

    async fn snapshot(&self, thread: Uuid) -> SavedDraftSnapshot {
        let raw: SavedDraftRow = sqlx::query_as(&format!(
            "SELECT {SAVED_DRAFT_COLS} FROM thread_summaries WHERE thread_id=$1"
        ))
        .bind(thread)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        SavedDraftSnapshot::try_from(raw).unwrap()
    }

    async fn open_turn(&self, caller: Uuid, origin: MessageOrigin) {
        self.bus
            .emit(BusEvent::Thread {
                thread_id: caller,
                event: ThreadEvent::MessageReceived {
                    provider: None,
                    reaction_event_id: None,
                    voice_session_id: None,
                    wake_mode: None,
                    text: "instruction".into(),
                    user_image_hashes: vec![],
                    device_id: None,
                    image_description: None,
                    parent_thread_id: None,
                    spawning_event_id: None,
                    mode: origin.mode(),
                    model: None,
                    reasoning_effort: None,
                    origin: Some(origin),
                },
                meta: EventMeta {
                    channel: Some(EventChannel::Chat),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();
    }

    async fn allow_send(&self, caller: Uuid, target: Uuid) -> Uuid {
        grant_submit_draft_permission_for_test(&self.pool, &self.bus, caller, target).await
    }

    async fn allow(&self, caller: Uuid, legacy_card: Option<Uuid>) -> String {
        let parsed = lucidos_engine::engine::question_parsing::parse_ask_user_question_inputs(
            &json!({
                "questions": [{"question":"Submit the saved draft?", "options":[
                    {"label":lucidos_engine::engine::permission::menu::ALLOW_ONCE_LABEL}, {"label":"Don't allow"}
                ]}]
            }),
        ).unwrap()
        .remove(0);
        let option_id = parsed.options[0].id.clone();
        let tool_use_id = format!("toolu-{}#q0", Uuid::new_v4());
        self.bus
            .emit(BusEvent::Thread {
                thread_id: caller,
                event: ThreadEvent::UserQuestionAsked {
                    tool_use_id: tool_use_id.clone(),
                    batch: None,
                    cc_session_id: String::new(),
                    question: parsed.question,
                    options: parsed.options,
                    worktree_path: None,
                    multi_select: false,
                    owner_approval: legacy_card.map(|target| OwnerApproval {
                        verb: lucidos_engine::engine::permission::Action::SubmitDraft,
                        target_thread_id: Some(target),
                        target_workspace_id: None,
                        snapshot_handle: None,
                    }),
                    permission_request: None,
                    prepared_card: None,
                    hook_input: None,
                },
                meta: EventMeta::NONE,
            })
            .await
            .unwrap();
        self.bus
            .emit(BusEvent::Thread {
                thread_id: caller,
                event: ThreadEvent::UserQuestionAnswered {
                    compose: None,
                    tool_use_id: tool_use_id.clone(),
                    quiet: false,
                    answer: AnswerKind::Selected { option_id },
                },
                meta: EventMeta::with_actor(Some(MessageOrigin::Device {
                    device_id: "test-owner".into(),
                })),
            })
            .await
            .unwrap();
        tool_use_id
    }

    async fn counts(&self) -> (i64, i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT count(*) FROM draft_submissions), (SELECT count(*) FROM thread_queue), \
             (SELECT count(*) FROM events WHERE event_type='DraftSubmissionAccepted')",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn compose_text(&self, thread: Uuid) -> String {
        sqlx::query_scalar("SELECT compose_text FROM thread_summaries WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn spent(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type='PermissionSpent'")
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn recorded_authority(&self, receipt: &DraftSubmissionReceipt) -> serde_json::Value {
        sqlx::query_scalar("SELECT payload->'data'->'authority' FROM events WHERE id=$1")
            .bind(receipt.event_id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

fn slug(error: Box<dyn std::error::Error + Send + Sync>) -> String {
    error.to_string()
}

#[tokio::test]
async fn a_permission_on_the_drafts_own_thread_consumes_the_draft() {
    let bench = Bench::new().await;
    let request = bench.draft(None).await;
    let caller = request.thread_id;
    bench.allow_send(caller, caller).await;
    bench
        .service()
        .submit_as_agent(caller, request.clone())
        .await
        .unwrap();
    assert_eq!(bench.spent().await, 1);
    assert_eq!(bench.compose_text(caller).await, "");
    bench.close().await;
}

#[tokio::test]
async fn a_live_permission_submits_once_and_a_retry_survives_the_spend() {
    let bench = Bench::new().await;
    let caller = Uuid::new_v4();
    bench.open_turn(caller, agent_thread_actor(caller)).await;
    let request = bench.draft(None).await;
    let permission_id = bench.allow_send(caller, request.thread_id).await;
    let receipt = bench
        .service()
        .submit_as_agent(caller, request.clone())
        .await
        .unwrap();
    assert_eq!(
        bench.recorded_authority(&receipt).await,
        json!({"kind":"permission","permission_id":permission_id})
    );
    assert_eq!(bench.spent().await, 1);
    assert_eq!(
        bench
            .service()
            .submit_as_agent(caller, request.clone())
            .await
            .unwrap(),
        receipt
    );
    sqlx::query("UPDATE thread_summaries SET compose_text = 'second text' WHERE thread_id = $1")
        .bind(request.thread_id)
        .execute(&bench.pool)
        .await
        .unwrap();
    let snapshot = bench.snapshot(request.thread_id).await;
    let second = SubmitDraftRequest {
        thread_id: request.thread_id,
        expected_revision: snapshot.draft_revision(),
        expected_epoch: snapshot.report().compose_epoch,
        retry_key: Uuid::new_v4(),
    };
    assert_eq!(
        slug(
            bench
                .service()
                .submit_as_agent(caller, second)
                .await
                .unwrap_err()
        ),
        "draft_owner_authority_missing"
    );
    assert_eq!(bench.spent().await, 1);
    assert_eq!(bench.counts().await, (1, 1, 1));
    bench.close().await;
}

#[tokio::test]
async fn subtree_ordinary_cards_legacy_cards_and_other_targets_grant_nothing() {
    let bench = Bench::new().await;
    let caller = Uuid::new_v4();
    bench.open_turn(caller, agent_thread_actor(caller)).await;

    let child = bench.draft(Some(caller)).await;
    bench.allow(caller, None).await;
    let other = bench.draft(None).await;
    bench.allow_send(caller, other.thread_id).await;
    let legacy = bench.draft(None).await;
    bench.allow(caller, Some(legacy.thread_id)).await;

    for request in [child, legacy] {
        let before = bench.snapshot(request.thread_id).await;
        assert_eq!(
            slug(
                bench
                    .service()
                    .submit_as_agent(caller, request.clone())
                    .await
                    .unwrap_err()
            ),
            "draft_owner_authority_missing"
        );
        assert_eq!(bench.snapshot(request.thread_id).await, before);
    }
    let spawned = Uuid::new_v4();
    bench.open_turn(spawned, agent_thread_actor(caller)).await;
    let request = bench.draft(None).await;
    assert!(bench
        .service()
        .submit_as_agent(spawned, request)
        .await
        .is_err());
    assert_eq!(bench.counts().await, (0, 0, 0));
    assert_eq!(bench.spent().await, 0);
    bench.close().await;
}

async fn refresh_snapshot(pool: &sqlx::PgPool, prepared: &mut PreparedDraftSubmission) {
    let raw: SavedDraftRow = sqlx::query_as(&format!(
        "SELECT {SAVED_DRAFT_COLS} FROM thread_summaries WHERE thread_id=$1"
    ))
    .bind(prepared.request.thread_id)
    .fetch_one(pool)
    .await
    .unwrap();
    prepared.snapshot = SavedDraftSnapshot::try_from(raw).unwrap();
    prepared.request.expected_revision = prepared.snapshot.draft_revision();
    prepared.request.expected_epoch = prepared.snapshot.report().compose_epoch;
}

async fn fixture(pool: &sqlx::PgPool) -> PreparedDraftSubmission {
    let thread = Uuid::new_v4();
    let caller = Uuid::new_v4();
    let instruction_event_id = open_turn(
        pool,
        caller,
        MessageOrigin::Device {
            device_id: "test-owner".into(),
        },
    )
    .await;
    sqlx::query("INSERT INTO thread_summaries (thread_id,title,source,message_count,last_activity,has_response,compose_text) VALUES ($1,'Saved draft','chat',0,now(),false,'saved text')")
        .bind(thread).execute(pool).await.unwrap();
    let sql = format!("SELECT {SAVED_DRAFT_COLS} FROM thread_summaries WHERE thread_id=$1");
    let raw: SavedDraftRow = sqlx::query_as(&sql)
        .bind(thread)
        .fetch_one(pool)
        .await
        .unwrap();
    let snapshot = SavedDraftSnapshot::try_from(raw).unwrap();
    let request = SubmitDraftRequest {
        thread_id: thread,
        expected_revision: snapshot.draft_revision(),
        expected_epoch: snapshot.report().compose_epoch,
        retry_key: Uuid::new_v4(),
    };
    let actor = MessageOrigin::Api {
        user_agent: None,
        mode: ActorMode::Agent,
        source_thread_id: Some(caller),
        emitting_trigger_id: None,
    };
    let queue_request = ThreadQueueRequest::AgentChat {
        hook_args: Default::default(),
        user_addressing: None,
        message: "saved text".into(),
        thread_id: thread,
        depth: 0,
        event_id: Some(Uuid::new_v4().to_string()),
        image_hashes: vec![],
        device_id: None,
        app_context: None,
        file_context: None,
        url_context: None,
        conflict_change_id: None,
        model: None,
        reasoning_effort: None,
        provider: None,
        use_coding_agent: Some(false),
        repo_id: None,
        cc_model: None,
        coding_agent: None,
        title: None,
        mode: ActorMode::Human,
        origin: None,
        parent_thread_id: None,
        spawning_event_id: None,
        wake_mode: None,
        app_id: None,
        integrated: false,
        review: None,
        spawning_trigger_id: None,
    };
    PreparedDraftSubmission {
        request,
        snapshot,
        queue_request,
        actor,
        authority: DraftSubmissionAuthority::StandingInstruction {
            instruction_event_id,
        },
    }
}

async fn open_turn(pool: &sqlx::PgPool, caller: Uuid, origin: MessageOrigin) -> Uuid {
    EventBus::new(pool.clone())
        .0
        .emit(BusEvent::Thread {
            thread_id: caller,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "instruction".into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                mode: origin.mode(),
                model: None,
                reasoning_effort: None,
                origin: Some(origin),
            },
            meta: EventMeta {
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap()
        .unwrap()
        .event_id
}

fn copy(prepared: &PreparedDraftSubmission) -> PreparedDraftSubmission {
    PreparedDraftSubmission {
        request: prepared.request.clone(),
        snapshot: prepared.snapshot.clone(),
        queue_request: prepared.queue_request.clone(),
        actor: prepared.actor.clone(),
        authority: prepared.authority.clone(),
    }
}

async fn counts(pool: &sqlx::PgPool) -> (i64, i64, i64) {
    sqlx::query_as("SELECT (SELECT count(*) FROM draft_submissions), (SELECT count(*) FROM thread_queue), (SELECT count(*) FROM events WHERE event_type='DraftSubmissionAccepted')")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn grant_send(pool: &sqlx::PgPool, prepared: &mut PreparedDraftSubmission) -> Uuid {
    let caller = prepared.actor.source_thread_id().unwrap();
    open_turn(pool, caller, prepared.actor.clone()).await;
    let bus = EventBus::new(pool.clone()).0;
    let permission_id =
        grant_submit_draft_permission_for_test(pool, &bus, caller, prepared.request.thread_id)
            .await;
    prepared.authority = DraftSubmissionAuthority::Permission { permission_id };
    permission_id
}

async fn spent(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'PermissionSpent'")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn end_reason(pool: &sqlx::PgPool, permission_id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT end_reason FROM permissions WHERE permission_id = $1")
        .bind(permission_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_forged_or_foreign_permission_never_authorizes_acceptance() {
    let (pool, db) = setup_test_db().await;
    let mut granted = fixture(&pool).await;
    let permission_id = grant_send(&pool, &mut granted).await;
    let bus = EventBus::new(pool.clone()).0;
    for forged_id in [Uuid::new_v4(), permission_id] {
        let mut other = fixture(&pool).await;
        let caller = other.actor.source_thread_id().unwrap();
        open_turn(&pool, caller, other.actor.clone()).await;
        other.authority = DraftSubmissionAuthority::Permission {
            permission_id: forged_id,
        };
        assert_eq!(
            bus.accept_saved_draft(other).await.unwrap_err().to_string(),
            "draft_owner_authority_missing"
        );
    }
    assert_eq!(counts(&pool).await, (0, 0, 0));
    assert_eq!(spent(&pool).await, 0);
    assert_eq!(end_reason(&pool, permission_id).await, None);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn permission_spend_rolls_back_with_acceptance_and_retry_does_not_spend_again() {
    let (pool, db) = setup_test_db().await;
    let mut prepared = fixture(&pool).await;
    let permission_id = grant_send(&pool, &mut prepared).await;
    let bus = EventBus::new(pool.clone()).0;
    sqlx::query(
        "ALTER TABLE thread_queue ADD CONSTRAINT refuse_test_entry CHECK (summary <> 'saved text')",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(bus.accept_saved_draft(copy(&prepared)).await.is_err());
    assert_eq!(counts(&pool).await, (0, 0, 0));
    assert_eq!(spent(&pool).await, 0);
    assert_eq!(end_reason(&pool, permission_id).await, None);
    sqlx::query("ALTER TABLE thread_queue DROP CONSTRAINT refuse_test_entry")
        .execute(&pool)
        .await
        .unwrap();
    let receipt = bus.accept_saved_draft(copy(&prepared)).await.unwrap();
    assert_eq!(bus.accept_saved_draft(prepared).await.unwrap(), receipt);
    assert_eq!(spent(&pool).await, 1);
    assert_eq!(
        end_reason(&pool, permission_id).await.as_deref(),
        Some("spent")
    );
    assert_eq!(counts(&pool).await, (1, 1, 1));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_spent_permission_sends_no_second_draft() {
    let (pool, db) = setup_test_db().await;
    let mut prepared = fixture(&pool).await;
    grant_send(&pool, &mut prepared).await;
    let bus = EventBus::new(pool.clone()).0;
    let mut second = copy(&prepared);
    bus.accept_saved_draft(prepared).await.unwrap();
    sqlx::query("UPDATE thread_summaries SET compose_text = 'saved text' WHERE thread_id = $1")
        .bind(second.request.thread_id)
        .execute(&pool)
        .await
        .unwrap();
    refresh_snapshot(&pool, &mut second).await;
    second.request.retry_key = Uuid::new_v4();
    assert_eq!(
        bus.accept_saved_draft(second)
            .await
            .unwrap_err()
            .to_string(),
        "draft_owner_authority_missing"
    );
    assert_eq!(spent(&pool).await, 1);
    assert_eq!(counts(&pool).await, (1, 1, 1));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn sends_racing_one_permission_spend_it_once() {
    let (pool, db) = setup_test_db().await;
    let mut first = fixture(&pool).await;
    grant_send(&pool, &mut first).await;
    let mut second = copy(&first);
    second.request.retry_key = Uuid::new_v4();
    let a = EventBus::new(pool.clone()).0;
    let b = EventBus::new(pool.clone()).0;
    let (a, b) = tokio::join!(a.accept_saved_draft(first), b.accept_saved_draft(second));
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(spent(&pool).await, 1);
    assert_eq!(counts(&pool).await, (1, 1, 1));
    pool.close().await;
    teardown_test_db(&db).await;
}
