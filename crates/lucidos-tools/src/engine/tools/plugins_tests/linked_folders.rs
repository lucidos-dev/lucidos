use std::os::unix::fs::symlink;

use super::*;
use crate::engine::ports::tools::ConfirmedUninstall;
use crate::engine::tools::plugins::{
    confirm_pending_uninstall, stage_uninstall_request, PLUGIN_UNINSTALL_REQUEST_PREFIX,
};

const NOTE: &str = "knowhow/demo/notes.md";
const OLD: &str = "knowhow/demo/old.md";
const TOP: &str = "knowhow/top.md";
const ICON_LINE: &str = "icon = \"media/icon.svg\"\n";

struct Outside(tempfile::TempDir);

impl Outside {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mine.txt"), "mine").unwrap();
        Self(dir)
    }

    /// Moves `data/<rel>` out of the workspace and links to it from there.
    fn taking(plugin: &Plugin, rel: &str) -> Self {
        let outside = Self::new();
        let inside = data_path(plugin.ws(), rel);
        if inside.exists() {
            copy_tree(&inside, outside.0.path());
            std::fs::remove_dir_all(&inside).unwrap();
        }
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        symlink(outside.0.path(), &inside).unwrap();
        outside
    }

    fn content(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files = Vec::new();
        collect(self.0.path(), &mut files);
        files.sort();
        files
    }
}

fn collect(dir: &Path, files: &mut Vec<(PathBuf, Vec<u8>)>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.push((path.clone(), Vec::new()));
            collect(&path, files);
        } else {
            files.push((path.clone(), std::fs::read(&path).unwrap()));
        }
    }
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn head(ws: &Path) -> Option<git2::Oid> {
    let repo = git2::Repository::open(ws).unwrap();
    let head = repo.head().ok()?.target();
    head
}

fn assert_names(error: &str, rel: &str) {
    assert!(error.contains(&format!("data/{rel}")), "{error}");
    assert!(error.contains("link"), "{error}");
}

impl Plugin {
    async fn try_stage(&self, manifest: &str, files: &[(&str, &[u8])]) -> Result<String, String> {
        let tag = uuid::Uuid::new_v4().to_string();
        let source = build_source(self.sources.path(), &tag, manifest, files);
        stage_install_request(&self.engine, source.to_str().unwrap()).await
    }

    pub(super) async fn stage_uninstall(&self) -> Result<serde_json::Value, String> {
        let staged = stage_uninstall_request(&self.engine, "demo").await?;
        let preview = staged
            .strip_prefix(PLUGIN_UNINSTALL_REQUEST_PREFIX)
            .unwrap();
        Ok(serde_json::from_str(preview).unwrap())
    }

    pub(super) async fn confirm_uninstall(
        &self,
        preview: &serde_json::Value,
    ) -> Result<ConfirmedUninstall, String> {
        let id = preview["uninstall_id"].as_str().unwrap();
        confirm_pending_uninstall(&self.engine, id, false, None).await
    }

    async fn refuses_to_confirm(&self, preview: &serde_json::Value, rel: &str) {
        let before = head(self.ws());
        let error = self.confirm(preview).await.err().expect("refused");
        assert_names(&error, rel);
        assert_eq!(head(self.ws()), before, "a refusal commits nothing");
    }
}

#[tokio::test]
async fn an_install_refuses_a_folder_linked_outside_data() {
    let files: &[(&str, &[u8])] = &[(NOTE, NOTES.as_bytes()), (TOP, b"top\n")];
    let plugin = Plugin::boot().await;
    let preview = plugin.stage(MANIFEST_V1, files).await;
    let outside = Outside::taking(&plugin, "knowhow/demo");
    let before = outside.content();

    plugin.refuses_to_confirm(&preview, NOTE).await;
    let error = plugin.try_stage(MANIFEST_V1, files).await.unwrap_err();
    assert_names(&error, NOTE);
    assert_eq!(outside.content(), before);
    assert!(!data_path(plugin.ws(), TOP).exists(), "nothing was written");
    plugin.done().await;
}

#[tokio::test]
async fn an_update_refuses_a_folder_linked_outside_data() {
    let v2: &[(&str, &[u8])] = &[(NOTE, NOTES_V2.as_bytes()), (TOP, b"new top\n")];
    let plugin = Plugin::installed(&[
        (NOTE, NOTES.as_bytes()),
        (OLD, TOPIC.as_bytes()),
        (TOP, b"top\n"),
    ])
    .await;
    let preview = plugin.stage(MANIFEST_V2, v2).await;
    assert_eq!(preview["removes"], serde_json::json!([OLD]));
    let outside = Outside::taking(&plugin, "knowhow/demo");
    let before = outside.content();

    plugin.refuses_to_confirm(&preview, NOTE).await;
    assert_names(&plugin.try_stage(MANIFEST_V2, v2).await.unwrap_err(), NOTE);
    let only_drops: &[(&str, &[u8])] = &[(TOP, b"new top\n")];
    let error = plugin.try_stage(MANIFEST_V2, only_drops).await.unwrap_err();
    assert_names(&error, "knowhow/demo/");
    assert_eq!(outside.content(), before);
    assert_eq!(read_data(plugin.ws(), TOP), "top\n");
    plugin.done().await;
}

