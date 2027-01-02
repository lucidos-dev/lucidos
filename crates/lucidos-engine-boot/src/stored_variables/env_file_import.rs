//! Retires the legacy per-workspace `data/.env` file.

use std::collections::{BTreeSet, HashMap};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use sqlx::PgPool;

use super::env_file_notices::{
    announce_moved_file, announce_stuck_file, announce_unreadable_file, announce_unsaved_names,
    announce_waiting_file,
};
use lucidos_store::core::ensure_workspace_gitignore_entries;
use lucidos_store::core::environment_variables::{
    validate_agent_name, EnvironmentVariableStore, NameRejection,
};
use lucidos_store::core::repository_lock::{lock_workspace_repo, WorkspaceRepoLock};
use lucidos_store::engine::SystemMutationEmitter;

/// `install.sh` writes these around its own lines, so they hold no user content.
const INSTALLER_MARKERS: [&str; 2] = [
    "# >>> lucidos install.sh (managed) >>>",
    "# <<< lucidos install.sh (managed) <<<",
];

const MOVED_PREFIX: &str = ".env.not-imported-";

fn unquote(s: &str) -> String {
    let bytes = s.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' || first == b'\'') && first == last {
            return s[1..s.len() - 1].to_string();
        }
    }
    s.to_string()
}

/// What a file holds beyond the variables the database already has.
///
/// INVARIANT: It carries names that pass the naming rule, and counts for the
/// rest. Any other text may be part of a secret, so it never leaves the file.
#[derive(Default)]
pub(super) struct Leftover {
    pub differing: BTreeSet<String>,
    pub reserved: BTreeSet<String>,
    pub waiting: BTreeSet<String>,
    pub comments: usize,
    pub unreadable: usize,
}

impl Leftover {
    fn is_empty(&self) -> bool {
        self.differing.is_empty()
            && self.reserved.is_empty()
            && self.waiting.is_empty()
            && self.comments == 0
            && self.unreadable == 0
    }
}

