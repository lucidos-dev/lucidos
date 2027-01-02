//! The *history copy*: a second set of names for a workspace's git history and
//! uploads, in a folder that agents cannot write (`docs/glossary.md`).
//!
//! INVARIANT: Everything here runs while the caller holds the workspace repo
//! lock. The lock checks for a wipe before its holder changes anything, and
//! records `main` when it is given back. What the holder itself deleted is part
//! of that record, so it never reads as a wipe.

mod folder;
mod prune;
mod repair;
#[cfg(test)]
mod replay;
mod save;
#[cfg(test)]
mod tests;
mod watch;
mod wipe;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use git2::{Oid, Repository};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::paths::HISTORY_SUBPATH;
use folder::Folder;
use watch::Commands;
pub use watch::{CommandWatch, HistorySave};
use wipe::Wipe;

type Failure = Box<dyn std::error::Error + Send + Sync>;

const SAVED_MAIN: &str = "saved-main";
const LIST: &str = "copy.json";
const SAVED_AT: &str = "saved-at";
const OBJECTS: &str = "objects";
const UPLOADS: &str = "uploads";
const SETTINGS: &str = "settings";
const REPLACED: &str = "replaced";

/// How long one save may take. The next one goes on where it stopped.
pub const SAVE_LIMIT: Duration = Duration::from_secs(5);

/// Something that left the live side this recently may have left in the wipe.
fn is_recent(gone: DateTime<Utc>) -> bool {
    Utc::now() - gone < chrono::Duration::hours(1)
}

fn older_than_days(since: DateTime<Utc>, days: i64) -> bool {
    Utc::now() - since > chrono::Duration::days(days)
}

const KEEP_OLD_MAIN_DAYS: i64 = 30;
const KEEP_DELETED_UPLOAD_DAYS: i64 = 7;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SavedRef {
    /// A commit id, or `ref: <name>` for a symbolic one.
    value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gone: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct OldMain {
    commit: String,
    since: DateTime<Utc>,
}

/// What the copy holds. Objects and uploads are listed by their own folders.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CopyList {
    main: String,
    head: String,
    refs: BTreeMap<String, SavedRef>,
    #[serde(default)]
    old_mains: Vec<OldMain>,
    #[serde(default)]
    settings_gone: BTreeMap<String, DateTime<Utc>>,
    #[serde(default)]
    uploads_gone: BTreeMap<String, DateTime<Utc>>,
}

/// What a wipe led to, for the notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepairReport {
    /// The one thread that ran a command, when there was only one.
    pub thread: Option<Uuid>,
    pub result: Result<Repaired, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Repaired {
    pub saved_until: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyStatus {
    /// Nothing has been saved yet, or the first save still runs.
    Building,
    Current(DateTime<Utc>),
    /// Why this workspace has no copy that is up to date.
    Missing(String),
}

/// What a check found. Only a trusted state may be recorded or saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checked {
    Trusted,
    Unknown,
}

#[derive(Default)]
struct Memory {
    list: Option<CopyList>,
    /// Folders whose names were all in the copy, by their change time.
    linked: HashMap<PathBuf, (i64, i64)>,
    problem: Option<String>,
    reported: Option<String>,
}

