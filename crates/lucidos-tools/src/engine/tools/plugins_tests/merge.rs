use super::super::helpers::{
    build_archive, extract_to, fresh_workspace, only_removals, recorded_only, removing, running,
};
use super::super::{
    confirm_pending_install, install_from_unpacked_with_bus, prepare_install_request,
    remove_dropped_files, stage_install_request, write_shipped_files, CloneAccess, InstallContext,
    InstalledPlugins, InstalledPluginsRead, LocalChangeReport, LocalChangeWrites, LucidosEngine,
    PendingInstallsMap, Reviewed, SourceType, PLUGIN_INSTALL_REQUEST_PREFIX,
};
use super::*;

use crate::core::plugins::validate_tree;
use crate::engine::event_bus::{BusEvent, MockEventBus, SystemEvent};
use crate::engine::thread_events::permission::side_effect::SideEffectCategory;
use crate::engine::tools::plugins::registry::{PluginBaseline, ShippedTriggers};
use crate::engine::trigger_writes::TriggerWrite;
use crate::test_support::{boot_mock_engine, setup_test_db, teardown_test_db};
use crate::triggers::config::{TriggerConfig, TriggerRun};
use crate::triggers::definition::{write_trigger_definition, TriggerDefinition};
use std::path::PathBuf;
use std::sync::Arc;

fn patch_for(ws: &Path, baseline: &PluginBaseline) -> Option<String> {
    super::local_patch(ws, baseline.commit.as_deref()?, &baseline.files)
}

fn plan_for(ws: &Path, baseline: &PluginBaseline, planned: &[PlannedFile]) -> UpdatePlan {
    super::plan_update(ws, "demo", baseline, planned, &BTreeSet::new())
}

const MANIFEST_V1: &str = r#"
id = "demo"
version = "1.0.0"
name = "Demo"
description = "test"
source = "https://github.com/example-org/example-repo"
"#;

const MANIFEST_V2: &str = r#"
id = "demo"
version = "2.0.0"
name = "Demo"
description = "test"
source = "https://github.com/example-org/example-repo"
"#;

const MANIFEST_V3: &str = r#"
id = "demo"
version = "3.0.0"
name = "Demo"
description = "test"
source = "https://github.com/example-org/example-repo"
"#;

const NOTES: &str = "# Notes\nintro\nalpha\nbravo\ncharlie\ndelta\necho\nfoxtrot\n";

const NOTES_V2: &str = "# Notes\nintro (v2)\nalpha\nbravo\ncharlie\ndelta\necho\nfoxtrot\n";

const NOTES_V3: &str = "# Notes\nintro (v3)\nalpha\nbravo\ncharlie\ndelta\necho\nfoxtrot\n";

const USER_SECTION: &str = "\n## Outlook snapshot\npeek-safe, EXAMINE only\n";

const TRIGGER_TOML: &str = "name = \"Watcher\"\n\n[[on]]\nevent_type = \"FooHappened\"\n\n[run]\ntype = \"intent\"\nintent = \"do the thing\"\n";

fn notes_with_user_section(body: &str) -> String {
    format!("{}{}", body, USER_SECTION)
}

fn data_path(ws: &Path, rel: &str) -> PathBuf {
    ws.join(crate::core::DATA_DIR).join(rel)
}

fn read_data(ws: &Path, rel: &str) -> String {
    std::fs::read_to_string(data_path(ws, rel)).expect("read data file")
}

fn write_data(ws: &Path, rel: &str, body: &str) {
    let p = data_path(ws, rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn stage(ws: &Path, tag: &str, manifest: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let dir = ws.join("staging").join(tag);
    std::fs::create_dir_all(&dir).unwrap();
    let archive = build_archive(&dir, "v.lucidos-plugin", manifest, files);
    extract_to(&dir, &archive)
}

fn recorded_install_commit(bus: &MockEventBus) -> String {
    bus.emitted_events()
        .iter()
        .rev()
        .find_map(|e| match e {
            BusEvent::System(SystemEvent::PluginInstalled { manifest, .. }) => manifest
                .get("commit")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            _ => None,
        })
        .expect("install must record its commit")
}

fn baseline(bus: &MockEventBus, files: &[&str]) -> PluginBaseline {
    PluginBaseline {
        commit: Some(recorded_install_commit(bus)),
        files: files.iter().map(|s| s.to_string()).collect(),
        triggers: shipped_watch(files),
    }
}

fn shipped_watch(files: &[&str]) -> ShippedTriggers {
    files
        .iter()
        .filter(|rel| **rel == WATCH)
        .map(|rel| {
            let mut shipped = TriggerDefinition::from_toml(TRIGGER_TOML).unwrap();
            shipped.slug = "watch".to_string();
            (rel.to_string(), shipped.as_registered("demo").unwrap())
        })
        .collect()
}

fn committed_blob(ws: &Path, commit: &str, rel: &str) -> String {
    let repo = git2::Repository::open(ws).unwrap();
    let tree = repo
        .revparse_single(commit)
        .unwrap()
        .peel_to_commit()
        .unwrap()
        .tree()
        .unwrap();
    let entry = tree
        .get_path(Path::new(&format!("data/{}", rel)))
        .unwrap_or_else(|e| panic!("{} must be in the install commit: {}", rel, e));
    let blob = repo.find_blob(entry.id()).unwrap();
    String::from_utf8(blob.content().to_vec()).unwrap()
}

fn in_commit(ws: &Path, commit: &str, rel: &str) -> bool {
    let repo = git2::Repository::open(ws).unwrap();
    let tree = repo
        .revparse_single(commit)
        .unwrap()
        .peel_to_commit()
        .unwrap()
        .tree()
        .unwrap();
    tree.get_path(Path::new(&format!("data/{}", rel))).is_ok()
}

#[derive(Debug)]
struct UpdateOutcome {
    merged: Vec<String>,
    conflicted: Vec<String>,
    replaced: Vec<String>,
    restored: Vec<String>,
    removed: Vec<String>,
    saved_paths: Vec<String>,
    removes: Vec<String>,
    removed_files: Vec<String>,
}

async fn install_first(ws: &Path, bus: &MockEventBus, files: &[(&str, &[u8])]) {
    let root = stage(ws, "v1", MANIFEST_V1, files);
    install_from_unpacked_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        ws,
        bus,
        &root,
        InstallContext::plain(SourceType::Archive, false),
    )
    .await
    .expect("first install must succeed");
}

async fn update(
    ws: &Path,
    bus: &MockEventBus,
    manifest: &str,
    files: &[(&str, &[u8])],
    baseline: &PluginBaseline,
    keep_local_changes: bool,
) -> UpdateOutcome {
    let version = crate::core::plugins::parse_manifest(manifest)
        .expect("fixture manifest must parse")
        .version;
    let root = stage(ws, &version, manifest, files);
    let (_, planned) = validate_tree(&root).expect("staged tree must validate");
    let plan = plan_for(ws, baseline, &planned);
    assert!(
        plan.detect_drift(ws).is_none(),
        "the plan was just built, so nothing can have drifted yet"
    );
    let removes = plan.removes();
    let write = install_from_unpacked_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        ws,
        bus,
        &root,
        InstallContext {
            reviewed: Some(Reviewed {
                plan: &plan,
                keep_local_changes,
            }),
            ..InstallContext::plain(SourceType::Archive, true)
        },
    )
    .await
    .expect("update must succeed");
    let (merged, conflicted, replaced, restored, removed, saved_paths) = write
        .local_changes
        .map(|r| {
            (
                r.merged,
                r.conflicted,
                r.replaced,
                r.restored,
                r.removed,
                r.saved_paths,
            )
        })
        .unwrap_or_default();
    UpdateOutcome {
        merged,
        conflicted,
        replaced,
        restored,
        removed,
        saved_paths,
        removes,
        removed_files: write.removed_files,
    }
}

