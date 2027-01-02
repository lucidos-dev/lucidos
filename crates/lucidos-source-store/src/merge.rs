//! Making a landing's merges again, in the store alone.
//!
//! The checkout's merge drivers, attributes and hooks are agent-writable. The
//! store takes both the drivers and the attributes from trusted `main`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::git::{failed, run, stderr, text, Call, MERGE, QUICK};
use crate::record::{ApprovedWork, LandingKind, MainMove, Verdict};
use crate::{SourceStore, StoreError};

const ATTRIBUTES: &str = ".gitattributes";
/// Registers this repository's merge drivers in the repository `GIT_DIR` names.
const DRIVER_SCRIPT: &str = "scripts/merge-drivers.sh";
const DRIVER_LIBRARY: &str = "scripts/lib/merge_drivers.sh";

/// Trusted `main`'s own merge rules, as git settings.
struct MergeRules {
    dir: tempfile::TempDir,
    config: Vec<String>,
}

struct Merged {
    tree: String,
    conflicts: Vec<String>,
}

impl SourceStore {
    /// Whether approved work alone turns `from` into `to`.
    pub(crate) async fn judge(
        &self,
        landing: &MainMove,
        trusted_main: &str,
        cli: Option<&Path>,
    ) -> Result<Verdict, StoreError> {
        if !self.is_ancestor(&landing.from, &landing.to).await? {
            return Ok(Verdict::Differs { files: Vec::new() });
        }
        if landing.kind == LandingKind::LaneIntegration {
            return self.judge_lane_integration(landing).await;
        }
        let rules = self.merge_rules(trusted_main, cli).await?;
        let mut tip = landing.from.clone();
        let mut conflicts = BTreeSet::new();
        for work in &landing.work {
            let merged = match work {
                ApprovedWork::Unproven { .. } => return Ok(Verdict::Differs { files: Vec::new() }),
                ApprovedWork::Snapshot(snapshot) => {
                    if self.is_ancestor(snapshot, &tip).await? {
                        continue;
                    }
                    let merged = self.merge_trees(&tip, snapshot, &rules).await?;
                    tip = self.commit(&merged.tree, &[&tip, snapshot]).await?;
                    merged
                }
                ApprovedWork::Undo { landed, before } => {
                    let merged = self.undo(&tip, landed, before.as_deref(), &rules).await?;
                    tip = self.commit(&merged.tree, &[&tip]).await?;
                    merged
                }
            };
            conflicts.extend(merged.conflicts);
        }
        conflicts.extend(self.differing_files(&tip, &landing.to).await?);
        // INVARIANT: A conflict is a difference even when the trees agree. Git
        // keeps one side of some conflicts, and an agent may have picked it.
        Ok(if conflicts.is_empty() {
            Verdict::Reproduced
        } else {
            Verdict::Differs {
                files: conflicts.into_iter().collect(),
            }
        })
    }

    async fn judge_lane_integration(&self, landing: &MainMove) -> Result<Verdict, StoreError> {
        if landing.work.is_empty() {
            return Ok(Verdict::Differs { files: Vec::new() });
        }
        for work in &landing.work {
            let ApprovedWork::Snapshot(snapshot) = work else {
                return Ok(Verdict::Differs { files: Vec::new() });
            };
            if !self.is_ancestor(snapshot, &landing.to).await? {
                return Ok(Verdict::Differs { files: Vec::new() });
            }
        }
        Ok(Verdict::Reproduced)
    }

    /// What a revert does: the change from `landed` back to `before`, on `tip`.
    async fn undo(
        &self,
        tip: &str,
        landed: &str,
        before: Option<&str>,
        rules: &MergeRules,
    ) -> Result<Merged, StoreError> {
        let before = before.map_or_else(|| format!("{landed}^1"), str::to_string);
        let base = self.commit(&format!("{landed}^{{tree}}"), &[]).await?;
        let ours = self.commit(&format!("{tip}^{{tree}}"), &[&base]).await?;
        let theirs = self.commit(&format!("{before}^{{tree}}"), &[&base]).await?;
        self.merge_trees(&ours, &theirs, rules).await
    }

