use super::super::super::registry::installed_plugin_summaries;
use super::*;
use crate::engine::ports::tools::{ConfirmedInstall, LocalChangeReport};
use crate::engine::tools::plugins::propose_local_patch_upstream;
use crate::triggers::definition::ensure_trigger_toml_gitignored;

const SAVED: &str = "artifacts/plugin-local-changes/demo/v2.0.0";

const FULL_TRIGGER_TOML: &str = r#"
name = "Watcher"
timezone = "Europe/Oslo"
app_id = "demo"
go_to_review = true
context_ceiling = "200k"
mcp_servers = ["calendar", "mail"]
model = "claude-opus-5-6"
reasoning_effort = "high"
provider = "anthropic"
continue_key = ["payload.item.id"]
actor = "payload.sender.email"

[[on]]
event_type = "FooHappened"

[on.condition]
kind = "urgent"
count = { gte = 3 }

[[on]]
event_type = "BarHappened"

[run]
type = "intent"
intent = "do the thing"
"#;

struct Plugin {
    engine: Arc<LucidosEngine>,
    workspace: tempfile::TempDir,
    sources: tempfile::TempDir,
    db: String,
}

impl Plugin {
    async fn boot() -> Self {
        let (_pool, db) = setup_test_db().await;
        let (engine, workspace) = boot_mock_engine(&db).await;
        if git2::Repository::open(workspace.path()).is_err() {
            git2::Repository::init(workspace.path()).unwrap();
        }
        ensure_trigger_toml_gitignored(workspace.path());
        Self {
            engine,
            workspace,
            sources: tempfile::tempdir().unwrap(),
            db,
        }
    }

    async fn installed(files: &[(&str, &[u8])]) -> Self {
        let plugin = Self::boot().await;
        plugin.update(MANIFEST_V1, files).await;
        plugin
    }

    async fn installed_watch() -> Self {
        Self::installed(&[(WATCH, TRIGGER_TOML.as_bytes())]).await
    }

    fn ws(&self) -> &Path {
        self.workspace.path()
    }

    async fn stage(&self, manifest: &str, files: &[(&str, &[u8])]) -> serde_json::Value {
        let tag = uuid::Uuid::new_v4().to_string();
        let source = build_source(self.sources.path(), &tag, manifest, files);
        let staged = stage_install_request(&self.engine, source.to_str().unwrap())
            .await
            .expect("staged");
        serde_json::from_str(staged.strip_prefix(PLUGIN_INSTALL_REQUEST_PREFIX).unwrap()).unwrap()
    }

    async fn confirm(&self, preview: &serde_json::Value) -> Result<ConfirmedInstall, String> {
        let id = preview["install_id"].as_str().unwrap();
        confirm_pending_install(&self.engine, id, true, false, None).await
    }

    async fn update(
        &self,
        manifest: &str,
        files: &[(&str, &[u8])],
    ) -> (serde_json::Value, Option<LocalChangeReport>) {
        let preview = self.stage(manifest, files).await;
        let outcome = self.confirm(&preview).await.expect("confirmed");
        (preview, outcome.local_changes)
    }

    fn triggers(&self) -> Vec<TriggerConfig> {
        let configs = self.engine.trigger_configs.read().unwrap();
        configs.values().cloned().collect()
    }

    fn trigger(&self, slug: &str) -> TriggerConfig {
        self.triggers()
            .into_iter()
            .find(|c| c.slug == slug)
            .unwrap_or_else(|| panic!("no trigger '{slug}'"))
    }

    async fn write(&self, write: TriggerWrite, id: &str, mut payload: serde_json::Value) {
        payload["trigger_id"] = serde_json::json!(id);
        self.engine
            .emit_trigger_write(write, id, payload, None)
            .await
            .unwrap();
    }

    async fn edit(&self, slug: &str, payload: serde_json::Value) {
        let id = self.trigger(slug).id;
        self.write(TriggerWrite::Updated, &id, payload).await;
    }

