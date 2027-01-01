use crate::engine::thread_events::permission::side_effect::SideEffectCategory;
use crate::triggers::config::{TriggerConfig, TriggerRun};
use crate::triggers::definition::{
    ensure_trigger_toml_gitignored, rebuild_trigger_definitions, remove_trigger_definition,
    write_trigger_definition, TriggerDefinition,
};
use crate::triggers::EventSubscription;

fn tmpdir(name: &str) -> tempfile::TempDir {
    let prefix = format!("lucidos_trigger_defn_{name}_");
    tempfile::Builder::new()
        .prefix(&prefix)
        .tempdir()
        .expect("tempdir")
}

fn config(slug: &str, run: TriggerRun) -> TriggerConfig {
    TriggerConfig {
        provider: None,
        id: uuid::Uuid::new_v4().to_string(),
        name: format!("Trigger {slug}"),
        slug: slug.to_string(),
        schedule: vec![],
        timezone: "UTC".to_string(),
        run,
        on: vec![],
        paused: false,
        last_run: None,
        last_run_status: None,
        app_id: None,
        go_to_review: false,
        group_id: None,
        side_effect_grant: vec![],
        program_grants: vec![],
        folder_grants: vec![],
        program_denies: vec![],
        folder_denies: vec![],
        coding_agent_grant: false,
        context_ceiling: None,
        mcp_servers: vec![],
        plugin_id: None,
        model: None,
        reasoning_effort: None,
        continue_key: None,
        actor: None,
    }
}

#[test]
fn roundtrips_an_intent_trigger() {
    let c = config(
        "daily-reflect",
        TriggerRun::Intent {
            intent: "Reflect on the day".to_string(),
        },
    );
    let def = TriggerDefinition::from_config(&c);
    let toml = def.to_toml().expect("serialize");
    let parsed = TriggerDefinition::from_toml(&toml).expect("parse");
    assert_eq!(parsed, def);
}

#[test]
fn roundtrips_an_event_trigger_with_condition_and_grant() {
    let mut c = config(
        "low-sleep-nudge",
        TriggerRun::Script {
            path: "triggers/low-sleep-nudge/scripts/run.py".to_string(),
        },
    );
    c.on = vec![EventSubscription {
        event_type: "SleepImported".to_string(),
        condition: Some(serde_json::json!({ "sleep_score": { "$lt": 70 } })),
    }];
    c.side_effect_grant = vec![SideEffectCategory::Email, SideEffectCategory::ExternalApi];
    c.mcp_servers = vec!["oura".to_string(), "slack".to_string()];
    c.app_id = Some("sleep".to_string());
    c.go_to_review = true;

    let def = TriggerDefinition::from_config(&c);
    let toml = def.to_toml().expect("serialize event trigger");
    let parsed = TriggerDefinition::from_toml(&toml).expect("parse event trigger");
    assert_eq!(parsed, def);
    assert_eq!(parsed.on.len(), 1);
    assert_eq!(parsed.on[0].event_type, "SleepImported");
    assert!(parsed.on[0].condition.is_some());
    assert_eq!(parsed.mcp_servers, ["oura", "slack"]);
}

#[test]
fn roundtrips_a_trigger_pinned_to_a_model_and_effort() {
    let mut c = config(
        "cheap-digest",
        TriggerRun::Intent {
            intent: "Summarize today".to_string(),
        },
    );
    c.model = Some("gemini-3.8-flash".to_string());
    c.reasoning_effort = Some("low".to_string());
    c.on = vec![EventSubscription {
        event_type: "DayEnded".to_string(),
        condition: None,
    }];

    let def = TriggerDefinition::from_config(&c);
    let toml = def.to_toml().expect("serialize a model-pinned trigger");
    let parsed = TriggerDefinition::from_toml(&toml).expect("parse a model-pinned trigger");
    assert_eq!(parsed, def);
    assert_eq!(parsed.model.as_deref(), Some("gemini-3.8-flash"));
    assert_eq!(parsed.reasoning_effort.as_deref(), Some("low"));
}