#[tokio::test]
async fn clean_merge_keeps_the_user_hunk_and_takes_upstreams() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;

    write_data(&ws, "knowhow/notes.md", &notes_with_user_section(NOTES));
    let base = baseline(&bus, &["knowhow/notes.md"]);

    let outcome = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
        &base,
        true,
    )
    .await;

    assert_eq!(outcome.merged, vec!["knowhow/notes.md".to_string()]);
    assert!(outcome.conflicted.is_empty() && outcome.replaced.is_empty());
    let on_disk = read_data(&ws, "knowhow/notes.md");
    assert!(
        on_disk.contains("intro (v2)"),
        "upstream's change must land: {on_disk}"
    );
    assert!(
        on_disk.contains("## Outlook snapshot"),
        "the user's section must survive: {on_disk}"
    );
    assert!(
        !on_disk.contains("<<<<<<<"),
        "a clean merge must not write markers: {on_disk}"
    );
    assert!(
        outcome.saved_paths.is_empty(),
        "a kept edit needs no copy aside"
    );
}

#[tokio::test]
async fn install_commit_records_upstream_not_merged() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    write_data(&ws, "knowhow/notes.md", &notes_with_user_section(NOTES));
    let base = baseline(&bus, &["knowhow/notes.md"]);

    update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
        &base,
        true,
    )
    .await;

    let commit = recorded_install_commit(&bus);
    assert_eq!(
        committed_blob(&ws, &commit, "knowhow/notes.md"),
        NOTES_V2,
        "the install commit must be a byte-exact copy of what v2 shipped"
    );
    assert!(
        read_data(&ws, "knowhow/notes.md").contains("## Outlook snapshot"),
        "while the working tree keeps the merge"
    );
}

#[tokio::test]
async fn patch_carries_forward_across_two_updates() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    write_data(&ws, "knowhow/notes.md", &notes_with_user_section(NOTES));

    let base_v1 = baseline(&bus, &["knowhow/notes.md"]);
    let first = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
        &base_v1,
        true,
    )
    .await;
    assert_eq!(first.merged, vec!["knowhow/notes.md".to_string()]);

    let base_v2 = baseline(&bus, &["knowhow/notes.md"]);
    let second = update(
        &ws,
        &bus,
        MANIFEST_V3,
        &[("knowhow/notes.md", NOTES_V3.as_bytes())],
        &base_v2,
        true,
    )
    .await;

    assert_eq!(
        second.merged,
        vec!["knowhow/notes.md".to_string()],
        "the second update must still see a local patch to merge"
    );
    let on_disk = read_data(&ws, "knowhow/notes.md");
    assert!(
        on_disk.contains("intro (v3)"),
        "v3's change must land: {on_disk}"
    );
    assert!(
        on_disk.contains("## Outlook snapshot"),
        "the patch must survive a SECOND update: {on_disk}"
    );
}

#[tokio::test]
async fn conflict_writes_upstream_and_saves_ours_aside() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;

    let ours = NOTES.replace("charlie", "charlie, my way");
    write_data(&ws, "knowhow/notes.md", &ours);
    let theirs = NOTES.replace("charlie", "charlie, upstream's way");
    let base = baseline(&bus, &["knowhow/notes.md"]);

    let outcome = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[("knowhow/notes.md", theirs.as_bytes())],
        &base,
        true,
    )
    .await;

    assert_eq!(outcome.conflicted, vec!["knowhow/notes.md".to_string()]);
    assert!(outcome.merged.is_empty());
    let on_disk = read_data(&ws, "knowhow/notes.md");
    assert_eq!(on_disk, theirs, "upstream must land verbatim on a conflict");
    assert!(!on_disk.contains("<<<<<<<"), "never write conflict markers");

    let saved = "artifacts/plugin-local-changes/demo/v2.0.0/knowhow/notes.md".to_string();
    assert!(
        outcome.saved_paths.contains(&saved),
        "the user's file must be saved aside: {:?}",
        outcome.saved_paths
    );
    assert_eq!(
        read_data(&ws, &saved),
        ours,
        "the saved copy must be their version verbatim"
    );
    let patch = read_data(&ws, &format!("{saved}.patch"));
    assert!(
        patch.contains("charlie, my way"),
        "the patch must carry their edit: {patch}"
    );
    assert!(
        outcome
            .saved_paths
            .iter()
            .any(|p| p.ends_with("v2.0.0/README.md")),
        "the folder must explain itself"
    );
}

#[tokio::test]
async fn trigger_projection_is_never_merged() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    let files: &[(&str, &[u8])] = &[
        ("knowhow/notes.md", NOTES.as_bytes()),
        ("triggers/watch/trigger.toml", TRIGGER_TOML.as_bytes()),
    ];
    install_first(&ws, &bus, files).await;

    let mut def = TriggerDefinition::from_toml(TRIGGER_TOML).unwrap();
    def.slug = "watch".to_string();
    def.plugin_id = Some("demo".to_string());
    let reserialized = def.to_toml().unwrap();
    assert_ne!(reserialized, TRIGGER_TOML, "test premise: bytes differ");
    write_data(&ws, "triggers/watch/trigger.toml", &reserialized);

    let base = baseline(&bus, &["knowhow/notes.md", "triggers/watch/trigger.toml"]);
    let outcome = update(&ws, &bus, MANIFEST_V2, files, &base, true).await;
    assert!(
        outcome.conflicted.is_empty() && outcome.merged.is_empty(),
        "a re-serialized projection is not a local edit: {outcome:?}"
    );

    let mut edited = TriggerDefinition::from_toml(TRIGGER_TOML).unwrap();
    edited.slug = "watch".to_string();
    edited.plugin_id = Some("demo".to_string());
    edited.run = TriggerRun::Intent {
        intent: "do something else".to_string(),
    };
    write_data(
        &ws,
        "triggers/watch/trigger.toml",
        &edited.to_toml().unwrap(),
    );
    let base = baseline(&bus, &["knowhow/notes.md", "triggers/watch/trigger.toml"]);
    let outcome = update(&ws, &bus, MANIFEST_V3, files, &base, true).await;
    assert_eq!(
        outcome.replaced,
        vec!["triggers/watch/trigger.toml".to_string()]
    );
    assert!(outcome.conflicted.is_empty(), "never a conflict");
}

#[tokio::test]
async fn unmodified_file_is_plainly_replaced() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    let base = baseline(&bus, &["knowhow/notes.md"]);

    let outcome = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
        &base,
        true,
    )
    .await;

    assert!(outcome.merged.is_empty());
    assert!(outcome.conflicted.is_empty());
    assert!(outcome.replaced.is_empty());
    assert!(outcome.saved_paths.is_empty());
    assert_eq!(read_data(&ws, "knowhow/notes.md"), NOTES_V2);
    assert!(
        !data_path(&ws, "artifacts/plugin-local-changes").exists(),
        "a normal update must not create a saved-changes folder"
    );
}