    async fn modified_paths(&self) -> Vec<String> {
        installed_plugin_summaries(&self.engine.pool, self.ws())
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.id == "demo")
            .expect("installed")
            .modified_paths
    }

    fn saved(&self, rel: &str) -> TriggerDefinition {
        TriggerDefinition::from_toml(&read_data(self.ws(), &format!("{SAVED}/{rel}"))).unwrap()
    }

    async fn done(self) {
        drop(self.engine);
        teardown_test_db(&self.db).await;
    }
}

fn intent(text: &str) -> serde_json::Value {
    serde_json::json!({ "run": { "type": "intent", "intent": text } })
}

fn intent_of(run: &TriggerRun) -> &str {
    match run {
        TriggerRun::Intent { intent } => intent,
        TriggerRun::Script { path } => path,
    }
}

fn no_changes() -> serde_json::Value {
    serde_json::json!([])
}

#[tokio::test]
async fn an_edited_trigger_is_saved_and_listed_as_replaced() {
    let plugin = Plugin::installed_watch().await;
    plugin.edit("watch", intent("my own words")).await;
    assert_eq!(plugin.modified_paths().await, [WATCH]);

    let v2 = TRIGGER_TOML.replace("do the thing", "do the new thing");
    let (preview, report) = plugin.update(MANIFEST_V2, &[(WATCH, v2.as_bytes())]).await;
    assert_eq!(
        preview["local_changes"],
        serde_json::json!([{ "path": WATCH, "outcome": "replaced" }])
    );
    assert_eq!(preview["removes"], no_changes());
    let report = report.expect("the edit is reported");
    assert_eq!(report.replaced, [WATCH]);
    assert!(report.saved_paths.contains(&format!("{SAVED}/{WATCH}")));
    assert_eq!(intent_of(&plugin.saved(WATCH).run), "my own words");
    assert_eq!(
        intent_of(&plugin.trigger("watch").run),
        "do the new thing",
        "the shipped version still wins"
    );
    assert!(plugin.modified_paths().await.is_empty());

    let readme = read_data(plugin.ws(), &format!("{SAVED}/README.md"));
    assert!(
        readme.contains("Editing a `trigger.toml` has no effect"),
        "{readme}"
    );
    plugin.done().await;
}

#[tokio::test]
async fn an_edit_that_matches_the_new_version_is_not_listed() {
    let plugin = Plugin::installed_watch().await;
    plugin.edit("watch", intent("do the new thing")).await;

    let v2 = TRIGGER_TOML.replace("do the thing", "do the new thing");
    let (preview, report) = plugin.update(MANIFEST_V2, &[(WATCH, v2.as_bytes())]).await;
    assert_eq!(preview["local_changes"], no_changes());
    assert!(report.is_none());
    plugin.done().await;
}

#[tokio::test]
async fn an_untouched_trigger_is_never_modified_and_keeps_the_users_settings() {
    let files: &[(&str, &[u8])] = &[(WATCH, FULL_TRIGGER_TOML.as_bytes())];
    let plugin = Plugin::installed(files).await;
    assert!(plugin.modified_paths().await.is_empty());

    let schedule = "0 0 8 * * *";
    plugin
        .edit(
            "watch",
            serde_json::json!({
                "schedule": [schedule],
                "group_id": "g1",
                "paused": true,
                "coding_agent_grant": true,
                "side_effect_grant": ["email"],
                "program_grants": [{ "pattern": "gh pr list" }],
            }),
        )
        .await;
    assert!(plugin.modified_paths().await.is_empty());
    let before = plugin.trigger("watch");
    assert!(before.holds_a_grant());

    let (preview, report) = plugin.update(MANIFEST_V2, files).await;
    assert_eq!(preview["local_changes"], no_changes());
    assert_eq!(preview["removes"], no_changes());
    assert!(report.is_none());

    let after = plugin.trigger("watch");
    assert_eq!(after.id, before.id);
    assert_eq!(after.schedule, [schedule]);
    assert_eq!(after.group_id.as_deref(), Some("g1"));
    assert!(after.paused);
    assert!(after.coding_agent_grant);
    assert_eq!(after.side_effect_grant, before.side_effect_grant);
    assert_eq!(after.program_grants, before.program_grants);
    assert!(plugin.modified_paths().await.is_empty());
    plugin.done().await;
}