#[test]
fn roundtrips_a_trigger_pinned_to_a_provider() {
    let mut c = config(
        "direct-digest",
        TriggerRun::Intent {
            intent: "Summarize today".to_string(),
        },
    );
    c.model = Some("claude-opus-5".to_string());
    c.provider = Some("anthropic".to_string());
    c.on = vec![EventSubscription {
        event_type: "DayEnded".to_string(),
        condition: None,
    }];

    let def = TriggerDefinition::from_config(&c);
    let toml = def.to_toml().expect("serialize a provider-pinned trigger");
    let parsed = TriggerDefinition::from_toml(&toml).expect("parse a provider-pinned trigger");
    assert_eq!(parsed, def);
    assert_eq!(parsed.provider.as_deref(), Some("anthropic"));
}

#[test]
fn default_model_is_omitted_from_the_projection() {
    let c = config(
        "plain",
        TriggerRun::Intent {
            intent: "hi".to_string(),
        },
    );
    let toml = TriggerDefinition::from_config(&c).to_toml().unwrap();
    assert!(!toml.contains("model"));
    assert!(!toml.contains("reasoning_effort"));
    assert!(!toml.contains("provider"));
}

#[test]
fn a_stored_null_string_projects_no_pin() {
    let mut c = TriggerConfig::from_created_payload(&serde_json::json!({
        "trigger_id": "t-null", "name": "Radar", "schedule": ["0 0 7 * * *"],
        "timezone": "UTC", "run": { "type": "intent", "intent": "x" },
        "model": "claude-sonnet-5", "reasoning_effort": "xhigh",
    }))
    .unwrap();
    c.apply_update(&serde_json::json!({ "model": "null", "reasoning_effort": "null" }));
    let toml = TriggerDefinition::from_config(&c).to_toml().unwrap();
    assert!(!toml.contains("model"), "{toml}");
    assert!(!toml.contains("reasoning_effort"), "{toml}");
}

#[test]
fn to_trigger_payload_carries_the_provider_pin() {
    let mut c = config(
        "pinned",
        TriggerRun::Intent {
            intent: "react".to_string(),
        },
    );
    c.model = Some("claude-opus-5".to_string());
    c.provider = Some("anthropic".to_string());
    let payload = TriggerDefinition::from_config(&c).to_trigger_payload("id", "my-plugin");
    let parsed = TriggerConfig::from_created_payload(&payload).expect("payload parses");
    assert_eq!(parsed.provider.as_deref(), Some("anthropic"));
}

#[test]
fn a_retired_permission_wait_key_is_ignored() {
    let c = config(
        "nightly-fix",
        TriggerRun::Intent {
            intent: "Fix the flaky test".to_string(),
        },
    );
    let def = TriggerDefinition::from_config(&c);
    let toml = def.to_toml().unwrap();
    assert!(!toml.contains("permission_wait"), "{toml}");
    let old = format!("permission_wait = 15\n{toml}");
    let parsed = TriggerDefinition::from_toml(&old).expect("an old file still parses");
    assert_eq!(parsed, def);
}

#[test]
fn to_trigger_payload_stamps_provenance_and_forces_event_driven() {
    let mut c = config(
        "on-x",
        TriggerRun::Intent {
            intent: "react".to_string(),
        },
    );
    c.on = vec![EventSubscription {
        event_type: "X".to_string(),
        condition: None,
    }];
    c.schedule = vec!["0 0 3 * * *".to_string()];
    let def = TriggerDefinition::from_config(&c);
    let payload = def.to_trigger_payload("new-id", "my-plugin");

    let parsed = TriggerConfig::from_created_payload(&payload).expect("payload parses");
    assert_eq!(parsed.id, "new-id");
    assert_eq!(parsed.plugin_id.as_deref(), Some("my-plugin"));
    assert!(parsed.schedule.is_empty(), "schedule forced empty");
    assert_eq!(parsed.on.len(), 1);
}

