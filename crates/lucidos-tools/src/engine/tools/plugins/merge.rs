use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::core::plugins::PlannedFile;
use crate::core::DATA_DIR;
use crate::engine::git_ops::WorkspaceRepoLock;
use crate::engine::pending_plugins::{
    hash_on_disk, LocalChange, LocalChangeOutcome, ResolvedChange, StagedContent, UpdatePlan,
};
use crate::triggers::definition::TriggerDefinition;

use super::containment::inside_data;
use super::registry::{modification_status_for, LiveTrigger, PluginBaseline};

const MAX_MERGE_BYTES: usize = 1024 * 1024;

pub(crate) const SAVED_CHANGES_ROOT: &str = "artifacts/plugin-local-changes";

/// The folder one update saves the user's discarded edits into.
///
/// INVARIANT: The folder is new, so an update never writes over an earlier
/// save. `paths` holds every file in it, `data/`-relative.
pub(crate) struct SavedCopies {
    data_dir: PathBuf,
    plugin_id: String,
    version: String,
    dir: String,
    paths: Vec<String>,
}

impl SavedCopies {
    pub(super) fn new(data_dir: &Path, plugin_id: &str, version: &str) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            plugin_id: plugin_id.to_string(),
            version: version.to_string(),
            dir: free_save_dir(data_dir, plugin_id, version),
            paths: Vec::new(),
        }
    }

    pub(super) fn paths(&self) -> &[String] {
        &self.paths
    }

    /// Copies the live file. A second save of one file keeps the newer copy,
    /// and drops a patch that described the older one.
    pub(super) fn save(&mut self, rel: &str, patch: Option<&str>) -> Result<(), String> {
        let copy = format!("{}/{}", self.dir, rel);
        let live = inside_data(&self.data_dir, rel)?;
        super::copy_atomic(&live, &inside_data(&self.data_dir, &copy)?)?;
        self.record(&copy);

        let patch_path = format!("{copy}.patch");
        match patch {
            Some(text) => self.write(&patch_path, text)?,
            None if self.paths.contains(&patch_path) => {
                std::fs::remove_file(self.data_dir.join(&patch_path))
                    .map_err(|e| format!("remove {patch_path}: {e}"))?;
                self.paths.retain(|path| *path != patch_path);
            }
            None => {}
        }

        let readme = format!("{}/README.md", self.dir);
        if !self.paths.contains(&readme) {
            let text = saved_changes_readme(&self.plugin_id, &self.version, &self.dir);
            self.write(&readme, &text)?;
        }
        Ok(())
    }

    fn write(&mut self, rel: &str, text: &str) -> Result<(), String> {
        super::write_atomic(text.as_bytes(), &self.data_dir.join(rel))?;
        self.record(rel);
        Ok(())
    }

    fn record(&mut self, rel: &str) {
        if !self.paths.iter().any(|path| path == rel) {
            self.paths.push(rel.to_string());
        }
    }
}

