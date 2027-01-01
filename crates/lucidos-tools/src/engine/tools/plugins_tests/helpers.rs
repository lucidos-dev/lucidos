use std::path::PathBuf;

use super::*;
use std::io::Write;

pub(super) async fn install_from_source_with_bus(
    workspace_path: &Path,
    bus: &dyn EventBusEmitter,
    source_str: &str,
    overwrite: bool,
) -> Result<String, String> {
    let source = detect_source(source_str)?;
    let (_scratch, plugin_root, source_type) =
        fetch_source(workspace_path, &source, &CloneAccess::unconfined())?;
    let write = install_from_unpacked_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        workspace_path,
        bus,
        &plugin_root,
        InstallContext::plain(source_type, overwrite),
    )
    .await?;
    Ok(write.summary)
}

pub(super) const FIXTURE_MANIFEST: &str = r#"
id = "fixture-plugin"
version = "0.1.0"
name = "Fixture Plugin"
description = "test"
source = "https://github.com/x/y"
"#;

pub(super) fn running() -> Result<semver::Version, String> {
    crate::engine::release_notices::running_release()
}

pub(super) fn build_archive(
    tmp: &Path,
    archive_name: &str,
    manifest: &str,
    files: &[(&str, &[u8])],
) -> PathBuf {
    let archive_path = tmp.join(archive_name);
    let file = std::fs::File::create(&archive_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts: zip::write::SimpleFileOptions =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("manifest.toml", opts).unwrap();
    zip.write_all(manifest.as_bytes()).unwrap();
    for (path, body) in files {
        zip.start_file(*path, opts).unwrap();
        zip.write_all(body).unwrap();
    }
    zip.finish().unwrap();
    archive_path
}

pub(super) fn build_fixture_archive(tmp: &Path, knowhow_body: &str) -> PathBuf {
    build_archive(
        tmp,
        "fixture.lucidos-plugin",
        FIXTURE_MANIFEST,
        &[
            ("knowhow/fixture.md", knowhow_body.as_bytes()),
            (
                "triggers/fixture/fixture.md",
                b"---\nname: Fixture\n---\nrun me",
            ),
        ],
    )
}

pub(super) fn extract_to(tmp: &Path, archive: &Path) -> PathBuf {
    let dest = tmp.join("unpacked");
    std::fs::create_dir_all(&dest).unwrap();
    super::source::extract_zip(archive, &dest).unwrap();
    dest
}

pub(super) fn fresh_workspace() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().to_path_buf();
    std::fs::create_dir_all(p.join("data")).unwrap();
    git2::Repository::init(&p).unwrap();
    (tmp, p)
}

pub(super) async fn read_events(
    pool: &sqlx::PgPool,
    event_type: &str,
    id: &str,
) -> Vec<serde_json::Value> {
    let rows: Vec<(serde_json::Value,)> = sqlx::query_as(
        r#"SELECT payload FROM events
           WHERE event_type = $1 AND aggregate_id = $2
           ORDER BY sequence ASC"#,
    )
    .bind(event_type)
    .bind(id)
    .fetch_all(pool)
    .await
    .expect("query events");
    rows.into_iter().map(|(p,)| p).collect()
}

pub(super) fn recorded_only(
    entries: &[(&str, &[&str])],
) -> std::collections::BTreeMap<String, super::registry::PluginBaseline> {
    entries
        .iter()
        .map(|(id, files)| {
            let baseline = super::registry::PluginBaseline {
                files: files.iter().map(|f| f.to_string()).collect(),
                ..Default::default()
            };
            (id.to_string(), baseline)
        })
        .collect()
}

pub(super) fn only_removals(paths: &[&str]) -> UpdatePlan {
    UpdatePlan {
        removals: paths.iter().map(|p| p.to_string()).collect(),
        ..Default::default()
    }
}

pub(super) fn removing(plan: &UpdatePlan) -> Reviewed<'_> {
    Reviewed {
        plan,
        keep_local_changes: true,
    }
}