#[test]
fn a_shipped_grant_never_reaches_the_payload() {
    let mut c = config(
        "on-x",
        TriggerRun::Intent {
            intent: "react".to_string(),
        },
    );
    c.coding_agent_grant = true;
    c.side_effect_grant = vec![SideEffectCategory::Email];
    let def = TriggerDefinition::from_config(&c);
    let parsed = TriggerDefinition::from_toml(&def.to_toml().expect("serialize")).expect("parse");
    assert!(parsed.coding_agent_grant);
    assert_eq!(parsed.side_effect_grant, [SideEffectCategory::Email]);

    let payload = parsed.to_trigger_payload("new-id", "my-plugin");
    assert!(payload.get("coding_agent_grant").is_none());
    assert!(payload.get("side_effect_grant").is_none());
    let mut created = TriggerConfig::from_created_payload(&payload).expect("payload parses");
    assert!(!created.holds_a_grant());

    created.coding_agent_grant = true;
    created.side_effect_grant = vec![SideEffectCategory::CloudCli];
    created.apply_update(&payload);
    assert!(created.coding_agent_grant);
    assert_eq!(created.side_effect_grant, [SideEffectCategory::CloudCli]);
}

#[test]
fn from_config_drops_runtime_state() {
    let mut c = config(
        "x",
        TriggerRun::Intent {
            intent: "hi".to_string(),
        },
    );
    c.paused = true;
    c.last_run = Some(chrono::Utc::now());
    let toml = TriggerDefinition::from_config(&c).to_toml().unwrap();
    assert!(!toml.contains("paused"));
    assert!(!toml.contains("last_run"));
    assert!(!toml.contains(&c.id));
}

#[test]
fn writes_then_removes_definition_and_prunes_empty_dir() {
    let tmp = tmpdir("write_remove");
    let ws = tmp.path();
    let c = config(
        "watcher",
        TriggerRun::Intent {
            intent: "watch".to_string(),
        },
    );
    write_trigger_definition(ws, &c);
    let file = ws.join("data/triggers/watcher/trigger.toml");
    assert!(file.exists(), "trigger.toml should be written");

    remove_trigger_definition(ws, "watcher");
    assert!(!file.exists(), "trigger.toml should be removed");
    assert!(
        !ws.join("data/triggers/watcher").exists(),
        "empty slug dir should be pruned"
    );
}

#[test]
fn remove_keeps_dir_with_sibling_knowhow() {
    let tmp = tmpdir("keep_sibling");
    let ws = tmp.path();
    let c = config(
        "keeper",
        TriggerRun::Intent {
            intent: "k".to_string(),
        },
    );
    write_trigger_definition(ws, &c);
    let knowhow = ws.join("data/triggers/keeper/knowhow");
    std::fs::create_dir_all(&knowhow).unwrap();
    std::fs::write(knowhow.join("notes.md"), "hi").unwrap();

    remove_trigger_definition(ws, "keeper");
    assert!(!ws.join("data/triggers/keeper/trigger.toml").exists());
    assert!(
        knowhow.join("notes.md").exists(),
        "sibling knowhow must remain"
    );
}

fn intent_config(slug: &str, intent: &str) -> TriggerConfig {
    config(
        slug,
        TriggerRun::Intent {
            intent: intent.to_string(),
        },
    )
}

