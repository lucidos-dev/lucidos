use std::collections::HashMap;
use std::future::Future;
use std::sync::LazyLock;

use sqlx::PgPool;

use super::model_registry::{routes_from_models, ModelRegistry, ModelRouting};
use crate::core::ModelStore;
use lucidos_events::core::model_types::{Model, ModelFields};
use lucidos_events::engine::event_bus::EventEmitter;
use lucidos_events::engine::thread_events::MessageOrigin;

static RELOAD_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

async fn read_routing(pool: &PgPool) -> Result<HashMap<String, ModelRouting>, sqlx::Error> {
    ModelStore::list(pool).await.map(routes_from_models)
}

pub async fn load_from_db(pool: &PgPool) -> HashMap<String, ModelRouting> {
    match read_routing(pool).await {
        Ok(routing) => routing,
        Err(e) => {
            crate::log_legacy!(
                "[ModelRegistry] Failed to load models table; routing falls back to prefix heuristic: {}",
                e
            );
            HashMap::new()
        }
    }
}

/// INVARIANT: Blocks its caller while it builds and drops a database, so a booted engine
/// never calls it. Its DROP DATABASE waits on the engine's half-open logins, which wait on it.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn migrated_test_registry() -> ModelRegistry {
    use lucidos_store::test_support::{setup_test_db, teardown_test_db};
    use std::sync::{Arc, OnceLock, RwLock};

    static MODELS: OnceLock<HashMap<String, ModelRouting>> = OnceLock::new();
    let models = MODELS.get_or_init(|| {
        std::thread::spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let (pool, db) = setup_test_db().await;
                    let routing = read_routing(&pool).await.expect("list migrated models");
                    pool.close().await;
                    teardown_test_db(&db).await;
                    routing
                })
        })
        .join()
        .expect("load the migrated test registry")
    });
    Arc::new(RwLock::new(models.clone()))
}

async fn reload_serialized<F, Fut>(lock: &tokio::sync::Mutex<()>, registry: &ModelRegistry, read: F)
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<HashMap<String, ModelRouting>, sqlx::Error>>,
{
    let _guard = lock.lock().await;
    let fresh = match read().await {
        Ok(routing) => routing,
        Err(e) => {
            crate::log_legacy!(
                "[ModelRegistry] reload failed; keeping current registry: {}",
                e
            );
            return;
        }
    };
    match registry.write() {
        Ok(mut guard) => {
            *guard = fresh;
            crate::log_legacy!(
                "[ModelRegistry] reloaded model→provider map ({} entries)",
                guard.len()
            );
        }
        Err(e) => crate::log_legacy!("[ModelRegistry] reload skipped (lock poisoned): {}", e),
    }
}

pub async fn reload(registry: &ModelRegistry, pool: &PgPool) {
    reload_serialized(&RELOAD_LOCK, registry, || read_routing(pool)).await;
}

/// INVARIANT: Reload the in-memory registry before announcing a model write, so
/// SSE-triggered picker fetches never observe stale options.
pub async fn create_and_reload(
    pool: &PgPool,
    registry: &ModelRegistry,
    event_bus: &(impl EventEmitter + ?Sized),
    id: &str,
    fields: &ModelFields,
    actor: Option<MessageOrigin>,
) -> Result<Model, sqlx::Error> {
    ModelStore::create_then(pool, event_bus, id, fields, actor, || {
        reload(registry, pool)
    })
    .await
}

pub async fn update_and_reload(
    pool: &PgPool,
    registry: &ModelRegistry,
    event_bus: &(impl EventEmitter + ?Sized),
    id: &str,
    fields: &ModelFields,
    actor: Option<MessageOrigin>,
) -> Result<bool, sqlx::Error> {
    ModelStore::update_then(pool, event_bus, id, fields, actor, || {
        reload(registry, pool)
    })
    .await
}

