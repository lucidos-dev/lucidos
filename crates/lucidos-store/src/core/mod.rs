pub mod agent_role;
pub mod agent_sandbox;
pub mod blobs;
mod sandboxed_command;
pub use lucidos_events::core::{
    apps, base_path, codegen, coding_agent, contained_path, data_prefixes, draft_submission,
    env_var, event_hooks, event_subscription, git_metadata, hex, home_path, host_sleep, keep_awake,
    mcp_servers, model_types, pinned_path, plan_status, proxy_timeout_bounds, shipped_dir, slug,
    snapshot, technical_literacy, tool_describe, user_path, webhook_ingress, webhook_refusal,
    workspace_origin,
};
pub mod changes;
mod commit_staging;
pub mod credentials;
pub mod data_access;
pub mod db_retry;
pub mod device_presence;
pub mod devices;
pub mod environment_variables;
pub mod events;
pub mod git;
pub mod grants;
pub mod handshake_approvals;
pub mod history_copy;
pub mod keep_before_change;
pub mod migration_marker;
pub mod models;
pub mod oauth_event_content;
pub mod pinned_apps;
pub mod pref_domain;
pub mod preference_catalog;
pub use preference_catalog as prefs;
pub mod preferences;
pub mod raw_credential_grants;
pub mod repository_lock;
pub mod restore_boundary;
pub mod secret_reference;
pub mod secret_store;
pub mod store;
pub mod subprocess_origin;
pub mod subprocess_secrets;
pub mod sweep_schedule;
pub use lucidos_agent_sandbox::temp_dirs;
pub mod trigger_folder_grant;
pub mod url_scope;
pub mod user_dir;
pub mod workspace_relocation;
pub mod worktree_pin;

pub fn database_url() -> String {
    boot_database().url.clone()
}

pub fn database_passfile() -> Option<&'static std::path::Path> {
    boot_database().passfile.as_deref()
}

/// INVARIANT: Point `url` at the boot password file when it signs in with the boot
/// password. A client tool then reads the file, and its environment holds no
/// password.
pub fn use_boot_passfile(url: &mut lucidos_pg_url::PgUrl) {
    let Some(passfile) = database_passfile() else {
        return;
    };
    let boot_password = lucidos_pg_url::PgUrl::parse(&database_url())
        .ok()
        .and_then(|boot| boot.password);
    if url.password.is_some() && url.password == boot_password && url.passfile().is_none() {
        let path = urlencoding::encode(&passfile.to_string_lossy()).into_owned();
        url.params
            .push((lucidos_pg_url::PASSFILE_PARAM.to_string(), path));
    }
}

struct BootDatabase {
    url: String,
    passfile: Option<std::path::PathBuf>,
    managed: bool,
    container: Option<String>,
}

pub const MANAGED_DATABASE_ENV: &str = "LUCIDOS_MANAGED_DATABASE";

pub use lucidos_home::database_container::CONTAINER_ENV as DATABASE_CONTAINER_ENV;

pub fn database_is_gateway_managed() -> bool {
    boot_database().managed
}

/// The server of `url`, for a Postgres client tool of a source install.
pub fn database_server(
    url: &lucidos_pg_url::PgUrl,
) -> lucidos_home::database_container::Server<'static> {
    boot_database().server(url)
}

impl BootDatabase {
    fn server(&self, url: &lucidos_pg_url::PgUrl) -> lucidos_home::database_container::Server<'_> {
        use lucidos_home::database_container::Server;
        let is_own = lucidos_pg_url::PgUrl::parse(&self.url)
            .is_ok_and(|own| (&own.host, own.port) == (&url.host, url.port));
        match self.container.as_deref() {
            Some(container) if is_own => Server::Ours(container),
            _ => Server::Other,
        }
    }

    fn from_env() -> Self {
        let container = std::env::var(DATABASE_CONTAINER_ENV)
            .ok()
            .filter(|container| !container.is_empty());
        let managed = std::env::var(MANAGED_DATABASE_ENV).as_deref() == Ok("1");
        let raw = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://lucidos@localhost:5432/lucidos".to_string());
        match lucidos_pg_url::inline_passfile(&raw) {
            Ok((url, passfile)) => Self {
                url,
                passfile,
                managed,
                container,
            },
            Err(e) => {
                crate::log_legacy!("[Startup] DATABASE_URL names no usable password: {e}");
                Self {
                    url: raw,
                    passfile: None,
                    managed: false,
                    container,
                }
            }
        }
    }
}

