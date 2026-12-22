use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const MAX_COMPRESSED_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_EXPANDED_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_NOTE_CHARS: usize = 4_000;
pub const NOTE_CONSENT: &str = "Your note is sent as you wrote it.";
pub const MAINTAINER_UNAVAILABLE: &str =
    "The maintainer destination is not available in this build";
pub const MAINTAINER_KEYS: &[&str] = &["age1pq1y67vqlfrsl7nvv3as6gtn54e4pajc6af57zwj20g56uk4andk4u6rywnntfuve6vmzfqkayr07ccunqf2c5y4zxlndn4dx6y29egmev9v64cwd3xdff7swe5tjt6w7ek08xlj89atpmn8an569dhxmujrpeyep9fzzy7rzq7mhdht2tywfrew7r8s3dkuy6d7dtfjrvfygxld8fh64gk6jc66z56w9zrzdfxxq6ed9ca4zz9hyrqvax44a2pyzuey3azcxeprmp8pvarrruhgca52f024uzvjr9vszwvdc6qsxvp7txcfadnw0j80r5zdqyekztvyenghu2aje2c7f29zw7advhrav2hzktchk9g6s89pcwx9fvqs4h9hqed99gkp2su4hxsf36zzaxxldmmt9mc4muhrhxpdjs8snresj4enkm22nerrys0c9jlmvhur2vq4euhknuerk2rv2c9dvyjnj72je2gf7qp8shggxux8sdd24dw9mdm52yuql8hht3rejdnumz0v93v84r5vm7pymut6j5dyd2t5mqqp0x3d4l7k09vckd9juzu8etxyc4fhz27gh6ss34c7p6yatt9w2rk85c4kl39a9dwpd9lruj4ayrkvl58f9637k0clc4llj3jqvrjda4qj2rlnwrel7tv2lmew3d64y30vl4agl9nvdy4utpylajjnfn4q05m6prrrg6n8y33celc3jzq4xjsve58hsd3e9v3l2943m3jyuvvg7cuvuw0ufjrdgp8dkuxk5f76cwtxzg88sqkvxpnnwgxht4e9vh9q5a02hrh8dwt4lcs3ycakcfppwxgn2wr5yxmray330gfqdqmrlrwjpnz4a59n2sgscgn5ej66sezhmjqve6ptgveguukvc8s76e24lujarhvhrduvnkj33a98c97vmtyg6puncr4zhgcqwzwpwfkpkpenykn4gj9nppp3d4de59xpd93v64350ev8zyutsg20dew0yqeca8900du4wef69g5zfz8q5xvrg82y9xrywajkjhxr09thuv9qfqpks8yhfvg67gglvfnh4yk9rzt9xc9ym45uv38pqgx06fm3rg6grtccvs4gf0qnppfu8ugjv85cyv6zzzjyc27ng33rwygduezf03je3q6khzcj7fpl8zkz0chfkq7rnggmd9p3qfzvqdgkkmck94yq2dsmnpxxue80cvqyh9e5phepy32kstyawsmu73sd7tpkqy0cw5c273jqgmn2y2jtyrud63w2pqztxvguvx837z8w0m9kx0n9s29jgpeq5vlsgss6d59pcplql49d3a5zeda7zgu9eqgsuh6wxaj6qwtpvsegpwfeqqu5732vwtsy4wfwwpqcj9fw9kmfc2fn9tqlxufcdc0eytn06esysdpxg30ujuregm7t2znqnpks7dgzvut4wljuenexmytd70me7ewg4fdhdjudzetms65rpgs40u7eja6ep97zvfd7c2mtvqtct78ejq7fzwv87yg53cfycyj49fepzm0x599x7d66z44er2t9fccyrhsuyug3pm3yed9y9jkse4fgjg482twdatgy3jjnfa2n4y6wpy2h3kna55q28kfuq2mq7hg9gerwatyu7mn4z6q76g86qc4yyfkj4hpgfr0ujppd28k4wd643799j0rxv4zcp6jh7kh07922t56jqh8qjv9zpe5v2d8ggggd2h259yv5wuqhz26z00usju3t2rr39zkckdgnk9t7l0cespq5jknj62qrkwfkec6w2fjf5fyrguhlwqrfytvg4apsl5f59q8s7cpexex60fkhwucfl8p9cahkxgzls9zehtngvmk6msvt68y8c9ufjjkw7sfzav88vv9e8h0qmp5tpledz6m3gz890cv3yzg04k8mu9g7ft80yunz2z3"];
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
