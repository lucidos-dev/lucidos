pub mod changes;
pub mod changes_projection;
pub use lucidos_events::core::{
    base_path, codegen, coding_agent, contained_path, data_prefixes, git_metadata, hex, home_path,
    host_sleep, keep_awake, model_types, pinned_path, plain_text, plan_status,
    proxy_timeout_bounds, shipped_dir, slug, technical_literacy, user_path, workspace_origin,
};
pub use lucidos_store::core::{
    agent_role, agent_sandbox, credentials, data_access, db_retry, device_presence, devices,
    environment_variables, events, git, grants, handshake_approvals, history_copy,
    keep_before_change, migration_marker, models, oauth_event_content, pinned_apps, pref_domain,
    preference_catalog, preferences, raw_credential_grants, repository_lock, secret_reference,
    secret_store, store, subprocess_origin, subprocess_secrets, sweep_schedule,
    trigger_folder_grant, url_scope, user_dir, worktree_pin,
};
pub use preference_catalog as prefs;

pub mod draft_submission;
pub mod event_hooks;
pub mod event_subscription;
pub mod pool_release;
pub use lucidos_agent_sandbox::temp_dirs;
pub mod webhook_deliveries;
pub mod workspace_relocation;

pub use lucidos_store::core::{
    add_path_unless_ignored, artifact_relative_path, blob_index_entry, commit_data_paths_added,
    commit_data_paths_removed, commit_data_paths_with_overrides, commit_index,
    commit_index_unless_unchanged, database_is_gateway_managed, database_passfile, database_url,
    echo_forms, ensure_state_dir_excluded_from_file_backup, ensure_workspace_gitignore_entries,
    env_var_segment, format_byte_size, header_echo_forms, is_binary_extension, is_path_traversal,
    is_tmp_path, is_transient_repo_contention, lucidos_database_url_env, mask_json_strings,
    migrate_prompts_to_intents, parse_md_frontmatter, pin_workspace_vite_port,
    redact_postgres_secrets, redact_postgres_secrets_in_json, redact_secret_bytes,
    redact_secret_values, reset_index_to_head, retry_while_repo_contended, sanitize_for_jsonb,
    scrub_database_url_from_process_env, set_agent_database_url, split_md_frontmatter,
    use_boot_passfile, write_json_atomic, IndexBase, APPS_DIR, ARTIFACTS_DIR, DATA_DIR,
    DEV_ENGINE_PORT_BASE, KNOWHOW_DIR, LUCIDOS_DATABASE_URL, MANAGED_DATABASE_ENV,
    MIN_REDACTABLE_SECRET_LEN, REDACTED_MARKER, TMP_DIR, TRIGGERS_DIR, WORKSPACE_GITIGNORE_ENTRIES,
};

pub use credentials::{
    auth_header_value, credential_scope_covers, normalized_base_urls, AuthType, Credential,
    CredentialInfo, CredentialStore,
};
pub use device_presence::DevicePresenceStore;
pub use devices::DeviceStore;
pub use environment_variables::{
    apply_to_subprocess_env, inherited_env_var, EnvironmentVariable, EnvironmentVariableStore,
};
pub use events::EventRow;
pub use grants::{grants_dir, GrantFile};
pub use models::{validate_routes, Model, ModelFields, ModelStore, Route};
pub use pinned_apps::{PinnedAppStore, PinnedAppUi};
pub use preferences::{ModelDefaults, PairStamp, PreferenceStore, ResolvedModelSelection};
pub use store::{
    AppLookup, ConversationMessage, ConversationSnapshot, EventStore, SessionMessage, Step,
    ThreadEventRow, ThreadSummary,
};
pub use subprocess_secrets::{
    argv_secret_values, inherited_secret_env, is_secret_env_name, known_secret_forms, redact_args,
    redact_argv, redact_subprocess_output, redact_subprocess_output_in_json,
    subprocess_secret_values, InheritedSecretEnv, InheritedSecrets,
};
pub use webhook_deliveries::DeliveryLedger;

pub use lucidos_events::core::tool_describe::*;

#[cfg(test)]
mod summary_version_event_bus_tests {
    use crate::engine::event_bus::{BusEvent, EventBus};
    use crate::engine::thread_events::{EventMeta, ThreadEvent};
    use crate::test_support::{seed_chat_thread, setup_test_db, teardown_test_db};
    use sqlx::PgPool;
    use uuid::Uuid;

    async fn version_of(pool: &PgPool, thread_id: Uuid) -> i64 {
        sqlx::query_scalar("SELECT summary_version FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_one(pool)
            .await
            .expect("read summary_version")
    }

    #[tokio::test]
    async fn an_emit_returns_the_version_its_broadcast_aggregate_carried() {
        let (pool, db) = setup_test_db().await;
        let (bus, _parent_rx) = EventBus::new(pool.clone());
        let id = seed_chat_thread(&bus, "work").await;
        let mut events = bus.subscribe();

        let emitted = bus
            .emit(BusEvent::Thread {
                thread_id: id,
                event: ThreadEvent::ThreadArchived,
                meta: EventMeta::NONE,
            })
            .await
            .expect("emit")
            .expect("persisted");
        let broadcast = loop {
            let event = events.recv().await.expect("broadcast");
            if event.event_id == emitted.event_id {
                break event;
            }
        };

        let carried = broadcast.aggregate.map(|a| a.summary_version);
        assert!(carried.is_some(), "a thread event carries its aggregate");
        assert_eq!(emitted.summary_version, carried);
        assert_eq!(emitted.summary_version, Some(version_of(&pool, id).await));
        teardown_test_db(&db).await;
    }
}