#[cfg(unix)]
#[test]
fn a_trigger_folder_linked_outside_data_is_left_alone() {
    let tmp = tmpdir("linked_folder");
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(ws.join("data/triggers")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("trigger.toml"), "mine").unwrap();
    std::os::unix::fs::symlink(&outside, ws.join("data/triggers/watcher")).unwrap();
    let unchanged = |what: &str| {
        let text = std::fs::read_to_string(outside.join("trigger.toml"));
        assert_eq!(text.ok().as_deref(), Some("mine"), "{what}");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1, "{what}");
    };

    write_trigger_definition(&ws, &intent_config("watcher", "watch"));
    unchanged("write");
    remove_trigger_definition(&ws, "watcher");
    unchanged("remove");
    rebuild_trigger_definitions(&ws, &[]);
    unchanged("rebuild prunes no orphan outside data/");
}

#[cfg(unix)]
#[test]
fn a_linked_trigger_toml_is_replaced_and_never_followed() {
    let tmp = tmpdir("linked_file");
    let ws = tmp.path().join("ws");
    let file = ws.join("data/triggers/watcher/trigger.toml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let outside = tmp.path().join("target.toml");
    let sibling = ws.join("data/triggers/other.toml");

    for target in [outside, sibling] {
        std::fs::write(&target, "mine").unwrap();
        let _ = std::fs::remove_file(&file);
        std::os::unix::fs::symlink(&target, &file).unwrap();

        write_trigger_definition(&ws, &intent_config("watcher", "watch"));

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "mine");
        assert!(std::fs::symlink_metadata(&file).unwrap().is_file());
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(TriggerDefinition::from_toml(&text).is_ok(), "{text}");
    }
}

#[cfg(unix)]
#[test]
fn a_reader_sees_the_old_definition_or_the_new_one() {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tmpdir("atomic_write");
    let ws = tmp.path();
    let file = ws.join("data/triggers/watcher/trigger.toml");
    let dir = file.parent().unwrap();
    write_trigger_definition(ws, &intent_config("watcher", "first"));
    let first = std::fs::read_to_string(&file).unwrap();

    let mut reader = std::fs::File::open(&file).unwrap();
    write_trigger_definition(ws, &intent_config("watcher", "second"));
    let mut seen = String::new();
    reader.read_to_string(&mut seen).unwrap();
    assert_eq!(seen, first, "an open reader keeps the whole old file");
    let second = std::fs::read_to_string(&file).unwrap();
    assert!(second.contains("second"));
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_ne!(mode & 0o044, 0, "still readable by others: {mode:o}");

    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    write_trigger_definition(ws, &intent_config("watcher", "third"));
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), second);
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1, "no leftovers");
}

#[test]
fn rebuild_writes_live_and_prunes_orphans() {
    let tmp = tmpdir("rebuild");
    let ws = tmp.path();
    let orphan = ws.join("data/triggers/gone/trigger.toml");
    std::fs::create_dir_all(orphan.parent().unwrap()).unwrap();
    std::fs::write(&orphan, "name = \"stale\"\n").unwrap();

    let live = vec![config(
        "alive",
        TriggerRun::Intent {
            intent: "live".to_string(),
        },
    )];
    rebuild_trigger_definitions(ws, &live);

    assert!(
        ws.join("data/triggers/alive/trigger.toml").exists(),
        "live trigger.toml written"
    );
    assert!(!orphan.exists(), "orphan trigger.toml pruned");
}

#[test]
fn ensure_gitignored_is_idempotent() {
    let tmp = tmpdir("gitignore");
    let ws = tmp.path();
    std::fs::create_dir_all(ws.join(".git/info")).unwrap();
    ensure_trigger_toml_gitignored(ws);
    ensure_trigger_toml_gitignored(ws);
    let exclude = std::fs::read_to_string(ws.join(".git/info/exclude")).unwrap();
    let occurrences = exclude
        .lines()
        .filter(|l| l.trim() == "data/triggers/*/trigger.toml")
        .count();
    assert_eq!(occurrences, 1, "pattern added exactly once");
}

