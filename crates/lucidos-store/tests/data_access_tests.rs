//! Which `data/` paths the engine opens for a read, a write or a delete.

use lucidos_store::core::agent_sandbox::FileAccessCheck;
use lucidos_store::core::data_access::*;
use lucidos_store::core::pinned_path::{swap_hook, PinnedPath};
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

type Pin = fn(&Path, &str) -> io::Result<PinnedPath>;
const PINS: [Pin; 3] = [pin_data_read, pin_data_write, pin_data_removal];

fn workspace() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap().join("ws");
    std::fs::create_dir_all(root.join("data/artifacts")).unwrap();
    std::fs::create_dir_all(root.join(".lucidos/artifacts")).unwrap();
    std::fs::write(root.join("data/artifacts/note.md"), "note").unwrap();
    (tmp, root)
}

fn relink_data(root: &Path, target: &Path) {
    std::fs::rename(root.join("data"), root.join("aside")).unwrap();
    symlink(target, root.join("data")).unwrap();
}

#[test]
fn an_ordinary_path_and_a_moved_data_folder_are_served() {
    let (tmp, root) = workspace();
    for pin in PINS {
        assert!(pin(&root, "artifacts/note.md").is_ok());
    }
    let moved = tmp.path().join("volume");
    std::fs::create_dir_all(moved.join("artifacts")).unwrap();
    relink_data(&root, &moved);
    for pin in PINS {
        assert!(pin(&root, "artifacts/note.md").is_ok());
    }
}

#[test]
fn a_data_folder_relinked_onto_a_private_folder_is_refused() {
    let (tmp, root) = workspace();
    let private = tmp.path().canonicalize().unwrap().join("vault");
    std::fs::create_dir_all(private.join("artifacts")).unwrap();
    lucidos_home::private::replace_paths(
        &lucidos_home::private::workspace_paths_file(&root),
        &[],
        std::slice::from_ref(&private),
    )
    .unwrap();
    relink_data(&root, &private);
    for pin in PINS {
        let err = pin(&root, "artifacts/note.md").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }
}

#[test]
fn a_data_folder_relinked_onto_engine_state_takes_no_write_or_delete() {
    let (_tmp, root) = workspace();
    relink_data(&root, &root.join(".lucidos"));
    for pin in [pin_data_write as Pin, pin_data_removal] {
        assert!(pin(&root, "artifacts/note.md").is_err());
    }
}

#[test]
fn a_note_may_link_to_an_ordinary_folder_but_never_to_a_hidden_one() {
    let (tmp, root) = workspace();
    let top = tmp.path().canonicalize().unwrap();
    let (notes, vault) = (top.join("notes"), top.join("vault"));
    for (dir, text) in [(&notes, "text"), (&vault, "hidden text")] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("a.md"), text).unwrap();
    }
    lucidos_home::private::replace_paths(
        &lucidos_home::private::workspace_paths_file(&root),
        &[],
        std::slice::from_ref(&vault),
    )
    .unwrap();
    let access = FileAccessCheck::for_workspace(&root);
    let link = root.join("data/knowhow");

    symlink(&notes, &link).unwrap();
    assert_eq!(read_note(&access, &link.join("a.md")).unwrap(), "text");

    let (moved, target) = (link.clone(), vault.clone());
    swap_hook::before_next_use(&notes.join("a.md"), move || {
        std::fs::remove_file(&moved).unwrap();
        symlink(target, moved).unwrap();
    });
    assert_eq!(read_note(&access, &link.join("a.md")).unwrap(), "text");

    let refused = read_note(&access, &link.join("a.md")).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn a_tree_linked_out_of_data_is_refused() {
    let (tmp, root) = workspace();
    std::fs::rename(root.join("data/artifacts"), root.join("aside")).unwrap();
    symlink(tmp.path(), root.join("data/artifacts")).unwrap();
    for pin in PINS {
        assert!(pin(&root, "artifacts/note.md").is_err());
    }
}

#[test]
fn nothing_inside_git_takes_a_write_or_a_delete() {
    let (tmp, root) = workspace();
    let repo = root.join("data/artifacts/repo");
    std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
    std::fs::write(repo.join(".git/config"), "[core]").unwrap();
    symlink(".git", repo.join("linked")).unwrap();
    symlink(".git/config", repo.join("settings")).unwrap();
    let check_all = || {
        for bad in [
            "artifacts/repo/.git",
            "artifacts/repo/.git/config",
            "artifacts/repo/.git/hooks/post-checkout",
            "artifacts/repo/.GIT/config",
            "artifacts/repo/.g\u{200c}it/config",
            "artifacts/repo/linked/config",
        ] {
            for pin in [pin_data_write as Pin, pin_data_removal] {
                let err = pin(&root, bad).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{bad}");
            }
        }
        assert!(pin_data_write(&root, "artifacts/repo/settings").is_err());
        assert!(pin_data_read(&root, "artifacts/repo/.git/config").is_ok());
        for good in [
            "artifacts/repo/.gitignore",
            "artifacts/repo/.gitattributes",
            "artifacts/repo/.github/ci.yml",
        ] {
            for pin in PINS {
                assert!(pin(&root, good).is_ok(), "{good}");
            }
        }
        for link in ["artifacts/repo/linked", "artifacts/repo/settings"] {
            assert!(pin_data_removal(&root, link).is_ok(), "{link}");
        }
    };
    check_all();
    let moved = tmp.path().join("volume");
    std::fs::rename(root.join("data"), &moved).unwrap();
    symlink(&moved, root.join("data")).unwrap();
    check_all();
}

#[test]
fn a_workspace_that_lies_inside_a_git_folder_still_takes_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join(".git/ws");
    std::fs::create_dir_all(root.join("data/artifacts")).unwrap();
    assert!(pin_data_write(&root, "artifacts/note.md").is_ok());
    assert!(pin_data_write(&root, "artifacts/repo/.git/config").is_err());
}

#[test]
fn a_workspace_inside_data_takes_no_write_and_no_delete() {
    const CHILD: &str = "LUCIDOS_TEST_WORKSPACE_INSIDE_DATA";
    if let Some(home) = std::env::var_os(CHILD) {
        let root = Path::new(&home).canonicalize().unwrap().join("ws");
        let inner = root.join("data/artifacts/inner");
        let config = root.with_file_name("gateway").join("config");
        for dir in [&inner.join("data"), &config] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let pins = [pin_data_write as Pin, pin_data_removal];
        for pin in pins {
            assert!(pin(&root, "artifacts/inner/data/note.md").is_ok());
        }
        let register = |dir: &Path| {
            let listed = serde_json::json!({"workspaces": [{"id": "inner", "dir": dir}]});
            std::fs::write(config.join("workspaces.json"), listed.to_string()).unwrap();
        };
        register(&inner);
        for pin in pins {
            assert!(pin(&root, "artifacts/inner/data/note.md").is_err());
            assert!(pin(&root, "artifacts/beside.md").is_ok());
        }
        assert!(pin_data_removal(&root, "artifacts").is_err());
        assert!(pin_data_read(&root, "artifacts/inner/data/note.md").is_ok());
        register(&root.join("data"));
        for pin in pins {
            assert!(pin(&root, "data/note.md").is_err());
        }
        register(&root);
        for pin in pins {
            assert!(pin(&root, "data/note.md").is_ok());
        }
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("HOME", home.path())
        .env(lucidos_home::GATEWAY_DATA_ENV, home.path().join("gateway"))
        .env(CHILD, home.path())
        .args([
            "--exact",
            "a_workspace_inside_data_takes_no_write_and_no_delete",
        ])
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && log.contains("1 passed"), "{log}");
}