    async fn merge_trees(
        &self,
        ours: &str,
        theirs: &str,
        rules: &MergeRules,
    ) -> Result<Merged, StoreError> {
        let call = Call {
            config: &rules.config,
            dir: Some(rules.dir.path()),
            timeout: Some(MERGE),
            ..Call::default()
        };
        let args = [
            "merge-tree",
            "--write-tree",
            "--no-messages",
            "--name-only",
            "-z",
            ours,
            theirs,
        ];
        let out = self.git_call(&args, call).await?;
        if !matches!(out.status.code(), Some(0 | 1)) {
            return Err(failed("merge-tree", &out));
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut fields = stdout.split('\0').filter(|field| !field.is_empty());
        let tree = fields
            .next()
            .ok_or_else(|| failed("merge-tree", &out))?
            .trim()
            .to_string();
        let mut conflicts: Vec<String> = fields.map(str::to_string).collect();
        if !out.status.success() && conflicts.is_empty() {
            conflicts.push("a file git could not name".into());
        }
        Ok(Merged { tree, conflicts })
    }

    async fn commit(&self, tree: &str, parents: &[&str]) -> Result<String, StoreError> {
        let mut args = vec!["commit-tree", tree, "-m", "Lucidos landing check"];
        for parent in parents {
            args.extend(["-p", parent]);
        }
        let envs: Vec<(&str, OsString)> = [
            ("GIT_AUTHOR_NAME", "Lucidos"),
            ("GIT_AUTHOR_EMAIL", "lucidos@localhost"),
            ("GIT_AUTHOR_DATE", "@0 +0000"),
            ("GIT_COMMITTER_NAME", "Lucidos"),
            ("GIT_COMMITTER_EMAIL", "lucidos@localhost"),
            ("GIT_COMMITTER_DATE", "@0 +0000"),
        ]
        .map(|(name, value)| (name, value.into()))
        .to_vec();
        let call = Call {
            envs: &envs,
            ..Call::default()
        };
        text("commit-tree", self.git_call(&args, call).await?)
    }

    async fn differing_files(&self, one: &str, other: &str) -> Result<Vec<String>, StoreError> {
        let (one, other) = (format!("{one}^{{tree}}"), format!("{other}^{{tree}}"));
        let args = [
            "diff-tree",
            "-r",
            "--no-renames",
            "--name-only",
            "-z",
            &one,
            &other,
        ];
        let out = self.git(&args).await?;
        if !out.status.success() {
            return Err(failed("diff-tree", &out));
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_string)
            .collect())
    }

    async fn merge_rules(
        &self,
        trusted_main: &str,
        cli: Option<&Path>,
    ) -> Result<MergeRules, StoreError> {
        let dir = self.scratch_dir()?;
        let attributes = dir.path().join("attributes");
        let listed = self.file_at(trusted_main, ATTRIBUTES).await?;
        std::fs::write(&attributes, listed.unwrap_or_default())?;
        let mut config = vec![format!("core.attributesFile={}", attributes.display())];
        if let Some(cli) = cli {
            if let Some(drivers) = self.register_drivers(trusted_main, cli, dir.path()).await? {
                config.push(format!("include.path={}", drivers.display()));
            }
        }
        Ok(MergeRules { dir, config })
    }

    /// Trusted `main`'s own script writes the driver settings. `None` when that
    /// commit has no script, or when it refuses the CLI. Merges then stay plain
    /// text, as they do in a checkout without the registration.
    async fn register_drivers(
        &self,
        trusted_main: &str,
        cli: &Path,
        dir: &Path,
    ) -> Result<Option<PathBuf>, StoreError> {
        for name in [DRIVER_SCRIPT, DRIVER_LIBRARY] {
            let Some(content) = self.file_at(trusted_main, name).await? else {
                return Ok(None);
            };
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap_or(dir))?;
            std::fs::write(path, content)?;
        }
        let settings = dir.join("drivers.git");
        self.git_text(&[
            "init",
            "-q",
            "--bare",
            "--template=",
            &settings.to_string_lossy(),
        ])
        .await?;
        let mut cmd = self.clean_command("bash", dir)?;
        cmd.arg(dir.join(DRIVER_SCRIPT))
            .arg(cli)
            .env("GIT_DIR", &settings);
        let out = run(cmd, DRIVER_SCRIPT, None, QUICK).await?;
        match out.status.code() {
            Some(0) => Ok(Some(settings.join("config"))),
            Some(1) => Ok(None),
            _ => Err(StoreError::Unavailable(format!(
                "{DRIVER_SCRIPT} failed: {}",
                stderr(&out)
            ))),
        }
    }

    async fn file_at(&self, commit: &str, path: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let listed = self.git_text(&["ls-tree", commit, "--", path]).await?;
        if listed.is_empty() {
            return Ok(None);
        }
        let named = format!("{commit}:{path}");
        let out = self.git(&["cat-file", "blob", &named]).await?;
        if !out.status.success() {
            return Err(failed("cat-file", &out));
        }
        Ok(Some(out.stdout))
    }
}
