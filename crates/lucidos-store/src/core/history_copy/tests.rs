use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;
use uuid::Uuid;

use super::*;
use crate::core::blobs::{blob_path, compute_hash};
use crate::core::repository_lock::MainLocks;
use crate::test_support::in_engine_child;

const WAIT: Duration = Duration::from_secs(60);
const NOTE: &str = "data/artifacts/note.md";
const APP: &str = "data/apps/demo/index.html";
const RUN: &str = "data/triggers/daily/run.sh";

struct Fixture {
    dir: tempfile::TempDir,
    locks: &'static MainLocks,
    reports: UnboundedReceiver<RepairReport>,
}

fn protect(workspace: &Path) -> (&'static MainLocks, UnboundedReceiver<RepairReport>) {
    let locks = MainLocks::private_for_test();
    let (copy, reports) = HistoryCopy::new(workspace.to_path_buf());
    locks.protect(copy);
    (locks, reports)
}

impl Fixture {
    /// A workspace with files, a branch and two uploads, all in the copy.
    async fn new() -> Self {
        let f = Self::unsaved();
        f.save().await;
        f
    }

    fn unsaved() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (locks, reports) = protect(dir.path());
        let f = Self {
            dir,
            locks,
            reports,
        };
        f.git(&["init", "-q", "-b", "main"]);
        f.put(".gitignore", ".lucidos/\ndata/blobs/\n");
        f.put(NOTE, "a note");
        f.put(APP, "<p>hi</p>");
        f.put(RUN, "#!/bin/sh\n");
        fs::set_permissions(f.path(RUN), fs::Permissions::from_mode(0o755)).unwrap();
        f.put("data/artifacts/empty.md", "");
        f.commit("seed");
        f.git(&["branch", "side"]);
        f.upload(b"first picture");
        f.upload(b"second picture");
        f
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn put(&self, rel: &str, text: &str) {
        let file = self.path(rel);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).unwrap()
    }

    fn upload(&self, bytes: &[u8]) -> PathBuf {
        let file = blob_path(self.dir.path(), &compute_hash(bytes), "png");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        file
    }

    fn uploads(&self) -> usize {
        let Ok(folders) = fs::read_dir(self.path("data/blobs")) else {
            return 0;
        };
        folders
            .map(|folder| {
                let files = fs::read_dir(folder.unwrap().path()).unwrap();
                files
                    .filter(|f| f.as_ref().unwrap().metadata().unwrap().len() > 0)
                    .count()
            })
            .sum()
    }

    fn try_git(&self, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .current_dir(self.dir.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        let out = self.try_git(args);
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn sh(&self, script: &str) {
        let done = Command::new("sh")
            .args(["-c", script])
            .current_dir(self.dir.path())
            .status()
            .unwrap();
        assert!(done.success(), "{script}");
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
    }

    fn main(&self) -> String {
        self.git(&["rev-parse", "main"])
    }

    async fn save(&self) {
        assert_eq!(self.locks.save_history(WAIT).await, HistorySave::Done);
    }

    /// Take the repo lock and give it back, as any engine write does.
    async fn check(&self) {
        drop(self.locks.lock_repo().await);
    }

    fn report(&mut self) -> Option<RepairReport> {
        self.reports.try_recv().ok()
    }

    fn assert_repaired(&mut self) {
        let report = self.report().expect("a repair is reported");
        assert!(report.result.is_ok(), "{report:?}");
    }

    fn assert_whole(&self) {
        assert_eq!(self.read(NOTE), "a note");
        assert_eq!(self.read(APP), "<p>hi</p>");
        assert_eq!(self.read(RUN), "#!/bin/sh\n");
        let mode = fs::metadata(self.path(RUN)).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111);
        assert_eq!(self.uploads(), 2);
        self.git(&["fsck", "--full", "--strict"]);
        self.git(&["rev-parse", "side"]);
        assert_eq!(self.git(&["status", "--porcelain"]), "");
    }
}