fn boot_database() -> &'static BootDatabase {
    static BOOT: std::sync::LazyLock<BootDatabase> =
        std::sync::LazyLock::new(BootDatabase::from_env);
    &BOOT
}

pub fn scrub_database_url_from_process_env() {
    database_url();
    std::env::remove_var("DATABASE_URL");
    std::env::remove_var(MANAGED_DATABASE_ENV);
    std::env::remove_var(DATABASE_CONTAINER_ENV);
}

pub const LUCIDOS_DATABASE_URL: &str = "LUCIDOS_DATABASE_URL";

static AGENT_DATABASE_URL: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn set_agent_database_url(url: String) {
    let _ = AGENT_DATABASE_URL.set(url);
}

/// INVARIANT: The `LUCIDOS_DATABASE_URL` pair for an agent-facing subprocess: coding-agent
/// sessions, chat `run_bash` / `run_python`, scripts, triggers and background
/// tasks. Nothing else gets it.
///
/// The command then names the variable, so the password never enters a
/// persisted tool-call argv. `None` until boot set up the agent role: a
/// subprocess never gets the engine's own role instead.
pub fn lucidos_database_url_env() -> Option<(String, String)> {
    AGENT_DATABASE_URL
        .get()
        .map(|url| (LUCIDOS_DATABASE_URL.to_string(), url.clone()))
}

/// INVARIANT: Convert a credential `service_name` or an OAuth provider name into the
/// `{NAME}` segment of an injected env var (`CRED_{NAME}`, `OAUTH_{NAME}_…`):
/// uppercased, with every character outside `[A-Z0-9_]` replaced by `_`.
///
/// Sanitizes by character CLASS, never a fixed list. A name like
/// `CRED_OAUTH:GOOGLE` is a legal `environ` entry and an illegal shell
/// identifier. Bash reads it as `$CRED_OAUTH` then a literal `:GOOGLE`, while
/// Python still reaches it through `os.environ`. That silent asymmetry between
/// two script runtimes is worse than either outcome alone.
///
/// No leading-digit guard: every caller prefixes `CRED_` or `OAUTH_`, so the
/// full variable name always starts with a letter.
///
/// Non-ASCII collapses to `_` per `char`, so the result is always ASCII and
/// the function never slices a multi-byte boundary.
pub fn env_var_segment(name: &str) -> String {
    name.chars()
        .map(|c| {
            let upper = c.to_ascii_uppercase();
            if upper.is_ascii_alphanumeric() || upper == '_' {
                upper
            } else {
                '_'
            }
        })
        .collect()
}

pub use lucidos_diagnostic_log::redaction::redact_postgres_secrets;

pub fn mask_json_strings(value: &mut serde_json::Value, mask: &impl Fn(&str) -> Option<String>) {
    match value {
        serde_json::Value::String(s) => {
            if let Some(masked) = mask(s) {
                *s = masked;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                mask_json_strings(item, mask);
            }
        }
        serde_json::Value::Object(map) => {
            mask_object_keys(map, mask);
            for item in map.values_mut() {
                mask_json_strings(item, mask);
            }
        }
        _ => {}
    }
}

/// INVARIANT: Renames each key of `map` that `mask` changes.
///
/// Masked keys can collide with each other or with a plain key. A plain key
/// keeps its name, and a masked one takes the first free `<masked> (n)`, so
/// no value is dropped. Every masked entry leaves before any returns, so a
/// new name never overwrites an entry still waiting to move.
fn mask_object_keys(
    map: &mut serde_json::Map<String, serde_json::Value>,
    mask: &impl Fn(&str) -> Option<String>,
) {
    let renamed: Vec<(String, String)> = map
        .keys()
        .filter_map(|key| mask(key).map(|masked| (key.clone(), masked)))
        .collect();
    let moved: Vec<(String, serde_json::Value)> = renamed
        .into_iter()
        .filter_map(|(key, masked)| Some((masked, map.remove(&key)?)))
        .collect();
    let mut next_suffix: std::collections::HashMap<String, usize> = Default::default();
    for (masked, value) in moved {
        let key = if map.contains_key(&masked) {
            let n = next_suffix.entry(masked.clone()).or_insert(2);
            loop {
                let candidate = format!("{masked} ({n})");
                *n += 1;
                if !map.contains_key(&candidate) {
                    break candidate;
                }
            }
        } else {
            masked
        };
        map.insert(key, value);
    }
}

