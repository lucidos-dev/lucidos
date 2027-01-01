use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use chrono::Utc;
use sqlx::PgPool;
use tokio::sync::broadcast::Receiver;
use uuid::Uuid;

use crate::core::artifacts::ArtifactChange;
use crate::core::EventStore;
use crate::engine::event_bus::{BusEvent, EmittedEvent, EventBus, SystemEvent};
use crate::engine::memory::correction::{index_correction, record_correction};
use crate::engine::memory::MemoryRuntime;
use crate::llm::model_registry::{self, ModelRegistry, ProviderKind};
use crate::llm::LlmProvider;
use crate::memory::{CorrectedMemory, EmbeddingProvider, MemorySource, PgVectorIndex};
use crate::ports::memory::{BoxError, EmbedderSlot, MemoryHost, NotificationSink};
use crate::ports::notifications::Tap;
use crate::test_support::{seed_chat_thread, setup_test_db, teardown_test_db};

const EXISTING: &str = "home: Oslo";
const UPDATED: &str = "home: Bergen";
const POISON: &str = "poison";

/// Every text gets its own direction, except the two `home:` texts. Those sit
/// close enough for one to supersede the other.
struct TestEmbedder {
    down: Arc<AtomicBool>,
}

fn vector(text: &str) -> Vec<f32> {
    let mut v = vec![0.0f32; 384];
    match text {
        EXISTING => v[0] = 1.0,
        UPDATED => {
            v[0] = 0.9;
            v[1] = 0.436;
        }
        _ => {
            let slot = text.bytes().fold(7usize, |h, b| {
                h.wrapping_mul(31).wrapping_add(usize::from(b))
            });
            v[2 + slot % 382] = 1.0;
        }
    }
    v
}

#[async_trait::async_trait]
impl EmbeddingProvider for TestEmbedder {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, BoxError> {
        Ok(self.embed_batch(&[text]).await?.remove(0))
    }

    async fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, BoxError> {
        if self.down.load(Ordering::SeqCst) {
            return Err("embedder is down".into());
        }
        Ok(texts.iter().map(|t| vector(t)).collect())
    }

    fn dimensions(&self) -> usize {
        384
    }

    fn model_id(&self) -> &str {
        "test-directions"
    }
}

type Answer = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// A model whose reply depends on the text to extract from, so the order of
/// concurrent calls does not matter.
struct TestModel {
    answer: Answer,
}

#[async_trait::async_trait]
impl LlmProvider for TestModel {
    async fn chat(
        &self,
        messages: Vec<crate::llm::Message>,
        tools: Vec<crate::llm::provider::ToolDefinition>,
        selection: crate::llm::ModelSelection<'_>,
        system_prompt: Option<&str>,
        on_token: Option<crate::llm::TokenCallback>,
        call: crate::llm::metered::CallToken,
    ) -> Result<crate::llm::provider::LlmResponse, BoxError> {
        let text = match &messages[0].content {
            crate::llm::MessageContent::Text(text) => text.clone(),
            other => format!("{other:?}"),
        };
        let reply = (self.answer)(&text)?;
        crate::test_support::ScriptedProvider::new(self.default_model(), vec![&reply])
            .chat(messages, tools, selection, system_prompt, on_token, call)
            .await
    }

    fn default_model(&self) -> &str {
        "claude-haiku-5-5"
    }
}

fn facts(facts: &[&str]) -> Result<String, String> {
    let facts: Vec<_> = facts
        .iter()
        .map(|fact| {
            serde_json::json!({
                "fact": fact, "importance": 0.6, "topic": "Home", "entities": ["home"],
            })
        })
        .collect();
    Ok(serde_json::Value::Array(facts).to_string())
}

struct NoNotifications;

#[async_trait::async_trait]
impl NotificationSink for NoNotifications {
    async fn create_notification(&self, _: &str, _: &str, _: Tap) -> Result<(), BoxError> {
        Ok(())
    }
}

