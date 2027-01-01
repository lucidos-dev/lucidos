use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU8, Ordering};

pub const ENGINE_BUILD_LOG_PATH: &str = ".lucidos/engine-build.log";

const TOO_MANY_CONNECTIONS: &str = "53300";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DatabaseHealth {
    Reachable = 0,
    NotAnswering = 1,
    PoolExhausted = 2,
}

impl DatabaseHealth {
    pub fn is_reachable(self) -> bool {
        self == Self::Reachable
    }

    pub fn is_pool_exhausted(self) -> bool {
        self == Self::PoolExhausted
    }

    pub fn of_failed_probe(direct_answered: bool, refusal_sqlstate: Option<&str>) -> Self {
        if direct_answered || refusal_sqlstate == Some(TOO_MANY_CONNECTIONS) {
            Self::PoolExhausted
        } else {
            Self::NotAnswering
        }
    }

    pub fn settle(reachable: bool, failure: Option<Self>) -> Self {
        match failure {
            Some(kind) if !reachable => kind,
            _ => Self::Reachable,
        }
    }
}

#[derive(Debug)]
pub struct DatabaseHealthCell(AtomicU8);

impl Default for DatabaseHealthCell {
    fn default() -> Self {
        Self(AtomicU8::new(DatabaseHealth::Reachable as u8))
    }
}

impl DatabaseHealthCell {
    pub fn load(&self) -> DatabaseHealth {
        match self.0.load(Ordering::Relaxed) {
            1 => DatabaseHealth::NotAnswering,
            2 => DatabaseHealth::PoolExhausted,
            _ => DatabaseHealth::Reachable,
        }
    }