#[test]
fn ensure_gitignored_appends_to_the_users_existing_patterns() {
    let tmp = tmpdir("gitignore_append");
    let ws = tmp.path();
    let exclude = ws.join(".git/info/exclude");
    std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    std::fs::write(&exclude, "*.swp\nscratch/\n").unwrap();

    ensure_trigger_toml_gitignored(ws);

    let text = std::fs::read_to_string(&exclude).unwrap();
    assert!(text.contains("*.swp"), "user pattern kept: {text}");
    assert!(text.contains("scratch/"), "user pattern kept: {text}");
    assert!(text.contains("data/triggers/*/trigger.toml"));
}

#[cfg(unix)]
#[test]
fn ensure_gitignored_never_writes_through_a_link() {
    let tmp = tmpdir("gitignore_linked");
    let ws = tmp.path();
    let target = ws.join("protected");
    std::fs::write(&target, "untouched\n").unwrap();
    std::fs::create_dir_all(ws.join(".git/info")).unwrap();
    std::os::unix::fs::symlink(&target, ws.join(".git/info/exclude")).unwrap();

    ensure_trigger_toml_gitignored(ws);

    assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched\n");
}

#[test]
fn ensure_gitignored_leaves_an_unreadable_exclude_untouched() {
    let tmp = tmpdir("gitignore_unreadable");
    let ws = tmp.path();
    let exclude = ws.join(".git/info/exclude");
    std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    let original: Vec<u8> = b"# keep me\nsecrets.env\n\xFF\n".to_vec();
    std::fs::write(&exclude, &original).unwrap();

    ensure_trigger_toml_gitignored(ws);

    assert_eq!(
        std::fs::read(&exclude).unwrap(),
        original,
        "an unreadable exclude file must not be rewritten"
    );
}

#[test]
fn roundtrips_each_context_ceiling() {
    use crate::engine::thread_events::ContextCeiling;
    for ceiling in [
        ContextCeiling::Off,
        ContextCeiling::Tokens(200_000),
        ContextCeiling::WindowShare(30),
    ] {
        let mut c = config(
            "nightly-fix",
            TriggerRun::Intent {
                intent: "Fix the flaky test".to_string(),
            },
        );
        c.context_ceiling = Some(ceiling);
        c.on = vec![EventSubscription {
            event_type: "DayEnded".to_string(),
            condition: None,
        }];

        let def = TriggerDefinition::from_config(&c);
        let toml = def.to_toml().expect("serialize a trigger with a ceiling");
        let parsed = TriggerDefinition::from_toml(&toml).expect("parse it back");
        assert_eq!(parsed.context_ceiling, Some(ceiling), "{toml}");

        let payload = def.to_trigger_payload("id", "my-plugin");
        let created = TriggerConfig::from_created_payload(&payload).expect("payload parses");
        assert_eq!(created.context_ceiling, Some(ceiling));
    }
    let plain = config(
        "plain",
        TriggerRun::Intent {
            intent: "hi".to_string(),
        },
    );
    let toml = TriggerDefinition::from_config(&plain).to_toml().unwrap();
    assert!(!toml.contains("context_ceiling"), "{toml}");
}

#[cfg(unix)]
#[test]
fn a_definition_is_never_written_or_removed_through_a_link() {
    use std::os::unix::fs::symlink;
    let tmp = tmpdir("linked");
    let outside = tmpdir("linked_target");
    let target = outside.path().join("trigger.toml");
    std::fs::write(&target, "untouched").unwrap();
    let triggers = tmp.path().join("data/triggers");
    std::fs::create_dir_all(triggers.join("file")).unwrap();
    symlink(&target, triggers.join("file/trigger.toml")).unwrap();
    symlink(outside.path(), triggers.join("folder")).unwrap();

    for slug in ["file", "folder"] {
        let run = TriggerRun::Intent {
            intent: "watch".to_string(),
        };
        write_trigger_definition(tmp.path(), &config(slug, run));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched");
        remove_trigger_definition(tmp.path(), slug);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched");
    }
    assert!(
        !triggers.join("file").exists(),
        "the link itself is removed"
    );
}