struct TestHost {
    pool: PgPool,
    bus: EventBus,
    store: EventStore,
    registry: ModelRegistry,
    model: Arc<dyn LlmProvider>,
    embedder: Arc<EmbedderSlot>,
    rebuilding: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    notifications: Arc<dyn NotificationSink>,
    history: Result<Vec<&'static str>, &'static str>,
    on_history: Box<dyn Fn() -> Result<(), &'static str> + Send + Sync>,
}

const UNREADABLE: &str = "unreadable/";
const NOT_TEXT: &str = "not-text/";

#[async_trait::async_trait]
impl MemoryHost for TestHost {
    fn pool(&self) -> &PgPool {
        &self.pool
    }
    fn event_bus(&self) -> &EventBus {
        &self.bus
    }
    fn event_store(&self) -> &EventStore {
        &self.store
    }
    fn read_artifact_text_at_commit(
        &self,
        path: &str,
        _commit: &str,
    ) -> Result<Option<String>, BoxError> {
        if path.starts_with(UNREADABLE) {
            return Err("the blob is missing".into());
        }
        Ok((!path.starts_with(NOT_TEXT)).then(|| format!("the text of {path}")))
    }
    fn walk_artifact_history(&self) -> Result<Vec<ArtifactChange>, BoxError> {
        (self.on_history)()?;
        let paths = self.history.clone()?;
        Ok(paths
            .into_iter()
            .map(|path| ArtifactChange {
                path: path.to_string(),
                commit_hash: "c1".to_string(),
                timestamp: Utc::now(),
            })
            .collect())
    }
    fn embedder(&self) -> &Arc<EmbedderSlot> {
        &self.embedder
    }
    fn model_registry(&self) -> &ModelRegistry {
        &self.registry
    }
    fn configured_provider_kinds(&self) -> Vec<ProviderKind> {
        Vec::new()
    }
    fn current_provider(&self) -> Arc<dyn LlmProvider> {
        self.model.clone()
    }
    async fn user_profile_snapshot(&self) -> String {
        String::new()
    }
    async fn user_language(&self) -> String {
        String::new()
    }
    async fn user_timezone(&self) -> String {
        "UTC".to_string()
    }
    fn rebuilding_memory(&self) -> &Arc<AtomicBool> {
        &self.rebuilding
    }
    fn cancel_rebuild(&self) -> &Arc<AtomicBool> {
        &self.cancel
    }
    fn notifications(&self) -> &Arc<dyn NotificationSink> {
        &self.notifications
    }
    async fn dashboard_tile_app_ids(&self) -> Result<Vec<String>, BoxError> {
        Ok(Vec::new())
    }
}

struct Bench {
    host: TestHost,
    db: String,
    rx: Receiver<EmittedEvent>,
    embedder_down: Arc<AtomicBool>,
}

/// What one run left behind.
struct Ran {
    pool: PgPool,
    db: String,
    ended: Vec<serde_json::Value>,
    frames: Vec<&'static str>,
    progress: Vec<(usize, usize)>,
    still_rebuilding: bool,
}

impl Bench {
    /// A workspace holding one memory entry, whose source is no longer there.
    async fn new() -> Self {
        let (pool, db) = setup_test_db().await;
        let (bus, _callbacks) = EventBus::new(pool.clone());
        let rx = bus.subscribe();
        let embedder_down = Arc::new(AtomicBool::new(false));
        let embedder = EmbedderSlot::empty();
        embedder.install(TestEmbedder {
            down: embedder_down.clone(),
        });
        let bench = Self {
            host: TestHost {
                store: EventStore::new(pool.clone()),
                pool,
                bus,
                registry: model_registry::empty(),
                model: Arc::new(TestModel {
                    answer: Box::new(|_| facts(&[])),
                }),
                embedder,
                rebuilding: Arc::new(AtomicBool::new(false)),
                cancel: Arc::new(AtomicBool::new(false)),
                notifications: Arc::new(NoNotifications),
                history: Ok(Vec::new()),
                on_history: Box::new(|| Ok(())),
            },
            db,
            rx,
            embedder_down,
        };
        let index = bench.index().await;
        index
            .index_entry(
                Uuid::new_v4(),
                &MemorySource::Event { id: Uuid::new_v4() },
                "Home",
                EXISTING,
                0.6,
                &["home".to_string()],
                &vector(EXISTING),
                bench.host.embedder.model_id(),
                Utc::now(),
                0,
            )
            .await
            .unwrap();
        bench
    }

