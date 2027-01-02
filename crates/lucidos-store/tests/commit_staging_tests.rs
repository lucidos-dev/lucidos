//! What a workspace commit stores for each path under `data/`.

mod common;

use common::held_repo_lock;
use lucidos_store::core::{
    add_data_changes, commit_data_paths_added, commit_data_paths_with_overrides, commit_index,
    reset_index_to_head, UnreadableNested,
};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

const HIDDEN: &str = "text the agent may not read";

struct Fixture {
    _tmp: tempfile::TempDir,
    workspace: PathBuf,
    hidden: PathBuf,
    repo: git2::Repository,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let top = tmp.path().canonicalize().unwrap();
    let (workspace, hidden) = (top.join("ws"), top.join("hidden"));
    fs::create_dir_all(workspace.join("data/artifacts")).unwrap();
    fs::create_dir(&hidden).unwrap();
    fs::write(hidden.join("note.md"), HIDDEN).unwrap();
    let repo = git2::Repository::init(&workspace).unwrap();
    Fixture {
        _tmp: tmp,
        workspace,
        hidden,
        repo,
    }
}

impl Fixture {
    fn data(&self, rel: &str) -> PathBuf {
        self.workspace.join("data").join(rel)
    }

    fn commit(&self, rel: &str) -> Result<String, git2::Error> {
        commit_data_paths_added(
            &held_repo_lock(),
            &self.workspace,
            &[rel.to_string()],
            "test",
        )
    }

    fn head_entry(&self, repo_path: &str) -> (i32, Vec<u8>) {
        let tree = self.repo.head().unwrap().peel_to_tree().unwrap();
        let entry = tree.get_path(Path::new(repo_path)).unwrap();
        let blob = self.repo.find_blob(entry.id()).unwrap();
        (entry.filemode(), blob.content().to_vec())
    }

    fn history_holds(&self, text: &str) -> bool {
        let odb = self.repo.odb().unwrap();
        let mut held = false;
        odb.foreach(|id| {
            let object = odb.read(*id).unwrap();
            held |= String::from_utf8_lossy(object.data()).contains(text);
            true
        })
        .unwrap();
        held
    }
}

#[test]
fn a_commit_never_stores_a_file_from_behind_a_linked_folder() {
    let f = fixture();
    symlink(&f.hidden, f.data("artifacts/out")).unwrap();

    let committed = f.commit("artifacts/out/note.md");

    assert!(!f.history_holds(HIDDEN), "the hidden text is in git");
    assert!(committed.is_err());
}

#[test]
fn a_link_is_committed_as_a_link() {
    let f = fixture();
    let target = f.hidden.join("note.md");
    symlink(&target, f.data("artifacts/latest.md")).unwrap();

    f.commit("artifacts/latest.md").unwrap();

    let (mode, text) = f.head_entry("data/artifacts/latest.md");
    assert_eq!(mode, i32::from(git2::FileMode::Link));
    assert_eq!(text, target.to_str().unwrap().as_bytes());
    assert!(!f.history_holds(HIDDEN));
}

type Route = dyn Fn(&Fixture) -> Result<String, git2::Error>;

