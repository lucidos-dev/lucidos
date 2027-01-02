use super::*;

fn access(dir: &std::path::Path) -> FileAccessCheck {
    FileAccessCheck::for_workspace(dir.parent().unwrap())
}

#[test]
fn parse_knowhow_with_description() {
    let text = "---\nname: Panasonic\ndescription: Controls Panasonic heatpumps via Comfort Cloud API\n---\n## API\nBase URL...";
    let (name, description, _) = parse_frontmatter(text).unwrap();
    assert_eq!(name, "Panasonic");
    assert_eq!(
        description,
        "Controls Panasonic heatpumps via Comfort Cloud API"
    );
}

#[test]
fn parse_knowhow_derives_description_from_body() {
    let text = "---\nname: Panasonic\n---\n# Heatpump API\nControls and monitors heatpumps.\nMore details.";
    let (name, description, _) = parse_frontmatter(text).unwrap();
    assert_eq!(name, "Panasonic");
    assert_eq!(description, "Panasonic: Controls and monitors heatpumps.");
}

#[test]
fn parse_knowhow_derives_description_skips_headings() {
    let text = "---\nname: Calendar\n---\n# Google Calendar\n\n## Purpose\n- Show events from imported calendars";
    let (name, description, _) = parse_frontmatter(text).unwrap();
    assert_eq!(name, "Calendar");
    assert_eq!(
        description,
        "Calendar: - Show events from imported calendars"
    );
}

#[test]
fn parse_knowhow_name_only_fallback() {
    let text = "---\nname: Empty Doc\n---\n# Just a heading\n";
    let (name, description, _) = parse_frontmatter(text).unwrap();
    assert_eq!(name, "Empty Doc");
    assert_eq!(description, "Empty Doc");
}

#[test]
fn parse_ignores_legacy_domains_and_keywords() {
    let text = "---\nname: Panasonic\ndomains:\n  - heatpump\n  - panasonic\n---\n# Heatpump API\nControls heatpumps.";
    let (name, description, _) = parse_frontmatter(text).unwrap();
    assert_eq!(name, "Panasonic");
    assert_eq!(description, "Panasonic: Controls heatpumps.");
}

#[test]
fn summary_excludes_content() {
    let summary = KnowhowSummary {
        id: "test".to_string(),
        name: "Test".to_string(),
        description: "Test description".to_string(),
    };
    let json = serde_json::to_string(&summary).unwrap();
    assert!(!json.contains("content"));
}

fn listed_ids(summaries: &[KnowhowSummary]) -> Vec<String> {
    let mut ids: Vec<String> = summaries.iter().map(|s| s.id.clone()).collect();
    ids.sort();
    ids
}

#[test]
fn top_level_root_lists_files_and_one_group_deep() {
    let tmp = tempfile::tempdir().unwrap();
    let kh = tmp.path().join("knowhow");

    write_knowhow_file(&kh.join("top.md"), "Top Level", "Top-level content.");
    write_knowhow_file(
        &kh.join("lucidos").join("nested.md"),
        "Nested",
        "Nested content.",
    );
    write_knowhow_file(
        &kh.join("lucidos").join("deep").join("deep-file.md"),
        "Deep",
        "Deep content.",
    );

    let summaries =
        KnowhowStore::load_summaries(&access(&kh), &kh, KnowhowListDepth::FilesAndGroups);
    assert_eq!(
        listed_ids(&summaries),
        vec!["lucidos/nested".to_string(), "top".to_string()],
        "a file two folders in is a reference, not a doc"
    );
}

#[test]
fn a_reference_below_the_listing_depth_still_loads_by_its_full_id() {
    let tmp = tempfile::tempdir().unwrap();
    let kh = tmp.path().join("knowhow");

    write_knowhow_file(
        &kh.join("lucidos").join("deep").join("deep-file.md"),
        "Deep",
        "Deep content.",
    );

    let direct = KnowhowStore::load(&access(&kh), &kh, "lucidos/deep/deep-file");
    assert_eq!(direct.map(|kh| kh.name), Some("Deep".to_string()));

    let fallback = KnowhowStore::load_with_fallback(&dirs(None, &kh), "lucidos/deep/deep-file");
    assert_eq!(fallback.map(|kh| kh.name), Some("Deep".to_string()));
}

