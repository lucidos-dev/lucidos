//! The checkout as an owner launch finds it, fixed as one commit.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::git::{checkout_text, text, Call, QUICK, WHOLE_HISTORY};
use crate::{is_object_id, CheckoutGit, SourceStore, StoreError};

/// One commit that no build has used yet. Its text comes from the checkout, so
/// control characters are gone: they could hide a line in a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCommit {
    pub id: String,
    pub author: String,
    pub subject: String,
}

/// What a launch builds when the owner says yes. A later edit is not in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// `head`, or a commit on top of it that holds the uncommitted work.
    pub commit: String,
    pub head: String,
    /// The tip of `main`, when `head` contains it.
    pub main: Option<String>,
    /// Commits of `head` that trusted `main` lacks, newest first.
    pub commits: Vec<ReviewCommit>,
    pub changed: Vec<String>,
    pub untracked: Vec<String>,
    /// Trusted `main` has commits that `head` lacks.
    pub goes_back: bool,
}

impl Candidate {
    pub fn needs_review(&self) -> bool {
        self.goes_back
            || !(self.commits.is_empty() && self.changed.is_empty() && self.untracked.is_empty())
    }
}

impl SourceStore {
    /// Write the checkout into the store as one commit, and list what `known`
    /// does not have. Nothing refers to that commit until the owner accepts it.
    pub(crate) async fn capture(
        &self,
        checkout_path: &Path,
        checkout: &dyn CheckoutGit,
        known: Option<&str>,
    ) -> Result<Candidate, StoreError> {
        let head = commit_named(checkout, "HEAD")
            .await?
            .ok_or_else(|| StoreError::Unavailable("the checkout has no commit yet".into()))?;
        let main = commit_named(checkout, "refs/heads/main").await?;
        let mut wanted = vec![head.as_str()];
        wanted.extend(main.as_deref());
        self.import(checkout, &wanted).await?;
        let main = match main {
            Some(main) if self.is_ancestor(&main, &head).await? => Some(main),
            _ => None,
        };
        let known = match known {
            Some(known) if self.holds(known).await? => Some(known),
            _ => None,
        };
        let commit = self
            .commit_working_tree(checkout_path, checkout, &head)
            .await?;
        let (changed, untracked) = self.differences(&head, &commit).await?;
        Ok(Candidate {
            commits: self.commits_since(known, &head).await?,
            goes_back: match known {
                Some(known) => !self.is_ancestor(known, &head).await?,
                None => false,
            },
            commit,
            head,
            main,
            changed,
            untracked,
        })
    }

    async fn commit_working_tree(
        &self,
        checkout_path: &Path,
        checkout: &dyn CheckoutGit,
        head: &str,
    ) -> Result<String, StoreError> {
        let scratch = self.scratch_dir()?;
        // INVARIANT: A fresh index. An entry of the checkout's own index can
        // claim that a changed file is unchanged.
        let envs = [
            ("GIT_INDEX_FILE", scratch.path().join("index").into()),
            ("GIT_WORK_TREE", checkout_path.into()),
        ];
        let ignored = scratch.path().join("ignored");
        write_ignore_list(checkout_path, checkout, &ignored).await?;
        let config = [
            format!("core.excludesFile={}", ignored.display()),
            "core.fileMode=true".into(),
        ];
        let run = |args: Vec<String>| {
            let (envs, config) = (&envs, &config);
            async move {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let call = Call {
                    envs,
                    config,
                    dir: Some(checkout_path),
                    timeout: Some(WHOLE_HISTORY),
                    ..Call::default()
                };
                text(args[0], self.git_call(&args, call).await?)
            }
        };
        run(vec!["read-tree".into(), head.into()]).await?;
        // INVARIANT: No link to a nested repository stays in the index. For one,
        // `git add` runs `git status` in there, with that repository's config.
        let entries = run(vec!["ls-files".into(), "-s".into(), "-z".into()]).await?;
        for link in entries.split('\0').filter(|e| e.starts_with("160000 ")) {
            let path = link.split_once('\t').map_or("", |(_, path)| path);
            run(vec![
                "update-index".into(),
                "--force-remove".into(),
                "--".into(),
                path.into(),
            ])
            .await?;
        }
        run(vec!["add".into(), "-A".into()]).await?;
        let tree = run(vec!["write-tree".into()]).await?;
        let committed = self
            .git_text(&["rev-parse", &format!("{head}^{{tree}}")])
            .await?;
        if tree == committed {
            return Ok(head.to_string());
        }
        self.commit_local_edits(&tree, head).await
    }