pub(crate) fn save_discarded(
    _held: &WorkspaceRepoLock,
    workspace_path: &Path,
    plugin_id: &str,
    version: &str,
    resolved: &[ResolvedChange<'_>],
) -> Result<SavedCopies, String> {
    let mut saved = SavedCopies::new(&workspace_path.join(DATA_DIR), plugin_id, version);
    for change in resolved {
        if let Some(patch) = change.to_save_aside() {
            saved.save(change.data_relative(), patch)?;
        }
    }
    Ok(saved)
}

pub(crate) fn free_save_dir(data_dir: &Path, plugin_id: &str, version: &str) -> String {
    let base = format!("{}/{}/v{}", SAVED_CHANGES_ROOT, plugin_id, version);
    if !data_dir.join(&base).exists() {
        return base;
    }
    (2u32..)
        .map(|n| format!("{}-{}", base, n))
        .find(|candidate| !data_dir.join(candidate).exists())
        .unwrap_or(base)
}

fn saved_changes_readme(plugin_id: &str, version: &str, dir: &str) -> String {
    format!(
        "# Local changes to {plugin_id}, kept from the update to v{version}\n\
         \n\
         Updating the {plugin_id} plugin could not keep these edits, so Lucidos \
         saved them here instead of losing them. A file the new version no \
         longer ships was removed from where it lived, and its copy is here.\n\
         \n\
         Each file here is your version exactly as it stood. Where Lucidos could \
         work one out, a matching `.patch` is the same edit as a diff against the \
         version you had installed.\n\
         \n\
         To re-apply one by hand, from the workspace root:\n\
         \n\
         ```\n\
         git apply data/{dir}/<path>.patch\n\
         ```\n\
         \n\
         If the new version moved that code too far for the patch to land, \
         copy the edit across from the whole-file copy instead.\n\
         \n\
         Editing a `trigger.toml` has no effect. For a trigger, read the saved \
         copy and make the change in the trigger itself.\n\
         \n\
         Nothing here is read by the plugin. Delete the folder once you are \
         done with it.\n",
        plugin_id = plugin_id,
        version = version,
        dir = dir,
    )
}

pub(crate) fn local_patch(workspace_path: &Path, commit: &str, files: &[String]) -> Option<String> {
    let status = modification_status_for(workspace_path, commit, files);
    if !status.modified {
        return None;
    }
    let repo = git2::Repository::open(workspace_path).ok()?;
    let tree = install_tree(&repo, commit)?;
    let data_dir = workspace_path.join(DATA_DIR);

    let mut out = String::new();
    for rel in &status.modified_paths {
        let Some(ours) = read_mergeable(&data_dir.join(rel)) else {
            continue;
        };
        if !is_mergeable_text(&ours) {
            continue;
        }
        let base = blob_at(&repo, &tree, rel);
        if base.as_deref().is_some_and(|b| !is_mergeable_text(b)) {
            continue;
        }
        if let Some(diff) = unified_diff(rel, base.as_deref(), &ours) {
            out.push_str(&diff);
        }
    }
    (!out.is_empty()).then_some(out)
}

struct OpenedBaseline<'r> {
    repo: &'r git2::Repository,
    tree: git2::Tree<'r>,
    modified: BTreeSet<String>,
}

pub(crate) fn watch_planned(workspace_path: &Path, planned: &[PlannedFile]) -> UpdatePlan {
    let data_dir = workspace_path.join(DATA_DIR);
    let watched = planned
        .iter()
        .map(|pf| watch(&data_dir, &pf.data_relative))
        .collect();
    UpdatePlan {
        watched,
        ..Default::default()
    }
}

fn watch(data_dir: &Path, data_relative: &str) -> (String, StagedContent) {
    let live = data_dir.join(data_relative);
    let staged = if super::plugin_trigger_slug(data_relative).is_some() {
        StagedContent::of_trigger(&live)
    } else {
        StagedContent::of_file(&live)
    };
    (data_relative.to_string(), staged)
}

pub(crate) fn plan_update(
    workspace_path: &Path,
    plugin_id: &str,
    baseline: &PluginBaseline,
    planned: &[PlannedFile],
    recorded_by_others: &BTreeSet<&str>,
) -> UpdatePlan {
    // INVARIANT: Taken before anything is judged. An edit landing during the
    // planning below then reads as drift instead of slipping through.
    let mut plan = watch_planned(workspace_path, planned);
    let repo = git2::Repository::open(workspace_path).ok();
    let opened = baseline
        .commit
        .as_deref()
        .zip(repo.as_ref())
        .and_then(|(commit, repo)| {
            let tree = install_tree(repo, commit)?;
            let status = modification_status_for(workspace_path, commit, &baseline.files);
            Some(OpenedBaseline {
                repo,
                tree,
                modified: status.modified_paths.into_iter().collect(),
            })
        });

    let data_dir = workspace_path.join(DATA_DIR);
    let recorded = &baseline.files;
    plan_shipped(&data_dir, opened.as_ref(), recorded, planned, &mut plan);
    plan_shipped_triggers(&data_dir, plugin_id, baseline, planned, &mut plan);
    plan_dropped(
        &data_dir,
        opened.as_ref(),
        recorded,
        planned,
        recorded_by_others,
        &mut plan,
    );
    plan_dropped_triggers(&data_dir, plugin_id, baseline, planned, &mut plan);
    plan
}