#[test]
fn load_by_id_finds_file_in_subdirectory() {
    let tmp = tempfile::tempdir().unwrap();
    let kh = tmp.path().join("knowhow");

    write_knowhow_file(
        &kh.join("lucidos").join("nested.md"),
        "Nested Doc",
        "Nested doc content.",
    );

    let summaries =
        KnowhowStore::load_summaries(&access(&kh), &kh, KnowhowListDepth::FilesAndGroups);
    assert_eq!(summaries.len(), 1);
    let id = &summaries[0].id;

    let loaded = KnowhowStore::load(&access(&kh), &kh, id);
    assert!(loaded.is_some(), "should load nested file by id '{}'", id);
    assert_eq!(loaded.unwrap().name, "Nested Doc");
}

#[test]
fn load_summary_has_description() {
    let tmp = tempfile::tempdir().unwrap();
    let kh = tmp.path().join("knowhow");

    write_knowhow_file(
        &kh.join("test.md"),
        "Test Doc",
        "This is the first paragraph.",
    );

    let summaries =
        KnowhowStore::load_summaries(&access(&kh), &kh, KnowhowListDepth::FilesAndGroups);
    assert_eq!(summaries.len(), 1);
    assert_eq!(
        summaries[0].description,
        "Test Doc: This is the first paragraph."
    );
}

#[test]
fn load_summary_uses_frontmatter_description() {
    let tmp = tempfile::tempdir().unwrap();
    let kh = tmp.path().join("knowhow");

    std::fs::create_dir_all(&kh).unwrap();
    std::fs::write(
        kh.join("test.md"),
        "---\nname: Test\ndescription: Custom description from frontmatter\n---\nBody content.",
    )
    .unwrap();

    let summaries =
        KnowhowStore::load_summaries(&access(&kh), &kh, KnowhowListDepth::FilesAndGroups);
    assert_eq!(summaries.len(), 1);
    assert_eq!(
        summaries[0].description,
        "Custom description from frontmatter"
    );
}

fn dirs(shared: Option<&std::path::Path>, local: &std::path::Path) -> KnowhowDirs {
    KnowhowDirs {
        access: access(local),
        shared: shared.map(|p| p.to_path_buf()),
        local: local.to_path_buf(),
        apps: None,
        triggers: None,
    }
}

fn dirs_with_apps(
    shared: Option<&std::path::Path>,
    local: &std::path::Path,
    apps: &std::path::Path,
) -> KnowhowDirs {
    KnowhowDirs {
        access: access(local),
        shared: shared.map(|p| p.to_path_buf()),
        local: local.to_path_buf(),
        apps: Some(apps.to_path_buf()),
        triggers: None,
    }
}

fn dirs_with_triggers(local: &std::path::Path, triggers: &std::path::Path) -> KnowhowDirs {
    KnowhowDirs {
        access: access(local),
        shared: None,
        local: local.to_path_buf(),
        apps: None,
        triggers: Some(triggers.to_path_buf()),
    }
}

