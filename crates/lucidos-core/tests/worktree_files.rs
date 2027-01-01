mod common;

pub use lucidos_core::{core, engine, ports};
pub mod test_support {
    pub use crate::common::*;
}

use crate::engine::git_ops::worktrees_dir;
use lucidos_core::engine::worktree_artifacts::WORKTREE_WORKSPACE_MARKER;
use lucidos_core::engine::worktree_files::*;
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

const MANIFEST: &str = "data/apps/a1/manifest.json";

struct Fixture {
    _tmp: tempfile::TempDir,
    workspace: PathBuf,
    worktree: PathBuf,
    outside: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let top = tmp.path().canonicalize().unwrap();
    let workspace = top.join("ws");
    let worktree = worktrees_dir(&workspace).join("thread-1");
    let outside = top.join("outside");
    fs::create_dir_all(&worktree).unwrap();
    fs::create_dir_all(outside.join("data/apps/a1")).unwrap();
    fs::write(outside.join("file"), "outside").unwrap();
    fs::write(outside.join(WORKTREE_WORKSPACE_MARKER), "outside").unwrap();
    fs::write(outside.join(MANIFEST), "outside").unwrap();
    Fixture {
        _tmp: tmp,
        workspace,
        worktree,
        outside,
    }
}

impl Fixture {
    async fn write(&self, repo_id: Option<&str>) -> io::Result<()> {
        write_marker(&self.workspace, &self.worktree, repo_id).await
    }

    async fn read(&self) -> io::Result<String> {
        read_marker(&self.workspace, &self.worktree).await
    }

    async fn manifest(&self) -> io::Result<String> {
        read_in_worktree(&self.workspace, &self.worktree, Path::new(MANIFEST)).await
    }

    fn owner(&self) -> String {
        self.workspace.to_string_lossy().into_owned()
    }

    fn hide(&self, path: PathBuf) {
        lucidos_home::private::replace_paths(
            &lucidos_home::private::workspace_paths_file(&self.workspace),
            &[],
            &[path],
        )
        .unwrap();
    }

    fn assert_outside_untouched(&self) {
        for name in ["file", WORKTREE_WORKSPACE_MARKER, MANIFEST] {
            let text = fs::read_to_string(self.outside.join(name)).unwrap();
            assert_eq!(text, "outside", "{name}");
        }
        assert!(!self.outside.join("missing").exists());
    }
}

fn make_fifo(path: &Path) {
    let made = std::process::Command::new("mkfifo").arg(path).status();
    assert!(made.unwrap().success());
}

#[tokio::test]
async fn the_marker_names_the_workspace_and_an_external_repository() {
    let f = fixture();
    f.write(None).await.unwrap();
    assert_eq!(f.read().await.unwrap(), f.owner());
    f.write(Some("rid")).await.unwrap();
    assert_eq!(f.read().await.unwrap(), format!("{}\nrid", f.owner()));
}

#[tokio::test]
async fn whatever_was_planted_at_the_marker_is_unread_and_then_replaced() {
    let f = fixture();
    let marker = f.worktree.join(WORKTREE_WORKSPACE_MARKER);
    let plants: [&dyn Fn(); 3] = [
        &|| symlink(f.outside.join("file"), &marker).unwrap(),
        &|| symlink(f.outside.join("missing"), &marker).unwrap(),
        &|| make_fifo(&marker),
    ];
    for plant in plants {
        plant();
        f.read().await.unwrap_err();
        f.write(None).await.unwrap();
        f.assert_outside_untouched();
        assert!(fs::symlink_metadata(&marker).unwrap().is_file());
        assert_eq!(f.read().await.unwrap(), f.owner());
        fs::remove_file(&marker).unwrap();
    }
}

#[tokio::test]
async fn a_worktree_folder_swapped_for_a_link_is_refused() {
    let f = fixture();
    fs::remove_dir(&f.worktree).unwrap();
    symlink(&f.outside, &f.worktree).unwrap();
    f.write(None).await.unwrap_err();
    f.read().await.unwrap_err();
    f.manifest().await.unwrap_err();
    f.assert_outside_untouched();

    let other_thread = worktrees_dir(&f.workspace).join("thread-2");
    fs::rename(&f.outside, &other_thread).unwrap();
    fs::remove_file(&f.worktree).unwrap();
    symlink(&other_thread, &f.worktree).unwrap();
    f.write(None).await.unwrap_err();
    f.read().await.unwrap_err();
    f.manifest().await.unwrap_err();
    let marker = fs::read_to_string(other_thread.join(WORKTREE_WORKSPACE_MARKER));
    assert_eq!(marker.unwrap(), "outside");
}

#[tokio::test]
async fn a_missing_worktree_is_not_created() {
    let f = fixture();
    fs::remove_dir(&f.worktree).unwrap();
    f.write(None).await.unwrap_err();
    assert!(!f.worktree.exists());
}

#[tokio::test]
async fn an_app_manifest_reads_only_from_inside_its_worktree() {
    let f = fixture();
    let manifest = f.worktree.join(MANIFEST);
    fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    fs::write(&manifest, "{}").unwrap();
    assert_eq!(f.manifest().await.unwrap(), "{}");

    fs::remove_file(&manifest).unwrap();
    symlink(f.outside.join("file"), &manifest).unwrap();
    f.manifest().await.unwrap_err();

    let other_thread = worktrees_dir(&f.workspace).join("thread-2");
    fs::create_dir(&other_thread).unwrap();
    fs::write(other_thread.join("notes"), "another thread's").unwrap();
    fs::remove_file(&manifest).unwrap();
    symlink(other_thread.join("notes"), &manifest).unwrap();
    f.manifest().await.unwrap_err();

    fs::remove_file(&manifest).unwrap();
    make_fifo(&manifest);
    f.manifest().await.unwrap_err();

    fs::remove_file(&manifest).unwrap();
    fs::write(&manifest, "{}").unwrap();
    f.hide(manifest.clone());
    let refused = f.manifest().await.unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
}

#[tokio::test]
async fn a_worktrees_folder_on_another_disk_and_a_worktree_elsewhere_work() {
    let mut f = fixture();
    let shared = worktrees_dir(&f.workspace);
    let moved = f.outside.join("volume");
    fs::rename(&shared, &moved).unwrap();
    symlink(&moved, &shared).unwrap();
    for worktree in [f.worktree.clone(), moved.join("thread-1")] {
        f.worktree = worktree;
        f.write(None).await.unwrap();
        assert_eq!(f.read().await.unwrap(), f.owner());
        fs::remove_file(f.worktree.join(WORKTREE_WORKSPACE_MARKER)).unwrap();
    }
    f.worktree = f.workspace.join("legacy-worktree");
    fs::create_dir_all(&f.worktree).unwrap();
    f.write(None).await.unwrap();
    assert_eq!(f.read().await.unwrap(), f.owner());

    f.hide(f.worktree.clone());
    f.read().await.unwrap_err();
    f.write(None).await.unwrap_err();
}
