use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::engine::event_bus::SystemEvent;
use crate::engine::thread_events::notification::SettingsPage;
use crate::engine::thread_events::MessageOrigin;
use crate::engine::{SystemMutation, SystemMutationEmitter};

mod loading;
pub use loading::{
    apply_to_process_env, startup_env_vars, Reach, SavedVariable, VariableAuthor,
    AGENT_ENGINE_NAMES,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentVariable {
    pub id: Uuid,
    pub name: String,
    pub value: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameRejection {
    Invalid,
    Reserved,
    /// INVARIANT: Only the user may set or delete this name. See [`is_user_only_name`].
    UserOnly,
}

impl NameRejection {
    pub fn message(&self, name: &str) -> String {
        match self {
            NameRejection::Invalid => format!(
                "Invalid environment variable name '{name}'. Use uppercase letters, digits, and \
                 underscores only, and don't start with a digit (e.g. MY_FLAG, LUCIDOS_REPO)."
            ),
            NameRejection::Reserved => format!(
                "'{name}' is reserved by the engine and can't be used as a user environment \
                 variable. Names starting with CRED_ or OAUTH_ and the engine-owned \
                 LUCIDOS_* / PATH / RUSTC_WRAPPER vars are off-limits."
            ),
            NameRejection::UserOnly => format!(
                "'{name}' can change what code runs, which checks apply or how Lucidos itself \
                 works, so an agent can't set or delete it. Ask the user to change it in {}.",
                SettingsPage::ENVIRONMENT_VARIABLES.path
            ),
        }
    }
}

/// INVARIANT: Engine-owned names a user variable must never clobber. The engine sets
/// them on every spawn (`engine_impl::scripts::build_script_env_vars`,
/// `runtime::spawn_env::apply_lucidos_env`), refuses them at creation and filters
/// them again at injection. `LUCIDOS_REPO` stays user-settable on purpose.
const RESERVED_EXACT: &[&str] = &[
    crate::core::LUCIDOS_DATABASE_URL,
    crate::core::MANAGED_DATABASE_ENV,
    crate::core::DATABASE_CONTAINER_ENV,
    "PATH",
    "RUSTC_WRAPPER",
    "LUCIDOS_WORKSPACE",
    "LUCIDOS_WORKSPACE_ORIGIN",
    crate::core::subprocess_origin::ENV_AGENT_ORIGIN_TOKEN,
    crate::core::subprocess_origin::ENV_SOURCE_THREAD_ID,
    lucidos_gateway_constants::ENV_RESTORE_GENERATION,
    "LUCIDOS_HOST_PID",
    "LUCIDOS_FRONTEND_PID",
    "LUCIDOS_API_PORT",
    "LUCIDOS_API_BASE_URL",
    "LUCIDOS_PROXY_URL",
    "LUCIDOS_EVENT_ID",
    "LUCIDOS_SESSION_KIND",
    AGENT_RUN_ENV,
    // INVARIANT: Only the launcher sets network exposure switches. Stored rows
    // cannot change the listener, TLS settings, or cross-origin browser access.
    "LUCIDOS_BIND_LOOPBACK",
    "LUCIDOS_BIND_ALL",
    "LUCIDOS_BIND_ADDR",
    "LUCIDOS_TLS_CERT",
    "LUCIDOS_TLS_KEY",
    "LUCIDOS_PERMISSIVE_CORS",
    // INVARIANT: Only the launcher names the files the engine runs and serves, its
    // private and sandbox boundaries, and which install it is. A stored row is
    // exported over the launch value, so it would replace them.
    "LUCIDOS_PG_BIN_DIR",
    "LUCIDOS_PG_LIB_DIR",
    "LUCIDOS_STATIC_DIR",
    "LUCIDOS_SDK_DIR",
    "LUCIDOS_CLI_BIN",
    "LUCIDOS_SYSTEM_KNOWHOW_DIR",
    "LUCIDOS_SYSTEM_WIDGETS_DIR",
    lucidos_home::private::DIR_ENV,
    lucidos_home::GATEWAY_DATA_ENV,
    crate::core::agent_sandbox::SANDBOXED_ENV,
    crate::core::agent_sandbox::OTHER_WORKSPACES_ENV,
    lucidos_secret_store::key_store::KEY_STORE_ENV,
    "LUCIDOS_PACKAGED",
    "LUCIDOS_GATEWAY_PORT",
    "LUCIDOS_HOOK_PORT",
    "LUCIDOS_WORKSPACE_ID",
    "LUCIDOS_FRONTEND_PREVIEW_KEY",
];

/// INVARIANT: Names the user may store and an agent may not. The engine reads them
/// itself, outside the agent sandbox.
const USER_ONLY_NAMES: &[&str] = &["CHROME"];

/// INVARIANT: Names whose value is a program that `git` or another tool runs. An agent
/// may not store one, and a saved command grant does not cover setting one. They
/// stay out of [`CODE_INJECTING_ENV_NAMES`], so the judge sees
/// `GIT_SEQUENCE_EDITOR=: git rebase -i`.
const HELPER_PROGRAM_ENV_NAMES: &[&str] = &[
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_SEQUENCE_EDITOR",
    "EDITOR",
    "VISUAL",
    "GIT_PROXY_COMMAND",
    "GIT_TEMPLATE_DIR",
];

/// INVARIANT: The only `LUCIDOS_*` names an agent may store. A new one stays the
/// user's until someone decides an agent may steer it.
pub const AGENT_LUCIDOS_NAMES: &[&str] = &[
    "LUCIDOS_REPO",
    "LUCIDOS_MAX_CONCURRENT_BUILDS",
    "LUCIDOS_CACHE_PROBE",
    "LUCIDOS_EMBEDDING_MODEL",
    "LUCIDOS_EXTRACTION_MODEL",
    "LUCIDOS_OPENCODE_FREE",
];

const RESERVED_PREFIXES: &[&str] = &["CRED_", "OAUTH_"];

pub fn is_valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_uppercase() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

pub fn is_reserved_name(name: &str) -> bool {
    RESERVED_EXACT.contains(&name) || RESERVED_PREFIXES.iter().any(|p| name.starts_with(p))
}

pub fn validate_name(name: &str) -> Result<(), NameRejection> {
    if !is_valid_name(name) {
        return Err(NameRejection::Invalid);
    }
    if is_reserved_name(name) {
        return Err(NameRejection::Reserved);
    }
    Ok(())
}

pub fn validate_agent_name(name: &str) -> Result<(), NameRejection> {
    validate_name(name)?;
    if is_user_only_name(name) {
        return Err(NameRejection::UserOnly);
    }
    Ok(())
}

fn is_user_only_name(name: &str) -> bool {
    lets_env_name_run_code(name)
        || USER_ONLY_NAMES.contains(&name)
        || (name.starts_with("LUCIDOS_") && !AGENT_LUCIDOS_NAMES.contains(&name))
}

/// INVARIANT: Store for user-managed environment variables.
///
/// **No caller can skip the event.** [`Self::upsert`], [`Self::update`] and
/// [`Self::delete`] are the only reachable mutators: the raw row writes
/// ([`Self::upsert_row`], [`Self::update_row`], [`Self::delete_row`]) are
/// private to this module. `EnvironmentVariable{Set,Deleted}` is what reloads
/// the Settings list on every device, and these values are deliberately
/// non-secret, so the event carries the value.
///
/// **The row and its event commit together.** The event names who saved the
/// value, and that decides where it loads (see [`loading`]).
pub struct EnvironmentVariableStore;

type Row = (Uuid, String, String, DateTime<Utc>, DateTime<Utc>);

fn parse_row(row: Row) -> EnvironmentVariable {
    let (id, name, value, created_at, updated_at) = row;
    EnvironmentVariable {
        id,
        name,
        value,
        created_at,
        updated_at,
    }
}

type WriteError = Box<dyn std::error::Error + Send + Sync>;

/// A row that is not there is an answer, not a failure.
fn found(written: Result<(), WriteError>) -> Result<bool, WriteError> {
    match written {
        Ok(()) => Ok(true),
        Err(e) => match e.downcast_ref::<sqlx::Error>() {
            Some(sqlx::Error::RowNotFound) => Ok(false),
            _ => Err(e),
        },
    }
}

fn require_one(result: sqlx::postgres::PgQueryResult) -> Result<(), sqlx::Error> {
    match result.rows_affected() {
        0 => Err(sqlx::Error::RowNotFound),
        _ => Ok(()),
    }
}

impl EnvironmentVariableStore {
    fn upsert_row(name: String, value: String) -> SystemMutation {
        Box::new(move |conn| {
            Box::pin(async move {
                sqlx::query(
                    r#"
                    INSERT INTO environment_variables (name, value)
                    VALUES ($1, $2)
                    ON CONFLICT (name) DO UPDATE SET
                        value = EXCLUDED.value,
                        updated_at = NOW()
                    "#,
                )
                .bind(name)
                .bind(value)
                .execute(conn)
                .await
                .and_then(require_one)
            })
        })
    }

    pub async fn upsert(
        event_bus: &(impl SystemMutationEmitter + ?Sized),
        name: &str,
        value: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), WriteError> {
        event_bus
            .emit_system_with_boxed_mutation(
                variable_set(name, value, actor),
                Self::upsert_row(name.to_string(), value.to_string()),
            )
            .await
    }

    pub async fn get(
        pool: &PgPool,
        name: &str,
    ) -> Result<Option<EnvironmentVariable>, sqlx::Error> {
        let row = sqlx::query_as::<_, Row>(
            r#"
            SELECT id, name, value, created_at, updated_at
            FROM environment_variables
            WHERE name = $1
            "#,
        )
        .bind(name)
        .fetch_optional(pool)
        .await?;
        Ok(row.map(parse_row))
    }

    pub async fn list(pool: &PgPool) -> Result<Vec<EnvironmentVariable>, sqlx::Error> {
        let rows = sqlx::query_as::<_, Row>(
            r#"
            SELECT id, name, value, created_at, updated_at
            FROM environment_variables
            ORDER BY name ASC
            "#,
        )
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().map(parse_row).collect())
    }

    fn update_row(name: String, value: String) -> SystemMutation {
        Box::new(move |conn| {
            Box::pin(async move {
                sqlx::query(
                    r#"
                    UPDATE environment_variables
                    SET value = $2, updated_at = NOW()
                    WHERE name = $1
                    "#,
                )
                .bind(name)
                .bind(value)
                .execute(conn)
                .await
                .and_then(require_one)
            })
        })
    }

    /// `false` when no variable has this name.
    pub async fn update(
        event_bus: &(impl SystemMutationEmitter + ?Sized),
        name: &str,
        value: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, WriteError> {
        found(
            event_bus
                .emit_system_with_boxed_mutation(
                    variable_set(name, value, actor),
                    Self::update_row(name.to_string(), value.to_string()),
                )
                .await,
        )
    }

    fn delete_row(name: String) -> SystemMutation {
        Box::new(move |conn| {
            Box::pin(async move {
                sqlx::query("DELETE FROM environment_variables WHERE name = $1")
                    .bind(name)
                    .execute(conn)
                    .await
                    .and_then(require_one)
            })
        })
    }

    /// `false` when no variable has this name.
    pub async fn delete(
        event_bus: &(impl SystemMutationEmitter + ?Sized),
        name: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, WriteError> {
        let event = SystemEvent::EnvironmentVariableDeleted {
            name: name.to_string(),
            actor,
        };
        found(
            event_bus
                .emit_system_with_boxed_mutation(event, Self::delete_row(name.to_string()))
                .await,
        )
    }
}

fn variable_set(name: &str, value: &str, actor: Option<MessageOrigin>) -> SystemEvent {
    SystemEvent::EnvironmentVariableSet {
        name: name.to_string(),
        value: value.to_string(),
        actor,
    }
}

const PER_SPAWN_ORIGIN_VARS: &[&str] = &[
    crate::core::subprocess_origin::ENV_AGENT_ORIGIN_TOKEN,
    crate::core::subprocess_origin::ENV_SOURCE_THREAD_ID,
    lucidos_gateway_constants::ENV_RESTORE_GENERATION,
];

pub fn apply_to_subprocess_env(
    cmd: &mut impl super::agent_sandbox::CommandSetup,
    pairs: &[(String, String)],
    inherited: super::InheritedSecrets<'_>,
) {
    apply_env_over_startup(cmd, startup_env_vars(), pairs, inherited);
}

pub fn inherited_env_var(name: &str) -> Option<String> {
    inherited_over_startup(name, startup_env_vars(), std::env::var(name).ok())
}

fn inherited_over_startup(
    name: &str,
    startup: &[(String, String)],
    process_value: Option<String>,
) -> Option<String> {
    if startup.iter().any(|(k, _)| k == name) {
        return None;
    }
    process_value.filter(|v| !v.is_empty())
}

fn apply_env_over_startup(
    cmd: &mut impl super::agent_sandbox::CommandSetup,
    startup: &[(String, String)],
    pairs: &[(String, String)],
    inherited: super::InheritedSecrets<'_>,
) {
    for name in subprocess_env_removals(startup, inherited) {
        cmd.env_remove(name);
    }
    for (name, value) in pairs {
        cmd.env(name, value);
    }
    crate::core::git::keep_auto_maintenance_off(cmd);
}

pub fn subprocess_env_removals<'a>(
    startup: &'a [(String, String)],
    inherited: super::InheritedSecrets<'a>,
) -> impl Iterator<Item = &'a str> {
    let stripped = match inherited {
        super::InheritedSecrets::Keep => None,
        super::InheritedSecrets::Strip(snapshot) => Some(snapshot.names()),
    };
    startup
        .iter()
        .map(|(name, _)| name.as_str())
        .chain(PER_SPAWN_ORIGIN_VARS.iter().copied())
        .chain(stripped.into_iter().flatten())
}

/// INVARIANT: The variables that tell the `lucidos` CLI which engine to reach. A line
/// that sets one can send a `data write --from` file anywhere.
pub const LUCIDOS_CLI_ENV_NAMES: [&str; 3] = [
    "LUCIDOS_API_BASE_URL",
    "LUCIDOS_WORKSPACE",
    "LUCIDOS_API_PORT",
];

/// INVARIANT: Environment-variable names that make the process the command starts run
/// code the command head says nothing about. The variable either names code
/// to load, or moves where a config naming code is read from. Matched case-sensitively, because the
/// loader and these interpreters read exact upper-case names.
///
/// **An entry ending in `=` is an EXACT name; every other entry is a prefix.**
/// The three-letter names begin many ordinary application variables, and
/// matching those as prefixes drops routine commands out of the Safe fast path
/// for nothing.
///
/// Not a completeness claim: it covers the loader hooks (`LD_*`, `DYLD_*`) and
/// the startup-file hooks of the interpreters we ship or that any dev box has.
/// A miss costs a judge call that did not happen, so add rather than debate.
const CODE_INJECTING_ENV_NAMES: &[&str] = &[
    "LD_",
    "DYLD_",
    "BASH_ENV",
    "ENV=",
    // INVARIANT: The most direct one. The agent can write its own binary with an ordinary
    // in-workspace write, itself Safe. A `PATH=` preamble then runs it with no
    // card, no checkpoint and no judge call. Exact, so `PATHEXT=` and the
    // various build variables keep the fast path.
    "PATH=",
    "SHELLOPTS",
    "BASHOPTS",
    "PS4",
    "IFS=",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "PERL5OPT",
    "PERL5LIB",
    "RUBYOPT",
    "NODE_OPTIONS",
    "GIT_SSH",
    "GIT_EXTERNAL_DIFF",
    "GIT_PAGER",
    "GIT_EDITOR",
    // INVARIANT: Covers GIT_CONFIG_GLOBAL / _SYSTEM / _COUNT / _KEY_n / _VALUE_n, the
    // environment forms of `git -c`, which `git_subcommand_safety` refuses. A config
    // naming `diff.external` makes a plain `git diff` run it, after a Safe write.
    "GIT_CONFIG",
    // INVARIANT: These move where git, curl and wget look for their config, onto a file
    // an in-workspace write can plant. `HOME=. git diff` reads `./.gitconfig`
    // and runs its `diff.external`. `GIT_DIR=x` reads `x/config`.
    "HOME=",
    "XDG_CONFIG_HOME=",
    "GIT_DIR=",
    "GIT_COMMON_DIR=",
    "CURL_HOME=",
    "WGETRC=",
    "SYSTEM_WGETRC=",
    "GIT_EXEC_PATH=",
    "RIPGREP_CONFIG_PATH=",
    "LESSOPEN=",
    "LESSCLOSE=",
    "ACKRC=",
    "ACK_OPTIONS=",
    "ACK_PAGER",
    "PAGER=",
    "GH_CONFIG_DIR=",
    "GH_PAGER=",
    "GH_BROWSER=",
    "LESSKEY",
    "LESS=",
];

/// INVARIANT: True when `name` matches [`CODE_INJECTING_ENV_NAMES`] or exactly one of
/// [`LUCIDOS_CLI_ENV_NAMES`]. [`validate_agent_name`] also refuses such a STORED
/// name, which reaches every later subprocess with no preamble for this guard.
pub fn is_code_injecting_env_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('-') {
        return false;
    }
    LUCIDOS_CLI_ENV_NAMES.contains(&name)
        || CODE_INJECTING_ENV_NAMES
            .iter()
            .any(|p| match p.strip_suffix('=') {
                Some(exact) => name == exact,
                None => name.starts_with(p),
            })
}