#[test]
fn load_merged_summaries_local_overrides_shared() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = tmp.path().join("shared");
    let local = tmp.path().join("local");

    write_knowhow_file(
        &shared.join("google-calendar.md"),
        "Google Calendar (shared)",
        "Shared version.",
    );
    write_knowhow_file(
        &shared.join("lucidos.md"),
        "Lucidos (shared)",
        "Shared Lucidos knowhow.",
    );

    write_knowhow_file(
        &local.join("google-calendar.md"),
        "Google Calendar (local)",
        "Local version.",
    );
    write_knowhow_file(&local.join("heatpump.md"), "Heatpump", "Heatpump content.");

    let summaries = KnowhowStore::load_merged_summaries(&dirs(Some(&shared), &local));
    let ids: Vec<&str> = summaries.iter().map(|s| s.id.as_str()).collect();

    assert_eq!(
        summaries.len(),
        3,
        "should have 3 unique entries: {:?}",
        ids
    );
    assert!(ids.contains(&"google-calendar"));
    assert!(ids.contains(&"lucidos"));
    assert!(ids.contains(&"heatpump"));

    let gc = summaries
        .iter()
        .find(|s| s.id == "google-calendar")
        .unwrap();
    assert!(
        gc.name.contains("local"),
        "local should override shared, got: {}",
        gc.name
    );
}

#[test]
fn group_folder_docs_in_the_top_level_root_stay_listed() {
    const DOCS: [&str; 6] = [
        "lucidos-ops/release-process",
        "lucidos-ops/nightly-pipeline",
        "lucidos-ops/nightly-release-prep",
        "lucidos-ops/applying-changes",
        "demo-director/v8-handoff",
        "triggers/notify-on-idle-trigger-design",
    ];

    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    for id in DOCS {
        write_knowhow_file(&local.join(format!("{}.md", id)), id, "Body.");
    }
    write_knowhow_file(
        &local.join("lucidos-ops/release-process/phase-table.md"),
        "Phase Table",
        "Body.",
    );

    let listed = listed_ids(&KnowhowStore::load_merged_summaries(&dirs(None, &local)));
    for id in DOCS {
        assert!(
            listed.contains(&id.to_string()),
            "'{id}' must stay listed, got: {listed:?}"
        );
    }
    assert!(
        !listed.contains(&"lucidos-ops/release-process/phase-table".to_string()),
        "a doc's reference must take no row of its own, got: {listed:?}"
    );
}

#[test]
fn load_merged_summaries_shared_none_is_local_only() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    write_knowhow_file(&local.join("test.md"), "Test", "Content.");

    let summaries = KnowhowStore::load_merged_summaries(&dirs(None, &local));
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].id, "test");
}

#[test]
fn load_with_fallback_prefers_local() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = tmp.path().join("shared");
    let local = tmp.path().join("local");

    write_knowhow_file(&shared.join("test.md"), "Shared Test", "Shared content.");
    write_knowhow_file(&local.join("test.md"), "Local Test", "Local content.");

    let kh = KnowhowStore::load_with_fallback(&dirs(Some(&shared), &local), "test").unwrap();
    assert_eq!(kh.name, "Local Test");
}

#[test]
fn load_with_fallback_falls_back_to_shared() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = tmp.path().join("shared");
    let local = tmp.path().join("local");
    std::fs::create_dir_all(&local).unwrap();

    write_knowhow_file(
        &shared.join("only-shared.md"),
        "Only Shared",
        "Shared content.",
    );

    let kh = KnowhowStore::load_with_fallback(&dirs(Some(&shared), &local), "only-shared").unwrap();
    assert_eq!(kh.name, "Only Shared");
}

#[test]
fn load_with_fallback_none_when_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    std::fs::create_dir_all(&local).unwrap();

    let kh = KnowhowStore::load_with_fallback(&dirs(None, &local), "missing");
    assert!(kh.is_none());
}

#[test]
fn load_knowhow_sections_merged_uses_both_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = tmp.path().join("shared");
    let local = tmp.path().join("local");

    write_knowhow_file(
        &shared.join("shared-ref.md"),
        "Shared Ref",
        "Shared reference content.",
    );
    write_knowhow_file(
        &local.join("local-ref.md"),
        "Local Ref",
        "Local reference content.",
    );

    let ids = vec!["shared-ref".to_string(), "local-ref".to_string()];
    let sections = load_knowhow_sections_merged(&dirs(Some(&shared), &local), None, &ids);
    assert!(
        sections.contains("Shared Ref"),
        "should include shared knowhow"
    );
    assert!(
        sections.contains("Local Ref"),
        "should include local knowhow"
    );
}

