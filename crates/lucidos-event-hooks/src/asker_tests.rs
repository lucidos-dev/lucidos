use super::*;
use lucidos_core::core::event_hooks::{EventHooks, HOOKS_DIR, HOOK_DEFINITION_FILE};
use lucidos_core::core::DATA_DIR;
use lucidos_core::engine::event_bus::{BusEvent, SystemEvent};
use lucidos_core::engine::thread_events::EventMeta;
use serde_json::json;

#[test]
fn apparmor_hook_choices_refusal_points_to_settings() {
    use lucidos_core::core::agent_sandbox::{ExactWriteScopeUnavailable, MountNamespaceCause};

    let error = std::io::Error::other(ExactWriteScopeUnavailable::MountNamespaceUnavailable(
        MountNamespaceCause::AppArmorMissingProfile,
    ));
    let message = choices_scope_failure(error);
    let exe = lucidos_core::paths::published_engine_exe().unwrap();
    assert!(message.contains(exe.to_str().unwrap()), "{message}");
    assert!(
        message.contains("Settings → Permissions → Agent sandbox"),
        "{message}"
    );
    assert!(!message.contains("abi <abi/4.0>"), "{message}");
}

const SLUG: &str = "gate";

const DEFINITION: &str =
    "name = \"Gate\"\nevent_type = \"MessageReceived\"\nscript = \"check.sh\"\n";

fn write_hook(workspace: &Path, definition: &str, script: &str) {
    let dir = workspace.join(DATA_DIR).join(HOOKS_DIR).join(SLUG);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(HOOK_DEFINITION_FILE), definition).unwrap();
    std::fs::write(dir.join("check.sh"), script).unwrap();
}

fn armed(workspace: &Path) -> ArmedHook {
    let listing = crate::WorkspaceHooks
        .list_definitions(workspace)
        .unwrap()
        .into_iter()
        .find(|listing| listing.slug() == SLUG)
        .unwrap();
    serde_json::from_value(json!({
        "slug": SLUG,
        "event_type": "MessageReceived",
        "content_hash": listing.content_hash().expect("a valid hook"),
        "armed_at": "2026-11-01T00:00:00Z",
    }))
    .unwrap()
}

fn pending(payload: serde_json::Value) -> PendingEvent {
    PendingEvent {
        event_type: "MessageReceived".to_string(),
        payload,
    }
}

#[test]
fn a_hook_that_still_hashes_as_armed_runs_from_its_copy() {
    let workspace = tempfile::tempdir().unwrap();
    write_hook(workspace.path(), DEFINITION, "echo allow\n");
    let (staged, definition) = checked_copy(workspace.path(), &armed(workspace.path())).unwrap();
    assert_eq!(definition.script, "check.sh");
    assert!(staged.root().join(SLUG).join("check.sh").is_file());
}

#[test]
fn an_edited_hook_refuses_as_changed() {
    let workspace = tempfile::tempdir().unwrap();
    write_hook(workspace.path(), DEFINITION, "echo allow\n");
    let armed = armed(workspace.path());
    write_hook(workspace.path(), DEFINITION, "echo edited\n");
    let refusal = checked_copy(workspace.path(), &armed).err().unwrap();
    assert_eq!(refusal.cause, RefusalCause::Changed, "{refusal:?}");
    assert!(refusal.reason.contains("arms it again"), "{refusal:?}");
}

#[test]
fn a_hook_that_broke_or_left_refuses_as_changed() {
    let workspace = tempfile::tempdir().unwrap();
    write_hook(workspace.path(), DEFINITION, "echo allow\n");
    let armed = armed(workspace.path());
    write_hook(workspace.path(), "not toml", "echo allow\n");
    let broke = checked_copy(workspace.path(), &armed).err().unwrap();
    assert_eq!(broke.cause, RefusalCause::Changed, "{broke:?}");

    std::fs::remove_dir_all(workspace.path().join(DATA_DIR).join(HOOKS_DIR)).unwrap();
    let left = checked_copy(workspace.path(), &armed).err().unwrap();
    assert_eq!(left.cause, RefusalCause::Changed, "{left:?}");
}