    async fn index(&self) -> PgVectorIndex {
        PgVectorIndex::new(self.host.pool.clone()).await.unwrap()
    }

    fn answering(
        mut self,
        answer: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
    ) -> Self {
        self.host.model = Arc::new(TestModel {
            answer: Box::new(answer),
        });
        self
    }

    async fn messages(self, texts: &[&str]) -> Self {
        for text in texts {
            seed_chat_thread(&self.host.bus, text).await;
        }
        self
    }

    async fn refusing_poison(self) -> Self {
        sqlx::query(&format!(
            "ALTER TABLE memory_entries ADD CONSTRAINT no_poison \
             CHECK (summary NOT LIKE '%{POISON}%')"
        ))
        .execute(&self.host.pool)
        .await
        .unwrap();
        self
    }

    async fn separate_pool(&self) -> PgPool {
        PgPool::connect_with((*self.host.pool.connect_options()).clone())
            .await
            .unwrap()
    }

    async fn rebuild(self, force: bool, re_extract_stale: bool) -> Ran {
        let index = self.index().await;
        self.rebuild_with(index, force, re_extract_stale).await
    }

    async fn rebuild_with(
        mut self,
        index: PgVectorIndex,
        force: bool,
        re_extract_stale: bool,
    ) -> Ran {
        let (pool, rebuilding) = (self.host.pool.clone(), self.host.rebuilding.clone());
        let runtime = MemoryRuntime::new(Arc::new(self.host), Some(index));
        let _ = tokio::spawn(
            async move { runtime.rebuild_memory(force, re_extract_stale, None).await },
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let mut frames = Vec::new();
        let mut progress = Vec::new();
        while let Ok(event) = self.rx.try_recv() {
            if let BusEvent::System(event) = event.typed {
                match event {
                    SystemEvent::MemoryRebuildProgress {
                        processed, total, ..
                    } => {
                        frames.push("progress");
                        progress.push((processed, total));
                    }
                    other if other.event_type() == "MemoryRebuildEnded" => frames.push("ended"),
                    _ => {}
                }
            }
        }
        let ended = sqlx::query_scalar(
            "SELECT payload->'data' FROM events WHERE event_type = 'MemoryRebuildEnded'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        Ran {
            pool,
            db: self.db,
            ended,
            frames,
            progress,
            still_rebuilding: rebuilding.load(Ordering::SeqCst),
        }
    }
}

impl Ran {
    async fn summaries(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT summary FROM memory_entries ORDER BY summary")
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }

    /// The one end event, sent after the last progress frame, with the flag free.
    fn end(&self) -> &serde_json::Value {
        assert_eq!(self.ended.len(), 1, "one end event: {:?}", self.ended);
        assert_eq!(self.frames.last(), Some(&"ended"), "{:?}", self.frames);
        assert!(!self.still_rebuilding, "the running flag is freed");
        &self.ended[0]
    }

    fn reason(&self) -> &str {
        self.end()["reason"].as_str().unwrap_or_default()
    }

    async fn assert_failed_unchanged(self) {
        assert_eq!(self.end()["outcome"], "failed");
        assert!(
            self.reason().contains("Your memories were not changed"),
            "{}",
            self.reason()
        );
        assert_eq!(self.summaries().await, [EXISTING]);
        self.close().await;
    }