#[test]
fn load_knowhow_sections_merged_local_overrides_shared() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = tmp.path().join("shared");
    let local = tmp.path().join("local");

    write_knowhow_file(
        &shared.join("overlap.md"),
        "Shared Version",
        "Shared content.",
    );
    write_knowhow_file(&local.join("overlap.md"), "Local Version", "Local content.");

    let ids = vec!["overlap".to_string()];
    let sections = load_knowhow_sections_merged(&dirs(Some(&shared), &local), None, &ids);
    assert!(
        sections.contains("Local Version"),
        "local should win over shared"
    );
    assert!(
        !sections.contains("Shared Version"),
        "shared should not appear when local exists"
    );
}

#[test]
fn load_knowhow_sections_merged_loads_system_knowhow_with_prefix() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    std::fs::create_dir_all(&local).unwrap();
    let system = tmp.path().join("system");

    write_knowhow_file(
        &system.join("best-practices.md"),
        "Best Practices",
        "System body content.",
    );

    let ids = vec!["system-knowhow/best-practices".to_string()];
    let sections = load_knowhow_sections_merged(&dirs(None, &local), Some(&system), &ids);
    assert!(
        sections.contains("[SYSTEM-KNOWHOW: Best Practices]"),
        "should tag with SYSTEM-KNOWHOW, got: {}",
        sections
    );
    assert!(sections.contains("System body content."));
}

#[test]
fn load_knowhow_sections_merged_mixes_system_and_user_knowhow() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    let system = tmp.path().join("system");

    write_knowhow_file(&local.join("user-doc.md"), "User Doc", "User body.");
    write_knowhow_file(&system.join("sys-doc.md"), "Sys Doc", "Sys body.");

    let ids = vec!["system-knowhow/sys-doc".to_string(), "user-doc".to_string()];
    let sections = load_knowhow_sections_merged(&dirs(None, &local), Some(&system), &ids);
    assert!(sections.contains("[SYSTEM-KNOWHOW: Sys Doc]"));
    assert!(sections.contains("[KNOW-HOW: User Doc]"));
}

#[test]
fn load_one_knowhow_section_returns_system_or_user_format() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    let system = tmp.path().join("system");
    write_knowhow_file(&local.join("user-doc.md"), "User Doc", "User body.");
    write_knowhow_file(&system.join("sys-doc.md"), "Sys Doc", "Sys body.");

    let user = load_one_knowhow_section(&dirs(None, &local), Some(&system), "user-doc")
        .expect("user knowhow should resolve");
    assert!(user.contains("[KNOW-HOW: User Doc]"));
    assert!(user.contains("User body."));

    let sys =
        load_one_knowhow_section(&dirs(None, &local), Some(&system), "system-knowhow/sys-doc")
            .expect("system knowhow should resolve");
    assert!(sys.contains("[SYSTEM-KNOWHOW: Sys Doc]"));
    assert!(sys.contains("Sys body."));

    let missing = load_one_knowhow_section(&dirs(None, &local), Some(&system), "no-such");
    assert!(missing.is_none());
}

#[test]
fn load_knowhow_sections_merged_handles_missing_system_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    std::fs::create_dir_all(&local).unwrap();

    let ids = vec!["system-knowhow/anything".to_string()];
    let sections = load_knowhow_sections_merged(&dirs(None, &local), None, &ids);
    assert_eq!(
        sections, "",
        "missing system_dir should drop system ids silently"
    );
}