#[test]
fn the_condition_filters_before_any_script() {
    let mut definition: HookDefinition = toml::from_str(DEFINITION).unwrap();
    assert!(condition_matches(
        &definition,
        &pending(json!({"text": "hi"}))
    ));
    definition.condition = Some(json!({"first_message": true}));
    assert!(!condition_matches(
        &definition,
        &pending(json!({"text": "hi"}))
    ));
    assert!(condition_matches(
        &definition,
        &pending(json!({"text": "hi", "first_message": true}))
    ));
}

#[test]
fn each_answer_maps_to_its_verdict() {
    let mut definition = crate::parse_definition(DEFINITION).unwrap();
    definition.arguments.insert(
        "ticket".into(),
        lucidos_core::core::event_hooks::HookArgument {
            label: "Ticket".into(),
            choices_script: Some("choices.sh".into()),
            create_label: None,
        },
    );
    assert_eq!(
        verdict_of(
            &definition,
            HookAnswer::Allow {
                events: vec![],
                knowhow: None,
                trace: None
            }
        ),
        HookVerdict::allowed(vec![])
    );
    let answer = HookAnswer::NeedsInput {
        argument: "ticket".into(),
        choices: None,
    };
    assert_eq!(
        verdict_of(&definition, answer.clone()),
        HookVerdict::NeedsInput {
            argument: "ticket".into(),
            label: "Ticket".into(),
            create_label: None,
            choices_timeout_secs: effective_timeout(definition.timeout_secs).as_secs(),
            choices: Vec::new(),
        },
    );
    definition.arguments.clear();
    assert!(matches!(
        verdict_of(&definition, answer),
        HookVerdict::Refused(Refusal {
            cause: RefusalCause::InvalidAnswer,
            ..
        })
    ));
    let refused = Refusal::new(RefusalCause::Refused, "No plan.".into(), None);
    assert_eq!(
        verdict_of(&definition, HookAnswer::Refuse(refused.clone())),
        HookVerdict::Refused(refused)
    );
}

#[tokio::test]
async fn an_armed_hook_stops_a_threads_first_message_as_itself() {
    lucidos_core::core::secret_store::key_store::install_test_key_store();
    lucidos_core::core::subprocess_origin::init_agent_origin_secret("asker-test".to_string());
    let (pool, db) = lucidos_core::test_support::setup_test_db().await;
    let (engine, _workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
        &db,
        Arc::new(lucidos_engine::engine::agent_host::NoAgentHost::default()),
    )
    .await;
    let workspace = engine.workspace_path().to_path_buf();
    write_hook(
        &workspace,
        &format!(
            "{DEFINITION}[arguments.ticket]\nlabel = \"Ticket\"\nchoices_script = \"choices.sh\"\n"
        ),
        r#"case "$(cat)" in
             *'"arguments":{"ticket":"TK-42"}'*) ;;
             *) exit 1 ;;
           esac
           printf '{"answer": "refuse", "reason": "token %s thread %s"}' \
             "${LUCIDOS_AGENT_ORIGIN_TOKEN%%.*}" "${LUCIDOS_THREAD_ID:-none}""#,
    );
    std::fs::write(
        workspace
            .join(DATA_DIR)
            .join(HOOKS_DIR)
            .join(SLUG)
            .join("choices.sh"),
        "echo '[]'\n",
    )
    .unwrap();
    let armed = armed(&workspace);
    engine
        .event_bus
        .emit(BusEvent::System(SystemEvent::EventHookArmed {
            slug: armed.slug,
            event_type: armed.event_type,
            content_hash: armed.content_hash,
            mode: armed.mode,
            actor: None,
        }))
        .await
        .unwrap();
    let (serving, serving_rx) = tokio::sync::watch::channel(false);
    engine
        .event_bus
        .install_event_hook_asker(Arc::new(WorkspaceHookAsker::new(&engine, serving_rx)))
        .await
        .unwrap();

    let asking = engine.clone();
    let mut ask = tokio::spawn(async move {
        asking
            .event_bus
            .ask_hooks_with_args(
                uuid::Uuid::new_v4(),
                &lucidos_core::test_support::message_received("hello"),
                &EventMeta::NONE,
                &lucidos_core::core::event_hooks::HookArgs::from([
                    ("ticket".into(), "TK-42".into()),
                    ("unrelated".into(), "skip".into()),
                ]),
            )
            .await
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(300), &mut ask)
            .await
            .is_err(),
        "no hook script runs before the engine serves"
    );
    assert_eq!(
        lucidos_core::test_support::hook_refusals(&pool, SLUG).await,
        0
    );
    serving.send(true).unwrap();
    let refusal = ask.await.unwrap().unwrap_err();
    assert_eq!(refusal.slug.as_deref(), Some(SLUG));
    assert_eq!(refusal.cause, RefusalCause::Refused);
    assert_eq!(refusal.reason, "token -@0@gate@- thread none");
    assert_eq!(
        lucidos_core::test_support::hook_refusals(&pool, SLUG).await,
        1
    );
    let copies = workspace.join(crate::staged::HOOK_RUNS_SUBPATH);
    assert_eq!(std::fs::read_dir(&copies).unwrap().count(), 0, "{copies:?}");

    lucidos_core::test_support::teardown_test_db(&db).await;
}

