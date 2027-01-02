//! `trusted.json`: the commit builds may use, and what could move it on.

use std::io::{self, Write};
use std::path::PathBuf;

use lucidos_home::source_builds::RECORD_FILE;
use lucidos_owner_lock::OwnerLock;
use serde::{Deserialize, Serialize};

use crate::git::CANDIDATE_REF;
use crate::origin::ConfirmedOrigin;
use crate::{CheckoutGit, Review, SourceStore, StoreError};

const LOCK_FILE: &str = "trusted.lock";
const FORMAT: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustRecord {
    format: u32,
    pub trusted_main: String,
    /// What an owner launch accepted on top of trusted `main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<ConfirmedOrigin>,
    /// Each move of `main` that Lucidos announced and trust has not passed yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moves: Vec<MainMove>,
    /// Each push to origin's `main` that trust has not passed yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) pushes: Vec<OwnPush>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) review: Option<Review>,
}

impl TrustRecord {
    pub(crate) fn confirmed(commit: &str) -> Self {
        Self {
            format: FORMAT,
            trusted_main: commit.to_string(),
            candidate: None,
            origin: None,
            moves: Vec::new(),
            pushes: Vec::new(),
            review: None,
        }
    }

    /// The *build target*: the commit that every tree of the store should reach.
    pub fn build_target(&self) -> &str {
        self.candidate.as_deref().unwrap_or(&self.trusted_main)
    }
}

/// How `to` was produced from `from` and `work`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandingKind {
    /// A direct merge or undo that the store reproduces byte for byte.
    #[default]
    Direct,
    /// A hardened landing-lane batch that may carry integration fixes.
    LaneIntegration,
}

impl LandingKind {
    fn is_direct(&self) -> bool {
        matches!(self, Self::Direct)
    }
}

/// One move of `main`, recorded before it happens. A crash then cannot strand
/// a good landing, because the restart still knows what was approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MainMove {
    pub from: String,
    pub to: String,
    pub work: Vec<ApprovedWork>,
    #[serde(default, skip_serializing_if = "LandingKind::is_direct")]
    pub kind: LandingKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
}

/// One push of `to` to origin's `main` by this host, recorded before it happens.
/// Origin then vouches only for what it had without the push.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OwnPush {
    /// Origin's `main` before the push, or `None` when the store could not tell.
    pub(crate) before: Option<String>,
    pub(crate) to: String,
    /// The confirmed origin URL `before` was fetched from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) origin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovedWork {
    /// The commit that an accepted Apply recorded.
    Snapshot(String),
    /// An accepted Revert. `before` is the first parent when it names nothing.
    Undo {
        landed: String,
        before: Option<String>,
    },
    /// Work whose approval the store could not check itself.
    Unproven { snapshot: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Reproduced,
    Differs { files: Vec<String> },
}

impl SourceStore {
    pub(crate) fn record_path(&self) -> PathBuf {
        self.root().join(RECORD_FILE)
    }

    pub fn record(&self) -> io::Result<TrustRecord> {
        let record: TrustRecord = serde_json::from_slice(&std::fs::read(self.record_path())?)?;
        if record.format != FORMAT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} has format {}, and this version reads format {FORMAT}",
                    self.record_path().display(),
                    record.format
                ),
            ));
        }
        Ok(record)
    }

    pub(crate) async fn lock(&self) -> Result<OwnerLock, StoreError> {
        let path = self.root().join(LOCK_FILE);
        let locked = tokio::task::spawn_blocking(move || OwnerLock::acquire(&path)).await;
        Ok(locked.map_err(io::Error::other)??)
    }

    pub(crate) fn write_record(&self, record: &TrustRecord) -> io::Result<()> {
        let mut staged = tempfile::NamedTempFile::new_in(self.root())?;
        serde_json::to_writer_pretty(&mut staged, record)?;
        staged.flush()?;
        staged.as_file().sync_all()?;
        staged.persist(self.record_path())?;
        std::fs::File::open(self.root())?.sync_all()
    }

    /// Change the record under its lock. Several workspaces share one store.
    pub(crate) async fn edit_record<T>(
        &self,
        edit: impl FnOnce(&mut TrustRecord) -> T,
    ) -> Result<T, StoreError> {
        let _held = self.lock().await?;
        let mut record = self.record()?;
        let before = record.clone();
        let answer = edit(&mut record);
        if record != before {
            self.write_record(&record)?;
        }
        Ok(answer)
    }

    /// Record a move of `main` before it happens.
    pub async fn announce_move(&self, planned: MainMove) -> Result<(), StoreError> {
        self.edit_record(|record| {
            if !record.moves.iter().any(|known| known.is_same(&planned)) {
                record.moves.push(planned);
            }
        })
        .await
    }

    /// Forget a move that did not happen.
    pub async fn withdraw_move(&self, planned: &MainMove) -> Result<(), StoreError> {
        self.edit_record(|record| record.moves.retain(|known| !known.is_same(planned)))
            .await
    }

    /// Build what an owner launch accepted, until trusted `main` moves.
    pub async fn accept_candidate(
        &self,
        checkout: &dyn CheckoutGit,
        commit: &str,
    ) -> Result<(), StoreError> {
        self.import(checkout, &[commit]).await?;
        self.git_text(&["update-ref", CANDIDATE_REF, commit])
            .await?;
        self.edit_record(|record| {
            record.candidate = (commit != record.trusted_main).then(|| commit.to_string());
        })
        .await
    }
}

impl MainMove {
    pub fn new(from: &str, to: &str, work: Vec<ApprovedWork>) -> Self {
        Self {
            from: from.to_string(),
            to: to.to_string(),
            work,
            kind: LandingKind::Direct,
            verdict: None,
        }
    }

    pub fn lane_integration(from: &str, to: &str, work: Vec<ApprovedWork>) -> Self {
        Self {
            from: from.to_string(),
            to: to.to_string(),
            work,
            kind: LandingKind::LaneIntegration,
            verdict: None,
        }
    }

    pub(crate) fn is_same(&self, other: &Self) -> bool {
        self.from == other.from
            && self.to == other.to
            && self.work == other.work
            && self.kind == other.kind
    }
}