    async fn close(self) {
        self.pool.close().await;
        teardown_test_db(&self.db).await;
    }
}

#[tokio::test]
async fn a_completed_run_ends_once_after_its_last_frame() {
    let ran = Bench::new()
        .await
        .answering(|text| match text {
            t if t.contains("one") => facts(&["fact one"]),
            t if t.contains("two") => facts(&["fact two"]),
            _ => facts(&[]),
        })
        .messages(&["message one", "message two"])
        .await
        .rebuild(true, false)
        .await;
    assert_eq!(
        *ran.end(),
        serde_json::json!({ "outcome": "completed", "partly_stored": 0, "not_stored": 0 })
    );
    assert!(ran.frames.contains(&"progress"));
    assert_eq!(ran.summaries().await, ["fact one", "fact two"]);
    ran.close().await;
}

#[tokio::test]
async fn a_run_with_nothing_to_do_still_ends() {
    let ran = Bench::new().await.rebuild(false, false).await;
    assert_eq!(ran.end()["outcome"], "completed");
    ran.close().await;
}

#[tokio::test]
async fn a_canceled_run_ends_as_canceled() {
    let bench = Bench::new().await;
    let cancel = bench.host.cancel.clone();
    let ran = bench
        .answering(move |text| {
            if text.contains("message one") {
                cancel.store(true, Ordering::SeqCst);
            }
            facts(&[])
        })
        .messages(&["message one", "message two"])
        .await
        .rebuild(false, false)
        .await;
    assert_eq!(ran.end()["outcome"], "canceled");
    ran.close().await;
}

#[tokio::test]
async fn a_cancel_during_the_trial_call_clears_nothing() {
    let bench = Bench::new().await;
    let cancel = bench.host.cancel.clone();
    let ran = bench
        .answering(move |_| {
            cancel.store(true, Ordering::SeqCst);
            facts(&[])
        })
        .rebuild(true, false)
        .await;
    assert_eq!(ran.end()["outcome"], "canceled");
    assert_eq!(ran.summaries().await, [EXISTING]);
    ran.close().await;
}

#[tokio::test]
async fn a_cancel_while_reading_history_makes_no_model_call() {
    let mut bench = Bench::new()
        .await
        .answering(|_| panic!("a canceled run calls no model"));
    let cancel = bench.host.cancel.clone();
    bench.host.on_history = Box::new(move || {
        cancel.store(true, Ordering::SeqCst);
        Ok(())
    });
    let ran = bench.rebuild(true, false).await;
    assert_eq!(ran.end()["outcome"], "canceled");
    assert_eq!(ran.summaries().await, [EXISTING]);
    ran.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_arrives_during_preflight_survives_a_full_rebuild() {
    let mut bench = Bench::new().await.answering(|text| match text {
        t if t.contains("late message") => facts(&["late fact"]),
        _ => facts(&[]),
    });
    let bus = bench.host.bus.clone();
    let arrived = AtomicBool::new(false);
    bench.host.on_history = Box::new(move || {
        if !arrived.swap(true, Ordering::SeqCst) {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(seed_chat_thread(&bus, "late message"))
            });
        }
        Ok(())
    });
    let ran = bench.rebuild(true, false).await;
    assert_eq!(ran.end()["outcome"], "completed");
    assert_eq!(ran.summaries().await, ["late fact"]);
    ran.close().await;
}

/// Runs `second` on the history read after a full rebuild's clear.
fn on_second_history_read(
    second: impl Fn() -> Result<(), &'static str> + Send + Sync + 'static,
) -> Box<dyn Fn() -> Result<(), &'static str> + Send + Sync> {
    let reads = std::sync::atomic::AtomicUsize::new(0);
    Box::new(move || {
        if reads.fetch_add(1, Ordering::SeqCst) == 1 {
            second()
        } else {
            Ok(())
        }
    })
}

#[tokio::test]
async fn a_failed_read_after_the_clear_still_rebuilds_from_preflight() {
    let mut bench = Bench::new()
        .await
        .answering(|text| match text {
            t if t.contains("message one") => facts(&["fact one"]),
            _ => facts(&[]),
        })
        .messages(&["message one"])
        .await;
    bench.host.on_history = on_second_history_read(|| Err("history is unreadable"));
    let ran = bench.rebuild(true, false).await;
    assert_eq!(ran.end()["outcome"], "completed");
    assert_eq!(ran.summaries().await, ["fact one"]);
    ran.close().await;
}

