//! Giving disk space back: links to objects that Git itself threw away.
//!
//! INVARIANT: An old link goes only after Git proved that the live repository
//! holds everything the copy lists. Every file that the proof relied on must be
//! in the copy too, and unchanged since. The proof takes minutes, so it runs without the repo lock.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::NaiveDateTime;

use super::folder::Folder;
use super::repair::REPLACED_NAME_FORMAT;
use super::save::{is_loose_folder, is_loose_object, is_pack_file, WORKTREE_RECORDS};
use super::{lock, older_than_days, Failure, HistoryCopy, OBJECTS, REPLACED, SAVE_LIMIT, SETTINGS};
use crate::core::git::git_cmd_kill_on_timeout_with;
use crate::core::repository_lock::MainLocks;
use crate::paths::HISTORY_SUBPATH;

const PROOF_LIMIT: Duration = Duration::from_secs(20 * 60);
const KEEP_REPLACED_DAYS: i64 = 30;

type Objects = HashSet<PathBuf>;

/// What a proof is about, read under the repo lock.
struct Claim {
    tips: Vec<String>,
    /// What the live repository has. The copy has all of it too.
    live: Objects,
    packs: Objects,
    old: Vec<PathBuf>,
}

fn objects_in(objects: Option<Folder>) -> std::io::Result<Objects> {
    let mut found = Objects::new();
    let Some(objects) = objects else {
        return Ok(found);
    };
    for name in objects.names()? {
        let wanted: fn(&OsStr) -> bool = match () {
            () if is_loose_folder(&name) => is_loose_object,
            () if name == "pack" => is_pack_file,
            () => continue,
        };
        if let Some(folder) = objects.child(&name)? {
            let files = folder.names()?.into_iter().filter(|file| wanted(file));
            found.extend(files.map(|file| Path::new(&name).join(file)));
        }
    }
    Ok(found)
}

fn packs_of(objects: &Objects) -> Objects {
    let packs = objects.iter().filter(|file| file.starts_with("pack"));
    packs.cloned().collect()
}

impl HistoryCopy {
    fn live_objects(&self) -> std::io::Result<Objects> {
        objects_in(Folder::open(&self.workspace, ".git/objects")?)
    }

    fn claim(&self) -> Result<Option<Claim>, Failure> {
        let mut memory = lock(&self.memory);
        let Some(list) = self.load_list(&mut memory)?.cloned() else {
            return Ok(None);
        };
        let live = self.live_objects()?;
        let copied = objects_in(self.home()?.child(OBJECTS)?)?;
        let old: Vec<PathBuf> = copied.difference(&live).cloned().collect();
        if old.is_empty() || !live.is_subset(&copied) {
            return Ok(None);
        }
        let mut tips: Vec<String> = vec![list.main, list.head.trim().to_string()];
        tips.extend(list.refs.into_values().map(|saved| saved.value));
        tips.extend(list.old_mains.into_iter().map(|old| old.commit));
        tips.extend(self.worktree_heads()?);
        tips.retain(|tip| !tip.starts_with("ref: "));
        tips.sort();
        tips.dedup();
        Ok(Some(Claim {
            tips,
            packs: packs_of(&live),
            live,
            old,
        }))
    }

    /// A worktree can stand on a commit that no branch names.
    fn worktree_heads(&self) -> Result<Vec<String>, Failure> {
        let mut heads = Vec::new();
        let Some(settings) = self.home()?.child(SETTINGS)? else {
            return Ok(heads);
        };
        let Some(records) = settings.child(WORKTREE_RECORDS)? else {
            return Ok(heads);
        };
        for name in records.names()? {
            if let Some(record) = records.child(&name)? {
                if let Some(head) = record.read("HEAD")? {
                    heads.push(String::from_utf8(head)?.trim().to_string());
                }
            }
        }
        Ok(heads)
    }

    async fn live_holds(&self, tips: &[String]) -> Result<bool, Failure> {
        // Many tips would not fit on one command line.
        for some in tips.chunks(500) {
            let mut args = vec!["--no-replace-objects", "rev-list", "--objects", "--quiet"];
            args.extend(some.iter().map(String::as_str));
            let proof = git_cmd_kill_on_timeout_with(&args, &self.workspace, PROOF_LIMIT).await?;
            if !proof.status.success() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn drop_old_links(&self, claim: &Claim) -> Result<usize, Failure> {
        let _memory = lock(&self.memory);
        let live = self.live_objects()?;
        if !claim.live.is_subset(&live) || packs_of(&live) != claim.packs {
            return Ok(0);
        }
        let Some(objects) = self.home()?.child(OBJECTS)? else {
            return Ok(0);
        };
        let mut dropped = 0;
        for file in claim.old.iter().filter(|file| !live.contains(*file)) {
            if let (Some(folder), Some(name)) = (file.parent(), file.file_name()) {
                if let Some(folder) = objects.child(folder)? {
                    folder.remove_file(name)?;
                    dropped += 1;
                }
            }
        }
        Ok(dropped)
    }

    /// Delete the wiped `.git` folders that a repair moved aside long ago.
    fn drop_old_replaced(&self) -> Result<(), Failure> {
        let Some(replaced) = self.home()?.child(REPLACED)? else {
            return Ok(());
        };
        for name in replaced.names()? {
            let Some(stamp) = name.to_str().and_then(|name| name.split('-').next()) else {
                continue;
            };
            let Ok(since) = NaiveDateTime::parse_from_str(stamp, REPLACED_NAME_FORMAT) else {
                continue;
            };
            if older_than_days(since.and_utc(), KEEP_REPLACED_DAYS) {
                let folder = self.workspace.join(HISTORY_SUBPATH).join(REPLACED);
                std::fs::remove_dir_all(folder.join(name))?;
            }
        }
        Ok(())
    }
}

impl MainLocks {
    /// Drop what the history copy no longer needs.
    pub async fn prune_history(&self) {
        match self.try_prune_history().await {
            Ok(0) => {}
            Ok(dropped) => crate::log_legacy!("[HistoryCopy] dropped {dropped} old links"),
            Err(e) => crate::log_legacy!("[HistoryCopy] could not drop old links: {e}"),
        }
    }

    pub(super) async fn try_prune_history(&self) -> Result<usize, Failure> {
        let Some(copy) = self.history().cloned() else {
            return Ok(0);
        };
        let held = self.lock_repo_named("history_copy:prune").await;
        if !held.workspace_is_trusted() {
            return Ok(0);
        }
        let reading = copy.clone();
        let claim = tokio::task::spawn_blocking(move || {
            let _held = held;
            reading.drop_old_replaced()?;
            // Git may have packed its objects anew since the last save.
            match reading.save(SAVE_LIMIT) {
                true => reading.claim(),
                false => Ok(None),
            }
        });
        let Some(claim) = claim.await?? else {
            return Ok(0);
        };
        if !copy.live_holds(&claim.tips).await? {
            crate::log_legacy!("[HistoryCopy] old links stay: Git no longer has all they hold");
            return Ok(0);
        }
        let held = self.lock_repo_named("history_copy:prune").await;
        if !held.workspace_is_trusted() {
            return Ok(0);
        }
        tokio::task::spawn_blocking(move || {
            let _held = held;
            copy.drop_old_links(&claim)
        })
        .await?
    }
}