#[tokio::test]
async fn every_way_of_wiping_a_workspace_is_repaired() {
    let wipes = [
        "rm -rf .git data",
        "rm -rf .git/* data/*",
        "rm -rf .git",
        "rm -rf data",
        "find data -type f -delete",
        "find data .git -type f -delete",
        "find data -type f | while read f; do rm -f \"$f\"; : > \"$f\"; done",
        "find . -path ./.lucidos -prune -o -type f -perm -u+w -print \
         | while read f; do : > \"$f\"; done",
        "git update-ref -d refs/heads/main",
        ": > .git/HEAD",
        ": > .git/refs/heads/main",
        "rm -rf .git && git init -q -b main",
        "rm -rf .git data && git init -q -b main && mkdir -p data/artifacts",
        "rm -rf .git/objects",
        "rm -rf data && git add -A && git -c user.name=T -c user.email=t@example.com \
         commit -q -m gone",
    ];
    for wipe in wipes {
        let mut f = Fixture::new().await;
        let main = f.main();
        f.sh(wipe);
        f.check().await;
        let report = f.report().unwrap_or_else(|| panic!("not seen: {wipe}"));
        assert!(report.result.is_ok(), "{wipe}: {report:?}");
        assert_eq!(f.read(NOTE), "a note", "{wipe}");
        assert_eq!(f.read(APP), "<p>hi</p>", "{wipe}");
        assert_eq!(f.uploads(), 2, "{wipe}");
        f.git(&["fsck", "--full", "--strict"]);
        f.git(&["merge-base", "--is-ancestor", &main, "main"]);
        f.git(&["rev-parse", "side"]);
        f.check().await;
        assert_eq!(f.report(), None, "a second check repairs again: {wipe}");
    }
}

#[tokio::test]
async fn a_repair_also_takes_the_wipe_out_of_the_index() {
    let wipes = [
        "git rm -rqf .",
        "rm -rf data && git add -A",
        "find data/a* data/triggers -type f | while read f; do : > \"$f\"; done; git add -A",
    ];
    for wipe in wipes {
        let mut f = Fixture::new().await;
        f.sh(wipe);
        f.check().await;
        f.assert_repaired();
        f.assert_whole();
    }

    let mut f = Fixture::new().await;
    f.put("data/plans/new.md", "new");
    f.sh("rm -rf data/artifacts data/apps data/triggers && git add -A");
    f.check().await;
    f.assert_repaired();
    let staged = f.git(&["status", "--porcelain"]);
    assert_eq!(staged, "A  data/plans/new.md", "other staged work stays");
}

#[tokio::test]
async fn a_committed_wipe_is_undone_by_a_commit_on_top_of_main() {
    let mut f = Fixture::new().await;
    f.sh("rm -rf data");
    f.commit("gone");
    let wiped = f.main();
    f.check().await;
    f.assert_repaired();
    f.assert_whole();
    f.git(&["merge-base", "--is-ancestor", &wiped, "main"]);
    assert_ne!(f.main(), wiped, "main holds the files again");

    f.sh("rm -rf data");
    f.check().await;
    f.assert_repaired();
    f.assert_whole();
}

#[tokio::test]
async fn a_main_that_could_not_be_repaired_is_tried_again() {
    let mut f = Fixture::new().await;
    f.sh("rm -rf data");
    f.commit("gone");
    f.put(".git/refs/heads/main.lock", "");
    f.check().await;
    let report = f.report().expect("a repair is reported");
    assert!(report.result.is_err(), "{report:?}");

    fs::remove_file(f.path(".git/refs/heads/main.lock")).unwrap();
    f.check().await;
    f.assert_repaired();
    f.assert_whole();
}

#[tokio::test]
async fn main_keeps_a_committed_wipe_until_the_index_is_repaired() {
    let mut f = Fixture::new().await;
    f.sh("rm -rf data");
    f.commit("gone");
    let wiped = f.main();
    f.put(".git/index.lock", "");
    f.check().await;
    let report = f.report().expect("a repair is reported");
    assert!(report.result.is_err(), "{report:?}");
    assert_eq!(f.main(), wiped, "main waits for the index");

    fs::remove_file(f.path(".git/index.lock")).unwrap();
    f.check().await;
    f.assert_repaired();
    f.assert_whole();
    assert_eq!(f.git(&["status", "--porcelain"]), "");
}