#[tokio::test]
async fn a_file_already_equal_to_the_new_version_is_not_a_local_change() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    let files: &[(&str, &[u8])] = &[
        ("knowhow/notes.md", NOTES.as_bytes()),
        ("apps/demo/index.html", b"<h1>v1</h1>\n"),
    ];
    install_first(&ws, &bus, files).await;

    let published = notes_with_user_section(NOTES);
    write_data(&ws, "knowhow/notes.md", &published);
    write_data(&ws, "apps/demo/index.html", "<h1>mine</h1>\n");
    let base = baseline(&bus, &["knowhow/notes.md", "apps/demo/index.html"]);

    let root = stage(
        &ws,
        "2.0.0-preview",
        MANIFEST_V2,
        &[
            ("knowhow/notes.md", published.as_bytes()),
            ("apps/demo/index.html", b"<h1>v2</h1>\n"),
        ],
    );
    let (_, planned) = validate_tree(&root).unwrap();
    let plan = plan_for(&ws, &base, &planned);

    let listed: Vec<String> = plan
        .preview_json()
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        listed,
        vec!["apps/demo/index.html".to_string()],
        "only the file that really differs from upstream is a decision"
    );

    let outcome = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[
            ("knowhow/notes.md", published.as_bytes()),
            ("apps/demo/index.html", b"<h1>v2</h1>\n"),
        ],
        &base,
        false,
    )
    .await;
    assert_eq!(outcome.replaced, vec!["apps/demo/index.html".to_string()]);
    assert!(outcome.merged.is_empty() && outcome.conflicted.is_empty());
    assert_eq!(
        outcome.saved_paths,
        vec![
            "artifacts/plugin-local-changes/demo/v2.0.0/apps/demo/index.html".to_string(),
            "artifacts/plugin-local-changes/demo/v2.0.0/apps/demo/index.html.patch".to_string(),
            "artifacts/plugin-local-changes/demo/v2.0.0/README.md".to_string(),
        ],
        "a file already equal to upstream has nothing to save aside"
    );
    assert_eq!(
        read_data(&ws, "knowhow/notes.md"),
        published,
        "and it lands as the new version ships it, which is what it already was"
    );
}

#[tokio::test]
async fn a_file_dropped_for_matching_upstream_is_still_drift_checked() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    let published = notes_with_user_section(NOTES);
    write_data(&ws, "knowhow/notes.md", &published);
    let base = baseline(&bus, &["knowhow/notes.md"]);

    let root = stage(
        &ws,
        "v2",
        MANIFEST_V2,
        &[("knowhow/notes.md", published.as_bytes())],
    );
    let (_, planned) = validate_tree(&root).unwrap();
    let plan = plan_for(&ws, &base, &planned);
    assert!(
        plan.preview_json().as_array().unwrap().is_empty(),
        "nothing to decide, so nothing to list"
    );
    assert!(
        plan.detect_drift(&ws).is_none(),
        "clean right after staging"
    );

    write_data(&ws, "knowhow/notes.md", "something else entirely\n");
    assert_eq!(
        plan.detect_drift(&ws).as_deref(),
        Some("knowhow/notes.md"),
        "an edit inside the staging window must still stop the confirm"
    );
}

#[tokio::test]
async fn keep_local_changes_false_replaces_and_saves_aside() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    let ours = notes_with_user_section(NOTES);
    write_data(&ws, "knowhow/notes.md", &ours);
    let base = baseline(&bus, &["knowhow/notes.md"]);

    let outcome = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
        &base,
        false,
    )
    .await;

    assert_eq!(outcome.replaced, vec!["knowhow/notes.md".to_string()]);
    assert!(outcome.merged.is_empty());
    assert_eq!(
        read_data(&ws, "knowhow/notes.md"),
        NOTES_V2,
        "opting out takes upstream verbatim"
    );
    assert_eq!(
        read_data(
            &ws,
            "artifacts/plugin-local-changes/demo/v2.0.0/knowhow/notes.md"
        ),
        ours,
        "and still keeps what it discarded"
    );
}

#[tokio::test]
async fn binary_file_is_replaced_not_merged() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("apps/demo/logo.bin", b"\x00\x01binary v1")]).await;
    std::fs::write(data_path(&ws, "apps/demo/logo.bin"), b"\x00\x01edited").unwrap();
    let base = baseline(&bus, &["apps/demo/logo.bin"]);

    let outcome = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[("apps/demo/logo.bin", b"\x00\x01binary v2")],
        &base,
        true,
    )
    .await;

    assert_eq!(outcome.replaced, vec!["apps/demo/logo.bin".to_string()]);
    assert!(outcome.merged.is_empty() && outcome.conflicted.is_empty());
    let saved = data_path(
        &ws,
        "artifacts/plugin-local-changes/demo/v2.0.0/apps/demo/logo.bin",
    );
    assert_eq!(std::fs::read(&saved).unwrap(), b"\x00\x01edited");
    assert!(
        !saved.with_extension("bin.patch").exists(),
        "a binary has no unified diff to file beside it"
    );
}

#[tokio::test]
async fn a_locally_deleted_file_is_restored_not_replaced() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    std::fs::remove_file(data_path(&ws, "knowhow/notes.md")).unwrap();
    let base = baseline(&bus, &["knowhow/notes.md"]);

    let outcome = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
        &base,
        true,
    )
    .await;

    assert_eq!(outcome.restored, vec!["knowhow/notes.md".to_string()]);
    assert!(outcome.replaced.is_empty(), "a deletion is not a replace");
    assert!(
        outcome.saved_paths.is_empty(),
        "a deletion has no content to save aside"
    );
    assert_eq!(read_data(&ws, "knowhow/notes.md"), NOTES_V2);
    assert!(
        !data_path(&ws, "artifacts/plugin-local-changes").exists(),
        "and so leaves no saved-changes folder behind"
    );
}

#[tokio::test]
async fn a_second_save_of_one_version_never_overwrites_the_first() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;

    let first_edit = NOTES.replace("charlie", "charlie, my first way");
    write_data(&ws, "knowhow/notes.md", &first_edit);
    let theirs = NOTES.replace("charlie", "charlie, upstream's way");
    let base = baseline(&bus, &["knowhow/notes.md"]);
    let first = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[("knowhow/notes.md", theirs.as_bytes())],
        &base,
        true,
    )
    .await;
    assert_eq!(first.conflicted, vec!["knowhow/notes.md".to_string()]);

    let second_edit = theirs.replace("delta", "delta, my second way");
    write_data(&ws, "knowhow/notes.md", &second_edit);
    let base = baseline(&bus, &["knowhow/notes.md"]);
    let second = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
        &base,
        false,
    )
    .await;
    assert_eq!(second.replaced, vec!["knowhow/notes.md".to_string()]);

    assert_eq!(
        read_data(
            &ws,
            "artifacts/plugin-local-changes/demo/v2.0.0/knowhow/notes.md"
        ),
        first_edit,
        "the first save must survive the second"
    );
    assert_eq!(
        read_data(
            &ws,
            "artifacts/plugin-local-changes/demo/v2.0.0-2/knowhow/notes.md"
        ),
        second_edit,
        "the second save goes to its own folder"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_merged_file_keeps_the_shipped_executable_bit() {
    use std::os::unix::fs::PermissionsExt;

    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("scripts/run.sh", NOTES.as_bytes())]).await;
    write_data(&ws, "scripts/run.sh", &notes_with_user_section(NOTES));
    let base = baseline(&bus, &["scripts/run.sh"]);

    let root = stage(
        &ws,
        "2.0.0",
        MANIFEST_V2,
        &[("scripts/run.sh", NOTES_V2.as_bytes())],
    );
    std::fs::set_permissions(
        root.join("scripts/run.sh"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();

    let (_, planned) = validate_tree(&root).unwrap();
    let plan = plan_for(&ws, &base, &planned);
    let write = install_from_unpacked_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        &ws,
        &bus,
        &root,
        InstallContext {
            reviewed: Some(Reviewed {
                plan: &plan,
                keep_local_changes: true,
            }),
            ..InstallContext::plain(SourceType::Archive, true)
        },
    )
    .await
    .expect("update must succeed");
    let report = write.local_changes.expect("the merge is reported");
    assert_eq!(report.merged, ["scripts/run.sh"]);

    let mode = std::fs::metadata(data_path(&ws, "scripts/run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert!(
        mode & 0o100 != 0,
        "a merged script must stay executable, got {:o}",
        mode
    );

    let repo = git2::Repository::open(&ws).unwrap();
    let entry = repo
        .revparse_single(&recorded_install_commit(&bus))
        .unwrap()
        .peel_to_commit()
        .unwrap()
        .tree()
        .unwrap()
        .get_path(Path::new("data/scripts/run.sh"))
        .unwrap();
    assert_eq!(
        entry.filemode(),
        0o100755,
        "the install commit must record the shipped mode, not the buffer default"
    );
}

#[test]
fn oversized_content_is_not_mergeable() {
    assert!(super::is_mergeable_text(b"ordinary text"));
    assert!(!super::is_mergeable_text(b"has a \0 byte"));
    assert!(!super::is_mergeable_text(&vec![
        b'a';
        super::MAX_MERGE_BYTES + 1
    ]));
    assert!(super::is_mergeable_text(&vec![
        b'a';
        super::MAX_MERGE_BYTES
    ]));
}

#[tokio::test]
async fn badge_still_modified_after_a_clean_merge() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    write_data(&ws, "knowhow/notes.md", &notes_with_user_section(NOTES));
    let base = baseline(&bus, &["knowhow/notes.md"]);

    update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
        &base,
        true,
    )
    .await;

    let status = super::modification_status_for(
        &ws,
        &recorded_install_commit(&bus),
        &["knowhow/notes.md".to_string()],
    );
    assert!(
        status.modified,
        "a kept patch is still a local modification"
    );
    assert_eq!(status.modified_paths, vec!["knowhow/notes.md".to_string()]);
}