/// INVARIANT: Recursively apply `redact_postgres_secrets` to every string inside a
/// `serde_json::Value`, object keys included. Scrubs a tool call's `args`
/// before they reach the event store or the SSE stream, since a Bash
/// `command` can carry a hardcoded URL.
///
/// Hot path: every tool-call event walks every string. The `contains` guard
/// short-circuits the regex and the allocation for any string that never
/// mentions "postgres".
pub fn redact_postgres_secrets_in_json(value: &mut serde_json::Value) {
    mask_json_strings(value, &|s| {
        if !s.contains("postgres") {
            return None;
        }
        let redacted = redact_postgres_secrets(s);
        (redacted != s).then_some(redacted)
    });
}

pub use lucidos_diagnostic_log::redaction::{
    echo_forms, header_echo_forms, redact_secret_bytes, redact_secret_values,
    MIN_REDACTABLE_SECRET_LEN, REDACTED_MARKER,
};

pub const DATA_DIR: &str = "data";
pub const ARTIFACTS_DIR: &str = "data/artifacts";
pub const APPS_DIR: &str = "data/apps";
pub const KNOWHOW_DIR: &str = "data/knowhow";
pub const TRIGGERS_DIR: &str = "data/triggers";

pub const TMP_DIR: &str = ".lucidos/tmp";

/// INVARIANT: Whether a normalized data path names a file inside [`TMP_DIR`]. Sibling of
/// `is_system_knowhow_path`: the two together are the whole set of prefixes
/// the file tools resolve outside `data/`, and both gate read-only enforcement.
///
/// Anchored on the path separator, so it answers `false` for the bare directory
/// (`.lucidos/tmp`) and for a sibling that merely shares the prefix
/// (`.lucidos/tmpfoo`). That matters because this predicate guards a security
/// boundary: a plain `starts_with(TMP_DIR)` would be correct only as long as
/// every caller normalized first, which is an invariant a future caller can
/// silently break.
pub fn is_tmp_path(data_path: &str) -> bool {
    data_path
        .strip_prefix(TMP_DIR)
        .is_some_and(|rest| rest.starts_with('/'))
}

pub fn write_json_atomic(
    path: &std::path::Path,
    value: &impl serde::Serialize,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use std::io::Write;
    let dir = path
        .parent()
        .ok_or_else(|| format!("no parent directory for {}", path.display()))?;
    std::fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut temp, value)?;
    temp.write_all(b"\n")?;
    temp.flush()?;
    temp.persist(path)?;
    Ok(())
}

pub use apps::AppKind;
use commit_staging::RepoKind;
pub use commit_staging::{
    add_data_changes, add_path_unless_ignored, blob_index_entry, data_changes, UnreadableNested,
};
pub use credentials::{
    auth_header_value, credential_scope_covers, normalized_base_urls, AuthType, Credential,
    CredentialInfo, CredentialStore,
};
pub use data_prefixes::{is_known_data_prefix, known_data_prefixes_text};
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
pub use tool_describe::*;

