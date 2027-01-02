use std::os::unix::fs::symlink;

use super::*;

struct Folders {
    _root: tempfile::TempDir,
    vault: PathBuf,
    open: PathBuf,
}

/// A bare repository at `dir`, as far as git's own test looks.
fn git_folder(dir: &Path) {
    for sub in ["objects/pack", "objects/info", "refs"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    std::fs::write(dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

impl Folders {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let top = root.path().canonicalize().unwrap();
        let (vault, open) = (top.join("vault"), top.join("open"));
        git_folder(&vault.join("diary/.git"));
        git_folder(&open.join(".git"));
        Self {
            _root: root,
            vault,
            open,
        }
    }

    fn reaches(&self, root: &Path) -> io::Result<bool> {
        reaches(root, std::slice::from_ref(&self.vault))
    }
}

#[test]
fn an_ordinary_repository_and_a_plain_folder_reach_nothing_private() {
    let at = Folders::new();
    assert!(!at.reaches(&at.open).unwrap());
    let plain = at.open.with_file_name("plain");
    std::fs::create_dir(&plain).unwrap();
    assert!(!at.reaches(&plain).unwrap());
    assert!(!at.reaches(&at.open.with_file_name("gone")).unwrap());
    assert!(at.reaches(&at.vault.join("diary")).unwrap());
    assert!(!reaches(&at.vault.join("diary"), &[]).unwrap());
}

#[test]
fn a_subfolder_reaches_what_its_repository_reaches() {
    let at = Folders::new();
    let sub = at.open.join("src/deep");
    std::fs::create_dir_all(&sub).unwrap();
    assert!(!at.reaches(&sub).unwrap());
    symlink(
        at.vault.join("diary/.git/objects/pack"),
        at.open.join(".git/objects/linked"),
    )
    .unwrap();
    assert!(at.reaches(&sub).unwrap());
}

#[test]
fn a_git_folder_that_git_skips_does_not_hide_the_one_above() {
    let at = Folders::new();
    symlink(at.vault.join("diary"), at.open.join(".git/linked")).unwrap();
    let sub = at.open.join("sub");
    std::fs::create_dir_all(sub.join(".git/objects")).unwrap();
    std::fs::create_dir_all(sub.join(".git/refs")).unwrap();
    std::fs::write(sub.join(".git/HEAD"), "nonsense").unwrap();
    assert!(at.reaches(&sub).unwrap());
    std::fs::write(sub.join(".git/HEAD"), "ref: refs/heads/main").unwrap();
    assert!(!at.reaches(&sub).unwrap());
}

#[test]
fn each_pointer_file_is_followed() {
    let at = Folders::new();
    let git = at.open.join(".git");
    let store = at.vault.join("diary/.git");

    std::fs::write(git.join("commondir"), format!("{}\n", store.display())).unwrap();
    assert!(at.reaches(&at.open).unwrap(), "commondir");
    std::fs::remove_file(git.join("commondir")).unwrap();

    let list = git.join("objects/info/alternates");
    std::fs::write(&list, "#comment\n\n../../../vault/diary/.git/objects\n").unwrap();
    assert!(at.reaches(&at.open).unwrap(), "a relative alternate");
    std::fs::write(&list, format!("{}\n", git.join("objects").display())).unwrap();
    assert!(!at.reaches(&at.open).unwrap(), "an alternate naming itself");

    let elsewhere = at.open.with_file_name("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(elsewhere.join(".git"), "gitdir: ../vault/diary/.git\n").unwrap();
    assert!(at.reaches(&elsewhere).unwrap(), "a relative .git file");
}

#[test]
fn a_clone_source_named_without_its_suffix_is_checked() {
    let at = Folders::new();
    let bare = at.open.with_file_name("bare.git");
    git_folder(&bare);
    symlink(at.vault.join("diary"), bare.join("linked")).unwrap();
    assert!(at.reaches(&at.open.with_file_name("bare")).unwrap());
}

#[test]
fn a_pointer_that_cannot_be_read_is_an_error_and_a_pipe_never_blocks() {
    let at = Folders::new();
    let list = at.open.join(".git/objects/info/alternates");
    std::fs::write(&list, "\"/quoted\\057path\"\n").unwrap();
    assert!(at.reaches(&at.open).is_err());
    std::fs::write(&list, vec![b'#'; MAX_POINTER_BYTES as usize + 1]).unwrap();
    assert!(at.reaches(&at.open).is_err());
    std::fs::remove_file(&list).unwrap();

    let pipe = std::ffi::CString::new(list.as_os_str().as_bytes()).unwrap();
    // SAFETY: `pipe` is a valid path that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    assert!(!at.reaches(&at.open).unwrap());
}