#[tokio::test]
async fn confirm_refuses_when_local_content_changed_since_staging() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    write_data(&ws, "knowhow/notes.md", &notes_with_user_section(NOTES));
    let base = baseline(&bus, &["knowhow/notes.md"]);

    let root = stage(
        &ws,
        "v2",
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
    );
    let (_, planned) = validate_tree(&root).unwrap();
    let plan = plan_for(&ws, &base, &planned);
    assert!(
        plan.detect_drift(&ws).is_none(),
        "clean right after staging"
    );

    write_data(&ws, "knowhow/notes.md", "something else entirely\n");
    assert_eq!(
        plan.detect_drift(&ws).as_deref(),
        Some("knowhow/notes.md"),
        "the confirm must be able to see the drift"
    );
}

fn build_source(root: &Path, tag: &str, manifest: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let dir = root.join("staging").join(tag);
    std::fs::create_dir_all(&dir).unwrap();
    build_archive(&dir, "v.lucidos-plugin", manifest, files)
}

fn stage_request(
    ws: &Path,
    manifest: &str,
    files: &[(&str, &[u8])],
    installed: InstalledPluginsRead,
) -> Arc<PendingInstallsMap> {
    let source = build_source(ws, "request", manifest, files);
    let pending = Arc::new(PendingInstallsMap::default());
    prepare_install_request(
        ws,
        &pending,
        source.to_str().unwrap(),
        &installed,
        &CloneAccess::unconfined(),
        &running(),
        None,
    )
    .expect("install staged");
    pending
}

fn staged_drift(pending: &PendingInstallsMap, ws: &Path) -> Option<String> {
    let installs = pending.lock().unwrap();
    assert_eq!(installs.len(), 1, "exactly one staged install");
    installs.values().next().unwrap().plan.detect_drift(ws)
}

#[tokio::test]
async fn confirm_refuses_when_an_unedited_file_changed_since_staging() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    let base = baseline(&bus, &["knowhow/notes.md"]);

    let root = stage(
        &ws,
        "v2",
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
    );
    let (_, planned) = validate_tree(&root).unwrap();
    let plan = plan_for(&ws, &base, &planned);
    assert!(
        plan.preview_json().as_array().unwrap().is_empty(),
        "an unedited file is no local change, so the panel lists nothing"
    );
    assert!(
        plan.detect_drift(&ws).is_none(),
        "clean right after staging"
    );

    write_data(&ws, "knowhow/notes.md", &notes_with_user_section(NOTES));
    assert_eq!(
        plan.detect_drift(&ws).as_deref(),
        Some("knowhow/notes.md"),
        "a first edit made after staging must stop the confirm"
    );
}

#[tokio::test]
async fn confirm_refuses_when_a_dropped_trigger_was_edited_since_staging() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(
        &ws,
        &bus,
        &[
            ("knowhow/notes.md", NOTES.as_bytes()),
            ("triggers/watch/trigger.toml", TRIGGER_TOML.as_bytes()),
        ],
    )
    .await;
    write_trigger_definition(&ws, &registered_watch_trigger());
    let base = baseline(&bus, &["knowhow/notes.md", "triggers/watch/trigger.toml"]);

    let root = stage(
        &ws,
        "v2",
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES.as_bytes())],
    );
    let (_, planned) = validate_tree(&root).unwrap();
    let plan = plan_for(&ws, &base, &planned);
    assert!(
        plan.detect_drift(&ws).is_none(),
        "clean right after staging"
    );

    let mut edited = registered_watch_trigger();
    edited.run = TriggerRun::Intent {
        intent: "do something else".to_string(),
    };
    write_trigger_definition(&ws, &edited);
    assert_eq!(
        plan.detect_drift(&ws).as_deref(),
        Some("triggers/watch/trigger.toml"),
        "the trigger resync would delete an edit the panel never showed"
    );
}

#[tokio::test]
async fn confirm_refuses_when_a_newly_shipped_path_appeared_since_staging() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    let base = baseline(&bus, &["knowhow/notes.md"]);

    let root = stage(
        &ws,
        "v2",
        MANIFEST_V2,
        &[
            ("knowhow/notes.md", NOTES.as_bytes()),
            ("knowhow/extra.md", b"shipped in v2\n"),
        ],
    );
    let (_, planned) = validate_tree(&root).unwrap();
    let plan = plan_for(&ws, &base, &planned);
    assert!(
        plan.detect_drift(&ws).is_none(),
        "a path absent at staging and still absent has not drifted"
    );

    write_data(&ws, "knowhow/extra.md", "the user's own file\n");
    assert_eq!(
        plan.detect_drift(&ws).as_deref(),
        Some("knowhow/extra.md"),
        "a file created after staging must stop the confirm"
    );
}

#[tokio::test]
async fn an_update_without_a_baseline_refuses_an_edit_made_since_staging() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    let installed = InstalledPlugins {
        baselines: recorded_only(&[("demo", &["knowhow/notes.md"])]),
        ..Default::default()
    };

    let pending = stage_request(
        &ws,
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
        Ok(installed),
    );
    assert_eq!(staged_drift(&pending, &ws), None, "clean after staging");

    write_data(&ws, "knowhow/notes.md", &notes_with_user_section(NOTES));
    assert_eq!(
        staged_drift(&pending, &ws).as_deref(),
        Some("knowhow/notes.md"),
        "a record without an install commit still needs the drift check"
    );
}

#[test]
fn a_first_install_refuses_an_overwritten_file_edited_since_staging() {
    let (_tmp, ws) = fresh_workspace();
    write_data(&ws, "knowhow/notes.md", "the user's own notes\n");

    let pending = stage_request(
        &ws,
        MANIFEST_V1,
        &[("knowhow/notes.md", NOTES.as_bytes())],
        Ok(InstalledPlugins::default()),
    );
    assert_eq!(
        staged_drift(&pending, &ws),
        None,
        "the listed overwrite is what the user agreed to"
    );

    write_data(&ws, "knowhow/notes.md", "newer notes\n");
    assert_eq!(
        staged_drift(&pending, &ws).as_deref(),
        Some("knowhow/notes.md"),
        "the content the user agreed to replace is gone"
    );
}