pub fn migrate_prompts_to_intents(
    _held: &repository_lock::WorkspaceRepoLock,
    workspace: &std::path::Path,
) {
    crate::log_legacy!("[Migration] Checking for legacy prompts/ directories...");
    let data_dir = workspace.join(DATA_DIR);

    let top_prompts = data_dir.join("prompts");
    if top_prompts.is_dir() {
        let triggers_dir = data_dir.join("triggers");
        match std::fs::read_dir(&top_prompts) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("md") {
                        continue;
                    }
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        let dest_dir = triggers_dir.join(stem);
                        if dest_dir.exists() {
                            continue;
                        }
                        if let Err(e) = std::fs::create_dir_all(&dest_dir) {
                            crate::log_legacy!(
                                "[Migration] Failed to create {}: {}",
                                dest_dir.display(),
                                e
                            );
                            continue;
                        }
                        let dest = dest_dir.join(entry.file_name());
                        if let Err(e) = std::fs::rename(&path, &dest) {
                            crate::log_legacy!(
                                "[Migration] Failed to move {} → {}: {}",
                                path.display(),
                                dest.display(),
                                e
                            );
                        } else {
                            crate::log_legacy!(
                                "[Migration] Moved prompt {} → {}",
                                path.display(),
                                dest.display()
                            );
                        }
                    }
                }
            }
            Err(e) => crate::log_legacy!(
                "[Migration] Failed to read {}: {}",
                top_prompts.display(),
                e
            ),
        }
        if std::fs::read_dir(&top_prompts)
            .map(|mut d| d.next().is_none())
            .unwrap_or(false)
        {
            if let Err(e) = std::fs::remove_dir(&top_prompts) {
                crate::log_legacy!("[Migration] Failed to remove empty data/prompts/: {}", e);
            } else {
                crate::log_legacy!("[Migration] Removed empty data/prompts/");
            }
        }
    }

    let apps_dir = data_dir.join("apps");
    if apps_dir.is_dir() {
        match std::fs::read_dir(&apps_dir) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let app_prompts = entry.path().join("prompts");
                    let app_intents = entry.path().join("intents");
                    if app_prompts.is_dir() && !app_intents.exists() {
                        if let Err(e) = std::fs::rename(&app_prompts, &app_intents) {
                            crate::log_legacy!(
                                "[Migration] Failed to rename {}/prompts → intents: {}",
                                entry.file_name().to_string_lossy(),
                                e
                            );
                        } else {
                            crate::log_legacy!(
                                "[Migration] Renamed {}/prompts → intents",
                                entry.file_name().to_string_lossy()
                            );
                        }
                    }
                }
            }
            Err(e) => {
                crate::log_legacy!("[Migration] Failed to read {}: {}", apps_dir.display(), e)
            }
        }
    }
}

/// INVARIANT: Engine-managed entries in every workspace's `.gitignore`. Workspaces
/// auto-track their `data/` tree under git (artifacts), so anything the
/// engine writes there that should NOT be versioned has to be listed here.
///
/// Order matters for diff stability: kept in the same order as historical
/// values so existing files don't get rewritten on startup — new entries are
/// appended at the end. `data/.env` is a legacy file that is imported at startup.
/// `data/.env.*` covers the file that import moves aside. Both can hold secrets
/// (see `stored_variables::migrate_env_file_to_db` in `lucidos-engine-boot`).
pub const WORKSPACE_GITIGNORE_ENTRIES: &[&str] = &[
    ".lucidos/",
    "data/postgres/",
    "data/blobs/",
    "data/.env",
    "data/plugin-media/",
    "data/.env.*",
];

pub fn ensure_workspace_gitignore_entries(
    _held: &repository_lock::WorkspaceRepoLock,
    workspace: &std::path::Path,
) -> std::io::Result<bool> {
    let path = workspace.join(".gitignore");
    let existing = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let already: std::collections::HashSet<&str> = existing.lines().map(str::trim).collect();
    let missing: Vec<&str> = WORKSPACE_GITIGNORE_ENTRIES
        .iter()
        .copied()
        .filter(|entry| !already.contains(entry))
        .collect();
    if missing.is_empty() {
        return Ok(false);
    }
    let mut next = existing.clone();
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    for entry in missing {
        next.push_str(entry);
        next.push('\n');
    }
    std::fs::write(&path, next)?;
    Ok(true)
}

pub fn ensure_state_dir_excluded_from_file_backup(
    workspace: &std::path::Path,
) -> std::io::Result<bool> {
    let state_dir = workspace.join(".lucidos");
    std::fs::create_dir_all(&state_dir)?;
    Ok(lucidos_file_backup_exclusion::ensure_excluded(&state_dir)?.changed())
}

#[must_use = "pass it to `commit_index` so a moved HEAD is refused"]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexBase(Option<git2::Oid>);

impl IndexBase {
    pub fn is_some(self) -> bool {
        self.0.is_some()
    }
}