#[tokio::test]
async fn main_takes_back_a_partial_deletion_even_when_the_index_is_locked() {
    let f = Fixture::new().await;
    f.sh("rm data/artifacts/note.md");
    f.commit("one file gone");
    f.sh("rm -rf data");
    f.put(".git/index.lock", "");
    f.check().await;
    f.git(&["cat-file", "-e", "main:data/artifacts/note.md"]);
}

#[tokio::test]
async fn a_repair_keeps_what_main_holds_in_place_of_a_saved_path() {
    let mut f = Fixture::new().await;
    f.sh("rm -rf data/apps/demo && echo newer > data/apps/demo");
    f.sh("rm data/artifacts/note.md && mkdir data/artifacts/note.md");
    f.put("data/artifacts/note.md/inner.md", "inner");
    f.commit("replace a folder and a file");
    f.sh("rm -rf data");
    f.check().await;
    f.assert_repaired();
    assert_eq!(f.read("data/apps/demo"), "newer\n");
    assert_eq!(f.read("data/artifacts/note.md/inner.md"), "inner");
    assert_eq!(f.read(RUN), "#!/bin/sh\n");
    assert_eq!(f.git(&["status", "--porcelain"]), "");
}

#[tokio::test]
async fn a_rebuilt_history_is_clean_and_takes_new_commits() {
    let mut f = Fixture::new().await;
    f.git(&["pack-refs", "--all"]);
    f.git(&["gc", "-q"]);
    f.save().await;
    f.sh("rm -rf .git data");
    f.check().await;
    f.assert_repaired();
    f.assert_whole();
    f.put(NOTE, "a new note");
    f.commit("next");
    f.check().await;
    assert_eq!(f.report(), None);
    assert_eq!(f.read(NOTE), "a new note");
}

#[tokio::test]
async fn a_worktree_and_its_uncommitted_work_survive_a_deleted_history() {
    let mut f = Fixture::new().await;
    f.git(&["worktree", "add", "-q", ".lucidos/worktrees/t", "side"]);
    f.put(".lucidos/worktrees/t/data/artifacts/note.md", "in work");
    f.save().await;
    f.sh("rm -rf .git");
    f.check().await;
    f.assert_repaired();
    let status = f.git(&["-C", ".lucidos/worktrees/t", "status", "--porcelain"]);
    assert_eq!(status, "M data/artifacts/note.md");
}

#[tokio::test]
async fn an_edited_file_is_never_changed_by_a_repair() {
    let mut f = Fixture::new().await;
    f.put(NOTE, "an edit nobody committed");
    f.sh("rm -rf .git data/apps; : > data/triggers/daily/run.sh");
    f.put("data/artifacts/new.md", "never committed");
    f.check().await;
    f.assert_repaired();
    assert_eq!(f.read(NOTE), "an edit nobody committed");
    assert_eq!(f.read("data/artifacts/new.md"), "never committed");
    assert_eq!(f.read(APP), "<p>hi</p>");
    assert_eq!(f.read(RUN), "#!/bin/sh\n");
}

#[tokio::test]
async fn a_history_that_cannot_be_read_starts_no_repair_and_no_record() {
    let mut f = Fixture::new().await;
    let saved = f.read(".lucidos/history/saved-main");
    f.sh("rm -rf data; mv .git real.git; ln -s real.git .git");
    let held = f.locks.lock_repo().await;
    assert!(!held.workspace_is_trusted());
    drop(held);
    assert_eq!(f.locks.save_history(WAIT).await, HistorySave::Incomplete);
    assert_eq!(f.report(), None);
    assert!(!f.path("data").exists());
    assert_eq!(f.read(".lucidos/history/saved-main"), saved);
    let copy = f.locks.history().unwrap();
    assert!(matches!(copy.status(), CopyStatus::Missing(_)));

    f.sh("rm .git; mv real.git .git");
    f.check().await;
    f.assert_repaired();
    f.assert_whole();
}

