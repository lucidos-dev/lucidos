use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const MAX_COMPRESSED_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_EXPANDED_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_NOTE_CHARS: usize = 4_000;
pub const NOTE_CONSENT: &str = "Your note is sent as you wrote it.";
pub const MAINTAINER_UNAVAILABLE: &str =
    "The maintainer destination is not available in this build";
pub const MAINTAINER_KEYS: &[&str] =
    &["age13afacqwwe37szkes8acrylvfwy4rhjq2x32n6m0g7kw45v6f34xqnkggz2"];
pub const DIAGNOSTIC_DROP_URL: &str = "https://lucidos.dev/api/diagnostic-drop";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportContext {
    pub thread_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_event_id: Option<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ReportDestination<PairingId = String> {
    Maintainer,
    Workspace {
        workspace: String,
    },
    PairedWorkspace {
        pairing: String,
        workspace: String,
        pairing_id: PairingId,
    },
}

impl ReportDestination {
    pub fn rendering(&self) -> crate::Destination {
        match self {
            Self::Maintainer => crate::Destination::Maintainer,
            Self::Workspace { .. } | Self::PairedWorkspace { .. } => crate::Destination::Owner,
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Maintainer => "maintainer".into(),
            Self::Workspace { workspace } => workspace.clone(),
            Self::PairedWorkspace {
                pairing, workspace, ..
            } => format!("{workspace}@{pairing}"),
        }
    }

    pub fn consent(&self, context: bool) -> String {
        match (self, context) {
            (Self::Maintainer, false) => {
                "Send encrypted diagnostics to the Lucidos maintainer, without conversation text.".into()
            }
            (Self::Maintainer, true) => {
                "Send encrypted diagnostics to the Lucidos maintainer without conversation text, and this thread’s steps without their text.".into()
            }
            (_, false) => format!("Send diagnostics to {}, keeping conversation text.", self.label()),
            (_, true) => format!("Send diagnostics to {}, keeping conversation text, including this thread’s text.", self.label()),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportRequest {
    pub source: String,
    pub destination: ReportDestination,
    pub context: Option<ReportContext>,
    pub note: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct SentResult {
    pub destination: String,
    pub report_code: Option<String>,
    pub recording: Recording,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Recording {
    Recorded,
    Pending,
    Unavailable,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Note(String);

#[derive(Debug)]
pub struct NoteTooLong;

impl std::fmt::Display for NoteTooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "A diagnostic note can have at most {MAX_NOTE_CHARS} characters"
        )
    }
}

impl std::error::Error for NoteTooLong {}

impl std::fmt::Debug for Note {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Note").finish_non_exhaustive()
    }
}

impl Note {
    pub fn new(text: &str) -> Result<Self, NoteTooLong> {
        if text.chars().take(MAX_NOTE_CHARS + 1).count() > MAX_NOTE_CHARS {
            return Err(NoteTooLong);
        }
        Ok(Self(crate::sanitize::redact_registered_secrets(text)))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn mask_registered_secrets(self) -> Self {
        Self(crate::sanitize::redact_registered_secrets(&self.0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    Engine,
    Gateway,
    Client,
    ClientRelaunch,
    Events,
    Faults,
    EngineStatus,
    Config,
    LastDeath,
    BootFailure,
    ThreadTimeline,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Missing {
    NotPresent,
    Unreadable,
    Invalid,
    EngineUnavailable,
    Unsupported,
    NotRecorded,
}
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SourceStatus {
    pub missing: Option<Missing>,
    pub lines: usize,
    pub invalid_lines: usize,
    pub unreadable_segments: usize,
    /// Set when the scan budget left older segments of this log unread.
    /// Every record after it is in the bundle, unless a size cap trimmed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_covered_from: Option<chrono::DateTime<chrono::Utc>>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub format_version: u32,
    pub sources: BTreeMap<Source, SourceStatus>,
    pub trimmed_lines: usize,
    pub gateway_version: String,
    pub gateway_build: String,
    pub release: String,
    pub versions: BTreeMap<String, String>,
    pub missing_versions: BTreeMap<String, Missing>,
    pub failure_window_days: i32,
    pub failure_row_limit: i64,
    pub configured: BTreeMap<String, bool>,
    pub engine_healthy: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<Note>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<ReportContext>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct TimelineLine {
    pub ts: String,
    pub source: Source,
    pub pid: u32,
    pub message: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Bundle {
    pub manifest: Manifest,
    pub timeline: Vec<TimelineLine>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paired_report_destinations_require_identity_but_keep_the_human_label() {
        let mut wire =
            json!({"kind": "paired-workspace", "workspace": "demo", "pairing": "office"});
        assert!(serde_json::from_value::<ReportDestination>(wire.clone()).is_err());
        wire["pairing_id"] = json!("cf58f269-3f9d-47fa-96e7-b496ee04c1d9");
        let destination: ReportDestination = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(destination.label(), "demo@office");
        assert_eq!(serde_json::to_value(destination).unwrap(), wire);
    }
}