fn assert_first_install_refuses_a_created_file(installed: InstalledPluginsRead) {
    let (_tmp, ws) = fresh_workspace();
    let pending = stage_request(
        &ws,
        MANIFEST_V1,
        &[("knowhow/notes.md", NOTES.as_bytes())],
        installed,
    );
    assert_eq!(staged_drift(&pending, &ws), None, "clean after staging");

    write_data(&ws, "knowhow/notes.md", "the user's own notes\n");
    assert_eq!(
        staged_drift(&pending, &ws).as_deref(),
        Some("knowhow/notes.md"),
        "the panel never listed this file as an overwrite"
    );
}

#[test]
fn a_first_install_refuses_a_file_created_since_staging() {
    assert_first_install_refuses_a_created_file(Ok(InstalledPlugins::default()));
}

#[test]
fn an_install_with_unreadable_records_refuses_a_file_created_since_staging() {
    assert_first_install_refuses_a_created_file(Err("events are unreadable".to_string()));
}

async fn stage_on(engine: &LucidosEngine, source: &Path) -> String {
    let staged = stage_install_request(engine, source.to_str().unwrap())
        .await
        .expect("install staged");
    let preview: serde_json::Value =
        serde_json::from_str(staged.strip_prefix(PLUGIN_INSTALL_REQUEST_PREFIX).unwrap()).unwrap();
    preview["install_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn confirming_an_update_keeps_an_edit_made_since_staging() {
    let (_pool, db) = setup_test_db().await;
    let (engine, workspace) = boot_mock_engine(&db).await;
    let ws = workspace.path();
    let sources = tempfile::tempdir().unwrap();
    let v1 = build_source(
        sources.path(),
        "v1",
        MANIFEST_V1,
        &[("knowhow/notes.md", NOTES.as_bytes())],
    );
    let v2 = build_source(
        sources.path(),
        "v2",
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
    );
    let first = stage_on(&engine, &v1).await;
    confirm_pending_install(&engine, &first, true, false, None)
        .await
        .expect("nothing changed since staging, so the install goes through");

    let reviewed = stage_on(&engine, &v2).await;
    let ours = notes_with_user_section(NOTES);
    write_data(ws, "knowhow/notes.md", &ours);
    let result = confirm_pending_install(&engine, &reviewed, true, false, None).await;
    assert_eq!(
        read_data(ws, "knowhow/notes.md"),
        ours,
        "the confirm must not overwrite an edit the panel never showed"
    );
    let Err(error) = result else {
        panic!("the confirm must refuse");
    };
    assert!(error.contains("knowhow/notes.md"), "{error}");

    let again = stage_on(&engine, &v2).await;
    let outcome = confirm_pending_install(&engine, &again, true, false, None)
        .await
        .expect("a fresh staging sees the edit");
    assert_eq!(
        outcome.local_changes.expect("the edit is reported").merged,
        ["knowhow/notes.md"]
    );
    assert_eq!(
        read_data(ws, "knowhow/notes.md"),
        notes_with_user_section(NOTES_V2)
    );

    drop(engine);
    teardown_test_db(&db).await;
}

const WATCH: &str = "triggers/watch/trigger.toml";

fn registered_watch_trigger() -> TriggerConfig {
    let mut def = TriggerDefinition::from_toml(TRIGGER_TOML).unwrap();
    def.slug = "watch".to_string();
    TriggerConfig::from_created_payload(&def.to_trigger_payload("t1", "demo")).unwrap()
}

fn watched_trigger_plan(ws: &Path) -> UpdatePlan {
    let root = stage(ws, "v2", MANIFEST_V2, &[(WATCH, TRIGGER_TOML.as_bytes())]);
    let (_, planned) = validate_tree(&root).unwrap();
    super::watch_planned(ws, &planned)
}

#[test]
fn the_engines_own_trigger_rewrite_is_not_drift() {
    let (_tmp, ws) = fresh_workspace();
    write_data(&ws, WATCH, TRIGGER_TOML);
    let plan = watched_trigger_plan(&ws);

    let mut config = registered_watch_trigger();
    write_trigger_definition(&ws, &config);
    assert_ne!(
        read_data(&ws, WATCH),
        TRIGGER_TOML,
        "test premise: the projection rewrites the bytes"
    );
    assert_eq!(plan.detect_drift(&ws), None, "same definition");

    config.coding_agent_grant = true;
    config.side_effect_grant = vec![SideEffectCategory::Email];
    write_trigger_definition(&ws, &config);
    assert_eq!(plan.detect_drift(&ws), None, "an update keeps grants");
}

type TriggerEdit = fn(&mut TriggerConfig);

#[test]
fn a_trigger_changed_since_staging_is_drift() {
    let edits: [(&str, TriggerEdit, Option<&str>); 4] = [
        (
            "an intent is overwritten",
            |c| {
                c.run = TriggerRun::Intent {
                    intent: "do something else".to_string(),
                }
            },
            Some(WATCH),
        ),
        (
            "a model is overwritten",
            |c| c.model = Some("mock".to_string()),
            Some(WATCH),
        ),
        (
            "a schedule is kept",
            |c| c.schedule = vec!["0 0 8 * * *".to_string()],
            None,
        ),
        (
            "a group is kept",
            |c| c.group_id = Some("g1".to_string()),
            None,
        ),
    ];
    for (what, edit, drift) in edits {
        let (_tmp, ws) = fresh_workspace();
        let mut config = registered_watch_trigger();
        write_trigger_definition(&ws, &config);
        let plan = watched_trigger_plan(&ws);
        assert_eq!(plan.detect_drift(&ws), None, "clean after staging");

        edit(&mut config);
        write_trigger_definition(&ws, &config);
        assert_eq!(plan.detect_drift(&ws).as_deref(), drift, "{what}");
    }
}

#[test]
fn a_trigger_removed_since_staging_is_drift() {
    let (_tmp, ws) = fresh_workspace();
    write_trigger_definition(&ws, &registered_watch_trigger());
    let plan = watched_trigger_plan(&ws);

    std::fs::remove_file(data_path(&ws, WATCH)).unwrap();
    assert_eq!(plan.detect_drift(&ws).as_deref(), Some(WATCH));
}

#[tokio::test]
async fn confirming_an_update_keeps_a_trigger_edit_made_since_staging() {
    let (_pool, db) = setup_test_db().await;
    let (engine, _workspace) = boot_mock_engine(&db).await;
    let sources = tempfile::tempdir().unwrap();
    let files: &[(&str, &[u8])] = &[(WATCH, TRIGGER_TOML.as_bytes())];
    let v1 = build_source(sources.path(), "v1", MANIFEST_V1, files);
    let v2 = build_source(sources.path(), "v2", MANIFEST_V2, files);
    let v3 = build_source(sources.path(), "v3", MANIFEST_V3, files);
    let watch_trigger = || {
        let configs = engine.trigger_configs.read().unwrap();
        configs
            .values()
            .find(|c| c.slug == "watch")
            .cloned()
            .expect("the plugin's trigger is registered")
    };

    let first = stage_on(&engine, &v1).await;
    confirm_pending_install(&engine, &first, true, false, None)
        .await
        .unwrap();
    let id = watch_trigger().id;

    let reviewed = stage_on(&engine, &v2).await;
    engine
        .emit_trigger_write(
            TriggerWrite::Updated,
            &id,
            serde_json::json!({ "trigger_id": id, "paused": true, "coding_agent_grant": true }),
            None,
        )
        .await
        .unwrap();
    confirm_pending_install(&engine, &reviewed, true, false, None)
        .await
        .expect("a pause and a grant survive an update, so neither refuses it");
    assert!(watch_trigger().paused);
    assert!(watch_trigger().coding_agent_grant);

    let reviewed = stage_on(&engine, &v3).await;
    let edited = TriggerRun::Intent {
        intent: "do something else".to_string(),
    };
    engine
        .emit_trigger_write(
            TriggerWrite::Updated,
            &id,
            serde_json::json!({ "trigger_id": id, "run": edited }),
            None,
        )
        .await
        .unwrap();
    let Err(error) = confirm_pending_install(&engine, &reviewed, true, false, None).await else {
        panic!("the confirm must refuse");
    };
    assert!(error.contains(WATCH), "{error}");
    assert_eq!(watch_trigger().run, edited);

    drop(engine);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn proposed_patch_applies_to_the_installed_version() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    let ours = notes_with_user_section(NOTES);
    write_data(&ws, "knowhow/notes.md", &ours);
    let base = baseline(&bus, &["knowhow/notes.md"]);

    let patch = patch_for(&ws, &base).expect("an edited plugin must yield a patch");
    assert!(
        patch.contains("data/knowhow/notes.md"),
        "paths must be repo-root relative so git apply lands them: {patch}"
    );

    let tmp = tempfile::tempdir().unwrap();
    let scratch = tmp.path().to_path_buf();
    std::fs::create_dir_all(scratch.join("data/knowhow")).unwrap();
    git2::Repository::init(&scratch).unwrap();
    std::fs::write(scratch.join("data/knowhow/notes.md"), NOTES).unwrap();
    let patch_file = scratch.join("local.patch");
    std::fs::write(&patch_file, &patch).unwrap();

    let out = std::process::Command::new("git")
        .args(["apply", "local.patch"])
        .current_dir(&scratch)
        .output()
        .expect("run git apply");
    assert!(
        out.status.success(),
        "git apply must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(scratch.join("data/knowhow/notes.md")).unwrap(),
        ours,
        "applying the patch must reproduce the user's file"
    );
}

#[tokio::test]
async fn nothing_to_propose_without_a_real_local_edit() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    let files: &[(&str, &[u8])] = &[
        ("knowhow/notes.md", NOTES.as_bytes()),
        ("triggers/watch/trigger.toml", TRIGGER_TOML.as_bytes()),
    ];
    install_first(&ws, &bus, files).await;
    let base = baseline(&bus, &["knowhow/notes.md", "triggers/watch/trigger.toml"]);
    assert!(
        patch_for(&ws, &base).is_none(),
        "a clean install has no patch to offer"
    );

    let mut edited = TriggerDefinition::from_toml(TRIGGER_TOML).unwrap();
    edited.slug = "watch".to_string();
    edited.plugin_id = Some("demo".to_string());
    edited.run = TriggerRun::Intent {
        intent: "do something else".to_string(),
    };
    write_data(
        &ws,
        "triggers/watch/trigger.toml",
        &edited.to_toml().unwrap(),
    );
    assert!(
        patch_for(&ws, &base).is_none(),
        "a trigger projection diff describes the serializer, not the user"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_mode_only_change_proposes_no_patch() {
    use std::os::unix::fs::PermissionsExt;

    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("scripts/run.sh", NOTES.as_bytes())]).await;
    let base = baseline(&bus, &["scripts/run.sh"]);

    std::fs::set_permissions(
        data_path(&ws, "scripts/run.sh"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert!(
        super::modification_status_for(&ws, base.commit.as_deref().unwrap(), &base.files).modified,
        "test premise: a chmod alone already reads as modified"
    );

    assert!(
        patch_for(&ws, &base).is_none(),
        "unchanged content has nothing to propose"
    );
}

#[tokio::test]
async fn user_added_app_file_upstream_now_ships_is_a_conflict() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("apps/demo/index.html", b"<h1>v1</h1>\n")]).await;
    write_data(&ws, "apps/demo/extra.js", "console.log('mine')\n");
    let base = baseline(&bus, &["apps/demo/index.html"]);

    let outcome = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[
            ("apps/demo/index.html", b"<h1>v2</h1>\n"),
            ("apps/demo/extra.js", b"console.log('upstream')\n"),
        ],
        &base,
        true,
    )
    .await;

    assert_eq!(outcome.conflicted, vec!["apps/demo/extra.js".to_string()]);
    assert_eq!(
        read_data(&ws, "apps/demo/extra.js"),
        "console.log('upstream')\n"
    );
    assert_eq!(
        read_data(
            &ws,
            "artifacts/plugin-local-changes/demo/v2.0.0/apps/demo/extra.js"
        ),
        "console.log('mine')\n"
    );
}