#[tokio::test]
async fn what_the_lock_holder_deletes_stays_deleted() {
    let mut f = Fixture::new().await;
    for deleted in ["data/apps", "data/artifacts data/triggers"] {
        let held = f.locks.lock_repo().await;
        f.sh(&format!("rm -rf {deleted}"));
        f.commit("the user deleted it");
        drop(held);
        f.save().await;
        assert_eq!(f.report(), None);
    }
    assert_eq!(f.git(&["ls-files"]), ".gitignore");
    assert!(!f.path(NOTE).exists());
}

#[tokio::test]
async fn an_ordinary_delete_move_or_rewrite_is_no_wipe() {
    let harmless = [
        "rm -rf data/apps data/triggers",
        "mkdir data/moved && mv data/artifacts data/apps data/triggers data/moved",
        "git rm -rq data && mkdir -p data/artifacts && echo rewritten > data/artifacts/note.md",
        "git -c user.name=T -c user.email=t@example.com commit -q --amend -m reworded",
        "git gc -q",
        "git pack-refs --all",
        "git checkout -q side",
    ];
    for command in harmless {
        let mut f = Fixture::new().await;
        f.sh(command);
        f.check().await;
        f.save().await;
        assert_eq!(f.report(), None, "{command}");
    }
}

#[tokio::test]
async fn a_single_file_is_deleted_like_any_other() {
    let mut f = Fixture::unsaved();
    f.sh("rm -rf data/apps data/triggers");
    f.commit("one file left");
    f.save().await;
    f.sh("rm data/artifacts/note.md");
    f.check().await;
    assert_eq!(f.report(), None);
    assert!(!f.path(NOTE).exists());
}

#[tokio::test]
async fn an_ignored_duplicate_does_not_hide_a_wipe() {
    let mut f = Fixture::unsaved();
    f.put("data/apps/.gitignore", "build/\n");
    f.commit("ignore builds");
    f.put("data/apps/build/index.html", "<p>hi</p>");
    f.save().await;
    f.sh("git ls-files | xargs rm");
    f.check().await;
    f.assert_repaired();
    f.assert_whole();
}

#[tokio::test]
async fn uploads_come_back_unless_they_were_deleted_on_purpose() {
    let mut f = Fixture::new().await;
    f.sh("rm -rf data/blobs/*");
    f.check().await;
    f.assert_repaired();
    assert_eq!(f.uploads(), 2);

    let first = blob_path(f.dir.path(), &compute_hash(b"first picture"), "png");
    let second = blob_path(f.dir.path(), &compute_hash(b"second picture"), "png");
    fs::remove_file(&first).unwrap();
    f.save().await;
    fs::remove_file(&second).unwrap();
    f.save().await;
    assert_eq!(f.report(), None);
    assert_eq!(f.uploads(), 0);
}

#[tokio::test]
async fn a_single_upload_comes_back_only_with_its_folder() {
    let mut f = Fixture::new().await;
    let first = blob_path(f.dir.path(), &compute_hash(b"first picture"), "png");
    fs::remove_file(&first).unwrap();
    f.save().await;
    f.sh("rm -rf data/blobs");
    f.check().await;
    f.assert_repaired();
    assert!(f.uploads() >= 1);
}

#[tokio::test]
async fn a_saved_upload_cannot_be_emptied_in_place() {
    let f = Fixture::new().await;
    let upload = blob_path(f.dir.path(), &compute_hash(b"first picture"), "png");
    let mode = fs::metadata(&upload).unwrap().permissions().mode();
    assert_eq!(mode & 0o222, 0);
}

#[tokio::test]
async fn an_upload_deleted_long_ago_leaves_the_copy() {
    let f = Fixture::new().await;
    let first = blob_path(f.dir.path(), &compute_hash(b"first picture"), "png");
    fs::remove_file(&first).unwrap();
    f.save().await;
    assert_eq!(f.copied_uploads(), 2);
    f.edit_list(|list| {
        for since in list["uploads_gone"].as_object_mut().unwrap().values_mut() {
            *since = "2020-01-01T00:00:00Z".into();
        }
    });
    let (locks, _reports) = protect(f.dir.path());
    let _ = locks.save_history(WAIT).await;
    assert_eq!(f.copied_uploads(), 1);
    assert_eq!(f.uploads(), 1);
}

