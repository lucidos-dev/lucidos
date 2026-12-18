use serde::{Deserialize, Serialize};
use sqlx::postgres::{PgArgumentBuffer, PgRow, PgTypeInfo, PgValueRef};
use sqlx::Postgres;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChangeStatus {
    Pending,
    SetAside,
    Applied,
    Discarded,
    Reverted,
    Withdrawn,
}

impl ChangeStatus {
    pub const ALL: [Self; 6] = [
        Self::Pending,
        Self::SetAside,
        Self::Applied,
        Self::Discarded,
        Self::Reverted,
        Self::Withdrawn,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::SetAside => "set_aside",
            Self::Applied => "applied",
            Self::Discarded => "discarded",
            Self::Reverted => "reverted",
            Self::Withdrawn => "withdrawn",
        }
    }
}

impl std::fmt::Display for ChangeStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ChangeStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == s)
            .ok_or_else(|| format!("unknown change status {s:?}"))
    }
}

impl Serialize for ChangeStatus {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ChangeStatus {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

impl sqlx::Type<Postgres> for ChangeStatus {
    fn type_info() -> PgTypeInfo {
        <&str as sqlx::Type<Postgres>>::type_info()
    }

    fn compatible(ty: &PgTypeInfo) -> bool {
        <&str as sqlx::Type<Postgres>>::compatible(ty)
    }
}

impl<'r> sqlx::Decode<'r, Postgres> for ChangeStatus {
    fn decode(value: PgValueRef<'r>) -> Result<Self, sqlx::error::BoxDynError> {
        Ok(<&str as sqlx::Decode<Postgres>>::decode(value)?.parse()?)
    }
}

impl sqlx::Encode<'_, Postgres> for ChangeStatus {
    fn encode_by_ref(
        &self,
        buf: &mut PgArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        <&str as sqlx::Encode<Postgres>>::encode_by_ref(&self.as_str(), buf)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeWorktree {
    pub path: String,
    pub temp_branch: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeShas {
    pub pre: Option<String>,
    pub post: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PendingThreadState {
    unsettled: bool,
    settling: bool,
    resolving_conflict: bool,
    owns_hardening: bool,
}

impl PendingThreadState {
    /// INVARIANT: `conflict_pairing_open` counts only while the thread is unsettled or
    /// settling. A pairing a crash left open on a finished thread must keep
    /// the row's Discard.
    pub fn new(unsettled: bool, settling: bool, conflict_pairing_open: bool) -> Self {
        Self {
            unsettled,
            settling,
            resolving_conflict: conflict_pairing_open && (unsettled || settling),
            owns_hardening: false,
        }
    }

    pub fn owning_hardening(self, owns_hardening: bool) -> Self {
        Self {
            owns_hardening,
            ..self
        }
    }

    pub fn unsettled(self) -> bool {
        self.unsettled
    }

    pub fn settling(self) -> bool {
        self.settling
    }

    pub fn resolving_conflict(self) -> bool {
        self.resolving_conflict
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConflictPrediction {
    #[default]
    Unknown,
    Clean,
    Conflict,
}

impl From<&crate::core::git::MergeProbe> for ConflictPrediction {
    fn from(probe: &crate::core::git::MergeProbe) -> Self {
        match probe {
            crate::core::git::MergeProbe::Clean => Self::Clean,
            crate::core::git::MergeProbe::Conflicts(_) => Self::Conflict,
            crate::core::git::MergeProbe::Unknown => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PendingApplyOutlook {
    pub phase_started_at: Option<chrono::DateTime<chrono::Utc>>,
    pub predicted_conflict: ConflictPrediction,
    pub hardening_satisfied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeStatusData {
    Pending {
        merge: Option<MergeWorktree>,
        thread: PendingThreadState,
        apply: PendingApplyOutlook,
    },
    SetAside,
    Applied(MergeShas),
    Reverted(MergeShas),
    Discarded,
    Withdrawn,
}

impl ChangeStatusData {
    pub fn status(&self) -> ChangeStatus {
        match self {
            Self::Pending { .. } => ChangeStatus::Pending,
            Self::SetAside => ChangeStatus::SetAside,
            Self::Applied(_) => ChangeStatus::Applied,
            Self::Reverted(_) => ChangeStatus::Reverted,
            Self::Discarded => ChangeStatus::Discarded,
            Self::Withdrawn => ChangeStatus::Withdrawn,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Change {
    pub id: Uuid,
    pub request_id: Uuid,
    pub thread_id: Option<Uuid>,
    pub branch_name: String,
    pub repo_root: String,
    pub description: String,
    pub file_count: i32,
    pub files: Vec<String>,
    pub requires_restart: bool,
    pub state: ChangeStatusData,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub resolved_at: Option<chrono::DateTime<chrono::Utc>>,
    pub hardened: bool,
    pub thread_title: Option<String>,
    pub commits: Vec<String>,
    pub summary: Option<String>,
    pub incomplete: bool,
}

impl Change {
    pub fn status(&self) -> ChangeStatus {
        self.state.status()
    }

    pub fn is_pending(&self) -> bool {
        matches!(self.state, ChangeStatusData::Pending { .. })
    }

    pub fn merge_worktree(&self) -> Option<&MergeWorktree> {
        match &self.state {
            ChangeStatusData::Pending { merge, .. } => merge.as_ref(),
            _ => None,
        }
    }

    pub fn merge_shas(&self) -> Option<&MergeShas> {
        match &self.state {
            ChangeStatusData::Applied(shas) | ChangeStatusData::Reverted(shas) => Some(shas),
            _ => None,
        }
    }

    pub fn thread_state(&self) -> Option<PendingThreadState> {
        match self.state {
            ChangeStatusData::Pending { thread, .. } => Some(thread),
            _ => None,
        }
    }

    pub fn needs_hardening(&self) -> bool {
        match &self.state {
            ChangeStatusData::Pending { thread, apply, .. } => {
                !thread.owns_hardening && !apply.hardening_satisfied
            }
            _ => false,
        }
    }

    pub fn apply_ready(&self) -> bool {
        self.thread_state().is_some_and(|t| !t.unsettled()) && !self.needs_hardening()
    }

    pub fn apply_outlook(&self) -> Option<PendingApplyOutlook> {
        match self.state {
            ChangeStatusData::Pending { apply, .. } => Some(apply),
            _ => None,
        }
    }
}

#[derive(sqlx::FromRow)]
struct ChangeRow {
    id: Uuid,
    request_id: Uuid,
    thread_id: Option<Uuid>,
    branch_name: String,
    repo_root: String,
    description: String,
    file_count: i32,
    files: Vec<String>,
    requires_restart: bool,
    status: ChangeStatus,
    created_at: chrono::DateTime<chrono::Utc>,
    resolved_at: Option<chrono::DateTime<chrono::Utc>>,
    merge_worktree_path: Option<String>,
    merge_temp_branch: Option<String>,
    hardened: bool,
    pre_merge_sha: Option<String>,
    post_merge_sha: Option<String>,
    thread_title: Option<String>,
    commits: Vec<String>,
    summary: Option<String>,
    incomplete: bool,
}

impl TryFrom<ChangeRow> for Change {
    type Error = sqlx::Error;

    fn try_from(row: ChangeRow) -> Result<Self, Self::Error> {
        let merge = match (row.merge_worktree_path, row.merge_temp_branch) {
            (Some(path), Some(temp_branch)) => Some(MergeWorktree { path, temp_branch }),
            (None, None) => None,
            (path, temp_branch) => {
                return Err(sqlx::Error::Decode(
                    format!(
                        "change {} has half a merge worktree: path {path:?}, temp branch {temp_branch:?}",
                        row.id
                    )
                    .into(),
                ))
            }
        };
        let shas = MergeShas {
            pre: row.pre_merge_sha,
            post: row.post_merge_sha,
        };
        let state = match row.status {
            ChangeStatus::Pending => ChangeStatusData::Pending {
                merge,
                thread: PendingThreadState::default(),
                apply: PendingApplyOutlook::default(),
            },
            ChangeStatus::SetAside => ChangeStatusData::SetAside,
            ChangeStatus::Applied => ChangeStatusData::Applied(shas),
            ChangeStatus::Reverted => ChangeStatusData::Reverted(shas),
            ChangeStatus::Discarded => ChangeStatusData::Discarded,
            ChangeStatus::Withdrawn => ChangeStatusData::Withdrawn,
        };
        Ok(Change {
            id: row.id,
            request_id: row.request_id,
            thread_id: row.thread_id,
            branch_name: row.branch_name,
            repo_root: row.repo_root,
            description: row.description,
            file_count: row.file_count,
            files: row.files,
            requires_restart: row.requires_restart,
            state,
            created_at: row.created_at,
            resolved_at: row.resolved_at,
            hardened: row.hardened,
            thread_title: row.thread_title,
            commits: row.commits,
            summary: row.summary,
            incomplete: row.incomplete,
        })
    }
}

impl<'r> sqlx::FromRow<'r, PgRow> for Change {
    fn from_row(row: &'r PgRow) -> Result<Self, sqlx::Error> {
        ChangeRow::from_row(row)?.try_into()
    }
}

#[derive(Serialize)]
struct ChangeWire<'a> {
    id: Uuid,
    request_id: Uuid,
    thread_id: Option<Uuid>,
    branch_name: &'a str,
    repo_root: &'a str,
    description: &'a str,
    file_count: i32,
    files: &'a [String],
    requires_restart: bool,
    status: ChangeStatus,
    created_at: chrono::DateTime<chrono::Utc>,
    resolved_at: Option<chrono::DateTime<chrono::Utc>>,
    merge_worktree_path: Option<&'a str>,
    merge_temp_branch: Option<&'a str>,
    hardened: bool,
    pre_merge_sha: Option<&'a str>,
    post_merge_sha: Option<&'a str>,
    thread_title: Option<&'a str>,
    commits: &'a [String],
    summary: Option<&'a str>,
    incomplete: bool,
    thread_unsettled: bool,
    thread_settling: bool,
    resolving_conflict: bool,
    apply_phase_started_at: Option<chrono::DateTime<chrono::Utc>>,
    predicted_conflict: Option<ConflictPrediction>,
    needs_hardening: bool,
    apply_ready: bool,
}

impl Serialize for Change {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let merge = self.merge_worktree();
        let shas = self.merge_shas();
        let thread = self.thread_state().unwrap_or_default();
        let apply = self.apply_outlook();
        ChangeWire {
            id: self.id,
            request_id: self.request_id,
            thread_id: self.thread_id,
            branch_name: &self.branch_name,
            repo_root: &self.repo_root,
            description: &self.description,
            file_count: self.file_count,
            files: &self.files,
            requires_restart: self.requires_restart,
            status: self.status(),
            created_at: self.created_at,
            resolved_at: self.resolved_at,
            merge_worktree_path: merge.map(|m| m.path.as_str()),
            merge_temp_branch: merge.map(|m| m.temp_branch.as_str()),
            hardened: self.hardened,
            pre_merge_sha: shas.and_then(|s| s.pre.as_deref()),
            post_merge_sha: shas.and_then(|s| s.post.as_deref()),
            thread_title: self.thread_title.as_deref(),
            commits: &self.commits,
            summary: self.summary.as_deref(),
            incomplete: self.incomplete,
            thread_unsettled: thread.unsettled(),
            thread_settling: thread.settling(),
            resolving_conflict: thread.resolving_conflict(),
            apply_phase_started_at: apply.and_then(|a| a.phase_started_at),
            predicted_conflict: apply.map(|a| a.predicted_conflict),
            needs_hardening: self.needs_hardening(),
            apply_ready: self.apply_ready(),
        }
        .serialize(serializer)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RestartGroup {
    pub thread_id: Option<Uuid>,
    pub thread_title: Option<String>,
    pub commits: Vec<String>,
}
