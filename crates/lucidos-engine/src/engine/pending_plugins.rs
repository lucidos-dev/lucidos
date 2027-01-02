use std::path::{Path, PathBuf};

use crate::core::{plugins::PluginManifest, DATA_DIR};
use crate::triggers::definition::TriggerDefinition;

pub struct PendingUninstall {
    pub plugin_id: String,
    pub plugin_version: String,
    pub plugin_name: String,
    pub hooks: Vec<PluginHook>,
    pub files_present: Vec<String>,
    pub files_missing: Vec<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

pub struct PendingInstall {
    pub staging: tempfile::TempDir,
    pub plugin_root: PathBuf,
    pub source_type: SourceType,
    pub source_string: String,
    pub plugin_id: String,
    pub plugin_version: String,
    pub plugin_name: String,
    pub setup: StagedSetup,
    pub hooks: Vec<PluginHook>,
    pub prior_hooks: Vec<PluginHook>,
    pub plan: UpdatePlan,
    pub recorded_files: Option<RecordedFiles>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginHook {
    pub slug: String,
    pub name: String,
    pub event_type: String,
    pub content_hash: String,
}

pub type RecordedFiles = std::collections::BTreeMap<String, Vec<String>>;

pub type PendingInstallsMap = std::sync::Mutex<std::collections::HashMap<String, PendingInstall>>;

pub type PendingUninstallsMap =
    std::sync::Mutex<std::collections::HashMap<String, PendingUninstall>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedSetup {
    pub text: Option<String>,
    pub revision: u64,
    pub reason: Option<String>,
}

/// INVARIANT: How a successfully-fetched plugin was obtained. Serialized into
/// `PluginInstalled.source_type` via `as_str()` -- the wire format is
/// `"git"` or `"archive"` and downstream consumers (events table,
/// future projections) match on those literals.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SourceType {
    Git,
    Archive,
}

impl SourceType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Archive => "archive",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalChangeOutcome {
    Merged,
    /// INVARIANT: Both sides changed the same region. Upstream wins on disk and the user's
    /// version is saved aside. These files are LLM context, so conflict markers
    /// would become an instruction the engine acts on.
    Conflict,
    /// INVARIANT: Not mergeable: an edited trigger, a binary, an oversized file, or a file
    /// that cannot be shown to be as shipped. Upstream wins on disk and the user's version is saved
    /// aside, so `Replaced` always implies a saved copy exists.
    Replaced,
    Restored,
    Removed,
}

impl LocalChangeOutcome {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Merged => "merged",
            Self::Conflict => "conflict",
            Self::Replaced => "replaced",
            Self::Restored => "restored",
            Self::Removed => "removed",
        }
    }

    fn discards_local_work(self) -> bool {
        matches!(self, Self::Conflict | Self::Replaced | Self::Removed)
    }
}

pub struct LocalChange {
    pub data_relative: String,
    pub outcome: LocalChangeOutcome,
    pub merged: Option<Vec<u8>>,
    /// INVARIANT: A unified diff from the install commit to the user's copy, saving a
    /// discarded edit as something re-appliable rather than a whole file alone.
    /// Generated for every change, since the user may still switch the panel's
    /// keep control off and discard one that would have merged. `None` for
    /// content no diff can express, such as a binary or an oversized file.
    pub patch: Option<String>,
    /// INVARIANT: The user's copy as it hashed when the plan was made, streamed off disk.
    /// `None` when they had deleted the file, so there is nothing to save aside.
    pub ours_oid: Option<git2::Oid>,
}

#[derive(Default)]
pub struct UpdatePlan {
    pub changes: Vec<LocalChange>,
    pub removals: Vec<String>,
    /// INVARIANT: Every path the confirm writes or removes, as it stood at staging.
    /// The user can edit any of them while the panel is open, listed or not.
    pub watched: Vec<(String, StagedContent)>,
}

pub enum StagedContent {
    /// `None` when no file was there.
    File(Option<git2::Oid>),
    Trigger(Box<TriggerDefinition>),
}

impl StagedContent {
    pub fn of_file(path: &Path) -> Self {
        Self::File(hash_on_disk(path))
    }

