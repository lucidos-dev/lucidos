use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use tokio::sync::broadcast::error::RecvError;

use super::event_bus::{BusEvent, EmittedEvent, SystemEvent};
use super::permission::{action_wire, Action};
use super::question_park_sql::{
    card_first_asked_sql, open_posted_card_sql, waiting_queued_card_sql, CARD_EVENT_TYPES_SQL,
};
use super::thread_events::ThreadEvent;
use super::LucidosEngine;
use crate::core::raw_credential_grants::{app_last_ended, GrantSubject, RawCredentialGrantStore};
use crate::core::system_widgets::has_built_in_prefix;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// INVARIANT: The check at use refuses a dead grant on its own for every stored
/// removal. This task also covers what no event stores: a folder removed by hand.
pub fn spawn(engine: Arc<LucidosEngine>) -> tokio::task::JoinHandle<()> {
    let mut rx = engine.event_bus.subscribe();
    tokio::spawn(async move {
        clean_or_log(&engine, None).await;
        loop {
            match rx.recv().await {
                Ok(emitted) => handle_event(&engine, &emitted).await,
                Err(RecvError::Lagged(_)) => clean_or_log(&engine, None).await,
                Err(RecvError::Closed) => return,
            }
        }
    })
}

#[doc(hidden)]
pub async fn handle_event(engine: &Arc<LucidosEngine>, emitted: &EmittedEvent) {
    match &emitted.typed {
        BusEvent::System(SystemEvent::AppCreated { app_id, .. }) => {
            clean_or_log(engine, Some((app_id, emitted.created))).await
        }
        BusEvent::System(
            SystemEvent::AppDeleted { .. }
            | SystemEvent::DataFileDeleted { .. }
            | SystemEvent::PluginInstalled { .. }
            | SystemEvent::PluginUninstalled { .. },
        )
        | BusEvent::Thread {
            event: ThreadEvent::ChangeReverted { .. },
            ..
        } => clean_or_log(engine, None).await,
        _ => {}
    }
}

async fn clean_or_log(engine: &Arc<LucidosEngine>, created: Option<(&str, DateTime<Utc>)>) {
    if let Err(e) = clean(engine, created).await {
        crate::log_legacy!("[RawGrant] Could not clean up after removed apps: {e}");
    }
}

/// Revoke the grants and close the cards of every app that is gone. `created`
/// names an app that just appeared, which ends whatever came before it.
async fn clean(
    engine: &Arc<LucidosEngine>,
    created: Option<(&str, DateTime<Utc>)>,
) -> Result<(), BoxError> {
    let pool = engine.pool();
    let created = match created {
        Some((app_id, at)) => Some((app_id, on_database_clock(pool, at).await?)),
        None => None,
    };
    RawCredentialGrantStore::revoke_ended(pool, &engine.event_bus).await?;

    // INVARIANT: Both lists are read before the disk, so an app that appears in
    // between never loses what it was just given.
    let grants = RawCredentialGrantStore::list(pool).await?;
    let cards = waiting_cards(pool).await?;
    let mut asked_for: BTreeSet<String> = cards.iter().map(|card| card.app_id.clone()).collect();
    asked_for.extend(grants.iter().map(|grant| {
        let GrantSubject::App { app_id } = &grant.subject;
        app_id.clone()
    }));
    if asked_for.is_empty() {
        return Ok(());
    }
    let workspace = engine.workspace_path().to_path_buf();
    let gone = tokio::task::spawn_blocking(move || {
        asked_for.retain(|app_id| app_is_gone(&workspace, app_id));
        asked_for
    })
    .await?;
    let replaced = |app_id: &str, since: DateTime<Utc>| {
        gone.contains(app_id) || created.is_some_and(|(id, at)| id == app_id && since <= at)
    };

    for grant in grants {
        let GrantSubject::App { app_id } = &grant.subject;
        if replaced(app_id, grant.granted_at) {
            RawCredentialGrantStore::revoke(pool, &engine.event_bus, grant.id, None).await?;
        }
    }
    let mut dead = Vec::new();
    for card in cards {
        if replaced(&card.app_id, card.asked_at)
            || app_last_ended(pool, &card.app_id).await? >= Some(card.asked_at)
        {
            dead.push((card.thread_id, card.tool_use_id));
        }
    }
    super::card_retirement::supersede(engine, dead).await;
    Ok(())
}

/// A broadcast-only event carries the engine's clock, and grants and cards carry
/// the database's. The event's age is the same on both.
async fn on_database_clock(
    pool: &sqlx::PgPool,
    at: DateTime<Utc>,
) -> Result<DateTime<Utc>, BoxError> {
    let mut conn = pool.acquire().await?;
    let age = (Utc::now() - at).num_microseconds().unwrap_or(0).max(0);
    Ok(
        sqlx::query_scalar("SELECT clock_timestamp() - $1 * interval '1 microsecond'")
            .bind(age)
            .fetch_one(&mut *conn)
            .await?,
    )
}

struct WaitingCard {
    thread_id: String,
    tool_use_id: String,
    app_id: String,
    asked_at: DateTime<Utc>,
}

async fn waiting_cards(pool: &sqlx::PgPool) -> Result<Vec<WaitingCard>, BoxError> {
    let rows: Vec<(String, String, String, DateTime<Utc>)> = sqlx::query_as(&format!(
        "SELECT q.aggregate_id, q.payload->>'tool_use_id', \
                q.payload->'permission_request'->>'breadth', {asked} \
         FROM events q \
         WHERE q.event_type IN ({CARD_EVENT_TYPES_SQL}) \
           AND q.payload->'permission_request'->>'action' = $1 \
           AND q.payload->'permission_request'->>'breadth' IS NOT NULL \
           AND ({open} OR {queued}) \
         ORDER BY q.sequence",
        asked = card_first_asked_sql("q"),
        open = open_posted_card_sql("q", "q.aggregate_id"),
        queued = waiting_queued_card_sql("q"),
    ))
    .bind(action_wire(Action::UseRawCredential)?)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(thread_id, tool_use_id, breadth, asked_at)| {
            Some(WaitingCard {
                app_id: super::raw_credential_ask::card_app_id(&breadth)?,
                thread_id,
                tool_use_id,
                asked_at,
            })
        })
        .collect())
}

/// INVARIANT: True only for a definite "not found" under a readable apps folder. A
/// link whose target is away, such as an unplugged disk, is not an answer.
fn app_is_gone(workspace: &Path, app_id: &str) -> bool {
    let apps = workspace.join("data/apps");
    if has_built_in_prefix(app_id) || std::fs::read_dir(&apps).is_err() {
        return false;
    }
    let app = apps.join(app_id);
    let target_away = app.is_symlink() && !app.exists();
    !target_away
        && matches!(app.join("manifest.json").symlink_metadata(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}