pub struct HistoryCopy {
    workspace: PathBuf,
    memory: Mutex<Memory>,
    commands: Mutex<Commands>,
    reports: mpsc::UnboundedSender<RepairReport>,
    save_waits: std::sync::atomic::AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl HistoryCopy {
    pub fn new(workspace: PathBuf) -> (Self, mpsc::UnboundedReceiver<RepairReport>) {
        let (reports, received) = mpsc::unbounded_channel();
        let copy = Self {
            workspace,
            memory: Mutex::default(),
            commands: Mutex::default(),
            reports,
            save_waits: false.into(),
        };
        (copy, received)
    }

    fn home(&self) -> std::io::Result<Folder> {
        Folder::open_or_create(&self.workspace, HISTORY_SUBPATH)
    }

    fn saved_main(&self) -> Result<Option<Oid>, Failure> {
        match self.home()?.read(SAVED_MAIN)? {
            Some(bytes) => Ok(Some(Oid::from_str(std::str::from_utf8(&bytes)?.trim())?)),
            None => Ok(None),
        }
    }

    fn write_saved_main(&self, commit: Oid) -> std::io::Result<()> {
        self.home()?
            .write(SAVED_MAIN, format!("{commit}\n").as_bytes())
    }

    fn saved_at(&self) -> Result<Option<DateTime<Utc>>, Failure> {
        match self.home()?.read(SAVED_AT)? {
            Some(bytes) => {
                let text = std::str::from_utf8(&bytes)?.trim();
                Ok(Some(DateTime::parse_from_rfc3339(text)?.to_utc()))
            }
            None => Ok(None),
        }
    }

    fn load_list<'m>(&self, memory: &'m mut Memory) -> Result<Option<&'m CopyList>, Failure> {
        if memory.list.is_none() {
            if let Some(bytes) = self.home()?.read(LIST)? {
                memory.list = Some(serde_json::from_slice(&bytes)?);
            }
        }
        Ok(memory.list.as_ref())
    }

    /// Look for a wipe and repair it. Runs before a holder of the repo lock
    /// changes anything.
    pub(super) fn check(&self) -> Checked {
        let mut memory = lock(&self.memory);
        match self.check_with(&mut memory) {
            Ok(checked) => checked,
            Err(e) => {
                crate::log_legacy!("[HistoryCopy] could not check the workspace: {e}");
                memory.problem = Some(e.to_string());
                Checked::Unknown
            }
        }
    }

    fn check_with(&self, memory: &mut Memory) -> Result<Checked, Failure> {
        std::fs::metadata(&self.workspace)?;
        let Some(saved) = self.saved_main()? else {
            return Ok(Checked::Trusted);
        };
        let wipe = self.find_wipe(memory, saved)?;
        if !wipe.any() {
            memory.reported = None;
            lock(&self.commands).found_clean();
            return Ok(Checked::Trusted);
        }
        let thread = lock(&self.commands).only_suspect();
        crate::log_legacy!("[HistoryCopy] the workspace was wiped: {wipe:?}");
        let result = self.repair(memory, wipe, saved).and_then(|repaired| {
            let left = self.find_wipe(memory, self.saved_main()?.unwrap_or(saved))?;
            match left.any() {
                true => Err("some files could not be put back".into()),
                false => Ok(repaired),
            }
        });
        let checked = match &result {
            Ok(_) => {
                memory.reported = None;
                lock(&self.commands).found_clean();
                Checked::Trusted
            }
            Err(_) => Checked::Unknown,
        };
        let result = result.map_err(|e| e.to_string());
        self.report(memory, RepairReport { thread, result });
        Ok(checked)
    }

    /// A repair that keeps failing for one reason is reported once.
    fn report(&self, memory: &mut Memory, report: RepairReport) {
        if let Err(reason) = &report.result {
            crate::log_legacy!("[HistoryCopy] the repair failed: {reason}");
            memory.problem = Some(reason.clone());
            if memory.reported.as_ref() == Some(reason) {
                return;
            }
            memory.reported = Some(reason.clone());
        }
        let _ = self.reports.send(report);
    }

    fn find_wipe(&self, memory: &mut Memory, saved: Oid) -> Result<Wipe, Failure> {
        let history = wipe::history_is_gone(&self.workspace, saved)?;
        let uploads = match self.load_list(memory)? {
            Some(list) => {
                wipe::uploads_are_gone(&self.workspace, self.listed_uploads(&list.uploads_gone)?)?
            }
            None => false,
        };
        // Without its history, Git cannot say which files are missing. The
        // repair then looks at each of them anyway.
        let files = !history
            && (wipe::workspace_files_are_gone(&self.workspace, saved)?
                || wipe::main_records_a_wipe(&self.workspace, saved)?);
        Ok(Wipe {
            history,
            files,
            uploads,
        })
    }

    /// Whether a commit of `tree` would record a wipe. A check that could not
    /// run never stops a commit.
    pub(super) fn is_a_wipe(&self, tree: Oid) -> bool {
        let answer = self.saved_main().and_then(|saved| match saved {
            Some(saved) => wipe::tree_is_a_wipe(&self.workspace, saved, tree),
            None => Ok(false),
        });
        answer.unwrap_or_else(|e| {
            crate::log_legacy!("[HistoryCopy] could not check a commit: {e}");
            false
        })
    }

    /// Record `main` as the holder of the repo lock leaves it.
    pub(super) fn record_main(&self) {
        if let Err(e) = self.try_record_main() {
            crate::log_legacy!("[HistoryCopy] could not record main: {e}");
        }
    }

    fn try_record_main(&self) -> Result<(), Failure> {
        let repo = Repository::open(&self.workspace)?;
        let Some(main) = wipe::main_commit(&repo)? else {
            return Ok(());
        };
        let saved = self.saved_main()?;
        if saved == Some(main) {
            return Ok(());
        }
        if let Some(saved) = saved {
            // A wipe that came while the lock was held stays visible.
            if wipe::history_is_gone(&self.workspace, saved)? {
                return Ok(());
            }
        }
        Ok(self.write_saved_main(main)?)
    }

    pub fn status(&self) -> CopyStatus {
        let memory = lock(&self.memory);
        if let Some(problem) = &memory.problem {
            return CopyStatus::Missing(problem.clone());
        }
        match self.saved_at() {
            Ok(Some(at)) => CopyStatus::Current(at),
            Ok(None) => CopyStatus::Building,
            Err(e) => CopyStatus::Missing(e.to_string()),
        }
    }
}

/// Forget what the workspace looked like, before a snapshot restore replaces its
/// files on purpose. The next check then only saves.
pub fn start_over(workspace: &Path) -> std::io::Result<()> {
    let Some(home) = Folder::open(workspace, HISTORY_SUBPATH)? else {
        return Ok(());
    };
    for name in [SAVED_MAIN, LIST, SAVED_AT] {
        if home.entry(name)?.is_some() {
            home.remove_file(name)?;
        }
    }
    for name in [UPLOADS, SETTINGS] {
        match std::fs::remove_dir_all(workspace.join(HISTORY_SUBPATH).join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}