#[tokio::test]
async fn a_cancel_during_the_read_after_the_clear_extracts_nothing() {
    let mut bench = Bench::new()
        .await
        .answering(|text| {
            assert!(
                !text.contains("message one"),
                "a canceled run extracts nothing"
            );
            facts(&[])
        })
        .messages(&["message one"])
        .await;
    let cancel = bench.host.cancel.clone();
    bench.host.on_history = on_second_history_read(move || {
        cancel.store(true, Ordering::SeqCst);
        Ok(())
    });
    let ran = bench.rebuild(true, false).await;
    assert_eq!(ran.end()["outcome"], "canceled");
    ran.close().await;
}

#[tokio::test]
async fn an_unreadable_file_is_counted_and_a_binary_one_is_skipped() {
    let mut bench = Bench::new().await;
    bench.host.history = Ok(vec!["unreadable/notes.md", "not-text/data.md"]);
    let ran = bench.rebuild(true, false).await;
    assert_eq!(
        *ran.end(),
        serde_json::json!({ "outcome": "completed", "partly_stored": 0, "not_stored": 1 })
    );
    ran.close().await;
}

#[tokio::test]
async fn only_the_last_frame_says_done() {
    let mut bench = Bench::new().await;
    bench.host.history = Ok(vec!["not-text/data.md"]);
    let ran = bench.rebuild(false, false).await;
    ran.end();
    let (last, earlier) = ran.progress.split_last().expect("progress frames");
    assert_eq!(last.0, last.1, "the last frame says done");
    assert!(
        earlier.iter().all(|(processed, total)| processed < total),
        "no frame before the correction replay says done: {:?}",
        ran.progress
    );
    ran.close().await;
}

#[tokio::test]
async fn a_panicked_run_ends_as_failed_and_frees_the_flag() {
    let ran = Bench::new()
        .await
        .answering(|text| {
            assert!(!text.contains("message one"), "a scripted panic");
            facts(&[])
        })
        .messages(&["message one"])
        .await
        .rebuild(true, false)
        .await;
    assert_eq!(ran.end()["outcome"], "failed");
    assert!(!ran.reason().contains("not changed"), "{}", ran.reason());
    ran.close().await;
}

#[tokio::test]
async fn a_failed_event_load_clears_nothing() {
    let mut bench = Bench::new().await;
    let closed = bench.separate_pool().await;
    closed.close().await;
    bench.host.store = EventStore::new(closed);
    bench
        .rebuild(true, false)
        .await
        .assert_failed_unchanged()
        .await;
}

#[tokio::test]
async fn a_failed_file_history_clears_nothing() {
    let mut bench = Bench::new().await;
    bench.host.history = Err("history is unreadable");
    bench
        .rebuild(true, false)
        .await
        .assert_failed_unchanged()
        .await;
}

#[tokio::test]
async fn a_model_that_does_not_answer_clears_nothing() {
    for (force, re_extract_stale) in [(true, false), (false, true)] {
        Bench::new()
            .await
            .answering(|_| Err("invalid api key".to_string()))
            .messages(&["message one"])
            .await
            .rebuild(force, re_extract_stale)
            .await
            .assert_failed_unchanged()
            .await;
    }
}

#[tokio::test]
async fn an_unreadable_index_fails_the_run_before_any_model_call() {
    let bench = Bench::new()
        .await
        .answering(|_| panic!("a plain rebuild that cannot read its index calls no model"))
        .messages(&["message one"])
        .await;
    let closed = bench.separate_pool().await;
    let index = PgVectorIndex::new(closed.clone()).await.unwrap();
    closed.close().await;
    bench
        .rebuild_with(index, false, false)
        .await
        .assert_failed_unchanged()
        .await;
}

