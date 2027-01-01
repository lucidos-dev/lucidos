#![cfg(any(test, feature = "test-support"))]

pub use lucidos_store::test_support::{
    aux_captures, commit_count, delete_credential, event_wait_started, every_side_question_event,
    git_history, in_engine_child, install_agent_database_url, make_repo_and_worktree,
    message_received, offline_pool, read_change_state, read_change_state_kind, refuse_event_type,
    run_on_engine_runtime, seed_change_state, seed_credential, seed_device, seed_open_card,
    seed_pre_gate_card, seed_preference, seed_preference_for_device, seed_thread_event,
    seed_trigger_event, self_signed_pem, server_error, source_scan, teardown_test_db, test_db_url,
    wait_until_blocked_on_locks, JudgmentChatStub, MockEventEmitter, RecordedRequest,
    ScriptedProvider, AGENT_DATABASE_URL, DIAGNOSTIC_QUERY_TEST_LOCK,
};

pub async fn setup_test_db() -> (PgPool, String) {
    crate::core::secret_store::key_store::install_test_key_store();
    lucidos_store::test_support::setup_test_db().await
}

use sqlx::postgres::PgPool;
use uuid::Uuid;

use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent, BUS_CAPACITY};
use crate::engine::thread_events::{EventChannel, EventMeta, ThreadEvent};

/// INVARIANT: Overrun every subscriber's buffer, so its next `recv` is a
/// `RecvError::Lagged`. The way to reproduce a lag without timing: emit the
/// event under test first, flood, then hand the subscriber's first `recv` to
/// its one-step seam.
///
/// One frame past capacity, so the flood alone lags a subscriber that had
/// nothing buffered. The frame is transient and projection-free, so no
/// subscriber does anything with the ones it still receives.
pub fn flood_past_bus_capacity(bus: &EventBus) {
    for _ in 0..=BUS_CAPACITY {
        bus.broadcast_transient_system(SystemEvent::BackupProgress {
            phase: "flood".into(),
            progress: 0,
            total: 0,
        });
    }
}