const TOPIC: &str = "# Topic\nhow to do the thing\n";

#[tokio::test]
async fn a_moved_file_ends_up_only_at_its_new_path() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(
        &ws,
        &bus,
        &[
            ("apps/demo/index.html", b"<h1>v1</h1>\n"),
            ("apps/demo/knowhow/topic.md", TOPIC.as_bytes()),
        ],
    )
    .await;
    let base = baseline(
        &bus,
        &["apps/demo/index.html", "apps/demo/knowhow/topic.md"],
    );

    let outcome = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[
            ("apps/demo/index.html", b"<h1>v2</h1>\n"),
            ("knowhow/topic.md", TOPIC.as_bytes()),
        ],
        &base,
        true,
    )
    .await;

    let old = "apps/demo/knowhow/topic.md".to_string();
    assert_eq!(outcome.removes, vec![old.clone()]);
    assert_eq!(outcome.removed_files, vec![old.clone()]);
    assert!(
        outcome.removed.is_empty() && outcome.saved_paths.is_empty(),
        "an unedited file needs no copy: {outcome:?}"
    );
    assert!(!data_path(&ws, &old).exists(), "the old copy must be gone");
    assert!(
        !data_path(&ws, "apps/demo/knowhow").exists(),
        "the folder it leaves empty is pruned"
    );
    assert_eq!(read_data(&ws, "knowhow/topic.md"), TOPIC);

    let commit = recorded_install_commit(&bus);
    assert!(
        !in_commit(&ws, &commit, &old),
        "the install commit holds only what v2 ships"
    );
    assert_eq!(committed_blob(&ws, &commit, "knowhow/topic.md"), TOPIC);
    let repo = git2::Repository::open(&ws).unwrap();
    let status = repo.status_file(Path::new(&format!("data/{old}"))).ok();
    assert!(
        status.is_none_or(|s| s.is_empty()),
        "the deletion is committed, not left in the working tree: {status:?}"
    );

    let recorded_removal = bus.emitted_events().iter().rev().find_map(|e| match e {
        BusEvent::System(SystemEvent::PluginInstalled { files_removed, .. }) => {
            Some(files_removed.clone())
        }
        _ => None,
    });
    assert_eq!(recorded_removal, Some(vec![old]), "the event records it");
}

#[tokio::test]
async fn a_user_file_beside_a_dropped_one_survives() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(
        &ws,
        &bus,
        &[
            ("apps/demo/index.html", b"<h1>v1</h1>\n"),
            ("apps/demo/knowhow/topic.md", TOPIC.as_bytes()),
        ],
    )
    .await;
    write_data(&ws, "apps/demo/knowhow/mine.md", "my own notes\n");
    let base = baseline(
        &bus,
        &["apps/demo/index.html", "apps/demo/knowhow/topic.md"],
    );

    let outcome = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[("apps/demo/index.html", b"<h1>v2</h1>\n")],
        &base,
        true,
    )
    .await;

    assert_eq!(outcome.removed_files, vec!["apps/demo/knowhow/topic.md"]);
    assert!(!data_path(&ws, "apps/demo/knowhow/topic.md").exists());
    assert_eq!(
        read_data(&ws, "apps/demo/knowhow/mine.md"),
        "my own notes\n"
    );
}

