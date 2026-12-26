#![deny(clippy::print_stdout, clippy::print_stderr)]
//! Shared coding-agent runtime, managed binary, update, and terminal primitives
//! (tier 2; depends on `lucidos-events` and `lucidos-store`, never `lucidos-core`).

pub use lucidos_store::{log, log_legacy, log_line, log_stamp, module_label, typed_log_line};

pub mod engine;
pub mod runtime;

pub(crate) use lucidos_store::paths;

#[cfg(test)]
pub(crate) mod test_support {
    pub(crate) use lucidos_store::test_support::*;

    pub(crate) async fn setup_test_db() -> (sqlx::PgPool, String) {
        lucidos_store::core::secret_store::key_store::install_test_key_store();
        lucidos_store::test_support::setup_test_db().await
    }

    pub(crate) async fn seed_chat_thread(
        bus: &(impl lucidos_events::engine::event_bus::EventEmitter + ?Sized),
        text: &str,
    ) -> uuid::Uuid {
        let thread_id = uuid::Uuid::new_v4();
        bus.emit(lucidos_events::engine::event_bus::BusEvent::Thread {
            thread_id,
            event: lucidos_events::engine::thread_events::ThreadEvent::MessageReceived {
                text: text.to_string(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                mode: lucidos_events::engine::thread_events::ActorMode::Human,
                model: None,
                reasoning_effort: None,
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                origin: None,
            },
            meta: lucidos_events::engine::thread_events::EventMeta {
                channel: Some(lucidos_events::engine::thread_events::EventChannel::Chat),
                ..lucidos_events::engine::thread_events::EventMeta::NONE
            },
        })
        .await
        .unwrap_or_else(|e| panic!("seed a chat thread: {e}"));
        thread_id
    }
}

pub(crate) mod core {
    pub(crate) use lucidos_events::core::shell;
    #[cfg(test)]
    pub(crate) use lucidos_store::core::LUCIDOS_DATABASE_URL;
    pub(crate) use lucidos_store::core::{
        agent_sandbox, apply_to_subprocess_env, environment_variables, inherited_secret_env,
        lucidos_database_url_env, preference_catalog, preference_catalog as prefs, preferences,
        redact_subprocess_output, subprocess_origin, subprocess_secret_values, InheritedSecrets,
    };
    #[cfg(test)]
    pub(crate) mod knowhow {
        pub(crate) use lucidos_store::core::pref_domain::doc_family_text;
    }
    pub(crate) mod snapshot {
        pub(crate) use lucidos_store::core::restore_boundary as boundary;
    }
}

pub(crate) mod llm {
    pub(crate) use lucidos_events::llm::coding_agent_models;
}

pub(crate) mod scheduler {
    pub(crate) mod user_tasks {
        pub(crate) use lucidos_events::engine::trigger_context::chain_depth_for_thread;
        #[cfg(test)]
        pub(crate) use lucidos_events::engine::trigger_context::ACTIVE_TRIGGER_ID;
    }
}
