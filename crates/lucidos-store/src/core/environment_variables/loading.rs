//! Where each saved variable may load, by who saved it.
//!
//! INVARIANT: The engine process and the user's terminal run outside the agent
//! sandbox. A value an agent saved reaches them only under a name in
//! [`AGENT_LUCIDOS_NAMES`] or [`AGENT_ENGINE_NAMES`].

use sqlx::PgPool;
use uuid::Uuid;

use super::{
    is_reserved_name, validate_agent_name, EnvironmentVariable, EnvironmentVariableStore,
    AGENT_LUCIDOS_NAMES,
};
use crate::engine::thread_events::MessageOrigin;

/// The names off the `LUCIDOS_*` list that reach the engine when an agent saves
/// them: who its commits name, and the telemetry opt-outs.
pub const AGENT_ENGINE_NAMES: &[&str] = &[
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "DISABLE_TELEMETRY",
    "CLAUDE_CODE_ENABLE_TELEMETRY",
];

/// Who saved the value a variable holds now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariableAuthor {
    Owner,
    Agent,
    /// A `data/.env` import, or a caller that proved nothing about itself.
    Unknown,
}

impl VariableAuthor {
    fn of(actor: Option<&MessageOrigin>, set_by_a_tool_call: bool) -> Self {
        match actor {
            Some(actor) if actor.is_proven_owner() => Self::Owner,
            Some(MessageOrigin::UnattestedCaller { .. }) => Self::Unknown,
            Some(_) => Self::Agent,
            None if set_by_a_tool_call => Self::Agent,
            None => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// The engine process, the user's terminal and agent commands.
    Everywhere,
    /// Only the commands, scripts and coding agents the engine spawns.
    AgentCommands,
    /// Nowhere until the owner saves it: a *held variable*.
    Held,
    /// Nowhere for anyone: the engine owns the name.
    Reserved,
}

impl Reach {
    pub fn of(name: &str, author: VariableAuthor) -> Self {
        if is_reserved_name(name) {
            return Self::Reserved;
        }
        let an_agent_may_set_it = validate_agent_name(name).is_ok();
        match author {
            VariableAuthor::Owner => Self::Everywhere,
            VariableAuthor::Agent if !an_agent_may_set_it => Self::Held,
            VariableAuthor::Unknown if !an_agent_may_set_it => Self::Everywhere,
            VariableAuthor::Agent | VariableAuthor::Unknown => {
                if AGENT_LUCIDOS_NAMES.contains(&name) || AGENT_ENGINE_NAMES.contains(&name) {
                    Self::Everywhere
                } else {
                    Self::AgentCommands
                }
            }
        }
    }
}

/// A saved variable, who saved its value and where that lets it load.
#[derive(Debug, Clone)]
pub struct SavedVariable {
    pub variable: EnvironmentVariable,
    pub author: VariableAuthor,
    pub reach: Reach,
    /// The `EnvironmentVariableSet` event that saved this value.
    pub set_event_id: Option<Uuid>,
}

#[derive(sqlx::FromRow)]
struct SavedRow {
    id: Uuid,
    name: String,
    value: String,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
    set_event_id: Option<Uuid>,
    actor: Option<serde_json::Value>,
    set_by_a_tool_call: bool,
}

/// INVARIANT: Older `env_vars` calls recorded no author. The tool call stands
/// just before its own write, so one in the minute before proves an agent.
const SAVED_VARIABLES_SQL: &str = r#"
    SELECT v.id, v.name, v.value, v.created_at, v.updated_at,
           s.id AS set_event_id,
           s.actor,
           (s.actor IS NULL AND EXISTS (
               SELECT 1 FROM events c
               WHERE c.event_type = 'ToolCalled'
                 AND c.created BETWEEN s.created - interval '1 minute' AND s.created
                 AND c.sequence < s.sequence
                 AND btrim(c.payload->'args'->>'name', E' \t\r\n') = v.name
                 AND CASE c.payload->>'name'
                       WHEN 'env_vars' THEN
                         btrim(c.payload->'args'->>'action') = 'set'
                       WHEN 'set_environment_variable' THEN
                         COALESCE(NULLIF(btrim(c.payload->'args'->>'action'), ''), 'set') = 'set'
                       ELSE FALSE
                     END
           )) IS TRUE AS set_by_a_tool_call
    FROM environment_variables v
    LEFT JOIN LATERAL (
        SELECT e.id, e.sequence, e.created,
               NULLIF(e.payload->'data'->'actor', 'null'::jsonb) AS actor
        FROM events e
        WHERE e.aggregate = 'environment_variable'
          AND e.aggregate_id = v.name
          AND e.event_type = 'EnvironmentVariableSet'
        ORDER BY e.sequence DESC
        LIMIT 1
    ) s ON TRUE
    ORDER BY v.name ASC
"#;

impl From<SavedRow> for SavedVariable {
    fn from(row: SavedRow) -> Self {
        let actor = row.actor.and_then(|actor| {
            serde_json::from_value::<MessageOrigin>(actor)
                .inspect_err(|e| {
                    crate::log_legacy!("[EnvVars] Unreadable author of '{}': {}", row.name, e)
                })
                .ok()
        });
        let author = VariableAuthor::of(actor.as_ref(), row.set_by_a_tool_call);
        Self {
            reach: Reach::of(&row.name, author),
            author,
            set_event_id: row.set_event_id,
            variable: EnvironmentVariable {
                id: row.id,
                name: row.name,
                value: row.value,
                created_at: row.created_at,
                updated_at: row.updated_at,
            },
        }
    }
}

type Pairs = Vec<(String, String)>;

fn pairs_reaching(saved: &[SavedVariable], reaches: &[Reach]) -> Pairs {
    saved
        .iter()
        .filter(|saved| reaches.contains(&saved.reach))
        .map(|saved| (saved.variable.name.clone(), saved.variable.value.clone()))
        .collect()
}

fn agent_pairs_of(saved: &[SavedVariable]) -> Pairs {
    pairs_reaching(saved, &[Reach::Everywhere, Reach::AgentCommands])
}

fn engine_pairs_of(saved: &[SavedVariable]) -> Pairs {
    pairs_reaching(saved, &[Reach::Everywhere])
}

/// What loaded at startup, one copy per destination.
#[derive(Default)]
struct StartupVariables {
    engine: Pairs,
    agent_commands: Pairs,
}

static STARTUP: std::sync::OnceLock<StartupVariables> = std::sync::OnceLock::new();

/// The rows the engine copied into its own process environment at startup.
pub fn startup_env_vars() -> &'static [(String, String)] {
    STARTUP.get().map_or(&[], |startup| &startup.engine)
}

fn startup_agent_env_vars() -> &'static [(String, String)] {
    STARTUP.get().map_or(&[], |startup| &startup.agent_commands)
}