#[tokio::test]
async fn an_edited_dropped_file_is_saved_aside_then_removed() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(
        &ws,
        &bus,
        &[
            ("knowhow/notes.md", NOTES.as_bytes()),
            ("knowhow/old.md", NOTES.as_bytes()),
        ],
    )
    .await;
    let ours = notes_with_user_section(NOTES);
    write_data(&ws, "knowhow/old.md", &ours);
    let base = baseline(&bus, &["knowhow/notes.md", "knowhow/old.md"]);
    let v2: &[(&str, &[u8])] = &[("knowhow/notes.md", NOTES_V2.as_bytes())];

    let root = stage(&ws, "preview", MANIFEST_V2, v2);
    let (_, planned) = validate_tree(&root).unwrap();
    let staged = plan_for(&ws, &base, &planned);
    assert_eq!(
        staged.preview_json(),
        serde_json::json!([{ "path": "knowhow/old.md", "outcome": "removed" }]),
        "the panel names it before confirm"
    );
    assert!(
        staged
            .resolve(false)
            .iter()
            .all(|c| c.outcome == LocalChangeOutcome::Removed),
        "switching the keep control off does not change a removal"
    );

    let outcome = update(&ws, &bus, MANIFEST_V2, v2, &base, true).await;

    assert_eq!(outcome.removed, vec!["knowhow/old.md".to_string()]);
    assert_eq!(outcome.removed_files, vec!["knowhow/old.md".to_string()]);
    assert!(!data_path(&ws, "knowhow/old.md").exists());
    let saved = "artifacts/plugin-local-changes/demo/v2.0.0/knowhow/old.md";
    assert_eq!(read_data(&ws, saved), ours, "the whole file is kept");
    let patch = read_data(&ws, &format!("{saved}.patch"));
    assert!(
        patch.contains("## Outlook snapshot"),
        "and the edit as a patch: {patch}"
    );
}

#[tokio::test]
async fn a_legacy_record_saves_every_dropped_file_aside() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(
        &ws,
        &bus,
        &[
            ("knowhow/notes.md", NOTES.as_bytes()),
            ("knowhow/old.md", TOPIC.as_bytes()),
        ],
    )
    .await;
    let legacy = PluginBaseline {
        commit: None,
        ..baseline(&bus, &["knowhow/notes.md", "knowhow/old.md"])
    };

    let outcome = update(
        &ws,
        &bus,
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
        &legacy,
        true,
    )
    .await;

    assert_eq!(outcome.removed, vec!["knowhow/old.md".to_string()]);
    assert!(!data_path(&ws, "knowhow/old.md").exists());
    let saved = "artifacts/plugin-local-changes/demo/v2.0.0/knowhow/old.md";
    assert_eq!(read_data(&ws, saved), TOPIC);
    assert!(
        !data_path(&ws, &format!("{saved}.patch")).exists(),
        "with no baseline there is nothing to diff against"
    );
    assert_eq!(
        read_data(&ws, "knowhow/notes.md"),
        NOTES_V2,
        "the new version still wins"
    );
    assert_eq!(
        outcome.replaced,
        ["knowhow/notes.md"],
        "no edit can be ruled out, so the old copy is saved"
    );
}

#[tokio::test]
async fn paths_an_update_must_not_delete_are_skipped() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(
        &ws,
        &bus,
        &[
            ("knowhow/notes.md", NOTES.as_bytes()),
            ("knowhow/shared.md", TOPIC.as_bytes()),
            ("knowhow/gone.md", TOPIC.as_bytes()),
            ("triggers/watch/trigger.toml", TRIGGER_TOML.as_bytes()),
        ],
    )
    .await;
    std::fs::remove_file(data_path(&ws, "knowhow/gone.md")).unwrap();
    write_data(&ws, "config/secrets.json", "{}");
    std::fs::write(ws.join("outside.md"), "x").unwrap();
    write_trigger_definition(&ws, &registered_watch_trigger());
    let base = baseline(
        &bus,
        &[
            "knowhow/notes.md",
            "knowhow/shared.md",
            "knowhow/gone.md",
            "triggers/watch/trigger.toml",
            "config/secrets.json",
            "../outside.md",
        ],
    );
    let others: BTreeSet<&str> = ["knowhow/shared.md"].into();

    let root = stage(
        &ws,
        "v2",
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
    );
    let (_, planned) = validate_tree(&root).unwrap();
    let plan = super::plan_update(&ws, "demo", &base, &planned, &others);

    assert_eq!(
        plan.removes(),
        [WATCH],
        "shared, missing and unsafe paths are skipped, and the trigger resync removes the trigger"
    );
    assert!(plan.preview_json().as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_case_only_rename_is_not_removed() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/Topic.md", TOPIC.as_bytes())]).await;
    let base = baseline(&bus, &["knowhow/Topic.md"]);

    let root = stage(
        &ws,
        "v2",
        MANIFEST_V2,
        &[("knowhow/topic.md", TOPIC.as_bytes())],
    );
    let (_, planned) = validate_tree(&root).unwrap();
    let plan = plan_for(&ws, &base, &planned);

    assert!(plan.removes().is_empty(), "{:?}", plan.removes());
}

#[tokio::test]
async fn a_dropped_file_the_install_commit_lacks_is_saved_aside() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    write_data(&ws, "knowhow/uncommitted.md", "only on disk\n");
    let base = baseline(&bus, &["knowhow/notes.md", "knowhow/uncommitted.md"]);

    let root = stage(
        &ws,
        "v2",
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
    );
    let (_, planned) = validate_tree(&root).unwrap();
    let plan = plan_for(&ws, &base, &planned);

    assert_eq!(
        plan.preview_json(),
        serde_json::json!([{ "path": "knowhow/uncommitted.md", "outcome": "removed" }])
    );
}

#[tokio::test]
async fn a_dropped_file_changed_after_staging_refuses_the_confirm() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(
        &ws,
        &bus,
        &[
            ("knowhow/notes.md", NOTES.as_bytes()),
            ("knowhow/old.md", TOPIC.as_bytes()),
        ],
    )
    .await;
    let base = baseline(&bus, &["knowhow/notes.md", "knowhow/old.md"]);

    let root = stage(
        &ws,
        "v2",
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES.as_bytes())],
    );
    let (_, planned) = validate_tree(&root).unwrap();
    let plan = plan_for(&ws, &base, &planned);
    assert_eq!(plan.removes(), vec!["knowhow/old.md".to_string()]);
    assert!(plan.preview_json().as_array().unwrap().is_empty());
    assert!(
        plan.detect_drift(&ws).is_none(),
        "clean right after staging"
    );

    write_data(&ws, "knowhow/old.md", "a late edit\n");
    assert_eq!(
        plan.detect_drift(&ws).as_deref(),
        Some("knowhow/old.md"),
        "a late edit to a file about to be removed must stop the confirm"
    );
}