#[tokio::test]
async fn an_undo_after_an_edit_never_becomes_the_baseline() {
    let plugin = Plugin::installed_watch().await;
    plugin.edit("watch", intent("my own words")).await;
    let edited = plugin.trigger("watch");
    plugin.edit("watch", intent("a second try")).await;
    plugin
        .write(
            TriggerWrite::Updated,
            &edited.id,
            edited.to_created_payload(),
        )
        .await;
    assert_eq!(
        intent_of(&plugin.trigger("watch").run),
        "my own words",
        "test premise: the undo restored the first edit"
    );
    assert_eq!(plugin.modified_paths().await, [WATCH]);

    let (preview, _) = plugin
        .update(MANIFEST_V2, &[(WATCH, TRIGGER_TOML.as_bytes())])
        .await;
    assert_eq!(preview["local_changes"][0]["outcome"], "replaced");
    assert_eq!(intent_of(&plugin.saved(WATCH).run), "my own words");
    plugin.done().await;
}

#[tokio::test]
async fn an_unknown_shipped_version_saves_the_copy_and_keeps_the_badge_off() {
    let plugin = Plugin::installed_watch().await;
    let deleted = sqlx::query(
        "DELETE FROM events WHERE event_type = 'TriggerCreated' AND payload->>'plugin_id' = 'demo'",
    )
    .execute(&plugin.engine.pool)
    .await
    .unwrap();
    assert_eq!(deleted.rows_affected(), 1, "test premise");
    assert!(plugin.modified_paths().await.is_empty());

    let v2 = TRIGGER_TOML.replace("do the thing", "do the new thing");
    let (preview, report) = plugin.update(MANIFEST_V2, &[(WATCH, v2.as_bytes())]).await;
    assert_eq!(
        preview["local_changes"],
        serde_json::json!([{ "path": WATCH, "outcome": "replaced" }])
    );
    assert!(report.is_some());
    assert_eq!(intent_of(&plugin.saved(WATCH).run), "do the thing");
    plugin.done().await;
}

#[tokio::test]
async fn a_dropped_trigger_is_listed_and_an_edited_one_is_saved() {
    let files: &[(&str, &[u8])] = &[
        ("knowhow/notes.md", NOTES.as_bytes()),
        (WATCH, TRIGGER_TOML.as_bytes()),
        ("triggers/other/trigger.toml", TRIGGER_TOML.as_bytes()),
        ("triggers/timed/trigger.toml", TRIGGER_TOML.as_bytes()),
    ];
    let plugin = Plugin::installed(files).await;
    plugin.edit("other", intent("my own words")).await;
    plugin
        .edit("timed", serde_json::json!({ "schedule": ["0 0 8 * * *"] }))
        .await;

    let (preview, report) = plugin
        .update(MANIFEST_V2, &[("knowhow/notes.md", NOTES.as_bytes())])
        .await;
    assert_eq!(
        preview["removes"],
        serde_json::json!([
            "triggers/other/trigger.toml",
            "triggers/timed/trigger.toml",
            WATCH
        ])
    );
    assert_eq!(
        preview["local_changes"],
        serde_json::json!([
            { "path": "triggers/other/trigger.toml", "outcome": "removed" },
            { "path": "triggers/timed/trigger.toml", "outcome": "removed" },
        ])
    );
    assert_eq!(report.expect("two edits are reported").removed.len(), 2);
    assert_eq!(
        intent_of(&plugin.saved("triggers/other/trigger.toml").run),
        "my own words"
    );
    assert_eq!(
        plugin.saved("triggers/timed/trigger.toml").schedule,
        ["0 0 8 * * *"]
    );
    assert!(!data_path(plugin.ws(), &format!("{SAVED}/{WATCH}")).exists());
    assert!(plugin.triggers().is_empty());
    assert!(!data_path(plugin.ws(), WATCH).exists());
    plugin.done().await;
}

