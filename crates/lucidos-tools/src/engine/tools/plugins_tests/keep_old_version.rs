use super::*;
use crate::engine::tools::plugins::write_upstream_patch;
use crate::test_support::{commit_count, git_history};

const NOTE: &str = "knowhow/demo/notes.md";
const OTHER: &str = "knowhow/demo/other.md";
const EDIT: &[u8] = b"an edit nobody committed\n";

fn kept(plugin: &Plugin, rel: &str) -> bool {
    let edit = String::from_utf8(EDIT.to_vec()).unwrap();
    git_history(plugin.ws(), &format!("data/{rel}")).contains(&edit)
}

fn put(plugin: &Plugin, rel: &str, bytes: &[u8]) {
    let file = data_path(plugin.ws(), rel);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, bytes).unwrap();
}

fn lock_index(plugin: &Plugin) -> PathBuf {
    let lock = plugin.ws().join(".git/index.lock");
    std::fs::write(&lock, "").unwrap();
    lock
}

const FILES: &[(&str, &[u8])] = &[(NOTE, b"shipped\n"), (OTHER, b"shipped\n")];

#[tokio::test]
async fn an_install_keeps_files_it_did_not_install_or_writes_nothing() {
    let plugin = Plugin::boot().await;
    put(&plugin, NOTE, EDIT);
    put(&plugin, OTHER, EDIT);

    let lock = lock_index(&plugin);
    let preview = plugin.stage(MANIFEST_V1, FILES).await;
    let refusal = plugin.confirm(&preview).await.err().unwrap();
    assert!(refusal.contains("Nothing was "), "{refusal}");
    for rel in [NOTE, OTHER] {
        assert_eq!(read_data(plugin.ws(), rel).as_bytes(), EDIT, "{rel}");
    }
    std::fs::remove_file(lock).unwrap();

    let preview = plugin.stage(MANIFEST_V1, FILES).await;
    let before = commit_count(plugin.ws());
    let installed = plugin.confirm(&preview).await.unwrap();
    assert!(
        !installed.summary.contains("No copy"),
        "{}",
        installed.summary
    );
    assert_eq!(
        commit_count(plugin.ws()),
        before + 2,
        "one keep, one install"
    );
    for rel in [NOTE, OTHER] {
        assert!(kept(&plugin, rel), "{rel} was lost");
        assert_eq!(read_data(plugin.ws(), rel), "shipped\n");
    }
    plugin.done().await;
}

#[tokio::test]
async fn an_install_over_an_ignored_file_says_no_copy_was_kept() {
    let plugin = Plugin::boot().await;
    put(&plugin, ".gitignore", b"notes.md\n");
    put(&plugin, NOTE, EDIT);
    let preview = plugin.stage(MANIFEST_V1, FILES).await;

    let installed = plugin.confirm(&preview).await.unwrap();

    assert!(
        installed.summary.contains("No copy of the old version")
            && installed.summary.contains(NOTE),
        "{}",
        installed.summary
    );
    assert!(!kept(&plugin, NOTE));
    plugin.done().await;
}

#[tokio::test]
async fn an_uninstall_keeps_an_edited_file_or_deletes_nothing() {
    let plugin = Plugin::installed(FILES).await;
    put(&plugin, OTHER, EDIT);

    let lock = lock_index(&plugin);
    let preview = plugin.stage_uninstall().await.unwrap();
    let refusal = plugin.confirm_uninstall(&preview).await.err().unwrap();
    assert!(refusal.contains("Nothing was "), "{refusal}");
    assert_eq!(read_data(plugin.ws(), NOTE), "shipped\n");
    assert_eq!(read_data(plugin.ws(), OTHER).as_bytes(), EDIT);
    std::fs::remove_file(lock).unwrap();

    let preview = plugin.stage_uninstall().await.unwrap();
    let gone = plugin.confirm_uninstall(&preview).await.unwrap();
    assert!(!gone.summary.contains("No copy"), "{}", gone.summary);
    assert!(kept(&plugin, OTHER));
    assert!(!data_path(plugin.ws(), OTHER).exists());
    plugin.done().await;
}

#[tokio::test]
async fn an_uninstall_keeps_a_link_as_a_link() {
    let plugin = Plugin::installed(FILES).await;
    let target = "knowhow/mine.md";
    put(&plugin, target, EDIT);
    let link = data_path(plugin.ws(), NOTE);
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink("../mine.md", &link).unwrap();

    let preview = plugin.stage_uninstall().await.unwrap();
    plugin.confirm_uninstall(&preview).await.unwrap();

    assert!(!link.is_symlink());
    assert_eq!(read_data(plugin.ws(), target).as_bytes(), EDIT);
    let texts = git_history(plugin.ws(), &format!("data/{NOTE}"));
    assert_eq!(texts, ["../mine.md", "shipped\n"]);
    plugin.done().await;
}

#[tokio::test]
async fn a_second_upstream_patch_keeps_an_edited_first_one() {
    let (_tmp, ws) = fresh_workspace();
    let path = "artifacts/plugin-local-changes/demo/proposed-v1.0.0.patch";
    let held = crate::engine::git_ops::lock_workspace_repo().await;
    for (patch, on_disk) in [("first", None), ("second", Some(EDIT))] {
        if let Some(edit) = on_disk {
            std::fs::write(data_path(&ws, path), edit).unwrap();
        }
        let saved = write_upstream_patch(&held, &ws, path, patch, "Patch")
            .await
            .unwrap();
        assert!(saved.not_kept.is_empty());
    }
    let edit = std::str::from_utf8(EDIT).unwrap();
    let texts = git_history(&ws, &format!("data/{path}"));
    assert_eq!(texts, ["second", edit, "first"]);
}