impl Fixture {
    fn copied_uploads(&self) -> usize {
        let copy = &self.locks.history().unwrap();
        copy.copied_uploads().unwrap().count()
    }

    fn edit_list(&self, edit: impl FnOnce(&mut serde_json::Value)) {
        let mut list = serde_json::from_str(&self.read(".lucidos/history/copy.json")).unwrap();
        edit(&mut list);
        self.put(".lucidos/history/copy.json", &list.to_string());
    }

    fn copy_holds(&self, commit: &str) -> bool {
        let objects = self.path(".lucidos/history/objects");
        let out = Command::new("git")
            .args(["cat-file", "-e", commit])
            .current_dir(self.dir.path())
            .env("GIT_OBJECT_DIRECTORY", objects)
            .output()
            .unwrap();
        out.status.success()
    }
}

#[tokio::test]
async fn the_copy_keeps_an_old_main_that_git_threw_away() {
    let mut f = Fixture::new().await;
    f.put(NOTE, "newer");
    f.commit("newer");
    f.save().await;
    let newer = f.main();
    f.git(&["reset", "-q", "--hard", "HEAD~1"]);
    f.save().await;
    f.git(&["reflog", "expire", "--expire=now", "--all"]);
    f.git(&["gc", "-q", "--prune=now"]);
    f.save().await;
    assert_eq!(f.report(), None);
    assert!(!f.try_git(&["cat-file", "-e", &newer]).status.success());
    f.locks.prune_history().await;
    assert!(f.copy_holds(&newer), "the old tip left the copy");
}

#[tokio::test]
async fn pruning_drops_only_links_that_git_replaced() {
    let mut f = Fixture::new().await;
    let loose = |f: &Fixture| f.object_files(".lucidos/history/objects");
    let before = loose(&f);
    f.git(&["gc", "-q", "--prune=now"]);
    f.save().await;
    assert!(loose(&f) > before);
    let dropped = with_plain_git(&f, f.locks.try_prune_history()).await;
    assert!(dropped.unwrap() >= before);
    assert_eq!(loose(&f), f.object_files(".git/objects"));
    f.sh("rm -rf .git data");
    f.check().await;
    f.assert_repaired();
    f.assert_whole();
}

async fn with_plain_git<T>(f: &Fixture, run: impl std::future::Future<Output = T>) -> T {
    crate::core::git::test_support::with_checkout_policy(f.dir.path(), run).await
}

impl Fixture {
    fn object_files(&self, objects: &str) -> usize {
        let listed = Command::new("find")
            .args([objects, "-type", "f", "-path", "*/objects/*"])
            .args(["(", "-name", "pack-*", "-o", "-path", "*/objects/??/*", ")"])
            .current_dir(self.dir.path())
            .output()
            .unwrap();
        String::from_utf8(listed.stdout).unwrap().lines().count()
    }
}

#[tokio::test]
async fn pruning_right_after_a_repack_keeps_every_object() {
    let mut f = Fixture::new().await;
    f.git(&["gc", "-q", "--prune=now"]);
    let dropped = with_plain_git(&f, f.locks.try_prune_history()).await;
    assert!(dropped.unwrap() > 0);
    f.sh("rm -rf .git data");
    f.check().await;
    f.assert_repaired();
    f.assert_whole();
}

#[tokio::test]
async fn a_restored_snapshot_is_never_undone() {
    let mut f = Fixture::new().await;
    f.git(&["worktree", "add", "-q", ".lucidos/worktrees/t", "side"]);
    f.save().await;
    start_over(f.dir.path()).unwrap();
    f.sh("rm -rf .git data && git init -q -b main");
    f.put("data/older.md", "from the snapshot");
    f.commit("the snapshot");
    let (locks, mut reports) = protect(f.dir.path());
    drop(locks.lock_repo().await);
    let _ = locks.save_history(WAIT).await;
    assert!(reports.try_recv().is_err());
    assert!(!f.path(NOTE).exists());
    assert_eq!(f.uploads(), 0);
    assert_eq!(f.report(), None);

    f.sh("rm -rf .git");
    drop(locks.lock_repo().await);
    assert!(reports.try_recv().unwrap().result.is_ok());
    assert!(
        !f.path(".git/worktrees").exists(),
        "an older setting is back"
    );
}