#[tokio::test]
async fn items_the_model_failed_on_are_counted() {
    let mut bench = Bench::new().await;
    bench.host.history = Ok(vec!["notes.md"]);
    let ran = bench
        .answering(|text| match text {
            t if t.contains("message one") || t.contains("notes.md") => Err("model broke".into()),
            _ => facts(&[]),
        })
        .messages(&["message one"])
        .await
        .rebuild(true, false)
        .await;
    assert_eq!(
        *ran.end(),
        serde_json::json!({ "outcome": "completed", "partly_stored": 1, "not_stored": 1 }),
        "a message keeps its raw text and a file keeps nothing"
    );
    ran.close().await;
}

#[tokio::test]
async fn items_the_embedder_failed_on_are_counted() {
    let bench = Bench::new().await;
    let down = bench.embedder_down.clone();
    let ran = bench
        .answering(move |text| {
            if text.contains("message one") {
                down.store(true, Ordering::SeqCst);
            }
            facts(&["fact one"])
        })
        .messages(&["message one"])
        .await
        .rebuild(true, false)
        .await;
    assert_eq!(ran.end()["not_stored"], 1);
    assert_eq!(ran.end()["partly_stored"], 0);
    ran.close().await;
}

#[tokio::test]
async fn items_whose_write_failed_are_counted() {
    let ran = Bench::new()
        .await
        .refusing_poison()
        .await
        .answering(|text| match text {
            t if t.contains("all lost") => facts(&["poison one"]),
            t if t.contains("half lost") => facts(&["fact two", "poison two"]),
            _ => facts(&[]),
        })
        .messages(&["all lost", "half lost"])
        .await
        .rebuild(true, false)
        .await;
    assert_eq!(ran.end()["outcome"], "completed");
    assert_eq!(ran.end()["not_stored"], 1);
    assert_eq!(ran.end()["partly_stored"], 1);
    assert_eq!(ran.summaries().await, ["fact two"]);
    ran.close().await;
}

#[tokio::test]
async fn a_newer_fact_replaces_the_one_it_supersedes() {
    let ran = Bench::new()
        .await
        .answering(|_| facts(&[UPDATED]))
        .messages(&["message one"])
        .await
        .rebuild(false, false)
        .await;
    assert_eq!(ran.summaries().await, [UPDATED]);
    ran.close().await;
}

#[tokio::test]
async fn a_fact_survives_when_its_replacement_is_not_written() {
    let bench = Bench::new().await;
    sqlx::query(&format!(
        "ALTER TABLE memory_entries ADD CONSTRAINT no_update CHECK (summary <> '{UPDATED}')"
    ))
    .execute(&bench.host.pool)
    .await
    .unwrap();
    let ran = bench
        .answering(|_| facts(&[UPDATED]))
        .messages(&["message one"])
        .await
        .rebuild(false, false)
        .await;
    assert_eq!(ran.summaries().await, [EXISTING]);
    assert_eq!(ran.end()["not_stored"], 1);
    ran.close().await;
}

#[tokio::test]
async fn corrections_that_cannot_be_re_applied_fail_the_run() {
    let bench = Bench::new().await;
    let index = bench.index().await;
    let removed = vec![CorrectedMemory {
        summary: "fact one".to_string(),
        source: MemorySource::Event { id: Uuid::new_v4() },
        entities: vec![],
    }];
    let event = record_correction(
        &bench.host.bus,
        "one",
        "fact one",
        removed,
        Some("fact 1"),
        None,
    )
    .await
    .unwrap();
    index_correction(
        &index,
        bench.host.embedder.as_ref(),
        event,
        "fact 1",
        Utc::now(),
    )
    .await
    .unwrap();
    let down = bench.embedder_down.clone();
    let ran = bench
        .answering(move |text| {
            if text.contains("message one") {
                down.store(true, Ordering::SeqCst);
            }
            facts(&[])
        })
        .messages(&["message one"])
        .await
        .rebuild(true, false)
        .await;
    assert_eq!(ran.end()["outcome"], "failed");
    assert!(ran.reason().contains("correction"), "{}", ran.reason());
    ran.close().await;
}