pub fn reset_index_to_head(
    repo: &git2::Repository,
    index: &mut git2::Index,
) -> Result<IndexBase, git2::Error> {
    let head = repo.head().ok().and_then(|h| h.peel_to_commit().ok());
    let base = IndexBase(head.map(|c| c.id()));
    if let Some(id) = base.0 {
        index.read_tree(&repo.find_commit(id)?.tree()?)?;
    }
    Ok(base)
}

pub fn is_transient_repo_contention(e: &git2::Error) -> bool {
    use git2::{ErrorClass, ErrorCode};
    match e.code() {
        ErrorCode::Locked => true,
        ErrorCode::Modified => matches!(e.class(), ErrorClass::Object | ErrorClass::Reference),
        _ => false,
    }
}

const CONTENTION_ATTEMPTS: u32 = 25;
const CONTENTION_BACKOFF: std::time::Duration = std::time::Duration::from_millis(40);

/// INVARIANT: Run a git2 repository write, retrying briefly while another writer
/// keeps winning the race. See [`is_transient_repo_contention`].
///
/// - **`op` must be idempotent.** Stage inside `op`, never before: callers open
///   with [`reset_index_to_head`], which pins the retry onto the new HEAD.
/// - Delete callers remove files outside `op`, stage tolerantly, and finish via
///   [`commit_index_unless_unchanged`].
/// - Sleeps the calling thread on contention only; prefer a blocking context.
/// - Any non-contention error returns immediately.
pub fn retry_while_repo_contended<T>(
    mut op: impl FnMut() -> Result<T, git2::Error>,
) -> Result<T, git2::Error> {
    let mut attempt = 1;
    loop {
        match op() {
            Err(e) if attempt < CONTENTION_ATTEMPTS && is_transient_repo_contention(&e) => {
                std::thread::sleep(CONTENTION_BACKOFF);
                attempt += 1;
            }
            settled => return settled,
        }
    }
}

pub use lucidos_gateway_constants::DEV_ENGINE_PORT_BASE;

pub fn pin_workspace_vite_port(
    _held: &repository_lock::WorkspaceRepoLock,
    workspace: &std::path::Path,
    vite_port: u16,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let path = workspace.join("lucidos.toml");
    if path.exists() {
        return Ok(false);
    }
    let body = format!("[ports]\nvite = {}\n", vite_port);
    std::fs::write(&path, body)?;

    match commit_new_lucidos_toml(workspace) {
        Ok(()) => Ok(true),
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            Err(e)
        }
    }
}

/// INVARIANT: Deliberately NOT routed through `retry_while_repo_contended`: this runs once
/// during engine startup on a workspace we just git-init'd, before any manager,
/// timer or agent session exists to compete for HEAD.
fn commit_new_lucidos_toml(
    workspace: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let repo = git2::Repository::open(workspace)?;
    let mut index = repo.index()?;
    let base = reset_index_to_head(&repo, &mut index)?;
    index.add_path(std::path::Path::new("lucidos.toml"))?;
    index.write()?;
    commit_index(&repo, "chore: pin workspace vite port", base)?;
    Ok(())
}

/// INVARIANT: Open the workspace repo at `workspace_path`, stage the given `data/`-relative
/// paths (additions/modifications), and commit them in one commit. Returns the
/// commit sha.
pub fn commit_data_paths_added(
    held: &repository_lock::WorkspaceRepoLock,
    workspace_path: &std::path::Path,
    data_relative_paths: &[String],
    message: &str,
) -> Result<String, git2::Error> {
    commit_data_paths_with_overrides(held, workspace_path, data_relative_paths, &[], &[], message)
}