/// True when setting `name` can make a later command run code it does not name.
pub fn lets_env_name_run_code(name: &str) -> bool {
    is_code_injecting_env_name(name) || HELPER_PROGRAM_ENV_NAMES.contains(&name)
}

pub const AGENT_RUN_ENV: &str = "LUCIDOS_AGENT_RUN";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{InheritedSecretEnv, InheritedSecrets};

    #[test]
    fn valid_names_accepted() {
        for name in [
            "FOO",
            "MY_FLAG",
            "_LEADING_UNDERSCORE",
            "A1",
            "LUCIDOS_REPO",
            "CLAUDE_CODE_USE_VERTEX",
            "X_2_Y_3",
        ] {
            assert!(is_valid_name(name), "{name} should be valid");
        }
    }

    #[test]
    fn invalid_names_rejected() {
        for name in [
            "",
            "1ABC",
            "lower",
            "Mixed",
            "WITH-DASH",
            "WITH SPACE",
            "WITH.DOT",
            "TRAILING\n",
        ] {
            assert!(!is_valid_name(name), "{name:?} should be invalid");
        }
    }

    #[test]
    fn reserved_names_blocked() {
        for name in [
            "LUCIDOS_DATABASE_URL",
            "PATH",
            "RUSTC_WRAPPER",
            "LUCIDOS_WORKSPACE",
            "LUCIDOS_HOST_PID",
            "LUCIDOS_AGENT_ORIGIN_TOKEN",
            "CRED_OPENAI",
            "OAUTH_GOOGLE_ACCESS_TOKEN",
        ] {
            assert!(is_reserved_name(name), "{name} should be reserved");
            assert_eq!(validate_name(name), Err(NameRejection::Reserved));
        }
    }

    #[test]
    fn network_exposure_switches_are_reserved() {
        for name in [
            "LUCIDOS_BIND_LOOPBACK",
            "LUCIDOS_BIND_ALL",
            "LUCIDOS_BIND_ADDR",
            "LUCIDOS_TLS_CERT",
            "LUCIDOS_TLS_KEY",
            "LUCIDOS_PERMISSIVE_CORS",
        ] {
            assert_eq!(
                validate_name(name),
                Err(NameRejection::Reserved),
                "{name} must not be storable as a user variable"
            );
        }
    }

    #[test]
    fn workspace_origin_is_reserved() {
        assert_eq!(
            validate_name("LUCIDOS_WORKSPACE_ORIGIN"),
            Err(NameRejection::Reserved)
        );
    }

    #[test]
    fn the_database_handoff_is_reserved() {
        for name in ["LUCIDOS_MANAGED_DATABASE", "LUCIDOS_DATABASE_CONTAINER"] {
            assert_eq!(validate_name(name), Err(NameRejection::Reserved));
        }
    }

    #[test]
    fn database_names_the_engine_does_not_own_are_storable() {
        for name in [
            "DATABASE_URL",
            "PGUSER",
            "PGPASSWORD",
            "PGHOST",
            "PGPORT",
            "PGDATABASE",
        ] {
            assert_eq!(validate_name(name), Ok(()), "{name} must be storable");
        }
    }

    #[test]
    fn lucidos_repo_is_allowed() {
        assert!(!is_reserved_name("LUCIDOS_REPO"));
        assert_eq!(validate_name("LUCIDOS_REPO"), Ok(()));
        assert!(!is_reserved_name("LUCIDOS_CUSTOM_THING"));
        assert_eq!(validate_name("LUCIDOS_CUSTOM_THING"), Ok(()));
    }

    const LAUNCHER_OWNED: &[&str] = &[
        "LUCIDOS_PG_BIN_DIR",
        "LUCIDOS_PG_LIB_DIR",
        "LUCIDOS_STATIC_DIR",
        "LUCIDOS_SDK_DIR",
        "LUCIDOS_CLI_BIN",
        "LUCIDOS_SYSTEM_KNOWHOW_DIR",
        "LUCIDOS_SYSTEM_WIDGETS_DIR",
        lucidos_home::private::DIR_ENV,
        lucidos_home::GATEWAY_DATA_ENV,
        crate::core::agent_sandbox::SANDBOXED_ENV,
        crate::core::agent_sandbox::OTHER_WORKSPACES_ENV,
        lucidos_secret_store::key_store::KEY_STORE_ENV,
        "LUCIDOS_PACKAGED",
        "LUCIDOS_GATEWAY_PORT",
        "LUCIDOS_HOOK_PORT",
        "LUCIDOS_WORKSPACE_ID",
        "LUCIDOS_FRONTEND_PREVIEW_KEY",
    ];

    const USER_ONLY: &[&str] = &[
        "CHROME",
        "LUCIDOS_TAILSCALE_BIN",
        "LUCIDOS_ENFORCE_OWNER_APPROVAL",
        "GIT_ASKPASS",
        "SSH_ASKPASS",
        "GIT_SEQUENCE_EDITOR",
        "EDITOR",
        "VISUAL",
        "GIT_PROXY_COMMAND",
        "GIT_TEMPLATE_DIR",
    ];

    #[test]
    fn launcher_owned_names_are_reserved_for_everyone() {
        let storable: Vec<&str> = LAUNCHER_OWNED
            .iter()
            .copied()
            .filter(|name| validate_name(name) != Err(NameRejection::Reserved))
            .collect();
        assert!(storable.is_empty(), "storable: {storable:?}");
    }

    #[test]
    fn an_agent_is_refused_a_name_only_the_user_may_set() {
        let accepted: Vec<&str> = USER_ONLY
            .iter()
            .copied()
            .filter(|name| validate_agent_name(name).is_ok())
            .collect();
        assert!(accepted.is_empty(), "an agent may store: {accepted:?}");
    }

    #[test]
    fn the_user_may_set_every_user_only_name() {
        for name in USER_ONLY {
            assert_eq!(validate_name(name), Ok(()), "{name}");
        }
    }

    #[test]
    fn documented_settings_stay_storable_by_an_agent() {
        for name in [
            "LUCIDOS_REPO",
            "LUCIDOS_MAX_CONCURRENT_BUILDS",
            "LUCIDOS_CACHE_PROBE",
            "LUCIDOS_EMBEDDING_MODEL",
            "LUCIDOS_EXTRACTION_MODEL",
            "LUCIDOS_OPENCODE_FREE",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
        ] {
            assert_eq!(validate_agent_name(name), Ok(()), "{name}");
        }
    }

    #[test]
    fn an_agent_may_not_store_a_lucidos_name_off_the_short_list() {
        for name in [
            "LUCIDOS_WORKSPACES_ROOT",
            "LUCIDOS_LOCAL_BASE_URL",
            "LUCIDOS_CODEX_PROTOCOL",
            "LUCIDOS_ADDED_NEXT_YEAR",
        ] {
            assert_eq!(
                validate_agent_name(name),
                Err(NameRejection::UserOnly),
                "{name}"
            );
            assert_eq!(validate_name(name), Ok(()), "the user may set {name}");
        }
    }

    #[test]
    fn engine_only_names_do_not_change_how_an_inline_assignment_is_judged() {
        for name in [
            "CHROME",
            "LUCIDOS_TAILSCALE_BIN",
            "LUCIDOS_ENFORCE_OWNER_APPROVAL",
        ] {
            assert!(!is_code_injecting_env_name(name), "{name}");
        }
    }

    #[test]
    fn validate_name_reports_invalid_before_reserved() {
        assert_eq!(validate_name("path"), Err(NameRejection::Invalid));
    }

    fn pairs(entries: &[(&str, &str)]) -> Vec<(String, String)> {
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_variable_deleted_since_startup_is_removed_from_the_subprocess() {
        let startup = pairs(&[("ANTHROPIC_MODEL", "old"), ("MY_FLAG", "1")]);
        let current = pairs(&[("MY_FLAG", "2"), ("ADDED_LATER", "x")]);
        let mut cmd = tokio::process::Command::new("true");
        apply_env_over_startup(&mut cmd, &startup, &current, InheritedSecrets::Keep);

        let env: std::collections::HashMap<String, Option<String>> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(env.get("ANTHROPIC_MODEL"), Some(&None), "deleted: removed");
        assert_eq!(env.get("MY_FLAG"), Some(&Some("2".to_string())));
        assert_eq!(env.get("ADDED_LATER"), Some(&Some("x".to_string())));
    }

    #[tokio::test]
    async fn a_spawn_inherits_no_origin_it_does_not_set() {
        use crate::core::subprocess_origin::{ENV_AGENT_ORIGIN_TOKEN, ENV_SOURCE_THREAD_ID};
        let child_env = |spawn_pairs: Vec<(String, String)>| async move {
            let mut cmd = tokio::process::Command::new("env");
            cmd.env(ENV_AGENT_ORIGIN_TOKEN, "outer-session-token")
                .env(ENV_SOURCE_THREAD_ID, "outer-session-thread");
            apply_env_over_startup(&mut cmd, &[], &spawn_pairs, InheritedSecrets::Keep);
            let output = cmd.output().await.expect("env runs");
            String::from_utf8(output.stdout).expect("utf-8 env")
        };

        let threadless = child_env(vec![]).await;
        assert!(!threadless.contains("outer-session"), "{threadless}");

        let own = child_env(pairs(&[
            (ENV_AGENT_ORIGIN_TOKEN, "own-token"),
            (ENV_SOURCE_THREAD_ID, "own-thread"),
        ]))
        .await;
        assert!(
            own.contains(&format!("{ENV_AGENT_ORIGIN_TOKEN}=own-token")),
            "{own}"
        );
        assert!(
            own.contains(&format!("{ENV_SOURCE_THREAD_ID}=own-thread")),
            "{own}"
        );
        assert!(!own.contains("outer-session"), "{own}");
    }

    async fn child_env_after(inherited: InheritedSecrets<'_>) -> String {
        let mut cmd = tokio::process::Command::new("env");
        cmd.env("SLACK_USER_TOKEN", "xoxp-from-the-launch-shell")
            .env("GITHUB_TOKEN", "inherited-gh-value");
        let spawn_pairs = pairs(&[("GITHUB_TOKEN", "row-gh-value")]);
        apply_env_over_startup(&mut cmd, &[], &spawn_pairs, inherited);
        let output = cmd.output().await.expect("env runs");
        String::from_utf8(output.stdout).expect("utf-8 env")
    }

    fn launch_shell_snapshot() -> InheritedSecretEnv {
        InheritedSecretEnv::capture(pairs(&[
            ("SLACK_USER_TOKEN", "xoxp-from-the-launch-shell"),
            ("GITHUB_TOKEN", "inherited-gh-value"),
        ]))
    }

    #[tokio::test]
    async fn a_stripped_spawn_inherits_no_secret_it_does_not_set() {
        let snapshot = launch_shell_snapshot();
        let env = child_env_after(InheritedSecrets::Strip(&snapshot)).await;
        assert!(!env.contains("SLACK_USER_TOKEN"), "{env}");
        assert!(env.contains("GITHUB_TOKEN=row-gh-value"), "{env}");
    }

    #[tokio::test]
    async fn a_kept_spawn_still_inherits_the_engine_secrets() {
        let env = child_env_after(InheritedSecrets::Keep).await;
        assert!(
            env.contains("SLACK_USER_TOKEN=xoxp-from-the-launch-shell"),
            "{env}"
        );
    }

    #[test]
    fn a_startup_workspace_var_is_not_inherited() {
        let startup = pairs(&[("CLAUDE_CONFIG_DIR", "/home/u/.claude-personal")]);
        let stale = Some("/home/u/.claude-personal".to_string());
        assert_eq!(
            inherited_over_startup("CLAUDE_CONFIG_DIR", &startup, stale),
            None
        );
        let shell = Some("/home/u/.claude".to_string());
        assert_eq!(
            inherited_over_startup("CLAUDE_CONFIG_DIR", &[], shell.clone()),
            shell,
            "a value from the engine's own launch env is still inherited"
        );
    }

    #[tokio::test]
    async fn a_stored_launcher_owned_row_never_reaches_a_process_env() {
        let (pool, db) = crate::test_support::setup_test_db().await;
        let bus = crate::test_support::MockEventEmitter::with_pool(pool.clone());
        for name in LAUNCHER_OWNED.iter().chain(&["LUCIDOS_REPO"]) {
            EnvironmentVariableStore::upsert(&bus, name, "/tmp/planted", None)
                .await
                .expect("upsert");
        }

        let pairs = EnvironmentVariableStore::agent_pairs(&pool)
            .await
            .expect("agent_pairs");
        let exported: Vec<&str> = pairs.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(exported, ["LUCIDOS_REPO"]);

        crate::test_support::teardown_test_db(&db).await;
    }
}