#[tokio::test]
async fn a_schedule_added_to_a_dropped_trigger_since_staging_refuses() {
    let plugin = Plugin::installed_watch().await;
    let preview = plugin
        .stage(MANIFEST_V2, &[("knowhow/notes.md", NOTES.as_bytes())])
        .await;
    assert_eq!(preview["removes"], serde_json::json!([WATCH]));

    plugin
        .edit("watch", serde_json::json!({ "schedule": ["0 0 8 * * *"] }))
        .await;
    let Err(error) = plugin.confirm(&preview).await else {
        panic!("the confirm must refuse");
    };
    assert!(error.contains(WATCH), "{error}");
    assert_eq!(plugin.trigger("watch").schedule, ["0 0 8 * * *"]);
    plugin.done().await;
}

#[tokio::test]
async fn a_renamed_trigger_folder_lists_the_old_trigger_as_removed() {
    let plugin = Plugin::installed_watch().await;
    plugin.edit("watch", intent("my own words")).await;

    let (preview, _) = plugin
        .update(
            MANIFEST_V2,
            &[("triggers/watcher/trigger.toml", TRIGGER_TOML.as_bytes())],
        )
        .await;
    assert_eq!(preview["removes"], serde_json::json!([WATCH]));
    assert_eq!(intent_of(&plugin.saved(WATCH).run), "my own words");
    let slugs: Vec<String> = plugin.triggers().into_iter().map(|c| c.slug).collect();
    assert_eq!(slugs, ["watcher"]);
    plugin.done().await;
}

/// On a case-sensitive disk, a link makes both spellings name one folder, as a
/// case-insensitive disk already does.
#[tokio::test]
async fn a_folder_renamed_only_in_case_keeps_the_saved_edit_and_the_new_file() {
    let old = "triggers/Watch/trigger.toml";
    let plugin = Plugin::installed(&[(old, TRIGGER_TOML.as_bytes())]).await;
    plugin.edit("Watch", intent("my own words")).await;
    write_data(plugin.ws(), "triggers/Watch/notes.md", "mine\n");
    let link = plugin
        .ws()
        .join(crate::core::DATA_DIR)
        .join("triggers/watch");
    if !link.exists() {
        std::os::unix::fs::symlink("Watch", link).unwrap();
    }

    let (preview, _) = plugin
        .update(MANIFEST_V2, &[(WATCH, TRIGGER_TOML.as_bytes())])
        .await;
    assert_eq!(preview["removes"], serde_json::json!([old]));
    assert_eq!(intent_of(&plugin.saved(old).run), "my own words");
    let slugs: Vec<String> = plugin.triggers().into_iter().map(|c| c.slug).collect();
    assert_eq!(slugs, ["watch"]);
    let live = TriggerDefinition::from_toml(&read_data(plugin.ws(), WATCH)).unwrap();
    assert_eq!(live.slug, "watch");
    assert_eq!(intent_of(&live.run), "do the thing");
    plugin.done().await;
}

#[tokio::test]
async fn sending_only_a_trigger_edit_to_the_author_says_why_it_cannot() {
    let plugin = Plugin::installed_watch().await;
    plugin.edit("watch", intent("my own words")).await;
    assert_eq!(plugin.modified_paths().await, [WATCH]);

    let error = propose_local_patch_upstream(&plugin.engine, "demo", None)
        .await
        .err()
        .unwrap();
    assert!(error.contains("trigger"), "{error}");
    plugin.done().await;
}

#[tokio::test]
async fn a_trigger_with_a_changed_slug_is_saved_and_listed() {
    let plugin = Plugin::installed_watch().await;
    plugin
        .edit("watch", serde_json::json!({ "slug": "mine" }))
        .await;

    let (preview, _) = plugin
        .update(MANIFEST_V2, &[(WATCH, TRIGGER_TOML.as_bytes())])
        .await;
    let mine = "triggers/mine/trigger.toml";
    assert_eq!(preview["removes"], serde_json::json!([mine]));
    assert_eq!(intent_of(&plugin.saved(mine).run), "do the thing");
    let slugs: Vec<String> = plugin.triggers().into_iter().map(|c| c.slug).collect();
    assert_eq!(slugs, ["watch"], "the shipped trigger is registered again");
    plugin.done().await;
}