/// INVARIANT: [`commit_data_paths_added`], but recording chosen paths from a
/// buffer instead of the working tree.
///
/// Plugin merges write merged bytes to disk while committing upstream bytes as
/// the next-update baseline. Each override supplies its git file mode so
/// executables are not recorded as `100644`. Overrides not listed in
/// `data_relative_paths` are ignored. `removals` stage already-deleted files
/// and skip untracked paths.
pub fn commit_data_paths_with_overrides(
    _held: &repository_lock::WorkspaceRepoLock,
    workspace_path: &std::path::Path,
    data_relative_paths: &[String],
    overrides: &[(String, Vec<u8>, u32)],
    removals: &[String],
    message: &str,
) -> Result<String, git2::Error> {
    for p in data_relative_paths.iter().chain(removals) {
        if is_path_traversal(p) {
            return Err(git2::Error::from_str(&format!(
                "Path traversal not allowed: {}",
                p
            )));
        }
    }
    let repo = git2::Repository::open(workspace_path)?;
    retry_while_repo_contended(|| {
        let mut index = repo.index()?;
        let base = reset_index_to_head(&repo, &mut index)?;
        for p in data_relative_paths {
            let repo_relative = format!("data/{}", p);
            match overrides.iter().find(|(path, _, _)| path == p) {
                Some((_, bytes, mode)) => {
                    commit_staging::forget_folder(&mut index, repo_relative.as_bytes())?;
                    index.add_frombuffer(
                        &blob_index_entry(&repo_relative, git2::Oid::zero(), *mode),
                        bytes,
                    )?
                }
                None => add_path_unless_ignored(&repo, &mut index, &repo_relative)?,
            }
        }
        for p in removals {
            let repo_relative = format!("data/{}", p);
            let path = std::path::Path::new(&repo_relative);
            if index.get_path(path, 0).is_some() {
                index.remove_path(path)?;
            }
        }
        index.write()?;
        commit_index(&repo, message, base)
    })
}

pub fn commit_data_paths_removed(
    _held: &repository_lock::WorkspaceRepoLock,
    workspace_path: &std::path::Path,
    data_relative_paths: &[String],
    message: &str,
) -> Result<Option<String>, git2::Error> {
    let repo = git2::Repository::open(workspace_path)?;
    retry_while_repo_contended(|| {
        let mut index = repo.index()?;
        let base = reset_index_to_head(&repo, &mut index)?;
        let mut staged_any = false;
        for p in data_relative_paths {
            if is_path_traversal(p) {
                continue;
            }
            if index
                .remove_path(std::path::Path::new(&format!("data/{}", p)))
                .is_ok()
            {
                staged_any = true;
            }
        }
        if !staged_any {
            return Ok(None);
        }
        index.write()?;
        commit_index(&repo, message, base).map(Some)
    })
}

pub fn commit_index(
    repo: &git2::Repository,
    message: &str,
    base: IndexBase,
) -> Result<String, git2::Error> {
    let tree_id = repo.index()?.write_tree()?;
    commit_tree(repo, message, base, tree_id, RepoKind::Workspace)
}

fn commit_tree(
    repo: &git2::Repository,
    message: &str,
    base: IndexBase,
    tree_id: git2::Oid,
    kind: RepoKind,
) -> Result<String, git2::Error> {
    let tree = repo.find_tree(tree_id)?;

    let sig = kind.author(repo)?;

    let parent = base.0.map(|id| repo.find_commit(id)).transpose()?;
    let parents: Vec<&git2::Commit> = parent.iter().collect();

    let commit_id = repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &parents)?;

    Ok(commit_id.to_string())
}

/// INVARIANT: [`commit_index`], except an index identical to HEAD's tree
/// returns HEAD's sha instead of recording an empty commit.
///
/// This makes delete helpers safe to retry when a competing writer commits the
/// same deletion first. Callers stage removals tolerantly instead of
/// propagating `remove_path` errors for absent entries.
pub fn commit_index_unless_unchanged(
    repo: &git2::Repository,
    message: &str,
    base: IndexBase,
) -> Result<String, git2::Error> {
    let mut index = repo.index()?;
    let tree_id = index.write_tree()?;
    if let Ok(head) = repo.head() {
        if let Ok(head_commit) = head.peel_to_commit() {
            if head_commit.tree()?.id() == tree_id {
                return Ok(head_commit.id().to_string());
            }
        }
    }
    commit_index(repo, message, base)
}

/// INVARIANT: Reject paths that escape their base directory: any `..`
/// substring or leading path separator. Symlink escapes still require
/// [`contained_path::join_contained`].
///
/// Single canonical traversal guard for HTTP handlers, file tools, and scripts.
/// Deliberately fail-closed: rejects `..` anywhere without normalizing or
/// percent-decoding first.
pub fn is_path_traversal(path: &str) -> bool {
    path.contains("..") || path.starts_with('/') || path.starts_with('\\')
}