#[tokio::test]
async fn change_hook_reads_marker_and_landing_facts_in_its_script() {
    let (_pool, db) = lucidos_core::test_support::setup_test_db().await;
    lucidos_core::core::secret_store::key_store::install_test_key_store();
    let (engine, _workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
        &db,
        Arc::new(lucidos_engine::engine::agent_host::NoAgentHost::default()),
    )
    .await;
    let workspace = engine.workspace_path();
    write_hook(
        workspace,
        &DEFINITION.replace("MessageReceived", "ChangeApplyRequested"),
        r#"case "$(cat)" in
             *'"change_context":{'*'"landing_files":null'*'"state":"missing"'*) ;;
             *) exit 1 ;;
           esac
           printf '{"answer":"refuse","reason":"marker and unknown landing checked"}'"#,
    );
    let armed = armed(workspace);
    engine
        .event_bus
        .emit(BusEvent::System(SystemEvent::EventHookArmed {
            slug: armed.slug,
            event_type: "ChangeApplyRequested".into(),
            content_hash: armed.content_hash,
            mode: armed.mode,
            actor: None,
        }))
        .await
        .unwrap();
    let (_serving, serving_rx) = tokio::sync::watch::channel(true);
    engine
        .event_bus
        .install_event_hook_asker(Arc::new(WorkspaceHookAsker::new(&engine, serving_rx)))
        .await
        .unwrap();

    let refusal = engine
        .event_bus
        .ask_hooks(
            uuid::Uuid::new_v4(),
            &lucidos_core::engine::thread_events::ThreadEvent::ChangeApplyRequested {
                change_id: uuid::Uuid::new_v4().to_string(),
                branch_name: "missing-branch".into(),
                repo_root: workspace.to_string_lossy().into_owned(),
                attempt: 1,
                commit_sha: None,
                snapshot_sha: None,
                files: None,
                batch_id: None,
            },
            &EventMeta::NONE,
        )
        .await
        .unwrap_err();
    assert_eq!(refusal.cause, RefusalCause::Refused);
    assert_eq!(refusal.reason, "marker and unknown landing checked");

    drop(engine);
    lucidos_core::test_support::teardown_test_db(&db).await;
}

