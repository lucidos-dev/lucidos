pub mod announced_surfaces;
pub mod apps;
pub mod artifact_writer;
pub mod artifacts;
pub mod aux_context_backfill;
pub mod base_path;
pub mod blobs;
pub mod credentials;
pub mod data_prefixes;
pub mod email;
pub mod fonts;
pub mod git_auth;
mod image_decode;
pub mod image_described_backfill;
pub mod image_migration;
pub mod intents;
pub mod knowhow;
pub mod mcp_servers;
pub mod oauth;
pub mod oauth_callback;
pub mod oauth_registry;
pub mod plugin_catalog_cache;
pub mod plugin_marketplaces;
pub mod plugin_media;
pub mod plugins;
pub mod repositories;
pub mod repository_folder;
pub mod response_style;
pub mod script_output;
pub mod secret_store;
pub mod shell;
pub mod system_knowhow;
pub mod system_widgets;
pub mod technical_literacy;
pub mod themes;
pub mod thread_folders;
pub mod webhook_ingress;
pub mod webhook_probe_token;
pub mod webhook_refusal;
pub mod webhooks;
pub mod workspace_fonts;

pub use apps::{App, AppFiles, AppKind, AppManager, AppReveal, NewAppKind};
pub use artifacts::{
    is_build_output_file, is_build_output_path, is_vendored_path, list_searchable_data_files,
    list_user_data_files, walk_searchable_data, ArtifactManager, CommandStart, EditsBeforeCommand,
    WriteAnnouncement, VENDORED_DIR_NAMES,
};
pub use credentials::{credential_for_url, UrlCredential};
pub use data_prefixes::{is_known_data_prefix, known_data_prefixes_text};
pub use email::{EmailAccount, EmailAccountInfo, EmailStore, MailPassword};
pub use intents::{Intent, IntentStore};
pub use knowhow::{Knowhow, KnowhowDirs, KnowhowListDepth, KnowhowStore, KnowhowSummary};
pub use mcp_servers::{
    LaunchLineMode, LaunchSpec, LaunchSpecExt, McpEnvValue, McpLaunchLine, McpServer,
    McpServerStore, McpToolKey, McpToolSwitches,
};
pub use oauth::{OAuthAccount, OAuthAccountInfo, OAuthStore};
pub use oauth_registry::OAuthProviderRow;
pub use shell::{command_shell, TaskOutcome};
pub use system_knowhow::{is_system_knowhow_path, resolve_system_knowhow_dir, SystemKnowhowStore};
pub use system_widgets::{resolve_system_widgets_dir, BUILT_IN_WIDGET_PREFIX};
pub use webhooks::{Webhook, WebhookStore};

#[allow(unused_imports)]
pub(crate) use lucidos_events::core::{
    codegen, coding_agent, contained_path, git_metadata, hex, home_path, host_sleep, keep_awake,
    model_types, pinned_path, plan_status, proxy_timeout_bounds, shipped_dir, slug, user_path,
    workspace_origin,
};
#[allow(unused_imports)]
pub(crate) use lucidos_store::core::{
    add_data_changes, add_path_unless_ignored, agent_role, agent_sandbox, artifact_relative_path,
    auth_header_value, blob_index_entry, commit_data_paths_added, commit_data_paths_removed,
    commit_data_paths_with_overrides, commit_index, commit_index_unless_unchanged,
    credential_scope_covers, data_access, data_changes, database_is_gateway_managed,
    database_passfile, database_url, db_retry, device_presence, devices, echo_forms,
    ensure_state_dir_excluded_from_file_backup, ensure_workspace_gitignore_entries,
    env_var_segment, environment_variables, events, format_byte_size, git, grants,
    handshake_approvals, header_echo_forms, history_copy, inherited_secret_env,
    is_binary_extension, is_path_traversal, is_tmp_path, is_transient_repo_contention,
    keep_before_change, lucidos_database_url_env, mask_json_strings, migrate_prompts_to_intents,
    migration_marker, models, normalized_base_urls, parse_md_frontmatter, pin_workspace_vite_port,
    pinned_apps, pref_domain, preference_catalog, preference_catalog as prefs, preferences,
    raw_credential_grants, redact_postgres_secrets, redact_postgres_secrets_in_json,
    redact_secret_bytes, redact_secret_values, repository_lock, reset_index_to_head,
    retry_while_repo_contended, sanitize_for_jsonb, scrub_database_url_from_process_env,
    secret_reference, set_agent_database_url, split_md_frontmatter, store, subprocess_origin,
    subprocess_secrets, sweep_schedule, trigger_folder_grant, url_scope, use_boot_passfile,
    write_json_atomic, AuthType, Credential, CredentialInfo, CredentialStore, EventStore,
    IndexBase, InheritedSecretEnv, InheritedSecrets, PreferenceStore, UnreadableNested, APPS_DIR,
    ARTIFACTS_DIR, DATA_DIR, DEV_ENGINE_PORT_BASE, KNOWHOW_DIR, LUCIDOS_DATABASE_URL,
    MANAGED_DATABASE_ENV, MIN_REDACTABLE_SECRET_LEN, REDACTED_MARKER, TMP_DIR, TRIGGERS_DIR,
    WORKSPACE_GITIGNORE_ENTRIES,
};