pub fn artifact_relative_path(path: &str) -> &str {
    path.strip_prefix("artifacts/").unwrap_or(path)
}

pub fn is_binary_extension(ext: &str) -> bool {
    matches!(
        ext,
        "pdf"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "ico"
            | "heic"
            | "heif"
            | "tiff"
            | "tif"
            | "bmp"
            | "avif"
            | "zip"
            | "tar"
            | "gz"
            | "rar"
            | "7z"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "mp3"
            | "mp4"
            | "wav"
            | "avi"
            | "mov"
            | "exe"
            | "dll"
            | "so"
            | "dylib"
            | "woff"
            | "woff2"
            | "ttf"
            | "eot"
    )
}

pub fn split_md_frontmatter(text: &str) -> Option<(&str, String)> {
    if !text.starts_with("---") {
        return None;
    }
    let parts: Vec<&str> = text.splitn(3, "---").collect();
    if parts.len() < 3 {
        return None;
    }
    Some((
        parts[1].trim(),
        parts[2].trim_start_matches('\n').to_string(),
    ))
}

pub fn parse_md_frontmatter(text: &str, list_field: &str) -> Option<(String, Vec<String>, String)> {
    let (frontmatter, body) = split_md_frontmatter(text)?;

    let mut name = None;
    let mut list_values = Vec::new();
    let mut in_list = false;
    let list_prefix = format!("{}:", list_field);

    for line in frontmatter.lines() {
        if let Some(value) = line.strip_prefix("name:") {
            in_list = false;
            let v = value.trim().trim_matches('"');
            if !v.is_empty() {
                name = Some(v.to_string());
            }
        } else if let Some(value) = line.strip_prefix(&list_prefix) {
            let v = value.trim().trim_matches('"');
            if !v.is_empty() {
                list_values.push(v.to_string());
                in_list = false;
            } else {
                in_list = true;
            }
        } else if in_list {
            let trimmed = line.trim();
            if let Some(item) = trimmed.strip_prefix("- ") {
                list_values.push(item.trim().trim_matches('"').to_string());
            } else if !trimmed.is_empty() && !trimmed.starts_with('#') {
                in_list = false;
            }
        }
    }

    let name = name?;
    Some((name, list_values, body))
}

pub fn sanitize_for_jsonb(s: &str) -> String {
    s.replace('\0', "")
}

pub fn format_byte_size(bytes: usize) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{} bytes", bytes)
    }
}