#[tokio::test]
async fn an_update_refuses_to_save_copies_through_a_link() {
    let v2: &[(&str, &[u8])] = &[(TOP, b"shipped, second\n")];
    let plugin = Plugin::installed(&[(TOP, b"shipped, first\n")]).await;
    write_data(plugin.ws(), TOP, "my edit\n");
    let preview = plugin.stage(MANIFEST_V2, v2).await;
    let outside = Outside::taking(&plugin, "artifacts/plugin-local-changes");
    let before = outside.content();

    plugin.refuses_to_confirm(&preview, SAVED).await;
    assert_names(&plugin.try_stage(MANIFEST_V2, v2).await.unwrap_err(), SAVED);
    assert_eq!(outside.content(), before);
    assert_eq!(read_data(plugin.ws(), TOP), "my edit\n");

    write_data(plugin.ws(), TOP, "shipped, first\n");
    plugin.update(MANIFEST_V2, v2).await;
    assert_eq!(outside.content(), before, "nothing needed a saved copy");
    plugin.done().await;
}

#[tokio::test]
async fn an_uninstall_refuses_a_folder_linked_outside_data() {
    let plugin = Plugin::installed(&[(NOTE, NOTES.as_bytes()), (TOP, b"top\n")]).await;
    let preview = plugin.stage_uninstall().await.unwrap();
    let outside = Outside::taking(&plugin, "knowhow/demo");
    let before = outside.content();

    let error = plugin.confirm_uninstall(&preview).await.err().unwrap();
    assert_names(&error, NOTE);
    assert_names(&plugin.stage_uninstall().await.unwrap_err(), NOTE);
    assert_eq!(outside.content(), before);
    assert_eq!(read_data(plugin.ws(), TOP), "top\n", "nothing was deleted");
    plugin.done().await;
}

#[tokio::test]
async fn pictures_are_never_written_or_deleted_through_a_link() {
    let pictures = "plugin-media/demo";
    let manifest = format!("{MANIFEST_V1}{ICON_LINE}");
    let manifest_v2 = format!("{MANIFEST_V2}{ICON_LINE}");
    let v1: &[(&str, &[u8])] = &[(TOP, b"top\n"), ("media/icon.svg", b"<svg/>")];
    let v2: &[(&str, &[u8])] = &[(TOP, b"top\n"), ("media/icon.svg", b"<svg></svg>")];
    let plugin = Plugin::boot().await;
    plugin.update(&manifest, v1).await;
    let staged_update = plugin.stage(&manifest_v2, v2).await;
    let staged_uninstall = plugin.stage_uninstall().await.unwrap();
    let outside = Outside::taking(&plugin, "plugin-media");
    let before = outside.content();

    plugin.refuses_to_confirm(&staged_update, pictures).await;
    let uninstall = plugin.confirm_uninstall(&staged_uninstall).await;
    assert_names(&uninstall.err().unwrap(), pictures);
    let staged = plugin.try_stage(&manifest_v2, v2).await;
    assert_names(&staged.unwrap_err(), pictures);
    assert_names(&plugin.stage_uninstall().await.unwrap_err(), pictures);
    assert_eq!(outside.content(), before);
    assert_eq!(read_data(plugin.ws(), TOP), "top\n");
    plugin.done().await;
}

#[tokio::test]
async fn a_proposed_patch_is_never_written_through_a_link() {
    let plugin = Plugin::installed(&[(TOP, b"top\n")]).await;
    write_data(plugin.ws(), TOP, "my edit\n");
    let outside = Outside::taking(&plugin, "artifacts/plugin-local-changes");
    let before = outside.content();

    let error = propose_local_patch_upstream(&plugin.engine, "demo", None)
        .await
        .err()
        .unwrap();
    assert_names(
        &error,
        "artifacts/plugin-local-changes/demo/proposed-v1.0.0.patch",
    );
    assert_eq!(outside.content(), before);
    plugin.done().await;
}

#[tokio::test]
async fn a_whole_data_folder_linked_elsewhere_keeps_working() {
    let plugin = Plugin::boot().await;
    let data = plugin.ws().join(crate::core::DATA_DIR);
    let elsewhere = tempfile::tempdir().unwrap();
    copy_tree(&data, elsewhere.path());
    std::fs::remove_dir_all(&data).unwrap();
    symlink(elsewhere.path(), &data).unwrap();

    plugin
        .update(MANIFEST_V1, &[(TOP, b"top\n"), (OLD, b"old\n")])
        .await;
    write_data(plugin.ws(), TOP, "my edit\n");
    let (_, report) = plugin.update(MANIFEST_V2, &[(TOP, b"new top\n")]).await;
    assert!(!report.expect("the edit is reported").saved_paths.is_empty());
    assert_eq!(read_data(plugin.ws(), TOP), "new top\n");
    assert!(!elsewhere.path().join(OLD).exists());

    let preview = plugin.stage_uninstall().await.unwrap();
    plugin
        .confirm_uninstall(&preview)
        .await
        .expect("uninstalled");
    assert!(!elsewhere.path().join(TOP).exists());
    plugin.done().await;
}