#[tokio::test]
async fn a_trigger_the_user_deleted_is_restored_with_no_saved_copy() {
    let plugin = Plugin::installed_watch().await;
    let id = plugin.trigger("watch").id;
    plugin
        .write(TriggerWrite::Deleted, &id, serde_json::json!({}))
        .await;
    assert!(
        !data_path(plugin.ws(), WATCH).exists(),
        "test premise: the projection is gone"
    );

    let (preview, report) = plugin
        .update(MANIFEST_V2, &[(WATCH, TRIGGER_TOML.as_bytes())])
        .await;
    assert_eq!(
        preview["local_changes"],
        serde_json::json!([{ "path": WATCH, "outcome": "restored" }])
    );
    let report = report.expect("the restore is reported");
    assert_eq!(report.restored, [WATCH]);
    assert!(report.saved_paths.is_empty());
    plugin.trigger("watch");
    plugin.done().await;
}

#[tokio::test]
async fn the_users_own_trigger_in_the_same_folder_is_left_alone() {
    let plugin = Plugin::boot().await;
    plugin
        .write(
            TriggerWrite::Created,
            "mine",
            serde_json::json!({
                "name": "Mine", "slug": "watch", "schedule": ["0 0 8 * * *"],
                "run": { "type": "intent", "intent": "my own trigger" },
            }),
        )
        .await;
    let own = read_data(plugin.ws(), WATCH);
    let shipped: &[(&str, &[u8])] = &[
        ("knowhow/notes.md", NOTES.as_bytes()),
        (WATCH, TRIGGER_TOML.as_bytes()),
    ];
    plugin.update(MANIFEST_V1, shipped).await;
    assert_eq!(read_data(plugin.ws(), WATCH), own);
    assert!(plugin.modified_paths().await.is_empty());

    let v2 = TRIGGER_TOML.replace("do the thing", "do the new thing");
    let (preview, _) = plugin
        .update(MANIFEST_V2, &[shipped[0], (WATCH, v2.as_bytes())])
        .await;
    assert_eq!(preview["local_changes"], no_changes());
    assert_eq!(read_data(plugin.ws(), WATCH), own);

    let (preview, _) = plugin.update(MANIFEST_V3, &shipped[..1]).await;
    assert_eq!(preview["local_changes"], no_changes());
    assert_eq!(preview["removes"], no_changes());
    assert_eq!(read_data(plugin.ws(), WATCH), own);
    assert_eq!(plugin.trigger("watch").id, "mine");
    plugin.done().await;
}

#[tokio::test]
async fn a_missing_or_broken_projection_never_hides_an_edit() {
    for broken in [None, Some("name = \"Wat")] {
        let plugin = Plugin::installed_watch().await;
        plugin.edit("watch", intent("my own words")).await;
        match broken {
            None => std::fs::remove_file(data_path(plugin.ws(), WATCH)).unwrap(),
            Some(text) => write_data(plugin.ws(), WATCH, text),
        }

        let (preview, _) = plugin
            .update(MANIFEST_V2, &[(WATCH, TRIGGER_TOML.as_bytes())])
            .await;
        assert_eq!(
            preview["local_changes"],
            serde_json::json!([{ "path": WATCH, "outcome": "replaced" }]),
            "projection {broken:?}"
        );
        assert_eq!(intent_of(&plugin.saved(WATCH).run), "my own words");
        plugin.done().await;
    }
}

#[tokio::test]
async fn an_edit_to_a_shipped_file_git_ignores_is_saved() {
    const LOCAL: &str = "knowhow/local.md";
    let plugin = Plugin::boot().await;
    std::fs::write(
        plugin.ws().join(".git/info/exclude"),
        "data/knowhow/local.md\n",
    )
    .unwrap();
    plugin.update(MANIFEST_V1, &[(LOCAL, b"shipped\n")]).await;
    write_data(plugin.ws(), LOCAL, "my edit\n");

    let (preview, _) = plugin
        .update(MANIFEST_V2, &[(LOCAL, b"shipped v2\n")])
        .await;
    assert_eq!(
        preview["local_changes"],
        serde_json::json!([{ "path": LOCAL, "outcome": "replaced" }])
    );
    assert_eq!(
        read_data(plugin.ws(), &format!("{SAVED}/{LOCAL}")),
        "my edit\n"
    );
    assert_eq!(read_data(plugin.ws(), LOCAL), "shipped v2\n");
    plugin.done().await;
}