#[test]
fn a_file_that_takes_a_folders_name_is_committed() {
    const FILE: &str = "artifacts/notes";
    let from_disk = |f: &Fixture| f.commit(FILE);
    let from_a_buffer = |f: &Fixture| {
        let buffer = [(FILE.to_string(), b"file".to_vec(), 0o100644)];
        commit_data_paths_with_overrides(
            &held_repo_lock(),
            &f.workspace,
            &[FILE.to_string()],
            &buffer,
            &[],
            "test",
        )
    };
    let from_a_scan = |f: &Fixture| {
        let mut index = f.repo.index()?;
        let base = reset_index_to_head(&f.repo, &mut index)?;
        add_data_changes(&f.repo, &mut index, UnreadableNested::Refuse)?;
        index.write()?;
        commit_index(&f.repo, "test", base)
    };
    let routes: [&Route; 3] = [&from_disk, &from_a_buffer, &from_a_scan];
    for (route, commit) in routes.iter().enumerate() {
        let f = fixture();
        fs::create_dir(f.data(FILE)).unwrap();
        fs::write(f.data("artifacts/notes/a.md"), "note").unwrap();
        fs::write(f.data("artifacts/first.md"), "first").unwrap();
        f.commit("artifacts/first.md").unwrap();
        f.commit("artifacts/notes/a.md").unwrap();
        fs::remove_dir_all(f.data(FILE)).unwrap();
        fs::write(f.data(FILE), "file").unwrap();

        commit(&f).unwrap();

        let tree = f.repo.head().unwrap().peel_to_tree().unwrap();
        let entry = tree.get_path(Path::new("data/artifacts/notes")).unwrap();
        let kind = entry.kind();
        assert_eq!(kind, Some(git2::ObjectType::Blob), "route {route}");
        assert_eq!(f.head_entry("data/artifacts/notes").1, b"file");
    }
}

#[test]
fn a_folder_linked_inside_its_own_tree_still_commits() {
    let f = fixture();
    fs::create_dir(f.data("artifacts/real")).unwrap();
    fs::write(f.data("artifacts/real/note.md"), "ours").unwrap();
    symlink("real", f.data("artifacts/alias")).unwrap();

    f.commit("artifacts/alias/note.md").unwrap();

    let (_, text) = f.head_entry("data/artifacts/alias/note.md");
    assert_eq!(text, b"ours");
}

#[test]
fn a_data_folder_on_another_disk_still_commits() {
    let f = fixture();
    let moved = f.workspace.with_file_name("moved");
    fs::rename(f.workspace.join("data"), &moved).unwrap();
    symlink(&moved, f.workspace.join("data")).unwrap();
    fs::write(moved.join("artifacts/note.md"), "ours").unwrap();
    fs::write(moved.join("top.md"), "ours").unwrap();

    f.commit("artifacts/note.md").unwrap();
    f.commit("top.md").unwrap();

    assert_eq!(f.head_entry("data/artifacts/note.md").1, b"ours");
    assert_eq!(f.head_entry("data/top.md").1, b"ours");
}

const SEED: &[(&str, &str)] = &[
    (".gitattributes", "*.txt text eol=lf\n"),
    (".gitignore", "*.tmp\n"),
    ("same.md", "same"),
    ("edited.md", "before"),
    ("gone.md", "gone"),
    ("tool.sh", "tool"),
    ("lines.txt", "one\n"),
    ("file-then-folder", "file"),
    ("folder-then-file/inner.md", "inner"),
    ("file-then-link", "file"),
    ("Reports/first.md", "first"),
    ("tracked.tmp", "before"),
];