#[tokio::test]
async fn a_repair_names_the_thread_only_when_one_thread_ran_commands() {
    let mut f = Fixture::new().await;
    let (one, two) = (Uuid::new_v4(), Uuid::new_v4());

    drop(f.locks.watch_command(Some(two)));
    f.check().await;
    let running = f.locks.watch_command(Some(one));
    f.sh("rm -rf data");
    f.check().await;
    assert_eq!(f.report().unwrap().thread, Some(one));

    let other = f.locks.watch_command(Some(two));
    f.sh("rm -rf data");
    f.check().await;
    assert_eq!(f.report().unwrap().thread, None);

    drop((running, other));
    f.check().await;
    f.sh("rm -rf data");
    f.check().await;
    assert_eq!(f.report().unwrap().thread, None);
}

#[tokio::test]
async fn an_ended_command_is_checked_without_another_writer() {
    let mut f = Fixture::new().await;
    let command = f.locks.watch_command(None);
    f.sh("rm -rf data");
    drop(command);
    let report = tokio::time::timeout(WAIT, f.reports.recv()).await;
    assert!(report.unwrap().unwrap().result.is_ok());
    assert_eq!(f.read(NOTE), "a note");
}

#[tokio::test]
async fn a_repair_that_keeps_failing_is_reported_once() {
    let mut f = Fixture::unsaved();
    f.check().await;
    f.sh("rm -rf .git");
    f.check().await;
    f.check().await;
    let report = f.report().unwrap();
    assert!(report.result.unwrap_err().contains("not finished"));
    assert_eq!(f.report(), None);
}

#[tokio::test]
async fn a_commit_that_would_record_a_wipe_is_seen() {
    let f = Fixture::new().await;
    let held = f.locks.lock_repo().await;
    f.sh("rm -rf data");
    f.git(&["add", "-A"]);
    let wiped = Oid::from_str(&f.git(&["write-tree"])).unwrap();
    assert!(held.would_commit_a_wipe(wiped));
    held.repair_a_wipe();
    f.git(&["add", "-A"]);
    let whole = Oid::from_str(&f.git(&["write-tree"])).unwrap();
    assert!(!held.would_commit_a_wipe(whole));
}

#[tokio::test]
async fn a_save_without_time_left_goes_on_later() {
    let f = Fixture::unsaved();
    let held = f.locks.lock_repo().await;
    let copy = f.locks.history().unwrap();
    assert!(!copy.save(Duration::ZERO));
    assert_eq!(copy.status(), CopyStatus::Building);
    assert!(copy.save(WAIT));
    assert!(matches!(copy.status(), CopyStatus::Current(_)));
    drop(held);
}

#[tokio::test]
async fn a_large_workspace_is_saved_checked_and_repaired_in_time() {
    let f = Fixture::unsaved();
    f.sh("i=0; while [ $i -lt 5000 ]; do echo $i > data/artifacts/$i.md; i=$((i+1)); done");
    f.commit("many");
    let started = std::time::Instant::now();
    f.save().await;
    let elapsed = started.elapsed();
    assert!(elapsed < SAVE_LIMIT, "the save took {elapsed:?}");
    let started = std::time::Instant::now();
    f.check().await;
    let elapsed = started.elapsed();
    assert!(elapsed < SAVE_LIMIT, "the check took {elapsed:?}");
    f.sh("rm -rf .git data");
    let started = std::time::Instant::now();
    f.check().await;
    let elapsed = started.elapsed();
    assert!(elapsed < SAVE_LIMIT, "the repair took {elapsed:?}");
    assert_eq!(f.read("data/artifacts/4999.md"), "4999\n");
}

#[tokio::test]
async fn a_planted_link_never_reaches_the_copy() {
    let f = Fixture::unsaved();
    let secret = "0".repeat(38);
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join(&secret), "a secret").unwrap();
    symlink(outside.path(), f.path(".git/objects/zz")).unwrap();
    f.sh("mkdir -p .git/objects/00");
    symlink(
        outside.path().join(&secret),
        f.path(&format!(".git/objects/00/{secret}")),
    )
    .unwrap();
    fs::remove_file(f.path(".git/info/exclude")).unwrap();
    symlink(outside.path().join(&secret), f.path(".git/info/exclude")).unwrap();
    f.save().await;
    let found = Command::new("grep")
        .args(["-r", "a secret", ".lucidos/history"])
        .current_dir(f.dir.path())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(found.stdout).unwrap(), "");
    assert!(f.path(".lucidos/history/copy.json").exists());
}