#[tokio::test]
async fn a_file_the_plugin_never_shipped_is_saved_before_an_update_overwrites_it() {
    const TAKEN: &str = "knowhow/taken.md";
    let plugin = Plugin::boot().await;
    write_data(plugin.ws(), TAKEN, "the user's own notes\n");
    let notes: (&str, &[u8]) = ("knowhow/notes.md", NOTES.as_bytes());
    crate::core::commit_data_paths_added(
        &crate::core::repository_lock::held_for_test(),
        plugin.ws(),
        &[TAKEN.to_string()],
        "mine",
    )
    .unwrap();
    plugin.update(MANIFEST_V1, &[notes]).await;

    let (preview, _) = plugin
        .update(MANIFEST_V2, &[notes, (TAKEN, b"shipped in v2\n")])
        .await;
    assert_eq!(
        preview["local_changes"],
        serde_json::json!([{ "path": TAKEN, "outcome": "replaced" }])
    );
    assert_eq!(
        read_data(plugin.ws(), &format!("{SAVED}/{TAKEN}")),
        "the user's own notes\n"
    );
    plugin.done().await;
}

#[tokio::test]
async fn a_record_without_a_commit_saves_every_file_the_update_changes() {
    let same: (&str, &[u8]) = ("knowhow/same.md", b"unchanged\n");
    let plugin = Plugin::installed(&[("knowhow/notes.md", NOTES.as_bytes()), same]).await;
    sqlx::query(
        "UPDATE events SET payload = payload #- '{data,manifest,commit}' \
         WHERE event_type = 'PluginInstalled'",
    )
    .execute(&plugin.engine.pool)
    .await
    .unwrap();
    write_data(plugin.ws(), "knowhow/notes.md", "my edit\n");

    let (preview, _) = plugin
        .update(
            MANIFEST_V2,
            &[("knowhow/notes.md", NOTES_V2.as_bytes()), same],
        )
        .await;
    assert_eq!(
        preview["local_changes"],
        serde_json::json!([{ "path": "knowhow/notes.md", "outcome": "replaced" }])
    );
    assert_eq!(
        read_data(plugin.ws(), &format!("{SAVED}/knowhow/notes.md")),
        "my edit\n"
    );
    plugin.done().await;
}

#[tokio::test]
async fn a_confirm_that_fails_its_last_checks_leaves_no_saved_folder() {
    let plugin = Plugin::installed(&[("knowhow/notes.md", NOTES.as_bytes())]).await;
    let ours = NOTES.replace("charlie", "charlie, my way");
    write_data(plugin.ws(), "knowhow/notes.md", &ours);
    let theirs = NOTES.replace("charlie", "charlie, upstream's way");
    let preview = plugin
        .stage(MANIFEST_V2, &[("knowhow/notes.md", theirs.as_bytes())])
        .await;
    assert_eq!(preview["local_changes"][0]["outcome"], "conflict");
    let id = preview["install_id"].as_str().unwrap();
    let plugin_root = plugin.engine.pending_installs.lock().unwrap()[id]
        .plugin_root
        .clone();
    std::fs::write(plugin_root.join("STRAY.md"), "not plugin content").unwrap();

    assert!(plugin.confirm(&preview).await.is_err());
    assert_eq!(read_data(plugin.ws(), "knowhow/notes.md"), ours);
    assert!(!data_path(plugin.ws(), SAVED).exists());
    plugin.done().await;
}

#[cfg(unix)]
#[path = "keep_old_version.rs"]
mod keep_old_version;

#[cfg(unix)]
#[path = "linked_folders.rs"]
mod linked_folders;