/// Splits the file into the variables to import and what cannot be stored.
/// `saved` is what the database holds. The first line for a name wins.
fn sort_lines(
    contents: &str,
    mut saved: HashMap<String, String>,
) -> (Vec<(String, String)>, Leftover) {
    let mut to_import = Vec::new();
    let mut left = Leftover::default();
    for line in contents.lines().map(str::trim) {
        if line.is_empty() || INSTALLER_MARKERS.contains(&line) {
            continue;
        }
        if line.starts_with('#') {
            left.comments += 1;
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((name, value)) = line.split_once('=') else {
            left.unreadable += 1;
            continue;
        };
        let name = name.trim().to_string();
        let value = unquote(value.trim());
        let user_only = match validate_agent_name(&name) {
            Ok(()) => false,
            Err(NameRejection::UserOnly) => true,
            Err(NameRejection::Reserved) => {
                left.reserved.insert(name);
                continue;
            }
            Err(NameRejection::Invalid) => {
                left.unreadable += 1;
                continue;
            }
        };
        match saved.get(&name) {
            Some(kept) if *kept == value => {}
            Some(_) => {
                left.differing.insert(name);
            }
            // INVARIANT: An agent can write data/.env, so this name waits for the user.
            None if user_only => {
                left.waiting.insert(name);
            }
            None => {
                saved.insert(name.clone(), value.clone());
                to_import.push((name, value));
            }
        }
    }
    (to_import, left)
}

async fn saved_values(pool: &PgPool) -> Result<HashMap<String, String>, sqlx::Error> {
    Ok(EnvironmentVariableStore::list(pool)
        .await?
        .into_iter()
        .map(|variable| (variable.name, variable.value))
        .collect())
}

/// Imports an old `<workspace>/data/.env` into the `environment_variables` table.
///
/// INVARIANT: Nothing the database did not store is deleted (ADR 0965). The file is
/// - deleted when all of it was stored;
/// - left in place when a read or write failed, when a name waits for the user,
///   or when it changed during the import;
/// - moved aside, unchanged, in every other case.
///
/// INVARIANT: The user gets a notice when content could not be read, saved or stored.
/// A failed database read has none, since a notice needs the same database.
///
/// INVARIANT: No value and no unreadable text goes into a log or a notice.
///
/// Errors are logged, never fatal: a broken file must not stop the engine.
pub async fn migrate_env_file_to_db(
    pool: &PgPool,
    event_bus: &(impl SystemMutationEmitter + ?Sized),
    workspace: &Path,
) {
    import(pool, event_bus, workspace).await;
    announce_moved_files(pool, event_bus, workspace).await;
}

async fn import(
    pool: &PgPool,
    event_bus: &(impl SystemMutationEmitter + ?Sized),
    workspace: &Path,
) {
    let env_path = workspace.join(lucidos_store::core::DATA_DIR).join(".env");
    let contents = match std::fs::read_to_string(&env_path) {
        Ok(contents) => contents,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => {
            crate::log_legacy!(
                "[EnvMigration] Failed to read {}, so it stays in place: {}",
                env_path.display(),
                e
            );
            announce_unreadable_file(pool, event_bus, &env_path, &e).await;
            return;
        }
    };
    let saved = match saved_values(pool).await {
        Ok(saved) => saved,
        Err(e) => {
            crate::log_legacy!(
                "[EnvMigration] Could not read the saved variables, so data/.env stays for the next start: {e}"
            );
            return;
        }
    };

    let (to_import, left) = sort_lines(&contents, saved);
    let mut failed = BTreeSet::new();
    for (name, value) in &to_import {
        if let Err(e) = EnvironmentVariableStore::upsert(event_bus, name, value, None).await {
            crate::log_legacy!("[EnvMigration] Failed to import '{name}': {e}");
            failed.insert(name.clone());
        }
    }
    crate::log_legacy!(
        "[EnvMigration] Imported {} var(s) from data/.env, {} failed",
        to_import.len() - failed.len(),
        failed.len()
    );

    if !failed.is_empty() {
        announce_unsaved_names(pool, event_bus, &env_path, &failed).await;
    }
    if !left.waiting.is_empty() {
        announce_waiting_file(pool, event_bus, &env_path, &left).await;
        return;
    }
    if !failed.is_empty() {
        return;
    }
    if left.is_empty() {
        delete_stored_file(&env_path, &contents);
        return;
    }
    if let Err(e) = move_aside(
        &lock_workspace_repo().await,
        workspace,
        &env_path,
        &contents,
    ) {
        crate::log_legacy!(
            "[EnvMigration] Could not move {} aside, so it stays in place: {}",
            env_path.display(),
            e
        );
        announce_stuck_file(pool, event_bus, &env_path, &left).await;
    }
}

fn delete_stored_file(env_path: &Path, imported: &str) {
    let result = match changed_since_import(env_path, imported) {
        Ok(true) => return,
        Ok(false) => std::fs::remove_file(env_path),
        Err(e) => Err(e),
    };
    if let Err(e) = result {
        crate::log_legacy!(
            "[EnvMigration] Failed to delete {}: {}",
            env_path.display(),
            e
        );
    }
}

/// A file replaced during the import was never read, so it stays for the next start.
fn changed_since_import(env_path: &Path, imported: &str) -> io::Result<bool> {
    let changed = std::fs::read_to_string(env_path)? != imported;
    if changed {
        crate::log_legacy!(
            "[EnvMigration] data/.env changed during the import, so it stays for the next start"
        );
    }
    Ok(changed)
}

/// INVARIANT: The moved file can hold secrets, so Git must ignore it before it exists.
///
/// One rename captures whatever `data/.env` holds at that moment, so no later
/// replacement is lost. A link moves as a link, and its target stays as it is.
fn move_aside(
    held: &WorkspaceRepoLock,
    workspace: &Path,
    env_path: &Path,
    imported: &str,
) -> io::Result<()> {
    if changed_since_import(env_path, imported)? {
        return Ok(());
    }
    ensure_workspace_gitignore_entries(held, workspace)?;
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let (_, moved) = reserve_free_name(env_path, &stamp)?;
    if let Err(e) = std::fs::rename(env_path, &moved) {
        let _ = std::fs::remove_file(&moved);
        return Err(e);
    }
    settle_or_put_back(env_path, &moved, imported, &stamp)?;
    crate::log_legacy!(
        "[EnvMigration] Moved what was not imported to {}",
        moved.display()
    );
    Ok(())
}

/// An error puts the capture back, so the caller's notice names a file that is
/// there. A capture that cannot go back keeps the moved-file notice.
fn settle_or_put_back(
    env_path: &Path,
    moved: &Path,
    imported: &str,
    stamp: &str,
) -> io::Result<()> {
    let Err(e) = settle_capture(env_path, moved, imported, stamp) else {
        return Ok(());
    };
    match put_back(moved, env_path) {
        Ok(()) => Err(e),
        Err(back) => {
            crate::log_legacy!(
                "[EnvMigration] Could not finish or undo the move to {} ({e}, then {back})",
                moved.display()
            );
            Ok(())
        }
    }
}

/// A capture the import never read goes back to `data/.env`, unless a newer one
/// stands there. A capture it read becomes a new owner-only file, so another
/// name for the same file keeps its mode.
fn settle_capture(env_path: &Path, moved: &Path, imported: &str, stamp: &str) -> io::Result<()> {
    if std::fs::symlink_metadata(moved)?.is_symlink() {
        return Ok(());
    }
    if changed_since_import(moved, imported)? {
        return match put_back(moved, env_path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            done => done,
        };
    }
    let (mut copy, copy_path) = reserve_free_name(env_path, stamp)?;
    let written = copy
        .write_all(imported.as_bytes())
        .and_then(|()| copy.sync_all())
        .and_then(|()| std::fs::rename(&copy_path, moved));
    if written.is_err() {
        let _ = std::fs::remove_file(&copy_path);
    }
    written
}

/// INVARIANT: A hard link never replaces a newer data/.env.
fn put_back(moved: &Path, env_path: &Path) -> io::Result<()> {
    std::fs::hard_link(moved, env_path)?;
    std::fs::remove_file(moved)
}

/// Creates an empty owner-only file under a name no other file holds.
fn reserve_free_name(env_path: &Path, stamp: &str) -> io::Result<(std::fs::File, PathBuf)> {
    let mut attempt = 1u32;
    loop {
        let suffix = match attempt {
            1 => String::new(),
            n => format!("-{n}"),
        };
        let target = env_path.with_file_name(format!("{MOVED_PREFIX}{stamp}{suffix}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&target)
        {
            Ok(file) => return Ok((file, target)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => attempt += 1,
            Err(e) => return Err(e),
        }
    }
}

/// The names `reserve_free_name` makes. An agent can write here too, so any
/// other name is left out of the notices.
fn is_moved_name(name: &str) -> bool {
    name.strip_prefix(MOVED_PREFIX).is_some_and(|stamp| {
        !stamp.is_empty()
            && stamp
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'T' | b'Z' | b'-'))
    })
}

/// INVARIANT: Runs at every start, so a stop between the move and the notice
/// loses nothing. A notice that was sent is not sent again.
async fn announce_moved_files(
    pool: &PgPool,
    event_bus: &(impl SystemMutationEmitter + ?Sized),
    workspace: &Path,
) {
    let data = workspace.join(lucidos_store::core::DATA_DIR);
    let entries = match std::fs::read_dir(&data) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => {
            crate::log_legacy!("[EnvMigration] Failed to list {}: {}", data.display(), e);
            return;
        }
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| is_moved_name(name))
        .collect();
    if names.is_empty() {
        return;
    }
    names.sort();
    let saved = match saved_values(pool).await {
        Ok(saved) => saved,
        Err(e) => {
            crate::log_legacy!(
                "[EnvMigration] Could not read the saved variables for a notice: {e}"
            );
            return;
        }
    };
    for name in names {
        let path = data.join(&name);
        match std::fs::read_to_string(&path) {
            Ok(contents) => {
                let (_, left) = sort_lines(&contents, saved.clone());
                if !left.is_empty() {
                    announce_moved_file(pool, event_bus, &path, &name, &left).await;
                }
            }
            Err(e) => {
                crate::log_legacy!("[EnvMigration] Failed to read {}: {}", path.display(), e)
            }
        }
    }
}

#[cfg(test)]
#[path = "env_file_import_tests.rs"]
mod tests;