/// INVARIANT: A failed read falls back to the startup copy for the SAME
/// destination, so it never widens what loads. An empty fallback would strip
/// live variables, because a spawn removes every startup name missing here.
fn or_startup_copy(
    read: Result<Pairs, sqlx::Error>,
    startup: &[(String, String)],
    label: &str,
) -> Pairs {
    read.unwrap_or_else(|e| {
        crate::log_legacy!(
            "[{}] Failed to load user environment variables, using the startup copy: {}",
            label,
            e
        );
        startup.to_vec()
    })
}

impl EnvironmentVariableStore {
    /// Every row, with who saved it and where it may load.
    pub async fn saved(pool: &PgPool) -> Result<Vec<SavedVariable>, sqlx::Error> {
        let rows = sqlx::query_as::<_, SavedRow>(SAVED_VARIABLES_SQL)
            .fetch_all(pool)
            .await?;
        Ok(rows.into_iter().map(SavedVariable::from).collect())
    }

    /// The `(NAME, value)` pairs for a sandboxed subprocess. The caller adds the
    /// engine-owned variables after these, so the engine wins a collision.
    pub async fn agent_pairs(pool: &PgPool) -> Result<Pairs, sqlx::Error> {
        Ok(agent_pairs_of(&Self::saved(pool).await?))
    }

    /// The pairs for a process no agent-saved value may steer.
    pub async fn engine_pairs(pool: &PgPool) -> Result<Pairs, sqlx::Error> {
        Ok(engine_pairs_of(&Self::saved(pool).await?))
    }

    /// Every pair the engine does not own, held ones included. For masking
    /// stored values only: nothing may load these.
    pub async fn pairs_to_mask(pool: &PgPool) -> Result<Pairs, sqlx::Error> {
        Ok(Self::list(pool)
            .await?
            .into_iter()
            .filter(|v| !is_reserved_name(&v.name))
            .map(|v| (v.name, v.value))
            .collect())
    }

    /// [`Self::agent_pairs`] for a spawn about to happen, logged under `label`.
    pub async fn spawn_pairs(pool: &PgPool, label: &str) -> Pairs {
        or_startup_copy(
            Self::agent_pairs(pool).await,
            startup_agent_env_vars(),
            label,
        )
    }

    /// [`Self::engine_pairs`] for a spawn about to happen: the user's own shell,
    /// or an MCP server that holds a credential.
    pub async fn engine_spawn_pairs(pool: &PgPool, label: &str) -> Pairs {
        or_startup_copy(Self::engine_pairs(pool).await, startup_env_vars(), label)
    }
}

pub async fn apply_to_process_env(pool: &PgPool) {
    // INVARIANT: Before any row lands in the process env, so the snapshot holds only
    // what the engine inherited.
    crate::core::inherited_secret_env();
    let saved = match EnvironmentVariableStore::saved(pool).await {
        Ok(saved) => saved,
        Err(e) => {
            crate::log_legacy!(
                "[EnvVars] Failed to load environment variables for process env: {}",
                e
            );
            return;
        }
    };
    let startup = StartupVariables {
        engine: engine_pairs_of(&saved),
        agent_commands: agent_pairs_of(&saved),
    };
    for (name, value) in &startup.engine {
        // SAFETY: called once at startup, before the engine publishes its
        // live router or runs thread recovery. The boot response uses no
        // process environment, and no request-handling thread reads these
        // variables yet.
        unsafe {
            std::env::set_var(name, value);
        }
    }
    if STARTUP.set(startup).is_err() {
        crate::log_legacy!(
            "[EnvVars] apply_to_process_env ran twice; keeping the first startup copy"
        );
    }
}