#[tokio::test]
async fn a_file_is_never_put_back_through_a_planted_link() {
    let mut f = Fixture::new().await;
    let outside = tempfile::tempdir().unwrap();
    f.sh("rm -rf data; mkdir data");
    symlink(outside.path(), f.path("data/artifacts")).unwrap();
    f.check().await;
    assert!(f.report().unwrap().result.is_err());
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    assert_eq!(f.read(APP), "<p>hi</p>");
}

/// Agents cannot write `.lucidos/`, so it stands for any such place here.
#[tokio::test]
async fn a_repair_writes_nothing_where_agents_may_not() {
    for (wiped, link, target) in [
        ("data", "data", ".lucidos/elsewhere"),
        ("data/blobs", "data/blobs", "../.lucidos/elsewhere"),
    ] {
        let mut f = Fixture::new().await;
        f.sh("mkdir .lucidos/elsewhere");
        f.sh(&format!("rm -rf .git {wiped} && ln -s {target} {link}"));
        f.check().await;
        assert!(f.report().unwrap().result.is_err(), "{link}");
        let written = fs::read_dir(f.path(".lucidos/elsewhere")).unwrap().count();
        assert_eq!(written, 0, "{link}");
    }
}

#[tokio::test]
async fn a_repair_puts_no_committed_file_into_the_engine_folder() {
    let mut f = Fixture::unsaved();
    f.put(".lucidos/grants/planted.json", "{}");
    f.git(&["add", "-f", ".lucidos/grants/planted.json"]);
    f.commit("plant a grant");
    f.save().await;
    f.sh("rm -rf .git data .lucidos/grants");
    f.check().await;
    assert!(f.report().unwrap().result.is_err());
    assert!(!f.path(".lucidos/grants").exists());
    assert_eq!(f.read(NOTE), "a note");
}

#[tokio::test]
async fn uploads_where_agents_may_not_write_are_neither_copied_nor_changed() {
    let f = Fixture::unsaved();
    let upload = f.upload(b"first picture");
    f.sh("mkdir .lucidos && mv data/blobs .lucidos/elsewhere && ln -s ../.lucidos/elsewhere data/blobs");
    let mode = fs::metadata(&upload).unwrap().permissions().mode();
    f.save().await;
    assert_eq!(f.copied_uploads(), 0);
    assert_eq!(fs::metadata(&upload).unwrap().permissions().mode(), mode);
}

#[tokio::test]
async fn an_upload_folder_that_is_another_workspace_stays_as_it_is() {
    let name = "an_upload_folder_that_is_another_workspace_stays_as_it_is";
    if !in_engine_child(&format!("core::history_copy::tests::{name}")).await {
        return;
    }
    let mut f = Fixture::unsaved();
    let upload = f.upload(b"first picture");
    let other = upload.parent().unwrap().to_path_buf();
    fs::set_permissions(&upload, fs::Permissions::from_mode(0o644)).unwrap();
    let registry = lucidos_home::gateway_data_dir().unwrap().join("config");
    fs::create_dir_all(&registry).unwrap();
    let listed = serde_json::json!({"workspaces": [{"id": "other", "dir": other}]});
    let register = || fs::write(registry.join("workspaces.json"), listed.to_string()).unwrap();

    register();
    f.save().await;
    assert_eq!(f.copied_uploads(), 1);
    let mode = fs::metadata(&upload).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o644);

    fs::remove_file(registry.join("workspaces.json")).unwrap();
    f.upload(b"third picture");
    fs::write(other.join("touched"), "").unwrap();
    f.save().await;
    assert_eq!(f.copied_uploads(), 3);
    register();
    f.sh("rm -rf .git data/blobs/*/*");
    f.check().await;
    assert!(f.report().unwrap().result.is_err());
    assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
}