#[test]
fn load_knowhow_sections_merged_loads_app_scoped_knowhow() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    std::fs::create_dir_all(&local).unwrap();
    let apps = tmp.path().join("apps");
    write_knowhow_file(
        &apps
            .join("morning-log")
            .join("knowhow")
            .join("morning-log-data.md"),
        "Morning log data",
        "Data layout for morning log.",
    );

    let ids = vec!["morning-log/morning-log-data".to_string()];
    let sections = load_knowhow_sections_merged(&dirs_with_apps(None, &local, &apps), None, &ids);
    assert!(
        !sections.is_empty(),
        "app-scoped section should be loaded, got empty"
    );
    assert!(
        sections.contains("Morning log data"),
        "section should reference the file's name, got: {}",
        sections
    );
    assert!(
        sections.contains("Data layout for morning log."),
        "section should include body, got: {}",
        sections
    );
}

#[test]
fn load_with_fallback_loads_app_scoped_knowhow() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    std::fs::create_dir_all(&local).unwrap();
    let apps = tmp.path().join("apps");
    write_knowhow_file(
        &apps.join("foo").join("knowhow").join("bar.md"),
        "Foo Bar",
        "Body.",
    );

    let kh = KnowhowStore::load_with_fallback(&dirs_with_apps(None, &local, &apps), "foo/bar")
        .expect("app-scoped id should load");
    assert_eq!(kh.name, "Foo Bar");
}

#[test]
fn app_scoped_root_lists_only_its_own_top_level_files() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    std::fs::create_dir_all(&local).unwrap();
    let apps = tmp.path().join("apps");
    let kh_dir = apps.join("habit-tracker").join("knowhow");

    write_knowhow_file(&kh_dir.join("reach-metrics.md"), "Reach Metrics", "Body.");
    write_knowhow_file(
        &kh_dir.join("reach-metrics").join("field-table.md"),
        "Field Table",
        "Body.",
    );

    let listed: Vec<String> = KnowhowStore::load_app_summaries(&access(&apps), &apps)
        .into_iter()
        .map(|(app_id, s)| format!("{}/{}", app_id, s.id))
        .collect();
    assert_eq!(
        listed,
        vec!["habit-tracker/reach-metrics".to_string()],
        "a folder under an app's knowhow dir holds references"
    );

    let reference = KnowhowStore::load_with_fallback(
        &dirs_with_apps(None, &local, &apps),
        "habit-tracker/reach-metrics/field-table",
    );
    assert_eq!(
        reference.map(|kh| kh.name),
        Some("Field Table".to_string()),
        "the doc must still be able to load its own reference"
    );
}

#[test]
fn load_with_fallback_prefers_local_over_app_scoped() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    let apps = tmp.path().join("apps");
    write_knowhow_file(&local.join("foo").join("bar.md"), "Local Foo Bar", "Local.");
    write_knowhow_file(
        &apps.join("foo").join("knowhow").join("bar.md"),
        "App Foo Bar",
        "App.",
    );

    let kh = KnowhowStore::load_with_fallback(&dirs_with_apps(None, &local, &apps), "foo/bar")
        .expect("should load");
    assert_eq!(kh.name, "Local Foo Bar", "local must win over app-scoped");
}

#[test]
fn app_scoped_path_rejects_double_slash_escape() {
    let apps = std::path::PathBuf::from("/tmp/lucidos-test/apps");
    assert!(
        app_scoped_knowhow_path(&apps, "foo//bar").is_none(),
        "double-slash id must not produce a path",
    );
}

#[test]
fn app_scoped_path_rejects_backslash_escape() {
    let apps = std::path::PathBuf::from("/tmp/lucidos-test/apps");
    assert!(
        app_scoped_knowhow_path(&apps, "foo/\\escape").is_none(),
        "backslash-prefixed rest must not produce a path",
    );
}

#[test]
fn app_scoped_path_rejects_traversal_in_rest() {
    let apps = std::path::PathBuf::from("/tmp/lucidos-test/apps");
    assert!(app_scoped_knowhow_path(&apps, "foo/../bar").is_none());
}

