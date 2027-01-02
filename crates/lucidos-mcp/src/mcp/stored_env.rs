//! Which saved environment variables an MCP server starts with.
//!
//! INVARIANT: A server that holds a credential gets only what the owner's own
//! processes get. A value an agent saved, such as a proxy, could send that
//! credential elsewhere.

use sqlx::PgPool;
use uuid::Uuid;

use crate::core::environment_variables::{EnvironmentVariableStore, Reach};
use crate::core::{is_secret_env_name, redact_argv, McpEnvValue, McpServer};
use crate::engine::event_bus::{emit_system_unless_sent, EventEmitter, SystemEvent};
use crate::engine::thread_events::notification::SettingsPage;

const LOG_LABEL: &str = "MCP";

/// Whether the log mask finds a secret in `args`.
fn shows_a_secret(args: &[String]) -> bool {
    redact_argv(args) != args.join(" ")
}

/// A key may also sit in a plain value or an argument.
fn holds_a_credential(server: &McpServer) -> bool {
    server.env.iter().any(|(name, value)| match value {
        McpEnvValue::Credential { .. } => true,
        McpEnvValue::Plain(value) => {
            (!value.is_empty() && is_secret_env_name(name))
                || shows_a_secret(std::slice::from_ref(value))
        }
    }) || shows_a_secret(&server.args)
}

/// The saved pairs `server` starts with. Sends the notice for the ones it lacks.
pub(super) async fn for_launch(
    pool: &PgPool,
    event_bus: &(impl EventEmitter + ?Sized),
    server: &McpServer,
) -> Vec<(String, String)> {
    if !holds_a_credential(server) {
        return EnvironmentVariableStore::spawn_pairs(pool, LOG_LABEL).await;
    }
    if let Err(e) = announce_withheld(pool, event_bus, server).await {
        log_legacy!(
            "[MCP] Could not tell the user which variables '{}' starts without: {e}",
            server.id
        );
    }
    EnvironmentVariableStore::engine_spawn_pairs(pool, LOG_LABEL).await
}

async fn announce_withheld(
    pool: &PgPool,
    event_bus: &(impl EventEmitter + ?Sized),
    server: &McpServer,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let withheld: Vec<String> = EnvironmentVariableStore::saved(pool)
        .await?
        .into_iter()
        .filter(|saved| saved.reach == Reach::AgentCommands)
        .map(|saved| saved.variable.name)
        .filter(|name| !server.env.contains_key(name))
        .collect();
    if withheld.is_empty() {
        return Ok(());
    }
    let id = notice_id(&server.id, &withheld);
    emit_system_unless_sent(pool, event_bus, id, notice(id, &server.name, &withheld)).await
}

/// INVARIANT: One id per server and set of names, so a restart repeats no notice.
/// The store returns the names sorted.
fn notice_id(server_id: &str, withheld: &[String]) -> Uuid {
    let key = format!("mcp-variables-withheld:{server_id}:{}", withheld.join(","));
    Uuid::new_v5(&Uuid::NAMESPACE_OID, key.as_bytes())
}

fn notice(id: Uuid, server_name: &str, withheld: &[String]) -> SystemEvent {
    let names = withheld
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    SystemEvent::NotificationCreated {
        id: id.to_string(),
        title: "An MCP server starts without a saved variable".to_string(),
        message: format!(
            "`{server_name}` holds a credential, so it gets only the variables you saved \
             yourself. It does not get {names}. If the server needs one, check its value in \
             {}, tap Edit, then Save. Then turn the server off and on in Settings → MCP Servers.",
            SettingsPage::ENVIRONMENT_VARIABLES.link()
        ),
        task_id: None,
        app_id: None,
        thread_id: None,
        event_id: None,
        tap: SettingsPage::ENVIRONMENT_VARIABLES.tap(),
        actor: None,
        audience: None,
        push_group: None,
    }
}
