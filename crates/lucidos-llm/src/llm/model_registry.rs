pub use super::model_registry_db::{
    create_and_reload, delete_and_reload, load_from_db, reload, update_and_reload,
};
pub use lucidos_events::llm::model_registry::*;

#[cfg(test)]
mod registry_db_tests {
    use super::*;
    use crate::core::{ModelFields, ModelStore, Route};
    use crate::test_support::{setup_test_db, teardown_test_db};

    fn fields(label: &str, provider: &str, sort_order: i32) -> ModelFields {
        ModelFields {
            label: label.to_string(),
            routes: vec![Route {
                provider: provider.to_string(),
                id: None,
                context_window: None,
            }],
            preferred_provider: None,
            vision: false,
            sort_order,
        }
    }

    #[tokio::test]
    async fn the_default_effort_reaches_the_registry() {
        let (pool, db_name) = setup_test_db().await;
        let registry: ModelRegistry =
            std::sync::Arc::new(std::sync::RwLock::new(load_from_db(&pool).await));
        assert_eq!(default_effort(&registry, "claude-opus-5-5"), Some("medium"));
        assert_eq!(default_effort(&registry, "gpt-6-astra"), None);
        assert_eq!(default_effort(&registry, "no-such-model"), None);
        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn the_vision_flag_round_trips_into_the_registry() {
        let (pool, db_name) = setup_test_db().await;
        let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
        let looking = ModelFields {
            vision: true,
            ..fields("Looker", "local", 1000)
        };
        let created = ModelStore::create(&pool, &bus, "local/looker", &looking, None)
            .await
            .unwrap();
        assert!(created.vision);
        let registry = load_from_db(&pool).await;
        assert!(registry["local/looker"].vision);

        let blind = ModelFields {
            vision: false,
            ..looking
        };
        assert!(
            ModelStore::update(&pool, &bus, "local/looker", &blind, None)
                .await
                .unwrap()
        );
        let reread = ModelStore::get(&pool, "local/looker")
            .await
            .unwrap()
            .unwrap();
        assert!(!reread.vision);
        let registry = load_from_db(&pool).await;
        assert!(!registry["local/looker"].vision);
        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}