#[test]
fn knowhow_not_found_body_branches_on_prefix() {
    let user = knowhow_not_found_body("foo/bar");
    assert!(user.starts_with("Know-how 'foo/bar' not found."));
    assert!(user.contains("Use the know-how list"));

    let sys = knowhow_not_found_body("system-knowhow/baz");
    assert!(sys.starts_with("System knowhow 'system-knowhow/baz' not found."));
    assert!(sys.contains("Check the System Knowhow list"));
}

#[test]
fn is_not_found_body_round_trips_with_knowhow_not_found_body() {
    assert!(is_not_found_body(&knowhow_not_found_body("any-id")));
    assert!(is_not_found_body(&knowhow_not_found_body(
        "system-knowhow/any-id"
    )));
}

#[test]
fn is_not_found_body_rejects_real_doc_bodies() {
    assert!(!is_not_found_body("just some random doc body"));
    assert!(!is_not_found_body(
        "[KNOW-HOW: Some Doc]\nbody\n[END KNOW-HOW]"
    ));
    assert!(!is_not_found_body(""));
}

#[test]
fn load_with_fallback_resolves_trigger_scoped_id() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    std::fs::create_dir_all(&local).unwrap();
    let triggers = tmp.path().join("triggers");
    write_knowhow_file(
        &triggers
            .join("nightly-build")
            .join("knowhow")
            .join("orchestration.md"),
        "Orchestration",
        "Body.",
    );

    let kh = KnowhowStore::load_with_fallback(
        &dirs_with_triggers(&local, &triggers),
        "triggers/nightly-build/orchestration",
    )
    .expect("trigger-scoped id should resolve");
    assert_eq!(kh.name, "Orchestration");
    assert_eq!(kh.id, "triggers/nightly-build/orchestration");
}

#[test]
fn load_with_fallback_returns_none_for_unknown_trigger_id() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    std::fs::create_dir_all(&local).unwrap();
    let triggers = tmp.path().join("triggers");
    std::fs::create_dir_all(&triggers).unwrap();

    let kh = KnowhowStore::load_with_fallback(
        &dirs_with_triggers(&local, &triggers),
        "triggers/unknown/foo",
    );
    assert!(kh.is_none());
}

#[test]
fn trigger_scoped_path_rejects_traversal() {
    let triggers = std::path::PathBuf::from("/tmp/lucidos-test/triggers");
    assert!(trigger_scoped_knowhow_path(&triggers, "triggers/foo/../bar").is_none());
    assert!(trigger_scoped_knowhow_path(&triggers, "triggers//bar").is_none());
    assert!(trigger_scoped_knowhow_path(&triggers, "triggers/foo/").is_none());
    assert!(trigger_scoped_knowhow_path(&triggers, "foo/bar").is_none());
}

#[test]
fn load_trigger_summaries_reads_files_under_slug_knowhow_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let triggers = tmp.path().join("triggers");
    let kh_dir = triggers.join("nightly-build").join("knowhow");
    write_knowhow_file(
        &kh_dir.join("orchestration.md"),
        "Orchestration",
        "How nightly orchestrates each phase.",
    );
    write_knowhow_file(
        &kh_dir.join("rollback.md"),
        "Rollback",
        "Rollback procedure when a phase fails.",
    );

    let summaries =
        KnowhowStore::load_trigger_summaries(&access(&triggers), &triggers, "nightly-build");
    let ids: Vec<&str> = summaries.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(summaries.len(), 2, "got: {:?}", ids);
    assert!(ids.contains(&"orchestration"));
    assert!(ids.contains(&"rollback"));
    let orch = summaries.iter().find(|s| s.id == "orchestration").unwrap();
    assert_eq!(orch.name, "Orchestration");
}