    /// INVARIANT: The engine rewrites a trigger projection on its own, so its
    /// bytes prove nothing. A file that does not parse is compared as bytes.
    pub fn of_trigger(path: &Path) -> Self {
        match replaceable_definition(path) {
            Some(definition) => Self::Trigger(Box::new(definition)),
            None => Self::of_file(path),
        }
    }

    fn is_still_at(&self, path: &Path) -> bool {
        match self {
            Self::File(staged) => hash_on_disk(path) == *staged,
            Self::Trigger(staged) => {
                replaceable_definition(path).is_some_and(|now| now == **staged)
            }
        }
    }
}

fn replaceable_definition(path: &Path) -> Option<TriggerDefinition> {
    let text = std::fs::read_to_string(path).ok()?;
    let definition = TriggerDefinition::from_toml(&text).ok()?;
    Some(definition.shipped_part())
}

pub fn normalize_setup(setup: Option<&str>) -> Option<String> {
    setup
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

impl StagedSetup {
    pub fn from_manifest(manifest: &PluginManifest) -> Self {
        Self {
            text: normalize_setup(manifest.setup.as_deref()),
            revision: manifest.setup_revision,
            reason: manifest.setup_reason.clone(),
        }
    }
}

impl UpdatePlan {
    pub fn removes(&self) -> Vec<String> {
        let mut paths: Vec<String> = self
            .removals
            .iter()
            .cloned()
            .chain(
                self.changes
                    .iter()
                    .filter(|c| c.outcome == LocalChangeOutcome::Removed)
                    .map(|c| c.data_relative.clone()),
            )
            .collect();
        paths.sort();
        paths
    }

    /// Whether a confirm may save an edit aside, whichever way the panel's keep
    /// control is set.
    pub fn may_save_copies(&self) -> bool {
        self.changes.iter().any(|c| c.ours_oid.is_some())
    }

    pub fn preview_json(&self) -> serde_json::Value {
        serde_json::Value::Array(
            self.changes
                .iter()
                .map(|c| {
                    serde_json::json!({
                        "path": c.data_relative,
                        "outcome": c.outcome.as_str(),
                    })
                })
                .collect(),
        )
    }

    /// INVARIANT: The first watched path that changed after the panel was reviewed.
    /// The confirm then refuses. Nothing is overwritten or deleted on a
    /// judgment the user did not see.
    pub fn detect_drift(&self, workspace_path: &Path) -> Option<String> {
        let data_dir = workspace_path.join(DATA_DIR);
        self.watched
            .iter()
            .find(|(path, staged)| !staged.is_still_at(&data_dir.join(path)))
            .map(|(path, _)| path.clone())
    }

    /// Whether one path still holds what the panel was reviewed against.
    pub fn is_as_reviewed(&self, workspace_path: &Path, data_relative: &str) -> bool {
        let live = workspace_path.join(DATA_DIR).join(data_relative);
        self.watched
            .iter()
            .filter(|(path, _)| path == data_relative)
            .all(|(_, staged)| staged.is_still_at(&live))
    }

    pub fn resolve(&self, keep_local_changes: bool) -> Vec<ResolvedChange<'_>> {
        self.changes
            .iter()
            .map(|c| ResolvedChange {
                change: c,
                outcome: match (keep_local_changes, c.outcome) {
                    (true, outcome) => outcome,
                    (
                        false,
                        outcome @ (LocalChangeOutcome::Restored | LocalChangeOutcome::Removed),
                    ) => outcome,
                    (false, _) => LocalChangeOutcome::Replaced,
                },
            })
            .collect()
    }
}

pub struct ResolvedChange<'a> {
    change: &'a LocalChange,
    pub outcome: LocalChangeOutcome,
}

impl ResolvedChange<'_> {
    pub fn data_relative(&self) -> &str {
        &self.change.data_relative
    }

    pub fn merged_bytes(&self) -> Option<&[u8]> {
        (self.outcome == LocalChangeOutcome::Merged)
            .then_some(self.change.merged.as_deref())
            .flatten()
    }

    pub fn to_save_aside(&self) -> Option<Option<&str>> {
        if !self.outcome.discards_local_work() || self.change.ours_oid.is_none() {
            return None;
        }
        Some(self.change.patch.as_deref())
    }
}

pub fn hash_on_disk(path: &Path) -> Option<git2::Oid> {
    git2::Oid::hash_file(git2::ObjectType::Blob, path).ok()
}