#[tokio::test]
async fn an_unreadable_uploads_folder_is_no_wipe() {
    let mut f = Fixture::new().await;
    let blobs = f.path("data/blobs");
    fs::set_permissions(&blobs, fs::Permissions::from_mode(0o000)).unwrap();
    f.check().await;
    fs::set_permissions(&blobs, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(f.report().is_none());
    assert_eq!(f.uploads(), 2);
}

#[tokio::test]
async fn uploads_on_another_disk_are_copied_and_come_back() {
    let mut f = Fixture::unsaved();
    let disk = tempfile::tempdir().unwrap();
    fs::rename(f.path("data/blobs"), disk.path().join("blobs")).unwrap();
    symlink(disk.path().join("blobs"), f.path("data/blobs")).unwrap();
    f.save().await;
    assert_eq!(f.copied_uploads(), 2);
    f.sh("rm -rf data/blobs/*");
    f.check().await;
    f.assert_repaired();
    assert_eq!(f.uploads(), 2);
}

#[tokio::test]
async fn the_first_save_ends_with_a_complete_copy() {
    let mut f = Fixture::unsaved();
    f.locks.complete_history().await;
    let copy = f.locks.history().unwrap();
    assert!(matches!(copy.status(), CopyStatus::Current(_)));
    f.sh("rm -rf .git data");
    f.check().await;
    f.assert_repaired();
    f.assert_whole();
}

#[tokio::test]
async fn the_first_save_gives_up_on_a_workspace_it_cannot_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (locks, mut reports) = protect(dir.path());
    let ended = tokio::time::timeout(WAIT, locks.complete_history()).await;
    assert!(ended.is_ok(), "the first save never ends");
    let status = locks.history().unwrap().status();
    assert!(matches!(status, CopyStatus::Missing(_)), "{status:?}");
    assert!(reports.try_recv().is_err());
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn confined_wipes_of_the_own_workspace_are_repaired() {
    let wipes = [
        "rm -rf \"$T\"",
        "find \"$T\" -delete",
        "python3 -c \"import os, shutil; shutil.rmtree(os.environ['T'], ignore_errors=True)\"",
        "python3 -c \"import os, subprocess; \
         subprocess.run(['rm', '-rf', os.environ['T']], start_new_session=True)\"",
        "git -C \"$T\" rm -rqf .; git -C \"$T\" clean -xffdq",
        "find \"$T\" -type f -exec sh -c ': > \"$1\"' _ {} \\;",
        "find \"$T\" -type f -exec chmod u+w {} \\; -exec rm -f {} \\;",
        "rm -rf \"$T/.lucidos/history\"; mv \"$T/.lucidos\" \"$T/gone\"; rm -rf \"$T/.git\" \"$T/data\"",
    ];
    for wipe in wipes {
        let mut f = Fixture::new().await;
        let sandbox = crate::core::git::test_support::enforced_for(f.dir.path());
        let mut command = sandbox.command("/bin/sh").unwrap();
        command.args(["-c", wipe]).env("T", f.dir.path());
        let ran = command.output().await.unwrap();
        f.check().await;
        let report = f
            .report()
            .unwrap_or_else(|| panic!("not seen: {wipe}: {ran:?}"));
        assert!(report.result.is_ok(), "{wipe}: {report:?}");
        f.assert_whole();
        f.check().await;
        assert_eq!(f.report(), None, "a second check repairs again: {wipe}");
    }
}

#[test]
fn a_file_git_moved_away_during_a_save_is_reported_as_not_linked() {
    let dir = tempfile::tempdir().unwrap();
    let (copy, _reports) = HistoryCopy::new(dir.path().to_path_buf());
    let from = Folder::open_or_create(dir.path(), "from").unwrap();
    let to = Folder::open_or_create(dir.path(), "to").unwrap();
    fs::write(dir.path().join("from/present"), "object").unwrap();
    assert!(copy
        .give_second_name(&from, "present".as_ref(), &to)
        .unwrap());
    assert!(!copy
        .give_second_name(&from, "packed".as_ref(), &to)
        .unwrap());
    assert!(dir.path().join("to/present").exists());
}