#[test]
fn trigger_scoped_root_lists_only_its_own_top_level_files() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("local");
    std::fs::create_dir_all(&local).unwrap();
    let triggers = tmp.path().join("triggers");
    let kh_dir = triggers.join("nightly-build").join("knowhow");

    write_knowhow_file(&kh_dir.join("orchestration.md"), "Orchestration", "Body.");
    write_knowhow_file(
        &kh_dir.join("orchestration").join("phase-table.md"),
        "Phase Table",
        "Body.",
    );

    let summaries =
        KnowhowStore::load_trigger_summaries(&access(&triggers), &triggers, "nightly-build");
    assert_eq!(
        listed_ids(&summaries),
        vec!["orchestration".to_string()],
        "a folder under a trigger's knowhow dir holds references"
    );

    let reference = KnowhowStore::load_with_fallback(
        &dirs_with_triggers(&local, &triggers),
        "triggers/nightly-build/orchestration/phase-table",
    );
    assert_eq!(
        reference.map(|kh| kh.name),
        Some("Phase Table".to_string()),
        "the doc must still be able to load its own reference"
    );
}

#[test]
fn load_trigger_summaries_returns_empty_when_no_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let triggers = tmp.path().join("triggers");
    std::fs::create_dir_all(&triggers).unwrap();
    let summaries =
        KnowhowStore::load_trigger_summaries(&access(&triggers), &triggers, "no-such-slug");
    assert!(summaries.is_empty());
}

#[test]
fn app_scoped_path_builds_well_formed_path_for_safe_id() {
    let apps = std::path::PathBuf::from("/ws/data/apps");
    let p = app_scoped_knowhow_path(&apps, "finn-jobs/finn-search-workflow")
        .expect("safe id should produce a path");
    assert_eq!(
        p,
        std::path::PathBuf::from("/ws/data/apps/finn-jobs/knowhow/finn-search-workflow.md")
    );
}

mod guard_tests {
    use super::*;

    #[test]
    fn shipped_setup_interview_knowhow_resolves_by_its_routed_id() {
        let repo = crate::paths::repo_root().expect("repo root resolves under cargo test");
        let system = repo.join("system-knowhow");
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path().join("local");
        std::fs::create_dir_all(&local).unwrap();

        let section = load_one_knowhow_section(
            &dirs(None, &local),
            Some(&system),
            "system-knowhow/setup-interview",
        )
        .expect(
            "system-knowhow/setup-interview must resolve: the chat system prompt routes the \
         first-run entry point at this exact id",
        );
        assert!(
            section.contains("[SYSTEM-KNOWHOW: Setup Interview]"),
            "resolved doc should carry the system-knowhow tag and its frontmatter name, got: {section}"
        );
    }
}

#[test]
fn knowhow_data_paths_cover_workspace_app_and_trigger_knowhow() {
    for path in [
        "knowhow/tools/jq.md",
        "apps/habit-tracker/knowhow/storage.md",
        "triggers/morning-brief/knowhow/sources.md",
    ] {
        assert!(is_knowhow_data_path(path), "{path} is knowhow");
    }
    for path in [
        "knowhow/tools/jq.json",
        "artifacts/knowhow/notes.md",
        "apps/habit-tracker/README.md",
        "apps//knowhow/storage.md",
        "scripts/knowhow/run.md",
    ] {
        assert!(!is_knowhow_data_path(path), "{path} is not knowhow");
    }
}

#[test]
fn size_warning_fires_only_for_knowhow_over_the_cap() {
    let cap = KNOWHOW_MAX_BYTES as u64;
    assert_eq!(knowhow_size_warning("knowhow/a.md", cap), None);
    assert_eq!(knowhow_size_warning("artifacts/a.md", cap + 1), None);
    let warning = knowhow_size_warning("knowhow/a.md", cap + 1).expect("over the cap");
    assert!(warning.starts_with("knowhow/a.md is 25 KB"), "{warning}");
    assert!(warning.contains("building-knowhow"), "{warning}");
}

const HIDDEN_DOC: &str = "---\nname: Vault\n---\nhidden words";

