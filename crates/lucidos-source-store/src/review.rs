//! What the owner has to look at before a build may use the checkout's `main`.

use std::fmt::Write as _;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::capture::{printable, ReviewCommit};
use crate::git::{text, Call, WHOLE_HISTORY};
use crate::{
    is_object_id, LandingKind, SourceStore, Standing, StoreError, TrustRecord, Verdict, Why,
};

const LOG_FILE: &str = "review.log";

/// How many commits a [`Review`] names itself. The log holds all of them.
const NAMED: usize = 3;

/// The last settle's answer, when it could not trust `main`. Every workspace of
/// the checkout reads the same one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    /// The commit of `main` that was judged. A newer one needs its own review.
    pub main: String,
    pub finding: Finding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Finding {
    /// Only the owner can accept these. `newest` names the first few, and none
    /// when `main` went back to an older commit.
    Commits {
        total: usize,
        newest: Vec<ReviewCommit>,
    },
    /// The checkout's git files do not hold what their ids promise.
    Mismatch,
}

impl TrustRecord {
    /// The review that `main` waits for now, or `None` when it needs none or
    /// nobody judged it yet.
    pub fn review_of(&self, main: &str) -> Option<&Review> {
        self.review
            .as_ref()
            .filter(|review| review.main == main && self.trusted_main != main)
    }
}

struct ListedCommit {
    commit: ReviewCommit,
    files: Vec<String>,
}

impl SourceStore {
    pub fn review_log_path(&self) -> PathBuf {
        self.root().join(LOG_FILE)
    }

    pub(crate) async fn record_answer(
        &self,
        main: &str,
        answer: &Result<Standing, StoreError>,
    ) -> Result<(), StoreError> {
        let (finding, log) = match answer {
            Ok(Standing::Trusted) | Err(StoreError::Unavailable(_) | StoreError::NoAccess(_)) => {
                return Ok(())
            }
            Err(StoreError::Mismatch(detail)) => (
                Finding::Mismatch,
                format!(
                    "The source on disk does not match its commit.\n\n{}\n\n\
                     Nothing was built. A program may have changed the checkout's git files.\n",
                    printable(detail)
                ),
            ),
            Ok(Standing::AwaitsOwner(why)) => {
                let record = self.record()?;
                let listed = self.changes_since(&record.trusted_main, main).await?;
                let log = review_log(&record, why, &listed);
                let finding = Finding::Commits {
                    total: listed.len(),
                    newest: listed.into_iter().take(NAMED).map(|l| l.commit).collect(),
                };
                (finding, log)
            }
        };
        let mut staged = tempfile::NamedTempFile::new_in(self.root())?;
        std::io::Write::write_all(&mut staged, log.as_bytes())?;
        staged
            .persist(self.review_log_path())
            .map_err(std::io::Error::from)?;
        let review = Review {
            main: main.to_string(),
            finding,
        };
        self.edit_record(|record| record.review = Some(review))
            .await
    }

    /// The commits of `main` that `trusted` lacks, newest first, each with the
    /// files it changes. A merge counts against its first parent.
    async fn changes_since(
        &self,
        trusted: &str,
        main: &str,
    ) -> Result<Vec<ListedCommit>, StoreError> {
        let not = format!("^{trusted}");
        let args = [
            "log",
            "--name-only",
            "--no-renames",
            "--diff-merges=first-parent",
            "--format=%x01%H%n%an%n%s",
            main,
            &not,
        ];
        let call = Call {
            timeout: Some(WHOLE_HISTORY),
            ..Call::default()
        };
        let log = text("log", self.git_call(&args, call).await?)?;
        Ok(log
            .split('\u{1}')
            .filter_map(|entry| {
                let mut lines = entry.lines();
                Some(ListedCommit {
                    commit: ReviewCommit {
                        id: lines.next().filter(|id| is_object_id(id))?.to_string(),
                        author: printable(lines.next()?),
                        subject: printable(lines.next().unwrap_or_default()),
                    },
                    files: lines.filter(|l| !l.is_empty()).map(printable).collect(),
                })
            })
            .collect())
    }
}

fn review_log(record: &TrustRecord, why: &Why, listed: &[ListedCommit]) -> String {
    let mut log = format!(
        "main has commits to review before a build.\n\n{}\n",
        printable(&why.to_string())
    );
    if listed.is_empty() {
        log.push_str("\nmain went back to a commit older than the last one you trusted.\n");
    }
    for ListedCommit { commit, files } in listed {
        let _ = writeln!(
            log,
            "\n{} {} ({})",
            &commit.id[..10],
            commit.subject,
            commit.author
        );
        if let Some(reason) = reason_for(record, why, &commit.id) {
            let _ = writeln!(log, "  {reason}");
        }
        for file in files {
            let _ = writeln!(log, "    {file}");
        }
    }
    log
}

fn reason_for(record: &TrustRecord, why: &Why, commit: &str) -> Option<&'static str> {
    let landed = record.moves.iter().find(|planned| planned.to == commit);
    match (
        landed.map(|planned| planned.kind),
        landed.and_then(|planned| planned.verdict.as_ref()),
    ) {
        (Some(LandingKind::Direct), Some(Verdict::Reproduced)) => {
            Some("Lucidos landed this as you approved it.")
        }
        (Some(LandingKind::LaneIntegration), None) => Some(
            "Lucidos landed this hardened landing-lane batch; it may include integration edits.",
        ),
        (_, Some(Verdict::Differs { .. })) => {
            Some("Lucidos landed this, and it holds more than you approved.")
        }
        (_, None) if why.commit() == commit => Some("Nothing shows that you approved this."),
        _ => None,
    }
}