#[cfg(test)]
mod database_url_tests {
    use super::{database_url, scrub_database_url_from_process_env};

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn managed_provenance_is_bound_at_boot_and_never_inherited_by_children() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        database_url();
        let prior = std::env::var_os("DATABASE_URL");
        let prior_marker = std::env::var_os(super::MANAGED_DATABASE_ENV);
        std::env::set_var(
            "DATABASE_URL",
            "postgres:///boot?host=/tmp/fixture&user=admin",
        );
        std::env::remove_var(super::MANAGED_DATABASE_ENV);
        let external = super::BootDatabase::from_env();
        std::env::set_var(super::MANAGED_DATABASE_ENV, "1");
        let managed = super::BootDatabase::from_env();
        std::env::set_var(
            "DATABASE_URL",
            "postgres:///external?host=/tmp/other&user=admin",
        );
        assert!(!external.managed, "a later overlay cannot grant provenance");
        assert!(managed.managed);
        assert_eq!(
            managed.url, external.url,
            "the guarantee belongs to the boot database"
        );
        scrub_database_url_from_process_env();
        let child = std::process::Command::new("/usr/bin/env").output().unwrap();
        assert!(!String::from_utf8(child.stdout)
            .unwrap()
            .lines()
            .any(|l| l.starts_with("LUCIDOS_MANAGED_DATABASE=")));
        restore_database_url(prior);
        if let Some(value) = prior_marker {
            std::env::set_var(super::MANAGED_DATABASE_ENV, value);
        }
    }

    #[test]
    fn a_tool_for_the_boot_database_runs_in_the_container_that_was_named() {
        use lucidos_home::database_container::Server;
        let url = |port: u16| format!("postgres://u:p@127.0.0.1:{port}/db");
        let boot = |container: Option<&str>| super::BootDatabase {
            url: url(5435),
            passfile: None,
            managed: false,
            container: container.map(str::to_string),
        };
        let at = |url: &str| lucidos_pg_url::PgUrl::parse(url).unwrap();
        let own = url(5435);
        let named = boot(Some("pg"));
        assert_eq!(named.server(&at(&own)), Server::Ours("pg"));
        assert_eq!(boot(None).server(&at(&own)), Server::Other);
        for elsewhere in [url(5436), own.replace("127.0.0.1", "[::1]")] {
            assert_eq!(named.server(&at(&elsewhere)), Server::Other);
        }
    }

    fn restore_database_url(prior: Option<std::ffi::OsString>) {
        match prior {
            Some(v) => std::env::set_var("DATABASE_URL", v),
            None => std::env::remove_var("DATABASE_URL"),
        }
    }

    #[test]
    fn a_later_database_url_variable_does_not_move_the_engine() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let booted = database_url();
        let prior = std::env::var_os("DATABASE_URL");
        std::env::set_var(
            "DATABASE_URL",
            "postgres://user:pw@localhost:5432/someone_elses_app",
        );
        let after = database_url();
        restore_database_url(prior);
        assert_eq!(after, booted);
    }

    fn child_database_url() -> Option<String> {
        let output = std::process::Command::new("env")
            .output()
            .expect("spawn env");
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("DATABASE_URL="))
            .map(str::to_string)
    }

    #[test]
    fn no_child_inherits_the_engines_database_url_but_a_user_one_reaches_it() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let booted = database_url();
        let prior = std::env::var_os("DATABASE_URL");
        std::env::set_var("DATABASE_URL", &booted);

        scrub_database_url_from_process_env();
        let after_scrub = child_database_url();
        let user_url = "postgres://user:pw@localhost:5432/someone_elses_app";
        std::env::set_var("DATABASE_URL", user_url);
        let after_user_var = child_database_url();
        let engine_url = database_url();
        restore_database_url(prior);

        assert_eq!(after_scrub, None, "the engine's URL reached a child");
        assert_eq!(after_user_var.as_deref(), Some(user_url));
        assert_eq!(engine_url, booted, "the engine itself still knows its URL");
    }
}

#[cfg(test)]
mod is_tmp_path_tests {
    use super::is_tmp_path;

    #[test]
    fn matches_files_inside_the_scratch_tree() {
        assert!(is_tmp_path(".lucidos/tmp/notes.json"));
        assert!(is_tmp_path(".lucidos/tmp/some-repo/README.md"));
        assert!(is_tmp_path(".lucidos/tmp/"));
    }

    #[test]
    fn is_anchored_on_the_separator_not_the_string() {
        assert!(!is_tmp_path(".lucidos/tmpfoo"));
        assert!(!is_tmp_path(".lucidos/tmp-old/x"));
        assert!(!is_tmp_path(".lucidos/tmp"));
    }

    #[test]
    fn rejects_paths_outside_the_scratch_tree() {
        assert!(!is_tmp_path("artifacts/notes.md"));
        assert!(!is_tmp_path(".lucidos/worktrees/thread-x/src/main.rs"));
        assert!(!is_tmp_path(".lucidos/exhaust/run.log"));
        assert!(!is_tmp_path("artifacts/.lucidos/tmp/x.md"));
    }
}

#[cfg(test)]
mod format_byte_size_tests {
    use super::format_byte_size;

    #[test]
    fn formats_byte_sizes_across_thresholds() {
        assert_eq!(format_byte_size(0), "0 bytes");
        assert_eq!(format_byte_size(500), "500 bytes");
        assert_eq!(format_byte_size(1023), "1023 bytes");
        assert_eq!(format_byte_size(1024), "1.0 KB");
        assert_eq!(format_byte_size(1536), "1.5 KB");
        assert_eq!(format_byte_size(1_048_576), "1.0 MB");
        assert_eq!(format_byte_size(2_621_440), "2.5 MB");
    }
}
