use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaProblem {
    pub path: String,
    pub reason: String,
}

impl MediaProblem {
    pub fn new(path: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            reason: reason.into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginMedia {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default)]
    pub screenshots: Vec<String>,
    #[serde(default)]
    pub videos: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readme_url: Option<String>,
    #[serde(default)]
    pub problems: Vec<MediaProblem>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InstalledPluginSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default)]
    pub content: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
    /// INVARIANT: True when the plugin's shipped content differs from what it
    /// installed (local edits to an owned app, knowhow, script, or trigger).
    /// Derived on read by diffing against the install commit, never stored, so
    /// reverts self-heal and updates reset it. Drives the "Modified" badge.
    #[serde(default)]
    pub modified: bool,
    #[serde(default)]
    pub modified_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_requirement: Option<String>,
    pub media: PluginMedia,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub source: std::path::PathBuf,
    /// Path relative to `data/`, e.g. `knowhow/browser-skills.md`.
    pub data_relative: String,
}
