//! Which commands run, and the checks around them.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use uuid::Uuid;

use super::{lock, CopyStatus, HistoryCopy};
use crate::core::repository_lock::MainLocks;

/// The threads that ran a command since the workspace was last found whole.
/// `None` stands for a command that belongs to no thread.
#[derive(Default)]
pub(super) struct Commands {
    running: HashMap<Option<Uuid>, usize>,
    suspects: HashSet<Option<Uuid>>,
}

impl Commands {
    fn started(&mut self, thread: Option<Uuid>) {
        *self.running.entry(thread).or_default() += 1;
        self.suspects.insert(thread);
    }

    fn ended(&mut self, thread: Option<Uuid>) {
        if let Some(count) = self.running.get_mut(&thread) {
            *count -= 1;
            if *count == 0 {
                self.running.remove(&thread);
            }
        }
    }

    pub(super) fn found_clean(&mut self) {
        self.suspects = self.running.keys().copied().collect();
    }

    pub(super) fn only_suspect(&self) -> Option<Uuid> {
        let mut suspects = self.suspects.iter();
        match (suspects.next(), suspects.next()) {
            (Some(only), None) => *only,
            _ => None,
        }
    }
}

/// Whether the history copy was brought up to date.
#[must_use = "a command that runs after a missed save must say so"]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistorySave {
    Done,
    /// The workspace could not be trusted, or the save failed or ran out of time.
    Incomplete,
    /// Another holder kept the repo lock for too long.
    LockBusy,
}

/// A command that may write to the workspace. Dropping this ends it, and the
/// workspace is then checked and saved.
#[must_use = "hold it until the command and its child processes ended"]
pub struct CommandWatch(Option<Watched>);

struct Watched {
    locks: &'static MainLocks,
    copy: Arc<HistoryCopy>,
    thread: Option<Uuid>,
}

impl CommandWatch {
    /// A command that nothing needs to watch, such as a read-only review.
    pub fn none() -> Self {
        Self(None)
    }
}

impl Drop for CommandWatch {
    fn drop(&mut self) {
        if let Some(watched) = self.0.take() {
            lock(&watched.copy.commands).ended(watched.thread);
            watched.locks.save_history_soon();
        }
    }
}

const BETWEEN_TURNS: Duration = Duration::from_secs(2);
const SAVE_SOON_WAIT: Duration = Duration::from_secs(60);

impl MainLocks {
    /// Name `thread` as running a command, until the result is dropped.
    pub fn watch_command(&'static self, thread: Option<Uuid>) -> CommandWatch {
        CommandWatch(self.history().map(|copy| {
            lock(&copy.commands).started(thread);
            Watched {
                locks: self,
                copy: copy.clone(),
                thread,
            }
        }))
    }

    /// Check the workspace and bring its history copy up to date.
    pub async fn save_history(&self, wait: Duration) -> HistorySave {
        let Some(copy) = self.history().cloned() else {
            return HistorySave::Done;
        };
        let Some(held) = self.lock_repo_with_timeout(wait).await else {
            return HistorySave::LockBusy;
        };
        // INVARIANT: The blocking task owns the lock, so a caller that stops
        // waiting never lets a writer in beside the save.
        let saved = tokio::task::spawn_blocking(move || {
            held.workspace_is_trusted() && copy.save(super::SAVE_LIMIT)
        });
        match saved.await {
            Ok(true) => HistorySave::Done,
            Ok(false) => HistorySave::Incomplete,
            Err(e) => {
                crate::log_legacy!("[HistoryCopy] the save stopped: {e}");
                HistorySave::Incomplete
            }
        }
    }

    /// Save until the copy is complete. The first save of a large workspace
    /// takes several turns, and the lock is free between them.
    pub async fn complete_history(&self) {
        let Some(copy) = self.history().cloned() else {
            return;
        };
        loop {
            let held = self.lock_repo_named("history_copy:complete").await;
            let saving = copy.clone();
            let turn = tokio::task::spawn_blocking(move || {
                let complete = held.workspace_is_trusted() && saving.save(super::SAVE_LIMIT);
                drop(held);
                complete || matches!(saving.status(), CopyStatus::Missing(_))
            });
            match turn.await {
                Ok(false) => tokio::time::sleep(BETWEEN_TURNS).await,
                Ok(true) => return,
                Err(e) => {
                    crate::log_legacy!("[HistoryCopy] the first save stopped: {e}");
                    return;
                }
            }
        }
    }

    /// [`Self::save_history`] beside the caller. One save that waits its turn
    /// covers every request made before it starts.
    pub fn save_history_soon(&'static self) {
        let Some(copy) = self.history().cloned() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if copy.save_waits.swap(true, Ordering::SeqCst) {
            return;
        }
        runtime.spawn(async move {
            let held = self.lock_repo_with_timeout(SAVE_SOON_WAIT).await;
            copy.save_waits.store(false, Ordering::SeqCst);
            let Some(held) = held else {
                crate::log_legacy!("[HistoryCopy] no save: the repository stayed locked");
                return;
            };
            let _ = tokio::task::spawn_blocking(move || {
                if held.workspace_is_trusted() {
                    copy.save(super::SAVE_LIMIT);
                }
            })
            .await;
        });
    }
}
