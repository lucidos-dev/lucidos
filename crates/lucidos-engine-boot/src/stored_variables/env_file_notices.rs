//! Tells the user what the `data/.env` import did not store.

use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::time::UNIX_EPOCH;

use sqlx::PgPool;
use uuid::Uuid;

use super::env_file_import::Leftover;
use super::notices::environment_variables_notice;
use lucidos_store::engine::event_bus::{emit_system_unless_sent, EventEmitter};
use lucidos_store::engine::thread_events::notification::SettingsPage;

const NAMES_SHOWN: usize = 10;

fn name_list(names: &BTreeSet<String>) -> String {
    let shown: Vec<String> = names
        .iter()
        .take(NAMES_SHOWN)
        .map(|name| format!("`{name}`"))
        .collect();
    let shown = shown.join(", ");
    match names.len().saturating_sub(NAMES_SHOWN) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

fn counted(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
}

fn reasons(left: &Leftover) -> String {
    let mut lines = Vec::new();
    if !left.differing.is_empty() {
        lines.push(format!(
            "- {}: another value was already saved, and Lucidos kept that one.",
            name_list(&left.differing)
        ));
    }
    if !left.reserved.is_empty() {
        lines.push(format!(
            "- {}: Lucidos reserves this kind of name.",
            name_list(&left.reserved)
        ));
    }
    if !left.waiting.is_empty() {
        lines.push(format!(
            "- {}: only you may set this kind of name.",
            name_list(&left.waiting)
        ));
    }
    if left.unreadable > 0 {
        lines.push(format!(
            "- {} that Lucidos cannot read as `NAME=value`.",
            counted(left.unreadable, "line")
        ));
    }
    if left.comments > 0 {
        lines.push(format!("- {}.", counted(left.comments, "comment")));
    }
    lines.join("\n")
}

/// INVARIANT: One id per moved file, so a restart repeats no notice.
pub(super) async fn announce_moved_file(
    pool: &PgPool,
    event_bus: &(impl EventEmitter + ?Sized),
    path: &Path,
    file_name: &str,
    left: &Leftover,
) {
    let message = format!(
        "Lucidos imported your old `data/.env` file, but did not store all of it:\n\n{}\n\n\
         The whole file is now at `{}`, on the computer that runs Lucidos. Set what you still \
         need in {}. Then delete the file, since it may hold secrets.",
        reasons(left),
        path.display(),
        SettingsPage::ENVIRONMENT_VARIABLES.link()
    );
    send(
        pool,
        event_bus,
        format!("moved:{file_name}"),
        "Part of an old settings file was not imported",
        message,
    )
    .await;
}

pub(super) async fn announce_waiting_file(
    pool: &PgPool,
    event_bus: &(impl EventEmitter + ?Sized),
    path: &Path,
    left: &Leftover,
) {
    let page = SettingsPage::ENVIRONMENT_VARIABLES.link();
    let message = format!(
        "Only you may set {}, because an agent can write the file `{}`. The file is on the \
         computer that runs Lucidos. Set each name in {page}, or remove its line from the file. \
         Then restart the engine. Lucidos keeps the file until then.",
        name_list(&left.waiting),
        path.display(),
    );
    send(
        pool,
        event_bus,
        in_place_key("waiting", path),
        "An old settings file is waiting for you",
        message,
    )
    .await;
}

pub(super) async fn announce_stuck_file(
    pool: &PgPool,
    event_bus: &(impl EventEmitter + ?Sized),
    path: &Path,
    left: &Leftover,
) {
    let message = format!(
        "Lucidos imported your old `data/.env` file, but did not store all of it:\n\n{}\n\n\
         Lucidos could not move the file aside, so it is still at `{}`, on the computer that \
         runs Lucidos. Each start imports it again. Set what you still need in {}. Then delete \
         the file, since it may hold secrets.",
        reasons(left),
        path.display(),
        SettingsPage::ENVIRONMENT_VARIABLES.link()
    );
    send(
        pool,
        event_bus,
        in_place_key("stuck", path),
        "Part of an old settings file was not imported",
        message,
    )
    .await;
}

pub(super) async fn announce_unreadable_file(
    pool: &PgPool,
    event_bus: &(impl EventEmitter + ?Sized),
    path: &Path,
    error: &io::Error,
) {
    let reason = match error.kind() {
        io::ErrorKind::InvalidData => "it is not UTF-8 text".to_string(),
        _ => format!("Lucidos could not open it ({error})"),
    };
    let message = format!(
        "Lucidos did not import your old settings file `{}`, because {reason}. The file is on the \
         computer that runs Lucidos, and it stays there unchanged. Each start tries again. Fix \
         the file, or set what you need in {} and delete it.",
        path.display(),
        SettingsPage::ENVIRONMENT_VARIABLES.link()
    );
    send(
        pool,
        event_bus,
        in_place_key("unreadable", path),
        "An old settings file could not be read",
        message,
    )
    .await;
}

pub(super) async fn announce_unsaved_names(
    pool: &PgPool,
    event_bus: &(impl EventEmitter + ?Sized),
    path: &Path,
    names: &BTreeSet<String>,
) {
    let message = format!(
        "Lucidos could not save {} from your old settings file `{}`. The file stays on the \
         computer that runs Lucidos, and each start tries again. If a name is still missing in \
         {} after a restart, set it there.",
        name_list(names),
        path.display(),
        SettingsPage::ENVIRONMENT_VARIABLES.link()
    );
    send(
        pool,
        event_bus,
        in_place_key("unsaved", path),
        "Part of an old settings file could not be saved",
        message,
    )
    .await;
}

/// INVARIANT: The modification time stands for the file, so an unchanged file
/// gets one notice and a later file gets its own. A link whose target cannot be
/// reached is dated by the link.
fn in_place_key(reason: &str, path: &Path) -> String {
    let modified = std::fs::metadata(path)
        .or_else(|_| std::fs::symlink_metadata(path))
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |age| age.as_nanos());
    format!("{reason}:{modified}")
}

async fn send(
    pool: &PgPool,
    event_bus: &(impl EventEmitter + ?Sized),
    key: String,
    title: &str,
    message: String,
) {
    let id = Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("lucidos:env-file-import:{key}").as_bytes(),
    );
    let event = environment_variables_notice(id, title, message);
    if let Err(e) = emit_system_unless_sent(pool, event_bus, id, event).await {
        crate::log_legacy!(
            "[EnvMigration] Could not tell the user about an old data/.env, so the next start tries again: {e}"
        );
    }
}