    pub fn store(&self, health: DatabaseHealth) {
        self.0.store(health as u8, Ordering::Relaxed);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct ActiveThread {
    pub id: uuid::Uuid,
    pub title: String,
    pub state: String,
    #[serde(skip)]
    #[doc(hidden)]
    pub total: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveThreads {
    pub count: i64,
    pub threads: Vec<ActiveThread>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildDeferral {
    Admit,
    Defer(ActiveThreads),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BuildFailure {
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remedy: Option<String>,
    pub repeatable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<BuildFailureKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<Box<PendingReview>>,
}

/// The commits of `main` that wait for the owner, up to `commit`. `newest`
/// names the first few as "subject (author)".
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PendingReview {
    pub commit: String,
    pub total: usize,
    pub newest: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access: Option<OriginGuide>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OriginGuide {
    pub address: String,
    pub host: String,
    pub repository: String,
    pub finding: OriginFinding,
    pub token_page: Option<TokenPage>,
    pub references: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TokenPage {
    pub name: String,
    pub url: String,
    pub steps: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OriginFinding {
    Missing,
    Refused,
    NoRepository,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuildFailureKind {
    NotDelivered,
    UnsupportedLaunch,
    /// The engine still runs from the checkout, which agents can write.
    RelaunchNeeded,
    /// `main` holds a commit that only the owner can accept.
    AwaitsReview,
    /// The checkout's git files do not hold what their ids promise.
    SourceMismatch,
    /// The engine is built, and the frontend that fits it is not.
    FrontendFailed,
}

impl BuildFailure {
    pub fn delivery(kind: BuildFailureKind, summary: &str) -> Self {
        Self {
            summary: summary.to_string(),
            remedy: None,
            repeatable: false,
            kind: Some(kind),
            review: None,
        }
    }

    /// Whether only an act of the owner ends it. No build and no landing does.
    pub fn needs_owner(&self) -> bool {
        matches!(
            self.kind,
            Some(BuildFailureKind::RelaunchNeeded | BuildFailureKind::AwaitsReview)
        )
    }

    pub fn plain(summary: String) -> Self {
        Self {
            summary,
            remedy: None,
            repeatable: false,
            kind: None,
            review: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CommitGroupKind {
    New,
    Fixed,
    Improved,
    Other,
    Housekeeping,
}

impl CommitGroupKind {
    pub const COUNT: usize = 5;

    pub fn slot(self) -> usize {
        match self {
            CommitGroupKind::New => 0,
            CommitGroupKind::Fixed => 1,
            CommitGroupKind::Improved => 2,
            CommitGroupKind::Other => 3,
            CommitGroupKind::Housekeeping => 4,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CommitGroup {
    pub kind: CommitGroupKind,
    pub total: usize,
    pub descriptions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PendingCommits {
    pub total: usize,
    pub groups: Vec<CommitGroup>,
}

impl PendingCommits {
    pub fn from_groups(groups: Vec<CommitGroup>) -> Self {
        PendingCommits {
            total: groups.iter().map(|g| g.total).sum(),
            groups,
        }
    }
}

/// The shared build-watch's state, read alike by every device and every engine
/// on the checkout. Absent from the version status while the watcher runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FrontendBuildWatch {
    Stopped {
        notice_id: String,
        since_ms: i64,
        cause: Option<String>,
        acknowledged: bool,
    },
    Restarting {
        restart_id: String,
        deadline_ms: i64,
    },
    FirstBuildFailed {
        notice_id: String,
        restart_id: String,
        acknowledged: bool,
    },
    RestartFailed {
        notice_id: String,
        restart_id: String,
        reason: String,
        acknowledged: bool,
    },
}

impl FrontendBuildWatch {
    /// The notice OK dismisses, for every state that shows one.
    pub fn notice_id(&self) -> Option<&str> {
        match self {
            Self::Stopped { notice_id, .. }
            | Self::FirstBuildFailed { notice_id, .. }
            | Self::RestartFailed { notice_id, .. } => Some(notice_id),
            Self::Restarting { .. } => None,
        }
    }

    pub fn acknowledge(&mut self) {
        match self {
            Self::Stopped { acknowledged, .. }
            | Self::FirstBuildFailed { acknowledged, .. }
            | Self::RestartFailed { acknowledged, .. } => *acknowledged = true,
            Self::Restarting { .. } => {}
        }
    }
}

/// A build-watch restart that a request created or joined.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BuildWatchRestart {
    pub restart_id: String,
    pub deadline_ms: i64,
}

/// Wire shape of `GET /api/v1/engine/version-status`.
#[derive(Serialize)]
pub struct VersionStatus {
    pub build_id: String,
    pub update_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_build_id: Option<String>,
    pub packaged: bool,
    pub build_state: &'static str,
    pub source_behind_head: bool,
    pub shared_build_in_progress: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_failure: Option<BuildFailure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_elapsed_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_queued: Option<QueuedBuild>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_deferred: Option<DeferredBuild>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_commits: Option<PendingCommits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frontend_refresh_elapsed_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frontend_build_watch: Option<FrontendBuildWatch>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeferredBuild {
    pub coding_threads: i64,
    pub threads: Vec<ActiveThread>,
    pub deferred_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct QueuedBuild {
    pub holders: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangelogRelease {
    pub version: String,
    pub date: Option<String>,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FrontendPreviewStatus {
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
}

impl FrontendPreviewStatus {
    pub fn stopped() -> Self {
        Self {
            running: false,
            thread_id: None,
            path: None,
            started_at: None,
            worktree: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseNoticeItem {
    /// INVARIANT: Stable forever. The workspace cursor is this string.
    pub id: String,
    pub since: String,
    pub title: String,
    pub body: String,
    pub summary: String,
    #[serde(default, skip_serializing)]
    pub checks: Vec<String>,
    #[serde(default, skip_serializing)]
    pub action: Option<String>,
    #[serde(default, skip_serializing)]
    pub only_when: Option<NoticeCondition>,
    #[serde(default, skip_serializing)]
    pub superseded_by: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NoticeCondition {
    OnClassicMemory,
    HasIntents,
    HasUngrantedCodingAgentTrigger,
    CommandGuardTurnsOn,
    HasLegacyTriggerGrants,
    HasUngrantedRawCredentialUse,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GuardExposure {
    pub unapproved_mcp_server: bool,
    pub judge_unresolved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoticeItemState {
    #[serde(flatten)]
    pub notice: ReleaseNoticeItem,
    pub resolved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReleaseNotice {
    pub since: String,
    pub items: Vec<NoticeItemState>,
    pub resolved: bool,
    pub action_prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoticeState {
    #[serde(flatten)]
    pub item: NoticeItemState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_label: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_prompt: Option<String>,
    pub action_deferred: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoticeView {
    pub releases: Vec<ReleaseNotice>,
    pub owed_through: Option<String>,
    pub action_prompt: Option<String>,
    // Compatibility for older desktop frontends (docs/temporary-measures.md).
    pub notices: Vec<NoticeState>,
    pub next_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{DatabaseHealth, DatabaseHealthCell};

    #[test]
    fn the_cell_round_trips_every_verdict_and_starts_reachable() {
        let cell = DatabaseHealthCell::default();
        assert_eq!(cell.load(), DatabaseHealth::Reachable);
        for health in [
            DatabaseHealth::NotAnswering,
            DatabaseHealth::PoolExhausted,
            DatabaseHealth::Reachable,
        ] {
            cell.store(health);
            assert_eq!(cell.load(), health);
        }
    }
}