async fn wait_for_observed_row(pool: &sqlx::PgPool, slug: &str) -> serde_json::Value {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(payload) = sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT payload FROM events WHERE event_type = 'EventHookObserved' AND aggregate_id = $1 ORDER BY sequence DESC LIMIT 1",
        )
        .bind(slug)
        .fetch_optional(pool)
        .await
        .unwrap()
        {
            return payload["data"].clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for EventHookObserved for '{slug}'"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn observing_hook_changed_on_disk_does_not_execute_and_emits_changed_observation() {
    use lucidos_core::core::event_hooks::HookArmMode;

    let (_pool, db) = lucidos_core::test_support::setup_test_db().await;
    lucidos_core::core::secret_store::key_store::install_test_key_store();
    let (engine, _workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
        &db,
        Arc::new(lucidos_engine::engine::agent_host::NoAgentHost::default()),
    )
    .await;
    let workspace = engine.workspace_path().to_path_buf();
    write_hook(&workspace, DEFINITION, r#"printf '{"answer":"allow"}'"#);
    let armed_hook = armed(&workspace);
    engine
        .event_bus
        .emit(BusEvent::System(SystemEvent::EventHookArmed {
            slug: armed_hook.slug.clone(),
            event_type: "MessageReceived".into(),
            content_hash: armed_hook.content_hash.clone(),
            mode: HookArmMode::Observing,
            actor: None,
        }))
        .await
        .unwrap();
    let (_serving, serving_rx) = tokio::sync::watch::channel(true);
    engine
        .event_bus
        .install_event_hook_asker(Arc::new(WorkspaceHookAsker::new(&engine, serving_rx)))
        .await
        .unwrap();

    let marker = workspace.join("edited-ran.marker");
    write_hook(
        &workspace,
        DEFINITION,
        &format!(
            "touch \"{}\"\nprintf '{{\"answer\":\"allow\"}}'\n",
            marker.display()
        ),
    );

    let event = lucidos_core::test_support::message_received("hello");
    let _ = engine
        .event_bus
        .ask_hooks(uuid::Uuid::new_v4(), &event, &EventMeta::NONE)
        .await
        .expect("changed observing hook must not block");

    let data = wait_for_observed_row(engine.pool(), SLUG).await;
    assert_eq!(data["outcome"], "changed");
    assert!(!marker.exists(), "edited observing script must not execute");

    drop(engine);
    lucidos_core::test_support::teardown_test_db(&db).await;
}

#[tokio::test]
async fn observing_hook_masks_secrets_in_observed_reason_and_records_timeout() {
    use lucidos_core::core::event_hooks::HookArmMode;

    let (_pool, db) = lucidos_core::test_support::setup_test_db().await;
    lucidos_core::core::secret_store::key_store::install_test_key_store();
    let (engine, _workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
        &db,
        Arc::new(lucidos_engine::engine::agent_host::NoAgentHost::default()),
    )
    .await;
    let workspace = engine.workspace_path().to_path_buf();
    let secret_value = "super-secret-token-9876543210";
    lucidos_core::core::credentials::CredentialStore::upsert(
        engine.pool(),
        &engine.event_bus,
        "test-api",
        &[],
        lucidos_core::core::credentials::AuthType::Bearer,
        secret_value,
        None,
        None,
        None,
    )
    .await
    .unwrap();

    write_hook(
        &workspace,
        DEFINITION,
        &format!(r#"printf '{{"answer":"refuse","reason":"leaked {secret_value}"}}'"#),
    );
    let armed_hook = armed(&workspace);
    engine
        .event_bus
        .emit(BusEvent::System(SystemEvent::EventHookArmed {
            slug: armed_hook.slug.clone(),
            event_type: "MessageReceived".into(),
            content_hash: armed_hook.content_hash.clone(),
            mode: HookArmMode::Observing,
            actor: None,
        }))
        .await
        .unwrap();
    let (_serving, serving_rx) = tokio::sync::watch::channel(true);
    engine
        .event_bus
        .install_event_hook_asker(Arc::new(WorkspaceHookAsker::new(&engine, serving_rx)))
        .await
        .unwrap();

    let event = lucidos_core::test_support::message_received("hello");
    let _ = engine
        .event_bus
        .ask_hooks(uuid::Uuid::new_v4(), &event, &EventMeta::NONE)
        .await
        .expect("observing refusal must not block");

    let data = wait_for_observed_row(engine.pool(), SLUG).await;
    assert_eq!(data["outcome"], "refused");
    let reason = data["reason"].as_str().unwrap();
    assert!(
        !reason.contains(secret_value),
        "secret leaked into EventHookObserved.reason: {reason}"
    );

    let timeout_def = format!("{DEFINITION}timeout_secs = 1\n");
    write_hook(&workspace, &timeout_def, "sleep 5\n");
    let armed_timeout = armed(&workspace);
    engine
        .event_bus
        .emit(BusEvent::System(SystemEvent::EventHookArmed {
            slug: armed_timeout.slug.clone(),
            event_type: "MessageReceived".into(),
            content_hash: armed_timeout.content_hash.clone(),
            mode: HookArmMode::Observing,
            actor: None,
        }))
        .await
        .unwrap();

    let started = tokio::time::Instant::now();
    let _ = engine
        .event_bus
        .ask_hooks(uuid::Uuid::new_v4(), &event, &EventMeta::NONE)
        .await
        .expect("observing timeout must not block");
    assert!(started.elapsed() < std::time::Duration::from_millis(200));

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let outcomes: Vec<String> = sqlx::query_scalar(
            "SELECT payload->'data'->>'outcome' FROM events WHERE event_type = 'EventHookObserved' AND aggregate_id = $1 ORDER BY sequence ASC",
        )
        .bind(SLUG)
        .fetch_all(engine.pool())
        .await
        .unwrap();
        if outcomes.iter().any(|o| o == "timed-out") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for timed-out observation (got {outcomes:?})"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    drop(engine);
    lucidos_core::test_support::teardown_test_db(&db).await;
}

#[tokio::test]
async fn observing_malformed_hook_toml_redacts_stored_secrets() {
    use lucidos_core::core::event_hooks::HookArmMode;

    let (_pool, db) = lucidos_core::test_support::setup_test_db().await;
    lucidos_core::core::secret_store::key_store::install_test_key_store();
    let (engine, _workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
        &db,
        Arc::new(lucidos_engine::engine::agent_host::NoAgentHost::default()),
    )
    .await;
    let workspace = engine.workspace_path().to_path_buf();
    let secret_value = "tok-super-secret-toml-987654321";
    lucidos_core::core::credentials::CredentialStore::upsert(
        engine.pool(),
        &engine.event_bus,
        "test-toml-secret",
        &[],
        lucidos_core::core::credentials::AuthType::Bearer,
        secret_value,
        None,
        None,
        None,
    )
    .await
    .unwrap();

    write_hook(&workspace, DEFINITION, "printf '{\"allow\":true}\\n'\n");
    let armed_hook = armed(&workspace);
    engine
        .event_bus
        .emit(BusEvent::System(SystemEvent::EventHookArmed {
            slug: armed_hook.slug.clone(),
            event_type: "MessageReceived".into(),
            content_hash: armed_hook.content_hash.clone(),
            mode: HookArmMode::Observing,
            actor: None,
        }))
        .await
        .unwrap();
    let (_serving, serving_rx) = tokio::sync::watch::channel(true);
    engine
        .event_bus
        .install_event_hook_asker(Arc::new(WorkspaceHookAsker::new(&engine, serving_rx)))
        .await
        .unwrap();

    std::fs::write(
        workspace.join("data/hooks").join(SLUG).join("hook.toml"),
        format!("name = \"Broken\nleaked = {secret_value}\n"),
    )
    .unwrap();

    let event = lucidos_core::test_support::message_received("hello");
    let _ = engine
        .event_bus
        .ask_hooks(uuid::Uuid::new_v4(), &event, &EventMeta::NONE)
        .await
        .expect("observing malformed hook.toml must not block");

    let data = wait_for_observed_row(engine.pool(), SLUG).await;
    assert_eq!(data["outcome"], "changed");
    let reason = data["reason"].as_str().unwrap();
    assert!(
        !reason.contains(secret_value),
        "secret leaked from malformed hook.toml into EventHookObserved.reason: {reason}"
    );

    drop(engine);
    lucidos_core::test_support::teardown_test_db(&db).await;
}

#[tokio::test]
async fn preflight_observing_does_not_stage_and_matches_enforcing_condition() {
    use lucidos_core::core::event_hooks::{EventHookAsker, HookArmMode, ObservingPreflight};

    let (_pool, db) = lucidos_core::test_support::setup_test_db().await;
    let (engine, _workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
        &db,
        Arc::new(lucidos_engine::engine::agent_host::NoAgentHost::default()),
    )
    .await;
    let workspace = engine.workspace_path().to_path_buf();
    let def = concat!(
        "name = \"Gate\"\n",
        "event_type = \"ChangeProposed\"\n",
        "script = \"check.sh\"\n",
        "[condition]\n",
        "\"change_context.plan_marker.state\" = \"missing\"\n",
    );
    write_hook(&workspace, def, "printf '{\"allow\":true}\\n'\n");
    let armed_hook = armed(&workspace);
    let (_serving, serving_rx) = tokio::sync::watch::channel(true);
    let asker = Arc::new(WorkspaceHookAsker::new(&engine, serving_rx));

    // Occupy `.lucidos/hook-runs` with a regular file so staging cannot write there.
    let hook_runs = workspace.join(".lucidos/hook-runs");
    std::fs::create_dir_all(hook_runs.parent().unwrap()).unwrap();
    let _ = std::fs::remove_dir_all(&hook_runs);
    std::fs::write(&hook_runs, "not a directory").unwrap();

    // Unconditional hook with blocked staging dir must still report Matches (for Unavailable),
    // never Changed.
    write_hook(&workspace, DEFINITION, "printf '{\"allow\":true}\\n'\n");
    let plain_armed = armed(&workspace);
    let msg_pending = PendingEvent {
        event_type: "MessageReceived".into(),
        payload: serde_json::json!({ "text": "hello" }),
    };
    assert_eq!(
        asker.preflight_observing(&plain_armed, &msg_pending).await,
        ObservingPreflight::Matches
    );

    // Restore hook-runs and verify observing and enforcing evaluate ChangeProposed conditions
    // against the same raw event payload (without pre-injected change_context).
    std::fs::remove_file(&hook_runs).unwrap();
    write_hook(&workspace, def, "printf '{\"allow\":true}\\n'\n");
    let armed_cond = armed(&workspace);
    assert_eq!(armed_cond.content_hash, armed_hook.content_hash);
    engine
        .event_bus
        .install_event_hook_asker(asker.clone())
        .await
        .unwrap();
    engine
        .event_bus
        .emit(BusEvent::System(SystemEvent::EventHookArmed {
            slug: armed_cond.slug.clone(),
            event_type: "ChangeProposed".into(),
            content_hash: armed_cond.content_hash.clone(),
            mode: HookArmMode::Observing,
            actor: None,
        }))
        .await
        .unwrap();

    let proposed = lucidos_core::engine::thread_events::ThreadEvent::ChangeProposed {
        content: Default::default(),
        change_id: uuid::Uuid::new_v4().to_string(),
        description: Some("test".into()),
        files: vec!["README.md".into()],
        requires_restart: false,
        commit_sha: None,
        branch_name: "feat".into(),
        repo_root: workspace.to_string_lossy().into_owned(),
        hardened: false,
        incomplete: false,
        set_aside: false,
        path: String::new(),
        diff: String::new(),
        origin: None,
    };
    let _ = engine
        .event_bus
        .ask_hooks(uuid::Uuid::new_v4(), &proposed, &EventMeta::NONE)
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let observed_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE event_type = 'EventHookObserved' AND aggregate_id = $1",
    )
    .bind(SLUG)
    .fetch_one(engine.pool())
    .await
    .unwrap();
    assert_eq!(
        observed_count, 0,
        "observing mode must skip conditions on change_context just like enforcing mode"
    );

    drop(engine);
    lucidos_core::test_support::teardown_test_db(&db).await;
}

#[tokio::test]
async fn preflight_observing_waits_for_slot_instead_of_returning_matches() {
    use lucidos_core::core::event_hooks::{EventHookAsker, ObservingPreflight};

    let (_pool, db) = lucidos_core::test_support::setup_test_db().await;
    let (engine, _workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
        &db,
        Arc::new(lucidos_engine::engine::agent_host::NoAgentHost::default()),
    )
    .await;
    let workspace = engine.workspace_path().to_path_buf();
    let def = concat!(
        "name = \"Gate\"\n",
        "event_type = \"MessageReceived\"\n",
        "script = \"check.sh\"\n",
        "[condition]\n",
        "text = { \"$regex\" = \"deploy\" }\n",
    );
    write_hook(&workspace, def, "printf '{\"allow\":true}\\n'\n");
    let armed_hook = armed(&workspace);
    let (_serving, serving_rx) = tokio::sync::watch::channel(true);
    let asker = Arc::new(WorkspaceHookAsker::new(&engine, serving_rx));

    let non_matching = PendingEvent {
        event_type: "MessageReceived".into(),
        payload: serde_json::json!({ "text": "hello" }),
    };

    // Exhaust all preflight slots and verify a 5th caller waits and still classifies Skipped.
    let permits: Vec<_> = (0..4)
        .map(|_| asker.preflight_slots.try_acquire().unwrap())
        .collect();
    let asker_clone = Arc::clone(&asker);
    let hook_clone = armed_hook.clone();
    let pending_clone = non_matching.clone();
    let skip_task = tokio::spawn(async move {
        asker_clone
            .preflight_observing(&hook_clone, &pending_clone)
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(!skip_task.is_finished());
    drop(permits);
    assert_eq!(skip_task.await.unwrap(), ObservingPreflight::Skipped);

    // Edit the hook script, exhaust slots again, and verify it still reports Changed.
    write_hook(&workspace, def, "printf '{\"allow\":false}\\n'\n");
    let permits: Vec<_> = (0..4)
        .map(|_| asker.preflight_slots.try_acquire().unwrap())
        .collect();
    let asker_clone = Arc::clone(&asker);
    let hook_clone = armed_hook.clone();
    let pending_clone = PendingEvent {
        event_type: "MessageReceived".into(),
        payload: serde_json::json!({ "text": "deploy now" }),
    };
    let changed_task = tokio::spawn(async move {
        asker_clone
            .preflight_observing(&hook_clone, &pending_clone)
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(!changed_task.is_finished());
    drop(permits);
    assert!(matches!(
        changed_task.await.unwrap(),
        ObservingPreflight::Changed(_)
    ));

    drop(engine);
    lucidos_core::test_support::teardown_test_db(&db).await;
}

#[cfg(unix)]
#[tokio::test]
async fn preflight_observing_rejects_fifo_hook_definition_without_blocking() {
    use lucidos_core::core::event_hooks::{EventHookAsker, ObservingPreflight};

    let (_pool, db) = lucidos_core::test_support::setup_test_db().await;
    let (engine, _workspace) = lucidos_engine::test_support::boot_mock_engine_with_host(
        &db,
        Arc::new(lucidos_engine::engine::agent_host::NoAgentHost::default()),
    )
    .await;
    let workspace = engine.workspace_path().to_path_buf();
    write_hook(&workspace, DEFINITION, "printf '{\"allow\":true}\\n'\n");
    let armed_hook = armed(&workspace);
    let (_serving, serving_rx) = tokio::sync::watch::channel(true);
    let asker = Arc::new(WorkspaceHookAsker::new(&engine, serving_rx));

    let hook_toml = workspace
        .join(lucidos_core::core::DATA_DIR)
        .join(HOOKS_DIR)
        .join(SLUG)
        .join(HOOK_DEFINITION_FILE);
    std::fs::remove_file(&hook_toml).unwrap();
    let status = std::process::Command::new("/usr/bin/mkfifo")
        .arg(&hook_toml)
        .status()
        .unwrap();
    assert!(status.success(), "mkfifo failed: {status}");

    let pending = PendingEvent {
        event_type: "MessageReceived".into(),
        payload: serde_json::json!({ "text": "hello" }),
    };
    let result = match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        asker.preflight_observing(&armed_hook, &pending),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            let unblock = hook_toml.clone();
            std::thread::spawn(move || {
                let _ = std::fs::OpenOptions::new().write(true).open(&unblock);
            });
            drop(engine);
            lucidos_core::test_support::teardown_test_db(&db).await;
            panic!("preflight_observing must not block on a FIFO hook.toml");
        }
    };
    assert!(
        matches!(result, ObservingPreflight::Changed(_)),
        "expected Changed for FIFO hook.toml, got {result:?}"
    );

    drop(engine);
    lucidos_core::test_support::teardown_test_db(&db).await;
}
