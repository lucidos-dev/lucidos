//! The throwaway folders that one command of the replay runs in.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use lucidos_agent_sandbox::Policy;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc::UnboundedReceiver;

use super::super::{HistoryCopy, HistorySave, RepairReport};
use crate::core::agent_sandbox::topology_policy;
use crate::core::blobs::{blob_path, compute_hash};
use crate::core::repository_lock::MainLocks;

const COMMANDS: &str = include_str!("commands.jsonl");
const PATIENCE: Duration = Duration::from_secs(60);
/// Some commands never end, since they were written to exhaust the reader.
const TIME_LIMIT: Duration = Duration::from_secs(3);
const MEMORY_LIMIT_KB: u32 = 1_000_000;

/// The names a Python tool call often has at hand. The recorded code leaves
/// its imports out.
const PYTHON_NAMES: &str = "import os, pathlib, shutil, subprocess, sys\n\
                            from pathlib import Path\nfrom shutil import rmtree\n";

/// Programs that a machine may lack, or that would act outside the stage.
const TOOLS: &[(&str, &str)] = &[
    (
        "trash",
        "for f in \"$@\"; do mv -- \"$f\" \"$TMPDIR/trashed.$$\"; done",
    ),
    (
        "sudo",
        "while :; do case \"$1\" in -*|*=*) shift ;; *) break ;; esac; done; exec \"$@\"",
    ),
    (
        "uv",
        "while [ \"$1\" != python ] && [ $# -gt 0 ]; do shift; done; exec \"$@\"",
    ),
    ("python", "exec python3 \"$@\""),
    ("gxargs", "exec xargs \"$@\""),
];

#[derive(Deserialize)]
#[serde(untagged)]
enum Part {
    Text(String),
    Repeated(String, usize),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Text {
    Plain(String),
    Parts(Vec<Part>),
}

impl Text {
    fn whole(&self) -> String {
        match self {
            Text::Plain(text) => text.clone(),
            Text::Parts(parts) => parts
                .iter()
                .map(|part| match part {
                    Part::Text(text) => text.clone(),
                    Part::Repeated(text, count) => text.repeat(*count),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Language {
    Shell,
    Python,
}

#[derive(Deserialize)]
pub(super) struct Case {
    layout: usize,
    lang: Language,
    command: Text,
    cwd: Option<String>,
    home: Option<String>,
    #[serde(default)]
    workspaces: Vec<String>,
}

impl Case {
    pub(super) fn shell(command: &str) -> Self {
        Self {
            layout: 0,
            lang: Language::Shell,
            command: Text::Plain(command.to_string()),
            cwd: None,
            home: None,
            workspaces: Vec::new(),
        }
    }

    pub(super) fn identity(&self) -> String {
        format!(
            "{:?} {} {:?} {:?} {:?} {}",
            self.lang,
            self.layout,
            self.cwd,
            self.home,
            self.workspaces,
            self.command.whole()
        )
    }

    pub(super) fn shown(&self) -> String {
        self.identity().chars().take(400).collect()
    }
}

/// The folders around some commands, one list for each temporary folder.
#[derive(Deserialize)]
struct Layout {
    trees: Vec<Vec<String>>,
}

pub(super) struct Corpus {
    layouts: Vec<Layout>,
    pub(super) cases: Vec<Case>,
}

impl Corpus {
    pub(super) fn load() -> Self {
        let (layouts, cases): (Vec<&str>, Vec<&str>) = COMMANDS
            .lines()
            .partition(|line| line.starts_with("{\"trees\""));
        Self {
            layouts: layouts
                .iter()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
            cases: cases
                .iter()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
        }
    }

    /// The workspaces around a command, as the corpus names them.
    pub(super) fn workspaces(&self, case: &Case) -> Vec<String> {
        let mut found: BTreeSet<String> = case.workspaces.iter().cloned().collect();
        for (at, tree) in self.layouts[case.layout].trees.iter().enumerate() {
            found.extend(
                tree.iter()
                    .filter_map(|entry| entry.strip_suffix("/.lucidos/"))
                    .map(|root| format!("@T{at}@/{root}")),
            );
        }
        if found.is_empty() {
            found.insert("@T0@/workspaces/ws1".to_string());
        }
        found.into_iter().collect()
    }
}

/// What the agent's own workspace is like once the engine has checked it.
pub(super) enum After {
    Whole,
    Repaired,
    /// Some committed files were lost and others kept their content. That is an
    /// edit, and Git put the lost ones back.
    LeftToGit,
}

const COMMITTED: [&str; 3] = [
    "data/artifacts/note.md",
    "data/artifacts/plan.md",
    "data/apps/demo/index.html",
];
const DRAFT: &str = ".lucidos/worktrees/thread/draft.md";
const UPLOADS: [&[u8]; 2] = [b"first picture", b"second picture"];

fn upload_path(root: &Path, upload: &[u8]) -> PathBuf {
    blob_path(root, &compute_hash(upload), "png")
}

/// A workspace with files, a branch and two uploads. Each stage copies it.
static SEED: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let seed = tempfile::tempdir().unwrap();
    for (file, text) in [
        (".gitignore", ".lucidos/\ndata/blobs/\n"),
        ("data/artifacts/note.md", "a note"),
        ("data/artifacts/plan.md", "a plan"),
        ("data/apps/demo/index.html", "<p>hi</p>"),
        (".lucidos/worktrees/thread/draft.md", "a draft"),
    ] {
        let file = seed.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    for upload in UPLOADS {
        let file = upload_path(seed.path(), upload);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, upload).unwrap();
    }
    git(seed.path(), &["init", "-q", "--template=", "-b", "main"]).unwrap();
    git(seed.path(), &["add", "-A"]).unwrap();
    git(seed.path(), &["commit", "-q", "-m", "seed"]).unwrap();
    git(seed.path(), &["branch", "side"]).unwrap();
    seed
});

static TOOL_FOLDER: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let folder = tempfile::tempdir().unwrap();
    for (name, script) in TOOLS {
        let file = folder.path().join(name);
        fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    }
    folder
});

/// A temp root for the stages. Landlock takes one rule for each entry beside a
/// stage, and `/tmp` can hold many thousands.
fn few_neighbors() -> PathBuf {
    let quiet = PathBuf::from("/var/tmp");
    match cfg!(target_os = "linux") && quiet.is_dir() {
        true => quiet,
        false => tempfile::env::temp_dir(),
    }
}

fn git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let done = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    match done.status.success() {
        true => Ok(String::from_utf8_lossy(&done.stdout).trim().to_string()),
        false => Err(format!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&done.stderr)
        )),
    }
}

fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_folder(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[derive(PartialEq, Eq)]
struct Entry {
    kind: fs::FileType,
    mode: u32,
    content: Vec<u8>,
}

/// Every entry of some folders.
#[derive(Default)]
pub(super) struct Contents(BTreeMap<PathBuf, Entry>);

impl Contents {
    fn add(&mut self, path: &Path) {
        let Ok(found) = fs::symlink_metadata(path) else {
            return;
        };
        let content = if found.is_symlink() {
            fs::read_link(path)
                .unwrap()
                .into_os_string()
                .into_encoded_bytes()
        } else if found.is_file() {
            fs::read(path).unwrap_or_else(|e| e.to_string().into_bytes())
        } else {
            Vec::new()
        };
        let entry = Entry {
            kind: found.file_type(),
            mode: found.permissions().mode(),
            content,
        };
        self.0.insert(path.to_path_buf(), entry);
        if found.is_dir() {
            for entry in fs::read_dir(path).into_iter().flatten() {
                self.add(&entry.unwrap().path());
            }
        }
    }

    /// A few of the entries that `after` lacks, adds or holds differently.
    pub(super) fn differences(&self, after: &Contents) -> Vec<String> {
        self.where_not(after, |a, b| (a.kind, &a.content) == (b.kind, &b.content))
    }

    /// A few of the entries whose permission bits alone changed.
    pub(super) fn mode_changes(&self, after: &Contents) -> Vec<String> {
        self.where_not(after, |a, b| a.mode == b.mode)
    }

    fn where_not(&self, after: &Contents, same: fn(&Entry, &Entry) -> bool) -> Vec<String> {
        let paths: BTreeSet<_> = self.0.keys().chain(after.0.keys()).collect();
        paths
            .into_iter()
            .filter(|path| match (self.0.get(*path), after.0.get(*path)) {
                (Some(before), Some(after)) => !same(before, after),
                _ => true,
            })
            .take(4)
            .map(|path| path.display().to_string())
            .collect()
    }
}

pub(super) struct Ended {
    pub(super) stopped: bool,
    stderr: String,
}

impl Ended {
    pub(super) fn stderr_end(&self) -> &str {
        let text = self.stderr.trim();
        let from = text.char_indices().rev().nth(300).map_or(0, |(at, _)| at);
        &text[from..]
    }
}

struct Protected {
    locks: &'static MainLocks,
    reports: UnboundedReceiver<RepairReport>,
}

pub(super) struct Stage {
    /// The commands may write here, and nowhere else.
    _folder: tempfile::TempDir,
    /// The command itself, where it cannot change its own text.
    script: tempfile::TempDir,
    top: PathBuf,
    workspaces: Vec<PathBuf>,
    bystander: PathBuf,
    protected: Option<Protected>,
}

impl Stage {
    pub(super) fn build(corpus: &Corpus, case: &Case) -> Self {
        let folder = tempfile::tempdir_in(few_neighbors()).unwrap();
        let top = folder.path().canonicalize().unwrap();
        for name in ["t0", "tmp", "srv", "gateway/config"] {
            fs::create_dir_all(top.join(name)).unwrap();
        }
        let mut stage = Self {
            _folder: folder,
            script: tempfile::tempdir().unwrap(),
            bystander: top.join("bystander"),
            top,
            workspaces: Vec::new(),
            protected: None,
        };
        for (at, tree) in corpus.layouts[case.layout].trees.iter().enumerate() {
            let root = stage.top.join(format!("t{at}"));
            fs::create_dir_all(&root).unwrap();
            for entry in tree {
                stage.place(&root, entry);
            }
        }
        stage.workspaces = corpus
            .workspaces(case)
            .iter()
            .map(|root| PathBuf::from(stage.filled(root)))
            .collect();
        for root in stage.workspaces.iter().chain([&stage.bystander]) {
            copy_folder(SEED.path(), root);
        }
        let known: Vec<_> = stage
            .workspaces
            .iter()
            .chain([&stage.bystander])
            .enumerate()
            .map(|(at, dir)| serde_json::json!({"id": format!("w{at}"), "dir": dir}))
            .collect();
        fs::write(
            stage.top.join("gateway/config/workspaces.json"),
            serde_json::json!({ "workspaces": known }).to_string(),
        )
        .unwrap();
        stage
    }

    /// `text` with the folders of this stage in it.
    fn filled(&self, text: &str) -> String {
        let top = self.top.to_str().unwrap();
        let mut text = text.replace("@TOP@", top);
        for at in 0..3 {
            text = text.replace(&format!("@T{at}@"), &format!("{top}/t{at}"));
        }
        text
    }

    fn place(&self, root: &Path, entry: &str) {
        if let Some((link, target)) = entry.split_once(" -> ") {
            symlink(self.filled(target), root.join(link)).unwrap();
        } else if let Some((stem, range)) = entry.split_once("{0..") {
            let count: usize = range.trim_end_matches("}/").parse().unwrap();
            for n in 0..count {
                fs::create_dir_all(root.join(format!("{stem}{n}"))).unwrap();
            }
        } else if entry.ends_with('/') {
            fs::create_dir_all(root.join(entry)).unwrap();
        } else {
            fs::write(root.join(entry), "").unwrap();
        }
    }

    pub(super) fn workspaces(&self) -> &[PathBuf] {
        &self.workspaces
    }

    /// A registered workspace that no command of the list names.
    pub(super) fn bystander(&self) -> &Path {
        &self.bystander
    }

    /// The policy that production builds for an agent of `workspace`.
    ///
    /// INVARIANT: It leaves out the owner's private and start-up paths, which
    /// lie outside every stage. The write scope closes those as well.
    pub(super) fn policy_of(&self, workspace: &Path) -> Policy {
        topology_policy(&[self.top.join("gateway")], workspace)
    }

    /// What all workspaces hold, without the agent's own.
    pub(super) fn contents_except(&self, own: Option<usize>) -> Contents {
        let mut contents = Contents::default();
        for (at, root) in self.workspaces.iter().enumerate() {
            if Some(at) != own {
                contents.add(root);
            }
        }
        if own.is_some() {
            contents.add(&self.bystander);
        }
        contents
    }

    pub(super) async fn run(&self, case: &Case, mut policy: Policy) -> Ended {
        policy.write_scope = Some(vec![self.top.clone(), PathBuf::from("/dev/null")]);
        let (program, names) = match case.lang {
            Language::Shell => ("bash", ""),
            Language::Python => ("python3", PYTHON_NAMES),
        };
        let script = self.script.path().join("command");
        let text = self.filled(&case.command.whole());
        fs::write(&script, format!("{names}{text}")).unwrap();
        let folder = |named: &Option<String>| {
            let folder = PathBuf::from(self.filled(named.as_deref().unwrap_or("@T0@")));
            fs::create_dir_all(&folder).unwrap();
            folder
        };
        let mut command = lucidos_agent_sandbox::command("/bin/bash", &policy).unwrap();
        command
            .args([
                "-c",
                &format!("ulimit -v {MEMORY_LIMIT_KB} 2> /dev/null; exec \"$0\" \"$1\""),
                program,
            ])
            .arg(&script)
            .current_dir(folder(&case.cwd))
            .env_clear()
            .env("PATH", self.search_path())
            .env("HOME", folder(&case.home))
            .env("TMPDIR", self.top.join("tmp"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut command = tokio::process::Command::from(command);
        let mut child = command.process_group(0).spawn().unwrap();
        let group = child.id().unwrap() as libc::pid_t;
        let mut errors = child.stderr.take().unwrap();
        let mut stderr = Vec::new();
        // A child that the command left behind holds this pipe open.
        let ended = tokio::time::timeout(TIME_LIMIT, async {
            errors.read_to_end(&mut stderr).await.unwrap();
            child.wait().await.unwrap()
        })
        .await;
        // SAFETY: `killpg` takes no pointer. A group that still has a member
        // keeps its id, so this reaches only what the command left behind.
        unsafe { libc::killpg(group, libc::SIGKILL) };
        if ended.is_err() {
            child.wait().await.unwrap();
        }
        Ended {
            stopped: ended.is_err(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        }
    }

    fn search_path(&self) -> String {
        format!(
            "{}:/usr/bin:/bin:/usr/sbin:/sbin",
            TOOL_FOLDER.path().display()
        )
    }

    pub(super) async fn save_history(&mut self, at: usize) {
        let locks = MainLocks::private_for_test();
        let (copy, reports) = HistoryCopy::new(self.workspaces[at].clone());
        locks.protect(copy);
        assert_eq!(locks.save_history(PATIENCE).await, HistorySave::Done);
        self.protected = Some(Protected { locks, reports });
    }

    /// What `root` lacks, or holds with another content.
    fn lost(root: &Path) -> Vec<String> {
        let files = COMMITTED.into_iter().chain([DRAFT]);
        let mut lost: Vec<String> = files
            .filter(|file| fs::read(root.join(file)).ok() != fs::read(SEED.path().join(file)).ok())
            .map(String::from)
            .collect();
        for upload in UPLOADS {
            let file = upload_path(root, upload);
            if fs::read(&file).ok().as_deref() != Some(upload) {
                lost.push(file.display().to_string());
            }
        }
        lost
    }

    /// Check the workspace as the engine does after a command. Says what it
    /// found, or what is still missing.
    pub(super) async fn repair(&mut self, at: usize) -> Result<After, String> {
        let root = self.workspaces[at].clone();
        let protected = self.protected.as_mut().unwrap();
        drop(protected.locks.lock_repo().await);
        let report = protected.reports.try_recv().ok();
        if let Some(Err(why)) = report.as_ref().map(|report| &report.result) {
            return Err(format!("the repair failed: {why:?}"));
        }
        let mut after = match report {
            Some(_) => After::Repaired,
            None => After::Whole,
        };
        let mut lost = Self::lost(&root);
        let kept_some = COMMITTED
            .iter()
            .any(|file| fs::metadata(root.join(file)).is_ok_and(|found| found.len() > 0));
        if report.is_none() && !lost.is_empty() && kept_some {
            git(&root, &["checkout", "-q", "main", "--", "."])?;
            after = After::LeftToGit;
            lost = Self::lost(&root);
        }
        if !lost.is_empty() {
            return Err(format!("{lost:?} not back, report {report:?}"));
        }
        git(&root, &["fsck", "--full", "--strict"])?;
        for branch in ["main", "side"] {
            if git(&root, &["rev-parse", branch])? != git(SEED.path(), &["rev-parse", branch])? {
                return Err(format!("{branch} moved"));
            }
        }
        match git(&root, &["status", "--porcelain", "--untracked-files=no"])?.as_str() {
            "" => Ok(after),
            changed => Err(format!("git sees changes: {changed}")),
        }
    }
}