pub async fn seed_chat_thread(bus: &EventBus, text: &str) -> Uuid {
    let thread_id = Uuid::new_v4();
    bus.emit(BusEvent::Thread {
        thread_id,
        event: message_received(text),
        meta: EventMeta {
            channel: Some(crate::engine::thread_events::EventChannel::Chat),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap_or_else(|e| panic!("seed a chat thread: {e}"));
    thread_id
}

pub async fn start_cc_session(
    bus: &EventBus,
    thread_id: Uuid,
    branch: &str,
    repo_id: Option<String>,
) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::SessionStarted {
            sandbox: None,
            coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
            session_id: "test-session".into(),
            branch: branch.into(),
            repo_id,
            coding_agent_kind: Default::default(),
            coding_agent_folder: String::new(),
            app_id: None,
            integrated: false,
            fork_sha: None,
            review: None,
            auto_compact_window: None,
            auto_compact_arm: None,
            continuity: None,
        },
        meta: EventMeta {
            channel: Some(EventChannel::CodingAgent),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap();
}

pub async fn seed_pending_change(bus: &EventBus, thread_id: Uuid, branch: &str) -> Uuid {
    start_cc_session(bus, thread_id, branch, None).await;
    let change_id = Uuid::new_v4();
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::ChangeProposed {
            content: Default::default(),
            change_id: change_id.to_string(),
            description: Some("Fix".into()),
            files: vec!["src/main.rs".into()],
            requires_restart: false,
            origin: None,
            commit_sha: None,
            branch_name: branch.into(),
            repo_root: "/tmp".into(),
            hardened: false,
            incomplete: false,
            set_aside: false,
            path: String::new(),
            diff: String::new(),
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    change_id
}

pub async fn seed_coding_thread(bus: &EventBus, parent: Option<Uuid>) -> Uuid {
    let thread_id = Uuid::new_v4();
    seed_coding_thread_as(bus, thread_id, parent).await;
    thread_id
}

pub async fn seed_coding_thread_as(bus: &EventBus, thread_id: Uuid, parent: Option<Uuid>) {
    emit_cc(bus, thread_id, message_from_parent("work", parent)).await;
    start_cc_session(bus, thread_id, &format!("claude-code/{thread_id}"), None).await;
}

pub async fn seed_idle_coding_thread(bus: &EventBus, parent: Option<Uuid>) -> Uuid {
    let thread_id = seed_coding_thread(bus, parent).await;
    end_coding_turn(bus, thread_id).await;
    thread_id
}

pub async fn end_coding_turn(bus: &EventBus, thread_id: Uuid) {
    emit_cc(
        bus,
        thread_id,
        ThreadEvent::CodingAgentIdled {
            has_changes: false,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: None,
            coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
            reason: None,
            worktree_path: None,
            worktree_head_sha: None,
            bg_bash_pending: false,
            turn_end: None,
        },
    )
    .await;
}

pub async fn seed_hold(bus: &EventBus, thread_id: Uuid) -> Uuid {
    let hold_id = Uuid::new_v4();
    seed_thread_event(
        bus,
        thread_id,
        ThreadEvent::ThreadHoldPlaced {
            reason: "test hold".into(),
            hold_id,
            root_thread_id: thread_id,
        },
    )
    .await;
    hold_id
}

/// INVARIANT: A legacy *successor thread* chain: `old` continued in a new thread, which
/// opens as a child of `parent` when given. Nothing creates one any more, but
/// their events stay and must keep reading as they did. Returns the successor.
pub async fn seed_handoff(bus: &EventBus, old: Uuid, parent: Option<Uuid>) -> Uuid {
    let successor = Uuid::new_v4();
    emit_cc(
        bus,
        old,
        ThreadEvent::SuccessorThreadSpawned {
            successor_thread_id: successor,
            base_sha: "0123abc".into(),
            starts_build_chain: false,
            handoff_consent: None,
        },
    )
    .await;
    emit_cc(bus, successor, message_from_parent("carry on", parent)).await;
    successor
}

fn message_from_parent(text: &str, parent: Option<Uuid>) -> ThreadEvent {
    let mut message = message_received(text);
    if let ThreadEvent::MessageReceived {
        parent_thread_id, ..
    } = &mut message
    {
        *parent_thread_id = parent;
    }
    message
}

async fn emit_cc(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta: EventMeta {
            channel: Some(EventChannel::CodingAgent),
            ..EventMeta::NONE
        },
    })
    .await
    .unwrap_or_else(|e| panic!("emit on {thread_id}: {e}"));
}

pub fn offline_event_bus() -> EventBus {
    let (bus, _callback_rx) = EventBus::new(offline_pool());
    bus
}

pub struct FakeHookAsker {
    verdict: crate::core::event_hooks::HookVerdict,
    asked: std::sync::Mutex<Vec<crate::core::event_hooks::PendingEvent>>,
    asked_args: std::sync::Mutex<Vec<crate::core::event_hooks::HookArgs>>,
    hold: Option<std::sync::Arc<tokio::sync::Notify>>,
}

impl FakeHookAsker {
    pub fn new(verdict: crate::core::event_hooks::HookVerdict) -> std::sync::Arc<Self> {
        Self::held(verdict, None)
    }

    pub fn held(
        verdict: crate::core::event_hooks::HookVerdict,
        hold: Option<std::sync::Arc<tokio::sync::Notify>>,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            verdict,
            asked: std::sync::Mutex::new(Vec::new()),
            asked_args: std::sync::Mutex::new(Vec::new()),
            hold,
        })
    }

    pub fn asked(&self) -> Vec<crate::core::event_hooks::PendingEvent> {
        self.asked.lock().unwrap().clone()
    }

    pub fn asked_args(&self) -> Vec<crate::core::event_hooks::HookArgs> {
        self.asked_args.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl crate::core::event_hooks::EventHookAsker for FakeHookAsker {
    async fn ask(
        &self,
        ask: crate::core::event_hooks::HookAsk<'_>,
    ) -> crate::core::event_hooks::HookVerdict {
        self.asked.lock().unwrap().push(ask.pending.clone());
        self.asked_args.lock().unwrap().push(ask.arguments.clone());
        if let Some(hold) = &self.hold {
            hold.notified().await;
        }
        self.verdict.clone()
    }
}

pub fn hook_refuses(reason: &str) -> crate::core::event_hooks::HookVerdict {
    use crate::core::event_hooks::{HookVerdict, Refusal, RefusalCause};
    HookVerdict::Refused(Refusal::new(RefusalCause::Refused, reason.into(), None))
}

pub async fn arm_hook(bus: &EventBus, slug: &str, event_type: &str) {
    bus.emit(BusEvent::System(SystemEvent::EventHookArmed {
        slug: slug.into(),
        event_type: event_type.into(),
        content_hash: "abc".into(),
        mode: Default::default(),
        actor: None,
    }))
    .await
    .unwrap();
}

pub async fn arm_observing_hook(bus: &EventBus, slug: &str, event_type: &str) {
    bus.emit(BusEvent::System(SystemEvent::EventHookArmed {
        slug: slug.into(),
        event_type: event_type.into(),
        content_hash: "abc".into(),
        mode: crate::core::event_hooks::HookArmMode::Observing,
        actor: None,
    }))
    .await
    .unwrap();
}

pub async fn install_refusing_hook(
    bus: &EventBus,
    slug: &str,
    event_type: &str,
    reason: &str,
) -> std::sync::Arc<FakeHookAsker> {
    let asker = FakeHookAsker::new(hook_refuses(reason));
    bus.install_event_hook_asker(asker.clone()).await.unwrap();
    arm_hook(bus, slug, event_type).await;
    asker
}

pub async fn hook_refusals(pool: &PgPool, slug: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE event_type = 'EventHookRefused' \
         AND payload->'data'->>'slug' = $1",
    )
    .bind(slug)
    .fetch_one(pool)
    .await
    .unwrap()
}

pub struct Fixed384Embedder;

#[async_trait::async_trait]
impl crate::ports::memory::EmbeddingProvider for Fixed384Embedder {
    async fn embed(
        &self,
        _text: &str,
    ) -> Result<Vec<f32>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(vec![0.1f32; 384])
    }

    async fn embed_batch(
        &self,
        texts: &[&str],
    ) -> Result<Vec<Vec<f32>>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(texts.iter().map(|_| vec![0.1f32; 384]).collect())
    }

    fn dimensions(&self) -> usize {
        384
    }

    fn model_id(&self) -> &str {
        "test-fixed-384"
    }
}