pub async fn delete_and_reload(
    pool: &PgPool,
    registry: &ModelRegistry,
    event_bus: &(impl EventEmitter + ?Sized),
    id: &str,
    actor: Option<MessageOrigin>,
) -> Result<bool, sqlx::Error> {
    ModelStore::delete_then(pool, event_bus, id, actor, || reload(registry, pool)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Route;
    use crate::test_support::{setup_test_db, teardown_test_db};
    use lucidos_events::engine::event_bus::{
        BusEvent, EmitResult, EventBusEmitter, HistoricalReplay, SystemEvent,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    struct InspectOnEmit {
        registry: ModelRegistry,
        seen_labels: Arc<Mutex<Vec<Option<String>>>>,
    }

    #[async_trait::async_trait]
    impl EventBusEmitter for InspectOnEmit {
        async fn emit(
            &self,
            event: BusEvent,
        ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
            if let BusEvent::System(
                SystemEvent::ModelCreated { id, .. }
                | SystemEvent::ModelUpdated { id, .. }
                | SystemEvent::ModelDeleted { id, .. },
            ) = event
            {
                let label = self
                    .registry
                    .read()
                    .unwrap()
                    .get(&id)
                    .map(|row| row.label.clone());
                self.seen_labels.lock().unwrap().push(label);
            }
            Ok(None)
        }
    }

    #[async_trait::async_trait]
    impl EventEmitter for InspectOnEmit {
        fn broadcast_transient_system(&self, _event: SystemEvent) {}

        async fn replay_historical_event(
            &self,
            _replay: HistoricalReplay<'_>,
        ) -> Result<Option<i64>, sqlx::Error> {
            Ok(None)
        }
    }

    #[tokio::test]
    async fn workspace_override_keeps_saved_generation_and_effort_after_reload() {
        use crate::llm::coding_agent_models::current_builtin;
        use crate::llm::model_registry::{self, GenerationRule};
        let (pool, db) = setup_test_db().await;
        let registry = model_registry::empty();
        sqlx::raw_sql(r#"UPDATE models SET successor=NULL WHERE id IN ('gemini-3.8-flash','gemini-4-argon');
          UPDATE models SET default_effort=NULL,routes='[{"provider":"vertex","id":"custom-target"}]' WHERE id='gemini-4-hydrogen';"#).execute(&pool).await.unwrap();
        reload(&registry, &pool).await;
        assert_eq!(
            model_registry::default_effort(&registry, "gemini-4-hydrogen"),
            None
        );
        for id in ["gemini-3.8-flash", "gemini-4-argon"] {
            let row = model_registry::routing_for(&registry, id).unwrap();
            assert!(!current_builtin(&row));
            let saved = model_registry::resolve_generation(
                &registry,
                id,
                GenerationRule::AnyGeneration,
                |_| true,
            );
            assert_eq!(saved.model, id);
            assert_eq!(
                model_registry::resolve_route(&registry, &saved.model, None, |_| true)
                    .unwrap()
                    .wire_id,
                id
            );
        }
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn a_failed_reload_keeps_the_last_successful_registry() {
        let (pool, db) = setup_test_db().await;
        let registry = crate::llm::model_registry::empty();
        reload(&registry, &pool).await;
        let before = registry.read().unwrap().len();
        assert!(before > 0);
        pool.close().await;
        reload(&registry, &pool).await;
        assert_eq!(registry.read().unwrap().len(), before);
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn model_mutations_reload_the_registry_before_emitting_events() {
        let (pool, db) = setup_test_db().await;
        let registry = crate::llm::model_registry::empty();
        reload(&registry, &pool).await;
        let seen_labels = Arc::new(Mutex::new(Vec::new()));
        let emitter = InspectOnEmit {
            registry: registry.clone(),
            seen_labels: seen_labels.clone(),
        };
        let fields = |label: &str| ModelFields {
            label: label.to_string(),
            routes: vec![Route {
                provider: "openai".to_string(),
                id: None,
                context_window: Some(128_000),
            }],
            preferred_provider: None,
            vision: false,
            sort_order: 999,
        };

        create_and_reload(
            &pool,
            &registry,
            &emitter,
            "sync-test-model",
            &fields("First"),
            None,
        )
        .await
        .unwrap();
        update_and_reload(
            &pool,
            &registry,
            &emitter,
            "sync-test-model",
            &fields("Second"),
            None,
        )
        .await
        .unwrap();
        delete_and_reload(&pool, &registry, &emitter, "sync-test-model", None)
            .await
            .unwrap();

        assert_eq!(
            *seen_labels.lock().unwrap(),
            vec![Some("First".into()), Some("Second".into()), None]
        );
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn serialized_reloads_never_let_an_older_read_overwrite_a_newer_snapshot() {
        let (pool, db) = setup_test_db().await;
        let registry = crate::llm::model_registry::empty();
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());

        let fields = |label: &str| ModelFields {
            label: label.to_string(),
            routes: vec![Route {
                provider: "openai".to_string(),
                id: None,
                context_window: Some(128_000),
            }],
            preferred_provider: None,
            vision: false,
            sort_order: 999,
        };
        let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
        ModelStore::create(&pool, &bus, "race-model", &fields("First"), None)
            .await
            .unwrap();

        let t1 = {
            let lock = lock.clone();
            let registry = registry.clone();
            let pool = pool.clone();
            let entered = entered.clone();
            let release = release.clone();
            tokio::spawn(async move {
                reload_serialized(&lock, &registry, || async move {
                    let snapshot = read_routing(&pool).await;
                    entered.notify_one();
                    release.notified().await;
                    snapshot
                })
                .await;
            })
        };

        entered.notified().await;
        ModelStore::update(&pool, &bus, "race-model", &fields("Second"), None)
            .await
            .unwrap();

        let t2_entered = Arc::new(AtomicBool::new(false));
        let fut2 = reload_serialized(&lock, &registry, || {
            let t2_entered = t2_entered.clone();
            let pool = pool.clone();
            async move {
                t2_entered.store(true, Ordering::SeqCst);
                read_routing(&pool).await
            }
        });
        tokio::pin!(fut2);
        tokio::select! {
            biased;
            () = &mut fut2 => panic!("second reload finished while first still held the lock"),
            () = std::future::ready(()) => {}
        }
        assert!(
            !t2_entered.load(Ordering::SeqCst),
            "second reload must not start reading while the first reload is in flight"
        );

        release.notify_one();
        t1.await.unwrap();
        fut2.await;

        assert!(t2_entered.load(Ordering::SeqCst));
        assert_eq!(
            registry
                .read()
                .unwrap()
                .get("race-model")
                .map(|row| row.label.as_str()),
            Some("Second")
        );
        pool.close().await;
        teardown_test_db(&db).await;
    }
}