/// INVARIANT: A file is overwritten without a saved copy in two cases only. The
/// install commit proves it is as shipped, or it already equals the new version.
fn plan_shipped(
    data_dir: &Path,
    baseline: Option<&OpenedBaseline<'_>>,
    recorded: &[String],
    planned: &[PlannedFile],
    plan: &mut UpdatePlan,
) {
    for pf in planned {
        let rel = &pf.data_relative;
        if super::plugin_trigger_slug(rel).is_some() {
            continue;
        }
        let edited = baseline.filter(|b| b.modified.contains(rel));
        let as_shipped = edited.is_none()
            && recorded.contains(rel)
            && baseline.is_some_and(|b| oid_at(&b.tree, rel).is_some());
        if as_shipped {
            continue;
        }
        let live = data_dir.join(rel);
        let ours = read_mergeable(&live);
        // INVARIANT: The oid names the bytes the merge reads, so a change
        // between hashing and reading cannot slip past the drift check.
        let ours_oid = match &ours {
            Some(bytes) => oid_of(bytes),
            None => hash_on_disk(&live),
        };
        if ours_oid.is_none() && edited.is_none() {
            continue;
        }
        if ours_oid.is_some() && ours_oid == hash_on_disk(&pf.source) {
            continue;
        }

        let (outcome, merged, patch) = match edited {
            Some(b) => {
                let base = blob_at(b.repo, &b.tree, rel);
                let theirs = read_mergeable(&pf.source);
                let (outcome, merged) = classify(
                    b.repo,
                    pf,
                    base.as_deref(),
                    ours.as_deref(),
                    theirs.as_deref(),
                    ours_oid.is_some(),
                );
                (
                    outcome,
                    merged,
                    patch_of(rel, base.as_deref(), ours.as_deref()),
                )
            }
            None => (LocalChangeOutcome::Replaced, None, None),
        };
        // INVARIANT: The outcome is judged on this read. A copy that changed
        // since `watch_planned` and changed back must still refuse.
        plan.watched
            .push((rel.clone(), StagedContent::File(ours_oid)));
        plan.changes.push(LocalChange {
            data_relative: rel.clone(),
            outcome,
            merged,
            patch,
            ours_oid,
        });
    }
}

fn plan_shipped_triggers(
    data_dir: &Path,
    plugin_id: &str,
    baseline: &PluginBaseline,
    planned: &[PlannedFile],
    plan: &mut UpdatePlan,
) {
    for pf in planned {
        let rel = &pf.data_relative;
        if super::plugin_trigger_slug(rel).is_none() {
            continue;
        }
        let bytes = std::fs::read(data_dir.join(rel)).ok();
        let ours_oid = bytes.as_deref().and_then(oid_of);
        let (outcome, judged) = match LiveTrigger::parse(bytes.as_deref(), plugin_id) {
            LiveTrigger::NotThePlugins => continue,
            LiveTrigger::Missing if !baseline.files.contains(rel) => continue,
            LiveTrigger::Missing => (LocalChangeOutcome::Restored, StagedContent::File(None)),
            LiveTrigger::Unreadable => {
                (LocalChangeOutcome::Replaced, StagedContent::File(ours_oid))
            }
            LiveTrigger::ThePlugins(now) => {
                let ours = now.shipped_part();
                let new_version = std::fs::read_to_string(&pf.source)
                    .ok()
                    .and_then(|text| TriggerDefinition::from_toml(&text).ok())
                    .and_then(|shipped| shipped.as_registered(plugin_id));
                let nothing_lost = [baseline.triggers.get(rel), new_version.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|known| known.shipped_part() == ours);
                if nothing_lost {
                    continue;
                }
                (
                    LocalChangeOutcome::Replaced,
                    StagedContent::Trigger(Box::new(ours)),
                )
            }
        };
        plan.watched.push((rel.clone(), judged));
        plan.changes.push(LocalChange {
            data_relative: rel.clone(),
            outcome,
            merged: None,
            patch: trigger_patch(rel, baseline, bytes.as_deref()),
            ours_oid,
        });
    }
}