    /// INVARIANT: The same edits on the same commit give the same id, so a
    /// second launch without an edit compiles nothing.
    async fn commit_local_edits(&self, tree: &str, head: &str) -> Result<String, StoreError> {
        let date = self
            .git_text(&["show", "-s", "--format=%ct +0000", head])
            .await?;
        let mut envs = Vec::new();
        for role in ["GIT_AUTHOR", "GIT_COMMITTER"] {
            for (field, value) in [
                ("NAME", "Lucidos"),
                ("EMAIL", "lucidos@localhost"),
                ("DATE", date.as_str()),
            ] {
                envs.push((format!("{role}_{field}"), value.into()));
            }
        }
        let envs: Vec<_> = envs
            .iter()
            .map(|(name, value): &(String, std::ffi::OsString)| (name.as_str(), value.clone()))
            .collect();
        let call = Call {
            envs: &envs,
            ..Call::default()
        };
        let args = ["commit-tree", tree, "-p", head, "-m", "Local edits"];
        text("commit-tree", self.git_call(&args, call).await?)
    }

    async fn differences(
        &self,
        from: &str,
        to: &str,
    ) -> Result<(Vec<String>, Vec<String>), StoreError> {
        let list = self
            .git_text(&[
                "diff-tree",
                "-r",
                "-z",
                "--no-renames",
                "--name-status",
                from,
                to,
            ])
            .await?;
        let (mut changed, mut untracked) = (Vec::new(), Vec::new());
        let mut fields = list.split('\0').filter(|field| !field.is_empty());
        while let (Some(status), Some(file)) = (fields.next(), fields.next()) {
            let side = if status == "A" {
                &mut untracked
            } else {
                &mut changed
            };
            side.push(printable(file));
        }
        Ok((changed, untracked))
    }

    pub(crate) async fn commits_since(
        &self,
        known: Option<&str>,
        head: &str,
    ) -> Result<Vec<ReviewCommit>, StoreError> {
        let Some(known) = known else {
            return Ok(Vec::new());
        };
        let not = format!("^{known}");
        let log = self
            .git_text(&["log", "-z", "--format=%H%n%an%n%s", head, &not])
            .await?;
        Ok(log
            .split('\0')
            .filter_map(|entry| {
                let mut lines = entry.splitn(3, '\n');
                Some(ReviewCommit {
                    id: lines.next().filter(|id| is_object_id(id))?.to_string(),
                    author: printable(lines.next()?),
                    subject: printable(lines.next().unwrap_or_default()),
                })
            })
            .collect())
    }
}

/// The commit that `name` points at in the checkout, or `None` without one.
pub(crate) async fn commit_named(
    checkout: &dyn CheckoutGit,
    name: &str,
) -> Result<Option<String>, StoreError> {
    let named = format!("{name}^{{commit}}");
    let out = checkout
        .git(&["rev-parse", "--verify", "-q", &named], None, None, QUICK)
        .await
        .map_err(StoreError::Unavailable)?;
    if out.status.code() == Some(1) {
        return Ok(None);
    }
    text("rev-parse", out).map(Some)
}

/// What the owner's own git ignores beyond `.gitignore`. A planted line only
/// keeps a file out of the build.
async fn write_ignore_list(
    checkout_path: &Path,
    checkout: &dyn CheckoutGit,
    list: &Path,
) -> Result<(), StoreError> {
    let per_checkout =
        checkout_text(checkout, &["rev-parse", "--git-path", "info/exclude"]).await?;
    let out = checkout
        .git(
            &["config", "--path", "--get", "core.excludesFile"],
            None,
            None,
            QUICK,
        )
        .await
        .map_err(StoreError::Unavailable)?;
    let configured = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let global = if configured.is_empty() {
        default_ignore_file()
    } else {
        Some(PathBuf::from(configured))
    };
    let mut merged = std::fs::File::create(list)?;
    for file in [Some(checkout_path.join(per_checkout)), global]
        .into_iter()
        .flatten()
    {
        match std::fs::read(&file) {
            Ok(lines) => {
                merged.write_all(&lines)?;
                merged.write_all(b"\n")?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn default_ignore_file() -> Option<PathBuf> {
    let set = |name| std::env::var_os(name).filter(|dir| !dir.is_empty());
    let config = set("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(set("HOME")?).join(".config")))?;
    Some(config.join("git/ignore"))
}

pub(crate) fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if is_deceptive(c) { '?' } else { c })
        .collect()
}

/// Control characters, and the marks that reverse the direction of a line.
fn is_deceptive(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}
