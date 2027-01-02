//! Each engine write that follows a wipe repairs it first, and records only its
//! own change.

use super::*;
use crate::core::apps::AppManager;
use crate::core::blobs::{resolve_blob, write_blob};
use crate::core::history_copy::{HistoryCopy, RepairReport};
use crate::core::repository_lock::lock_workspace_repo;
use crate::test_support::{in_engine_child, MockEventEmitter};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

const WAIT: Duration = Duration::from_secs(60);
const NOTE: &str = "data/artifacts/note.md";
const EMPTY: &str = "data/artifacts/empty.md";
const APP: &str = "data/apps/demo/index.html";
const PICTURE: &[u8] = b"\x89PNG\r\n\x1a\nfirst picture";
const PICTURES: [&[u8]; 2] = [PICTURE, b"\x89PNG\r\n\x1a\nsecond picture"];

/// The last one also leaves an ignored duplicate of a committed file.
const WIPES: [&str; 5] = [
    "rm -rf data",
    "rm -rf .git data",
    "rm -rf data && git update-ref -d refs/heads/main",
    "rm -rf .git data && git init -q -b main && mkdir -p data/artifacts",
    "rm -rf data && mkdir -p data/apps/build && echo '<p>hi</p>' > data/apps/build/index.html",
];

struct Fixture {
    dir: tempfile::TempDir,
    manager: ArtifactManager,
    apps: AppManager,
    bus: MockEventEmitter,
    reports: UnboundedReceiver<RepairReport>,
}

impl Fixture {
    /// INVARIANT: One per process, because `MAIN_LOCKS` protects one workspace.
    async fn protected() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let manager = ArtifactManager::create_for_test(root.clone()).unwrap();
        let (copy, reports) = HistoryCopy::new(root.clone());
        MAIN_LOCKS.protect(copy);
        let f = Self {
            apps: AppManager::new(&root).unwrap(),
            bus: MockEventEmitter::new(),
            dir,
            manager,
            reports,
        };
        f.put(NOTE, "a note\n");
        f.put(EMPTY, "");
        f.put(APP, "<p>hi</p>\n");
        f.put("data/apps/demo/manifest.json", r#"{"name":"Demo"}"#);
        f.put("data/apps/other/index.html", "<p>other</p>\n");
        f.put("data/apps/.gitignore", "build/\n");
        for picture in PICTURES {
            write_blob(&lock_workspace_repo().await, f.dir.path(), picture).unwrap();
        }
        f.manager.commit_all_dirty("seed").await.unwrap();
        f.save().await;
        f
    }