fn plan_dropped(
    data_dir: &Path,
    baseline: Option<&OpenedBaseline<'_>>,
    recorded: &[String],
    planned: &[PlannedFile],
    recorded_by_others: &BTreeSet<&str>,
    plan: &mut UpdatePlan,
) {
    let shipped: BTreeSet<String> = planned
        .iter()
        .map(|pf| pf.data_relative.to_lowercase())
        .collect();
    let dropped = recorded.iter().filter(|rel| {
        !shipped.contains(&rel.to_lowercase())
            && !recorded_by_others.contains(rel.as_str())
            && super::update_may_remove(rel)
    });
    for rel in dropped {
        let live = data_dir.join(rel);
        let Some(ours_oid) = hash_on_disk(&live) else {
            continue;
        };
        plan.watched
            .push((rel.clone(), StagedContent::File(Some(ours_oid))));
        if baseline.is_some_and(|b| oid_at(&b.tree, rel) == Some(ours_oid)) {
            plan.removals.push(rel.clone());
            continue;
        }
        let patch = baseline.and_then(|b| {
            let base = blob_at(b.repo, &b.tree, rel);
            patch_of(rel, base.as_deref(), read_mergeable(&live).as_deref())
        });
        plan.changes.push(LocalChange {
            data_relative: rel.clone(),
            outcome: LocalChangeOutcome::Removed,
            merged: None,
            patch,
            ours_oid: Some(ours_oid),
        });
    }
}

/// INVARIANT: The trigger resync deletes every trigger of this plugin the new
/// version does not declare. Each one is listed here, wherever it now lives.
///
/// They are watched by exact bytes, so any later edit refuses the confirm.
fn plan_dropped_triggers(
    data_dir: &Path,
    plugin_id: &str,
    baseline: &PluginBaseline,
    planned: &[PlannedFile],
    plan: &mut UpdatePlan,
) {
    for rel in trigger_paths_on_disk(data_dir) {
        if planned.iter().any(|pf| pf.data_relative == rel) {
            continue;
        }
        let bytes = std::fs::read(data_dir.join(&rel)).ok();
        let as_shipped = match LiveTrigger::parse(bytes.as_deref(), plugin_id) {
            LiveTrigger::ThePlugins(now) => baseline.triggers.get(&rel) == Some(&*now),
            LiveTrigger::Unreadable if baseline.files.contains(&rel) => false,
            _ => continue,
        };
        let ours_oid = bytes.as_deref().and_then(oid_of);
        plan.watched
            .push((rel.clone(), StagedContent::File(ours_oid)));
        if as_shipped {
            plan.removals.push(rel);
            continue;
        }
        plan.changes.push(LocalChange {
            patch: trigger_patch(&rel, baseline, bytes.as_deref()),
            data_relative: rel,
            outcome: LocalChangeOutcome::Removed,
            merged: None,
            ours_oid,
        });
    }
}

fn trigger_paths_on_disk(data_dir: &Path) -> BTreeSet<String> {
    let Ok(entries) = std::fs::read_dir(data_dir.join("triggers")) else {
        return BTreeSet::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .map(|slug| super::plugin_trigger_path(&slug))
        .filter(|rel| data_dir.join(rel).is_file())
        .collect()
}

fn trigger_patch(rel: &str, baseline: &PluginBaseline, ours: Option<&[u8]>) -> Option<String> {
    let shipped = baseline.triggers.get(rel)?.to_toml().ok()?;
    patch_of(rel, Some(shipped.as_bytes()), ours)
}

fn oid_of(bytes: &[u8]) -> Option<git2::Oid> {
    git2::Oid::hash_object(git2::ObjectType::Blob, bytes).ok()
}

fn install_tree<'r>(repo: &'r git2::Repository, commit: &str) -> Option<git2::Tree<'r>> {
    repo.revparse_single(commit)
        .and_then(|obj| obj.peel_to_commit())
        .and_then(|c| c.tree())
        .ok()
}