#[tokio::test]
async fn two_different_oversized_files_are_not_treated_as_equal() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    let size = super::MAX_MERGE_BYTES + 1;
    let installed = vec![b'a'; size];
    install_first(&ws, &bus, &[("knowhow/big.md", installed.as_slice())]).await;
    std::fs::write(data_path(&ws, "knowhow/big.md"), vec![b'b'; size]).unwrap();
    let base = baseline(&bus, &["knowhow/big.md"]);

    let shipped = vec![b'c'; size];
    let root = stage(
        &ws,
        "v2",
        MANIFEST_V2,
        &[("knowhow/big.md", shipped.as_slice())],
    );
    let (_, planned) = validate_tree(&root).unwrap();
    let plan = plan_for(&ws, &base, &planned);

    assert_eq!(
        plan.preview_json(),
        serde_json::json!([{ "path": "knowhow/big.md", "outcome": "replaced" }]),
        "different oversized files must stay a decision, not read as equal"
    );
}

#[tokio::test]
async fn a_failed_write_deletes_nothing() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(
        &ws,
        &bus,
        &[
            ("knowhow/notes.md", NOTES.as_bytes()),
            ("knowhow/old.md", TOPIC.as_bytes()),
        ],
    )
    .await;
    write_data(&ws, "apps/demo", "a file where a folder is needed");
    let root = stage(
        &ws,
        "v2",
        MANIFEST_V2,
        &[("apps/demo/index.html", b"<h1>v2</h1>\n")],
    );
    let removals = only_removals(&["knowhow/old.md"]);

    let err = install_from_unpacked_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        &ws,
        &bus,
        &root,
        InstallContext {
            reviewed: Some(removing(&removals)),
            ..InstallContext::plain(SourceType::Archive, true)
        },
    )
    .await
    .expect_err("the write cannot land");

    assert!(err.contains("extract failed"), "{err}");
    assert_eq!(read_data(&ws, "knowhow/old.md"), TOPIC);
}

/// Everything the confirm does up to its last check, then `late_edits`, then the
/// writes themselves.
fn write_after_late_edits(
    ws: &Path,
    base: &PluginBaseline,
    root: &Path,
    late_edits: &[(&str, &str)],
) -> LocalChangeReport {
    let (_, planned) = validate_tree(root).unwrap();
    let plan = plan_for(ws, base, &planned);
    assert_eq!(plan.detect_drift(ws), None);
    let resolved = plan.resolve(true);
    let saved = super::save_discarded(
        &crate::core::repository_lock::held_for_test(),
        ws,
        "demo",
        "2.0.0",
        &resolved,
    )
    .unwrap();
    let mut local = LocalChangeWrites::new(&resolved, saved);
    for (rel, body) in late_edits {
        write_data(ws, rel, body);
    }
    let mut written = Vec::new();
    write_shipped_files(
        &crate::core::repository_lock::held_for_test(),
        ws,
        &planned,
        &plan,
        &mut local,
        &mut written,
    )
    .unwrap();
    remove_dropped_files(
        &crate::core::repository_lock::held_for_test(),
        ws,
        &plan,
        &written,
        &mut local,
    )
    .unwrap();
    local.into_report(None).expect("late edits are reported")
}

#[tokio::test]
async fn an_edit_between_the_last_check_and_the_write_is_saved() {
    const PLAIN: &str = "knowhow/plain.md";
    const OLD: &str = "knowhow/old.md";
    const MERGED: &str = "knowhow/notes.md";
    const SAVED: &str = "artifacts/plugin-local-changes/demo/v2.0.0";
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    let v1: &[(&str, &[u8])] = &[
        (MERGED, NOTES.as_bytes()),
        (PLAIN, b"plain\n"),
        (OLD, TOPIC.as_bytes()),
        (WATCH, TRIGGER_TOML.as_bytes()),
    ];
    install_first(&ws, &bus, v1).await;
    write_trigger_definition(&ws, &registered_watch_trigger());
    write_data(&ws, MERGED, &notes_with_user_section(NOTES));
    let base = baseline(&bus, &[MERGED, PLAIN, OLD, WATCH]);
    let v2: &[(&str, &[u8])] = &[
        (MERGED, NOTES_V2.as_bytes()),
        (PLAIN, b"plain, second\n"),
        (WATCH, TRIGGER_TOML.as_bytes()),
    ];
    let root = stage(&ws, "v2", MANIFEST_V2, v2);

    let late_trigger = TRIGGER_TOML.replace("do the thing", "my own words");
    let late = [
        (MERGED, "late notes\n"),
        (PLAIN, "late plain\n"),
        (OLD, "late old\n"),
        (WATCH, late_trigger.as_str()),
    ];
    let mut report = write_after_late_edits(&ws, &base, &root, &late);

    report.replaced.sort();
    assert_eq!(report.replaced, [MERGED, PLAIN, WATCH]);
    assert_eq!(report.removed, [OLD]);
    assert!(report.merged.is_empty(), "{:?}", report.merged);
    for (rel, body) in late {
        let copy = format!("{SAVED}/{rel}");
        assert_eq!(read_data(&ws, &copy), body);
        assert!(report.saved_paths.contains(&copy), "{copy}");
    }
    assert!(report.saved_paths.contains(&format!("{SAVED}/README.md")));
    for (rel, body) in v2 {
        assert_eq!(read_data(&ws, rel).as_bytes(), *body, "{rel}");
    }
    assert!(!data_path(&ws, OLD).exists());
}

#[tokio::test]
async fn a_late_edit_replaces_the_copy_saved_moments_before() {
    const NOTE: &str = "knowhow/notes.md";
    let copy = format!("artifacts/plugin-local-changes/demo/v2.0.0/{NOTE}");
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[(NOTE, NOTES.as_bytes())]).await;
    write_data(&ws, NOTE, &NOTES.replace("charlie", "charlie, my way"));
    let base = baseline(&bus, &[NOTE]);
    let theirs = NOTES.replace("charlie", "charlie, upstream's way");
    let root = stage(&ws, "v2", MANIFEST_V2, &[(NOTE, theirs.as_bytes())]);

    let report = write_after_late_edits(&ws, &base, &root, &[(NOTE, "newer\n")]);

    assert_eq!(report.replaced, [NOTE]);
    assert!(report.conflicted.is_empty());
    assert_eq!(read_data(&ws, &copy), "newer\n");
    let patch = format!("{copy}.patch");
    assert!(!report.saved_paths.contains(&patch));
    assert!(
        !data_path(&ws, &patch).exists(),
        "it described the old copy"
    );
}

#[tokio::test]
async fn confirm_never_removes_an_unsafe_or_trigger_path_even_if_listed() {
    let (_tmp, ws) = fresh_workspace();
    let bus = MockEventBus::new();
    install_first(&ws, &bus, &[("knowhow/notes.md", NOTES.as_bytes())]).await;
    write_data(&ws, "config/secrets.json", "{}");
    write_data(&ws, "triggers/watch/trigger.toml", TRIGGER_TOML);
    std::fs::write(ws.join("outside.md"), "x").unwrap();
    let removals = only_removals(&[
        "config/secrets.json",
        "triggers/watch/trigger.toml",
        "../outside.md",
    ]);
    let root = stage(
        &ws,
        "v2",
        MANIFEST_V2,
        &[("knowhow/notes.md", NOTES_V2.as_bytes())],
    );

    let write = install_from_unpacked_with_bus(
        &crate::engine::git_ops::lock_workspace_repo().await,
        &ws,
        &bus,
        &root,
        InstallContext {
            reviewed: Some(removing(&removals)),
            ..InstallContext::plain(SourceType::Archive, true)
        },
    )
    .await
    .expect("the update itself succeeds");

    assert!(write.removed_files.is_empty(), "{:?}", write.removed_files);
    assert!(data_path(&ws, "config/secrets.json").exists());
    assert!(data_path(&ws, "triggers/watch/trigger.toml").exists());
    assert!(ws.join("outside.md").exists());
}

#[path = "trigger_updates.rs"]
mod trigger_updates;