/// Every kind of change a workspace can hold, on top of [`SEED`].
fn change_everything(f: &Fixture) {
    let write = |rel: &str, text: &str| {
        let path = f.data("artifacts").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    let at = |rel: &str| f.data("artifacts").join(rel);
    write("edited.md", "after");
    write("tracked.tmp", "after");
    write("lines.txt", "one\r\ntwo\r\n");
    write("new/deep/file.md", "new");
    fs::rename(at("Reports"), at("reports")).unwrap();
    write("reports/second.md", "second");
    write("ignored.tmp", "ignored");
    write("new.sh", "new tool");
    for tool in ["tool.sh", "new.sh"] {
        fs::set_permissions(at(tool), fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::remove_file(at("gone.md")).unwrap();
    fs::remove_file(at("file-then-folder")).unwrap();
    write("file-then-folder/inner.md", "inner");
    fs::remove_dir_all(at("folder-then-file")).unwrap();
    write("folder-then-file", "file");
    fs::remove_file(at("file-then-link")).unwrap();
    symlink("same.md", at("file-then-link")).unwrap();
    fs::remove_file(at("link-then-file")).unwrap();
    write("link-then-file", "file");
    symlink(&f.hidden, at("new-link")).unwrap();
    commit_in_nested_repo(&at("nested"), "second");
    commit_in_nested_repo(&at("new-nested"), "first");
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"caf\xe9.md");
        fs::write(f.data("artifacts").join(name), "latin-1 name").unwrap();
    }
}

fn commit_in_nested_repo(at: &Path, message: &str) {
    let repo = git2::Repository::init(at).unwrap();
    let who = git2::Signature::now("Test", "test@example.com").unwrap();
    let tree = repo.index().unwrap().write_tree().unwrap();
    let tree = repo.find_tree(tree).unwrap();
    let parent = repo.head().ok().map(|head| head.peel_to_commit().unwrap());
    let parents: Vec<_> = parent.iter().collect();
    repo.commit(Some("HEAD"), &who, &who, message, &tree, &parents)
        .unwrap();
}

fn stage_with_git(index: &mut git2::Index) {
    index
        .add_all(["data"], git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.update_all(["data"], None).unwrap();
}

fn described(index: &git2::Index) -> Vec<String> {
    let is_file = |mode| mode & 0o170000 == 0o100000;
    index
        .iter()
        .map(|e| {
            let stat = is_file(e.mode).then(|| {
                let times = [e.ctime, e.mtime].map(|t| (t.seconds(), t.nanoseconds()));
                (times, e.dev, e.ino, e.uid, e.gid, e.file_size)
            });
            let path = String::from_utf8_lossy(&e.path);
            format!("{path} {:o} {} {stat:?}", e.mode, e.id)
        })
        .collect()
}

#[test]
fn staging_records_what_git_records_for_every_kind_of_change() {
    for setting in [
        None,
        Some(("core.ignorecase", true)),
        Some(("core.filemode", false)),
        Some(("core.symlinks", false)),
    ] {
        let f = fixture();
        for (rel, text) in SEED {
            let path = f.data("artifacts").join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        symlink("same.md", f.data("artifacts/link-then-file")).unwrap();
        commit_in_nested_repo(&f.data("artifacts/nested"), "first");
        let mut index = f.repo.index().unwrap();
        let base = reset_index_to_head(&f.repo, &mut index).unwrap();
        for tracked in ["tracked.tmp", "nested"] {
            let path = Path::new("data/artifacts").join(tracked);
            index.add_path(&path).unwrap();
        }
        stage_with_git(&mut index);
        index.write().unwrap();
        commit_index(&f.repo, "seed", base).unwrap();
        change_everything(&f);
        if let Some((name, value)) = setting {
            let mut config = f.repo.config().unwrap();
            config.set_bool(name, value).unwrap();
        }

        let staged = |stage: &dyn Fn(&git2::Repository, &mut git2::Index)| {
            let repo = git2::Repository::open(&f.workspace).unwrap();
            let mut index = repo.index().unwrap();
            let head = repo.head().unwrap().peel_to_tree().unwrap();
            index.read_tree(&head).unwrap();
            let before = described(&index);
            stage(&repo, &mut index);
            (before, described(&index))
        };
        let (seed, by_git) = staged(&|_, index| stage_with_git(index));
        let (_, by_us) =
            staged(&|repo, index| add_data_changes(repo, index, UnreadableNested::Refuse).unwrap());

        assert_eq!(by_us, by_git, "{setting:?}");
        let changed = by_git.iter().filter(|entry| !seed.contains(entry)).count();
        assert!(changed >= 11, "{setting:?} staged {changed}: {by_git:#?}");
        let has = |start: &str| by_git.iter().any(|entry| entry.starts_with(start));
        assert!(has("data/artifacts/nested 160000 "), "{by_git:#?}");
        let config = f.repo.config().unwrap().snapshot().unwrap();
        let ignores_case = config.get_bool("core.ignorecase").unwrap_or(false);
        assert_eq!(has("data/artifacts/Reports/second.md "), ignores_case);
    }
}