fn oid_at(tree: &git2::Tree<'_>, data_relative: &str) -> Option<git2::Oid> {
    tree.get_path(Path::new(&format!("{}/{}", DATA_DIR, data_relative)))
        .ok()
        .map(|entry| entry.id())
}

fn blob_at(repo: &git2::Repository, tree: &git2::Tree<'_>, data_relative: &str) -> Option<Vec<u8>> {
    oid_at(tree, data_relative)
        .and_then(|id| repo.find_blob(id).ok())
        .map(|blob| blob.content().to_vec())
}

fn patch_of(data_relative: &str, base: Option<&[u8]>, ours: Option<&[u8]>) -> Option<String> {
    ours.filter(|o| diffable(o, base))
        .and_then(|o| unified_diff(data_relative, base, o))
}

fn classify(
    repo: &git2::Repository,
    pf: &PlannedFile,
    base: Option<&[u8]>,
    ours: Option<&[u8]>,
    theirs: Option<&[u8]>,
    live_exists: bool,
) -> (LocalChangeOutcome, Option<Vec<u8>>) {
    if !live_exists {
        return (LocalChangeOutcome::Restored, None);
    }
    let (Some(ours), Some(theirs)) = (ours, theirs) else {
        return (LocalChangeOutcome::Replaced, None);
    };
    if [Some(ours), Some(theirs), base]
        .iter()
        .flatten()
        .any(|side| !is_mergeable_text(side))
    {
        return (LocalChangeOutcome::Replaced, None);
    }

    let empty: &[u8] = b"";
    let Ok(ids) = [base.unwrap_or(empty), ours, theirs]
        .iter()
        .map(|side| repo.blob(side))
        .collect::<Result<Vec<_>, _>>()
    else {
        return (LocalChangeOutcome::Replaced, None);
    };

    let entries: Vec<git2::IndexEntry> = ids
        .iter()
        .map(|id| crate::core::blob_index_entry(&pf.data_relative, *id, 0o100644))
        .collect();
    let mut opts = git2::MergeFileOptions::new();
    opts.style_standard(true);
    match repo.merge_file_from_index(&entries[0], &entries[1], &entries[2], Some(&mut opts)) {
        Ok(result) if result.is_automergeable() => {
            (LocalChangeOutcome::Merged, Some(result.content().to_vec()))
        }
        Ok(_) => (LocalChangeOutcome::Conflict, None),
        Err(e) => {
            log_legacy!(@Plugins, "merge {} failed, replacing instead: {}", pf.data_relative, e);
            (LocalChangeOutcome::Replaced, None)
        }
    }
}

fn is_mergeable_text(bytes: &[u8]) -> bool {
    bytes.len() <= MAX_MERGE_BYTES && !bytes.contains(&0)
}

fn diffable(ours: &[u8], base: Option<&[u8]>) -> bool {
    is_mergeable_text(ours) && base.is_none_or(is_mergeable_text)
}

/// INVARIANT: Read a file only when it is small enough to be worth merging.
///
/// The size is checked by `metadata` first, so an oversized file is never read
/// into memory at all. That matters because the caller runs over paths the user
/// may have replaced with anything, including a large binary asset.
fn read_mergeable(path: &Path) -> Option<Vec<u8>> {
    if std::fs::metadata(path).ok()?.len() > MAX_MERGE_BYTES as u64 {
        return None;
    }
    std::fs::read(path).ok()
}

fn unified_diff(data_relative: &str, base: Option<&[u8]>, ours: &[u8]) -> Option<String> {
    let repo_relative = format!("{}/{}", DATA_DIR, data_relative);
    let path = Path::new(&repo_relative);
    let mut patch =
        git2::Patch::from_buffers(base.unwrap_or(b""), Some(path), ours, Some(path), None).ok()?;
    let buf = patch.to_buf().ok()?;
    buf.as_str().map(str::to_string)
}

#[cfg(test)]
#[path = "../plugins_tests/merge.rs"]
mod tests;
