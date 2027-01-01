//! Tells the user about a saved variable that no longer loads where it did.

use sqlx::PgPool;
use uuid::Uuid;

use lucidos_store::core::environment_variables::{EnvironmentVariableStore, Reach, SavedVariable};
use lucidos_store::engine::event_bus::{emit_system_unless_sent, EventEmitter, SystemEvent};
use lucidos_store::engine::thread_events::notification::SettingsPage;

/// Names the engine process reads itself, off the lists an agent may steer it
/// with. A value under one of them that stays in agent commands gets a notice.
const ENGINE_READ_NAMES: &[&str] = &[
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "VERTEX_PROJECT_ID",
    "VERTEX_REGION",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "CLOUDSDK_CONFIG",
    "CODEX_HOME",
    "HF_HOME",
    "HF_ENDPOINT",
    "FASTEMBED_CACHE_DIR",
    "XDG_CACHE_HOME",
    "TMPDIR",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "TYPESAFE_API_KEY",
];

fn text(saved: &SavedVariable) -> Option<(&'static str, String)> {
    let name = &saved.variable.name;
    let page = SettingsPage::ENVIRONMENT_VARIABLES.link();
    match saved.reach {
        Reach::Held => Some((
            "A variable an agent set is on hold",
            format!(
                "An agent set `{name}`, and only you may set that name. Nothing loads it now. \
                 Check its value in {page}. To use it, tap Edit, then Save. To remove it, \
                 tap Delete."
            ),
        )),
        Reach::AgentCommands if ENGINE_READ_NAMES.contains(&name.as_str()) => Some((
            "Lucidos no longer uses a saved variable",
            format!(
                "You did not save `{name}` yourself, so only agent commands get it. Lucidos \
                 no longer uses it, for example to reach a model provider. Check its value in \
                 {page}. If Lucidos needs it, tap Edit, then Save, and restart the engine."
            ),
        )),
        Reach::Everywhere | Reach::AgentCommands | Reach::Reserved => None,
    }
}

/// INVARIANT: One id per saved value, so a restart repeats no notice and a new
/// value gets its own.
fn notice_id(saved: &SavedVariable) -> Uuid {
    let value_id = saved.set_event_id.unwrap_or_else(|| {
        Uuid::new_v5(
            &saved.variable.id,
            saved.variable.updated_at.to_rfc3339().as_bytes(),
        )
    });
    Uuid::new_v5(&value_id, b"environment-variable-not-loaded")
}

fn notice(saved: &SavedVariable) -> Option<(Uuid, SystemEvent)> {
    let (title, message) = text(saved)?;
    let id = notice_id(saved);
    Some((id, environment_variables_notice(id, title, message)))
}

/// A notice whose tap opens Settings → System → Environment Variables.
pub(super) fn environment_variables_notice(id: Uuid, title: &str, message: String) -> SystemEvent {
    SystemEvent::NotificationCreated {
        id: id.to_string(),
        title: title.to_string(),
        message,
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

/// Send each notice that is due and was never sent. Runs once at startup.
pub async fn announce_unloaded_variables(pool: &PgPool, event_bus: &(impl EventEmitter + ?Sized)) {
    if let Err(e) = send_due_notices(pool, event_bus).await {
        crate::log_legacy!(
            "[EnvVars] Could not tell the user about a variable that no longer loads: {e}"
        );
    }
}

async fn send_due_notices(
    pool: &PgPool,
    event_bus: &(impl EventEmitter + ?Sized),
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    for (id, event) in EnvironmentVariableStore::saved(pool)
        .await?
        .iter()
        .filter_map(notice)
    {
        emit_system_unless_sent(pool, event_bus, id, event).await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "notices_tests.rs"]
mod tests;