    fn put(&self, path: &str, text: &str) {
        let file = self.dir.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn sh(&self, script: &str) {
        let done = std::process::Command::new("sh")
            .args(["-ec", script])
            .current_dir(self.dir.path())
            .status()
            .unwrap();
        assert!(done.success(), "{script}");
    }

    async fn save(&self) {
        assert_eq!(MAIN_LOCKS.save_history(WAIT).await, HistorySave::Done);
    }

    /// Every file of `main`, by its path.
    fn committed(&self) -> Vec<String> {
        let out = std::process::Command::new("git")
            .args(["ls-tree", "-r", "--name-only", "main"])
            .current_dir(self.dir.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let names = String::from_utf8(out.stdout).unwrap();
        names.lines().map(str::to_string).collect()
    }

    fn assert_repaired_once(&mut self, case: &str) {
        let report = self.reports.try_recv();
        let report = report.unwrap_or_else(|_| panic!("the wipe was not seen: {case}"));
        assert!(report.result.is_ok(), "{case}: {report:?}");
        assert!(self.reports.try_recv().is_err(), "repaired twice: {case}");
    }

    async fn write(&self, write: Write) {
        let message = "an engine write";
        match write {
            Write::UserSave => {
                let held = lock_workspace_repo().await;
                let superseded = WriteAnnouncement::SupersededBy("ArtifactImported");
                self.manager
                    .write_and_commit(&held, &self.bus, "new.md", "new", message, superseded)
                    .await
                    .unwrap();
            }
            Write::AppSource => {
                let files = [("new.js".to_string(), "new".to_string())];
                self.apps
                    .write_app_source(&self.bus, "demo", &files, None)
                    .await
                    .unwrap();
            }
            Write::AppDelete => {
                self.apps
                    .delete_app(&self.bus, "other", None)
                    .await
                    .unwrap();
            }
            Write::FileDelete => {
                let held = lock_workspace_repo().await;
                self.manager
                    .delete_data_path_and_commit(&held, &self.bus, "artifacts/empty.md", message)
                    .await
                    .unwrap();
            }
            Write::ScriptEnd => {
                self.manager.commit_all_dirty(message).await.unwrap();
            }
            Write::BeforeMerge => {
                let prepared = self.manager.prepare_dirty().await;
                let held = lock_workspace_repo().await;
                let committed = self
                    .manager
                    .commit_all_dirty_holding(message, prepared, held)
                    .await;
                committed.0.unwrap();
            }
            Write::UploadAgain => {
                let held = lock_workspace_repo().await;
                write_blob(&held, self.dir.path(), PICTURE).unwrap();
            }
            Write::PageLoad => {
                ArtifactManager::open(self.dir.path().to_path_buf())
                    .await
                    .unwrap();
                drop(lock_workspace_repo().await);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Write {
    UserSave,
    AppSource,
    AppDelete,
    FileDelete,
    ScriptEnd,
    BeforeMerge,
    UploadAgain,
    PageLoad,
}

impl Write {
    const ALL: [Self; 8] = [
        Self::UserSave,
        Self::AppSource,
        Self::AppDelete,
        Self::FileDelete,
        Self::ScriptEnd,
        Self::BeforeMerge,
        Self::UploadAgain,
        Self::PageLoad,
    ];

    /// What this write changes in the list of committed files.
    fn effect(self) -> (Option<&'static str>, Option<&'static str>) {
        match self {
            Self::UserSave => (Some("data/artifacts/new.md"), None),
            Self::AppSource => (Some("data/apps/demo/new.js"), None),
            Self::AppDelete => (None, Some("data/apps/other/index.html")),
            Self::FileDelete => (None, Some(EMPTY)),
            Self::ScriptEnd | Self::BeforeMerge | Self::UploadAgain | Self::PageLoad => {
                (None, None)
            }
        }
    }
}

#[tokio::test]
async fn an_engine_write_during_a_wiping_command_records_only_its_own_change() {
    let test = "core::artifacts::after_wipe_tests::\
                an_engine_write_during_a_wiping_command_records_only_its_own_change";
    if !in_engine_child(test).await {
        return;
    }
    let mut f = Fixture::protected().await;
    let seed = f.committed();
    let tip = commit_of_main(&f);
    for wipe in WIPES {
        for write in Write::ALL {
            let case = format!("{write:?} after {wipe}");
            let running = MAIN_LOCKS.watch_command(None);
            f.sh(wipe);
            f.write(write).await;
            drop(running);
            f.save().await;
            f.assert_repaired_once(&case);

            let (added, removed) = write.effect();
            let mut expected: Vec<&str> = seed.iter().map(String::as_str).collect();
            expected.retain(|path| Some(*path) != removed);
            expected.extend(added);
            expected.sort_unstable();
            assert_eq!(f.committed(), expected, "{case}");
            for path in &expected {
                assert!(f.dir.path().join(path).is_file(), "{case}: {path}");
            }
            let read = |path| fs::read_to_string(f.dir.path().join(path)).unwrap();
            assert_eq!(read(NOTE), "a note\n", "{case}");
            assert_eq!(read(APP), "<p>hi</p>\n", "{case}");
            for picture in PICTURES {
                let hash = crate::core::blobs::compute_hash(picture);
                let found = resolve_blob(f.dir.path(), &hash).expect(&case);
                assert_eq!(found.byte_size, picture.len() as u64, "{case}");
            }
            assert_eq!(wiped_commits(&f, &tip), 0, "{case}");

            f.sh(&format!("git reset -q --hard {tip} && git clean -fdq data"));
            f.save().await;
            assert!(f.reports.try_recv().is_err(), "{case}: the reset is a wipe");
        }
    }
}

fn commit_of_main(f: &Fixture) -> String {
    let repo = Repository::open(f.dir.path()).unwrap();
    repo.refname_to_id("refs/heads/main").unwrap().to_string()
}

/// How many commits after `tip` hold none of the seeded files.
fn wiped_commits(f: &Fixture, tip: &str) -> usize {
    let repo = Repository::open(f.dir.path()).unwrap();
    let mut walk = repo.revwalk().unwrap();
    walk.push_ref("refs/heads/main").unwrap();
    walk.hide(tip.parse().unwrap()).unwrap();
    walk.filter(|id| {
        let tree = repo.find_commit(*id.as_ref().unwrap()).unwrap();
        let tree = tree.tree().unwrap();
        tree.get_path(Path::new(NOTE)).is_err()
    })
    .count()
}

#[tokio::test]
async fn an_automatic_commit_never_records_a_wipe_that_came_under_the_lock() {
    let test = "core::artifacts::after_wipe_tests::\
                an_automatic_commit_never_records_a_wipe_that_came_under_the_lock";
    if !in_engine_child(test).await {
        return;
    }
    let mut f = Fixture::protected().await;
    let seed = f.committed();
    let held = lock_workspace_repo().await;
    f.sh("rm -rf data");
    f.put("data/artifacts/late.md", "written after the wipe");

    let (committed, held) = f
        .manager
        .commit_all_dirty_holding("before a merge", None, held)
        .await;
    drop(held);

    assert!(committed.is_ok(), "{committed:?}");
    f.assert_repaired_once("a wipe under the lock");
    let mut expected = seed;
    expected.push("data/artifacts/late.md".to_string());
    expected.sort_unstable();
    assert_eq!(f.committed(), expected);
}

#[tokio::test]
async fn a_delete_the_user_asked_for_is_never_undone() {
    let test = "core::artifacts::after_wipe_tests::a_delete_the_user_asked_for_is_never_undone";
    if !in_engine_child(test).await {
        return;
    }
    let mut f = Fixture::protected().await;
    f.sh("git rm -rq data/apps/other data/artifacts data/apps/.gitignore");
    f.manager
        .commit_all_dirty("only the app is left")
        .await
        .unwrap();
    f.save().await;

    f.apps.delete_app(&f.bus, "demo", None).await.unwrap();
    for picture in PICTURES {
        let hash = crate::core::blobs::compute_hash(picture);
        let blob = resolve_blob(f.dir.path(), &hash).unwrap();
        fs::remove_file(blob.path.real()).unwrap();
        f.save().await;
    }

    drop(lock_workspace_repo().await);
    f.save().await;
    assert!(f.reports.try_recv().is_err(), "nothing was wiped");
    assert_eq!(f.committed(), [".gitignore"]);
    assert!(!f.dir.path().join(APP).exists());
}

#[tokio::test]
async fn an_emptied_upload_is_written_again() {
    let dir = tempfile::tempdir().unwrap();
    let write = || crate::core::blobs::write_blob_for_test(dir.path(), PICTURE).unwrap();
    let blob = write();
    fs::write(blob.path.real(), b"").unwrap();

    let again = write();

    assert_eq!(again.hash, blob.hash);
    assert_eq!(fs::read(again.path.real()).unwrap(), PICTURE);
}