/// A workspace whose notes link out: to `hidden/`, a private path, or to
/// `notes/`, an ordinary folder.
#[cfg(unix)]
fn workspace_linked_to(target: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let top = tmp.path().canonicalize().unwrap();
    let ws = top.join("ws");
    for dir in ["hidden", "notes"] {
        std::fs::create_dir_all(top.join(dir)).unwrap();
        std::fs::write(top.join(dir).join("doc.md"), HIDDEN_DOC).unwrap();
    }
    for dir in [
        "knowhow",
        "apps/demo/knowhow",
        "apps/demo/intents",
        "triggers/nightly/knowhow",
    ] {
        let dir = ws.join("data").join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(top.join(target).join("doc.md"), dir.join("doc.md")).unwrap();
    }
    std::fs::create_dir_all(ws.join(".lucidos")).unwrap();
    lucidos_home::private::replace_paths(
        &lucidos_home::private::workspace_paths_file(&ws),
        &[],
        &[top.join("hidden")],
    )
    .unwrap();
    (tmp, ws)
}

/// Every way a doc or an intent of the workspace reaches an agent.
#[cfg(unix)]
fn docs_an_agent_sees(ws: &std::path::Path) -> Vec<(&'static str, bool)> {
    let data = ws.join("data");
    let dirs = KnowhowDirs {
        access: FileAccessCheck::for_workspace(ws),
        shared: None,
        local: data.join("knowhow"),
        apps: Some(data.join("apps")),
        triggers: Some(data.join("triggers")),
    };
    let access = &dirs.access;
    let loads = |id| KnowhowStore::load_with_fallback(&dirs, id).is_some();
    let intents = crate::core::IntentStore::load_all(access, &data);
    vec![
        ("doc", loads("doc")),
        ("app doc", loads("demo/doc")),
        ("trigger doc", loads("triggers/nightly/doc")),
        (
            "listing",
            !KnowhowStore::load_merged_summaries(&dirs).is_empty(),
        ),
        (
            "app listing",
            !KnowhowStore::load_app_summaries(access, &data.join("apps")).is_empty(),
        ),
        (
            "trigger listing",
            !KnowhowStore::load_trigger_summaries(access, &data.join("triggers"), "nightly")
                .is_empty(),
        ),
        (
            "app bodies",
            load_app_knowhow(access, &data.join("apps/demo/knowhow")).contains("hidden words"),
        ),
        (
            "intent",
            crate::core::IntentStore::load(access, &data, "demo/doc").is_some(),
        ),
        ("intents", !intents.is_empty()),
    ]
}

#[cfg(unix)]
#[test]
fn a_doc_linked_to_a_private_path_never_reaches_an_agent() {
    let (_tmp, ws) = workspace_linked_to("hidden");
    for (what, seen) in docs_an_agent_sees(&ws) {
        assert!(!seen, "{what} showed the hidden file");
    }
}

#[cfg(unix)]
#[test]
fn a_doc_linked_to_an_ordinary_folder_still_loads() {
    let (_tmp, ws) = workspace_linked_to("notes");
    for (what, seen) in docs_an_agent_sees(&ws) {
        assert!(seen, "{what} lost a doc the user keeps elsewhere");
    }
}

#[cfg(unix)]
#[test]
fn a_shipped_doc_never_links_out_of_its_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let shipped = tmp.path().join("system-knowhow");
    std::fs::create_dir_all(&shipped).unwrap();
    std::fs::write(tmp.path().join("vault.md"), HIDDEN_DOC).unwrap();
    std::fs::write(shipped.join("real.md"), HIDDEN_DOC).unwrap();
    std::os::unix::fs::symlink(tmp.path().join("vault.md"), shipped.join("leak.md")).unwrap();

    assert!(SystemKnowhowStore::load(&shipped, "leak").is_none());
    assert!(SystemKnowhowStore::load(&shipped, "real").is_some());
    assert_eq!(
        listed_ids(&SystemKnowhowStore::load_summaries(&shipped)),
        ["real"]
    );
}
