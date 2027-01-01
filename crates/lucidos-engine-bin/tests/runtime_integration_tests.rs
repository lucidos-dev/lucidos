//! Cross-crate integration tests exercising `lucidos-runtime` drivers against
//! `lucidos-api` and `lucidos-engine`.

#[path = "../src/wiring/agent_drivers.rs"]
mod agent_drivers;
#[allow(dead_code)]
#[path = "../src/wiring/agent_host.rs"]
mod agent_host_wiring;

use std::time::Duration;
use tempfile::tempdir;
use uuid::Uuid;

use lucidos_agent_session::test_support::{
    answer_driver_side_question_for_test, EXTERNAL_WATCHDOG_LIMIT_MS, WATCHDOG_INACTIVITY_LIMIT_MS,
};
use lucidos_engine::core::shell::TaskOutcome;
use lucidos_engine::core::InheritedSecrets;
use lucidos_engine::engine::event_bus::{BusEvent, EventBus};
use lucidos_engine::engine::ports::event_wait::{CompletionDelivery, TaskSpec};
use lucidos_engine::engine::thread_events::{EventMeta, ThreadEvent};
use lucidos_engine::llm::ProviderBuildContext;
use lucidos_engine::runtime::agent_sandbox::Sandbox;
use lucidos_engine::runtime::CodingAgent;
use lucidos_engine::test_support::{setup_test_db, teardown_test_db, test_db_url};
use lucidos_event_wait::engine::bash_background::BackgroundBashRegistry;
use lucidos_runtime::runtime::python::PythonRuntime;
use lucidos_runtime::LocalAgentBackend;
use lucidos_tools::test_support::{
    build_python_background_command, execute_staged_and_clean_up_on_failure,
};

#[tokio::test]
async fn new_thread_model_selection_follows_database_reload() {
    use lucidos_engine::llm::model_registry;

    let (pool, db) = setup_test_db().await;
    let registry = model_registry::empty();
    let drivers = agent_drivers::builtin_drivers(&registry);
    model_registry::reload(&registry, &pool).await;
    for driver in &drivers {
        let cc = driver.id() == &CodingAgent::ClaudeCode.agent_id();
        let live = if cc {
            "claude-opus-5-5"
        } else {
            "gpt-6.3-astra"
        };
        let retired = if cc { "claude-opus-4-1" } else { "gpt-6.1-sol" };
        let options = driver.model_options();
        assert!(
            options.iter().any(|r| r.value == live),
            "{}: {live}",
            driver.id()
        );
        assert!(!options.iter().any(|r| r.value == retired));
        assert_eq!(driver.validate_model(Some(live)), Ok(Some(live.into())));
        assert!(driver.validate_model_id(live).is_ok());
        assert!(driver.validate_model(Some(retired)).is_err());
        if cc {
            assert!(driver.validate_model_id("claude-opus-5-5[1m]").is_ok());
            assert_eq!(
                driver.context_window("claude-opus-4-8@default"),
                Some(1_000_000)
            );
        }
    }
    {
        let mut guard = registry.write().unwrap();
        for id in ["claude-opus-5-5", "gpt-6.3-astra"] {
            guard.get_mut(id).expect("builtin row").enabled = false;
        }
    }
    for driver in &drivers {
        let live = if driver.id() == &CodingAgent::ClaudeCode.agent_id() {
            "claude-opus-5-5"
        } else {
            "gpt-6.3-astra"
        };
        assert!(
            driver.model_options().iter().any(|r| r.value == live),
            "{}: legacy enabled = false must not hide current builtin {live}",
            driver.id()
        );
    }
    sqlx::query(
        "UPDATE models SET successor = CASE id \
           WHEN 'claude-opus-5-5' THEN 'claude-sonnet-5-5' \
           WHEN 'gpt-6.3-astra' THEN 'gpt-6.2-sol' \
         END WHERE id IN ('claude-opus-5-5', 'gpt-6.3-astra')",
    )
    .execute(&pool)
    .await
    .unwrap();
    model_registry::reload(&registry, &pool).await;
    for driver in drivers {
        for id in ["claude-opus-5-5", "claude-opus-5-5[1m]", "gpt-6.3-astra"] {
            assert!(!driver.model_options().iter().any(|r| r.value == id));
            assert!(
                driver.validate_model_id(id).is_err(),
                "{}: {id}",
                driver.id()
            );
        }
    }
    pool.close().await;
    teardown_test_db(&db).await;
}

#[test]
fn build_command_raises_cc_byte_idle_deadline_past_the_engine_watchdog() {
    let ms =
        lucidos_agent_claude_code::claude_code::build_command_test_support::byte_idle_deadline();
    for (name, engine_limit) in [
        ("in-loop inactivity watchdog", WATCHDOG_INACTIVITY_LIMIT_MS),
        ("external watchdog", EXTERNAL_WATCHDOG_LIMIT_MS),
    ] {
        assert!(
            ms > engine_limit,
            "CC's byte-idle deadline ({ms}ms) must exceed the engine's {name} \
             ({engine_limit}ms) so a provider stall auto-resumes instead of failing the thread"
        );
    }
    assert!(
        (10_000..=1_800_000).contains(&ms),
        "CC clamps this env var to [10000, 1800000]ms; {ms}ms would not survive the clamp"
    );
}

async fn staging_fixture(ws: &std::path::Path, ceiling: Duration) -> PythonRuntime {
    std::fs::create_dir_all(ws.join("data/artifacts")).unwrap();
    std::fs::write(ws.join("data/artifacts/report.csv"), "original").unwrap();
    let runtime = PythonRuntime::new(ws.to_path_buf()).unwrap();
    runtime
        .execute(&Sandbox::unsandboxed(), "print('warmup')")
        .await
        .expect("warmup");
    runtime.with_execution_timeout(ceiling)
}

#[tokio::test]
async fn a_timed_out_staged_run_commits_nothing_and_cleans_up() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    let runtime = staging_fixture(ws, Duration::from_secs(1)).await;

    let staging = ws.join(".lucidos/staging").join("timed-out-run");
    let err = execute_staged_and_clean_up_on_failure(
        &runtime,
        &Sandbox::unsandboxed(),
        "open('data/artifacts/report.csv', 'w').write('half written')\n\
         import time\n\
         time.sleep(60)",
        vec![],
        &staging,
    )
    .await
    .expect_err("the script sleeps past the ceiling");

    assert!(err.contains("timed out"), "got: {err}");
    assert!(
        !staging.exists(),
        "a timed-out run must remove its staging tree: {}",
        staging.display()
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("data/artifacts/report.csv")).unwrap(),
        "original",
        "a timed-out run must not publish its half-written output"
    );
}

#[tokio::test]
async fn a_clean_staged_run_keeps_its_tree_for_the_committer() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    let runtime = staging_fixture(ws, Duration::from_secs(30)).await;

    let staging = ws.join(".lucidos/staging").join("clean-run");
    let out = execute_staged_and_clean_up_on_failure(
        &runtime,
        &Sandbox::unsandboxed(),
        "open('data/artifacts/report.csv', 'w').write('fresh'); print('done')",
        vec![],
        &staging,
    )
    .await
    .expect("a fast script must still succeed");

    assert_eq!(out.trim(), "done");
    assert_eq!(
        std::fs::read_to_string(staging.join("data/artifacts/report.csv")).unwrap(),
        "fresh",
        "the staged write must survive for the committer to publish"
    );
}

#[tokio::test]
async fn a_crashed_staged_run_also_cleans_up() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    let runtime = staging_fixture(ws, Duration::from_secs(30)).await;

    let staging = ws.join(".lucidos/staging").join("crashed-run");
    let err = execute_staged_and_clean_up_on_failure(
        &runtime,
        &Sandbox::unsandboxed(),
        "open('data/artifacts/report.csv', 'w').write('half written')\n\
         raise ValueError('kaboom')",
        vec![],
        &staging,
    )
    .await
    .expect_err("the script raises");

    assert!(err.contains("ValueError"), "got: {err}");
    assert!(
        !staging.exists(),
        "a crashed run must remove its staging tree"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("data/artifacts/report.csv")).unwrap(),
        "original"
    );
}

#[tokio::test]
async fn python_via_bash_background_runs_stdlib_script_and_drains_output() {
    let dir = tempdir().unwrap();
    let runtime = PythonRuntime::new(dir.path().to_path_buf()).unwrap();
    runtime
        .ensure_venv(&Sandbox::unsandboxed())
        .await
        .expect("ensure_venv");

    let script_dir = dir.path().join(".lucidos/exhaust/test-run");
    std::fs::create_dir_all(&script_dir).unwrap();
    let script_path = script_dir.join("script.py");
    std::fs::write(
        &script_path,
        "import sys\n\
         print('python_ok')\n\
         print('on stderr', file=sys.stderr)\n",
    )
    .unwrap();

    let reg = BackgroundBashRegistry::new();
    let command = build_python_background_command(runtime.python_bin(), &script_path);
    let spec = TaskSpec {
        timeout_secs: 10,
        description: None,
        delivery: CompletionDelivery::EventWait,
        inherited: InheritedSecrets::Keep,
    };
    let (task_id, _finish_rx) = reg
        .spawn_task(
            &Sandbox::unsandboxed(),
            &command,
            dir.path(),
            &[],
            None,
            spec,
        )
        .await
        .expect("spawn");

    let finished = reg
        .wait_until_finished(&task_id, Duration::from_secs(8))
        .await;
    assert!(finished, "python task did not finish within 8s");

    let snap = reg
        .read_output_in_memory_wait(&task_id, Duration::ZERO)
        .await
        .expect("snapshot");
    assert_eq!(
        snap.outcome,
        Some(TaskOutcome::Exited(0)),
        "python invocation failed: stderr={}",
        snap.stderr
    );
    assert!(
        snap.stdout.contains("python_ok"),
        "stdout was: {}",
        snap.stdout
    );
    assert!(
        snap.stderr.contains("on stderr"),
        "stderr was: {}",
        snap.stderr
    );
    assert!(snap.finished);
}

#[tokio::test]
async fn python_via_bash_background_inherits_provided_env_vars() {
    let dir = tempdir().unwrap();
    let runtime = PythonRuntime::new(dir.path().to_path_buf()).unwrap();
    runtime
        .ensure_venv(&Sandbox::unsandboxed())
        .await
        .expect("ensure_venv");

    let script_dir = dir.path().join(".lucidos/exhaust/env-test");
    std::fs::create_dir_all(&script_dir).unwrap();
    let script_path = script_dir.join("script.py");
    std::fs::write(
        &script_path,
        "import os\n\
         print('CRED_TEST=' + os.environ.get('CRED_TEST', '<missing>'))\n\
         print('LUCIDOS_WORKSPACE=' + os.environ.get('LUCIDOS_WORKSPACE', '<missing>'))\n",
    )
    .unwrap();

    let env = vec![
        ("CRED_TEST".to_string(), "secret-value".to_string()),
        (
            "LUCIDOS_WORKSPACE".to_string(),
            dir.path().to_string_lossy().to_string(),
        ),
    ];
    let reg = BackgroundBashRegistry::new();
    let command = build_python_background_command(runtime.python_bin(), &script_path);
    let spec = TaskSpec {
        timeout_secs: 10,
        description: None,
        delivery: CompletionDelivery::EventWait,
        inherited: InheritedSecrets::Keep,
    };
    let (task_id, _finish_rx) = reg
        .spawn_task(
            &Sandbox::unsandboxed(),
            &command,
            dir.path(),
            &env,
            None,
            spec,
        )
        .await
        .expect("spawn");

    let finished = reg
        .wait_until_finished(&task_id, Duration::from_secs(8))
        .await;
    assert!(finished);

    let snap = reg
        .read_output_in_memory_wait(&task_id, Duration::ZERO)
        .await
        .expect("snapshot");
    assert_eq!(
        snap.outcome,
        Some(TaskOutcome::Exited(0)),
        "stderr: {}",
        snap.stderr
    );
    assert!(
        snap.stdout.contains("CRED_TEST=[REDACTED]"),
        "the child must receive CRED_TEST and the drain must mask it: {}",
        snap.stdout
    );
    assert!(
        !snap.stdout.contains("secret-value"),
        "the drain handed the model a live credential: {}",
        snap.stdout
    );
    assert!(
        snap.stdout.contains("LUCIDOS_WORKSPACE="),
        "stdout did not see LUCIDOS_WORKSPACE: {}",
        snap.stdout
    );
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn codex_side_question_records_its_resolved_model_and_cost() {
    if !lucidos_engine::test_support::in_engine_child(
        "codex_side_question_records_its_resolved_model_and_cost",
    )
    .await
    {
        return;
    }
    lucidos_engine::core::secret_store::key_store::install_test_key_store();
    let (pool, db) = setup_test_db().await;
    let workspace = tempfile::tempdir().unwrap();
    let script = workspace.path().join("codex-stub.sh");
    let guard_reply = serde_json::json!({"id":6,"result":{"data":[{"errors":[],"hooks":[{
        "eventName":"preToolUse","handlerType":"command",
        "command":lucidos_agent_codex::codex_side_question::TOOL_GUARD_COMMAND,
        "key":lucidos_agent_codex::codex_side_question::GUARD_KEY,"isManaged":false,
        "matcher":"*","async":false,"enabled":true,"trustStatus":"trusted"
    }]}]}})
    .to_string()
    .replace('\'', "'\"'\"'");
    std::fs::write(&script, r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"id":1,"result":{}}' ;;
    *'"method":"config/read"'*) printf '%s\n' '{"id":5,"result":{"config":{"mcp_servers":{},"chatgpt_base_url":"https://chatgpt.com/backend-api"}}}' ;;
    *'"method":"account/read"'*) printf '%s\n' '{"id":8,"result":{"requiresOpenaiAuth":true,"account":{"type":"apiKey"}}}' ;;
    *'"method":"modelProvider/list"'*) printf '%s\n' '{"id":9,"result":{"defaultProviderId":"openai","data":[{"id":"openai","baseUrl":null,"settings":{"type":"openai"}}]}}' ;;
    *'"id":7'*) printf '%s\n' '{"id":7,"result":{"data":[{"errors":[],"hooks":[]}]}}' ;;
    *'"method":"hooks/list"'*) printf '%s\n' '__GUARD_REPLY__' ;;
    *'"method":"thread/fork"'*) printf '%s\n' '{"id":2,"result":{"thread":{"id":"fork"},"model":"gpt-5.5","modelProvider":"openai"}}' ;;
    *'"method":"turn/start"'*)
      printf '%s\n' '{"id":3,"result":{"turn":{"id":"turn"}}}'
      printf '%s\n' '{"method":"item/completed","params":{"threadId":"fork","item":{"type":"agentMessage","id":"answer","text":"An answer"}}}'
      printf '%s\n' '{"method":"thread/tokenUsage/updated","params":{"threadId":"fork","tokenUsage":{"last":{"inputTokens":100,"cachedInputTokens":20,"outputTokens":5}}}}'
      printf '%s\n' '{"method":"turn/completed","params":{"threadId":"fork","turn":{"id":"turn","status":"completed"}}}' ;;
  esac
done
"#.replace("__GUARD_REPLY__", &guard_reply)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    for (key, value) in [
        (
            lucidos_engine::core::prefs::AGENTS_UNSANDBOXED.spec.key,
            "true".to_string(),
        ),
        (
            lucidos_agent_codex::prefs::CODING_AGENT_CODEX_PATH.key(),
            script.to_string_lossy().into_owned(),
        ),
    ] {
        lucidos_engine::core::preferences::PreferenceStore::set_row_for_test(&pool, key, &value)
            .await
            .unwrap();
    }
    let model_registry = lucidos_engine::llm::model_registry::empty();
    let drivers = agent_drivers::builtin_drivers(&model_registry);
    let engine = lucidos_engine_boot::construction::construct_engine(
        workspace.path().to_path_buf(),
        &test_db_url(&db),
        ProviderBuildContext {
            default_model: "mock".into(),
            model_is_mock: true,
            vertex_project_id: String::new(),
            vertex_location: lucidos_engine::llm::vertex_defaults::location_handle(String::new()),
            vertex_token_cache: None,
            model_registry,
            not_served: Default::default(),
            claude_gateway_access: None,
            chatgpt_plan_access: None,
            github_copilot_token_cache: None,
        },
        std::sync::Arc::new(agent_host_wiring::EngineAgentHost),
        Box::new(lucidos_engine::engine::provider_test_support::TestProviders::default()),
        std::sync::Arc::new(LocalAgentBackend),
        drivers,
        None,
        None,
    )
    .await
    .unwrap();
    let thread = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO thread_summaries \
         (thread_id, title, source, coding_agent, message_count, last_activity, has_response, is_saved) \
         VALUES ($1, 't', 'claude_code', 'codex', 1, NOW(), FALSE, FALSE)",
    )
    .bind(thread)
    .execute(&pool)
    .await
    .unwrap();
    let bus: &EventBus = &engine.event_bus;
    bus.emit(BusEvent::Thread {
        thread_id: thread,
        event: ThreadEvent::CodingAgentIdled {
            has_changes: false,
            is_external_repo: false,
            requires_restart: false,
            cc_session_id: Some("main".into()),
            coding_agent: CodingAgent::Codex,
            reason: None,
            worktree_path: None,
            worktree_head_sha: None,
            bg_bash_pending: false,
            turn_end: None,
        },
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
    let answer = answer_driver_side_question_for_test(
        &engine,
        thread,
        &CodingAgent::Codex.agent_id(),
        "question",
        &[],
        tokio::time::Instant::now() + Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(answer, "An answer");
    let capture: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE thread_id=$1 AND event_type='ContextCaptured'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(capture["purpose"], "side_question");
    assert_eq!(capture["provider"], "openai");
    assert_eq!(capture["model"], "gpt-5.5");
    assert_eq!(capture["usage"]["input_tokens"], 100);
    drop(engine);
    pool.close().await;
    teardown_test_db(&db).await;
}

fn rung_catalog(
    registry: &lucidos_engine::llm::ModelRegistry,
) -> std::collections::BTreeMap<String, Vec<(String, String)>> {
    use lucidos_engine::llm::coding_agent_models::current_builtin;
    use std::collections::{BTreeMap, BTreeSet};

    let chat = {
        let rows = registry.read().unwrap();
        let mut pairs = BTreeSet::new();
        for (id, model) in rows.iter().filter(|(_, row)| current_builtin(row)) {
            for route in &model.routes {
                for &effort in
                    lucidos_engine::llm::supported_efforts(route.provider, &route.wire_id)
                {
                    pairs.insert((id.clone(), effort.to_string()));
                }
            }
        }
        pairs.into_iter().collect()
    };
    let mut catalog = BTreeMap::from([("chat".to_string(), chat)]);
    for driver in agent_drivers::builtin_drivers(registry) {
        let options = driver.model_options();
        let rows = registry.read().unwrap();
        let pairs = options
            .iter()
            .filter(|row| rows.get(&row.value).is_some_and(current_builtin))
            .flat_map(|row| {
                row.reasoning_efforts
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|effort| (row.value.clone(), effort))
            })
            .collect();
        catalog.insert(driver.id().as_str().replace('-', "_"), pairs);
    }
    catalog
}

#[test]
#[ignore = "writes the migrated catalogue for the offline rung estimator"]
fn export_rung_catalog() {
    let path = std::env::var_os("LUCIDOS_RUNG_CATALOG").expect("set the catalogue output path");
    let registry = lucidos_engine::llm::model_registry_db::migrated_test_registry();
    let catalog = serde_json::to_vec(&rung_catalog(&registry)).unwrap();
    std::fs::write(path, catalog).expect("write the migrated catalogue");
}

#[test]
fn all_shipped_surfaces_match_the_migrated_catalog_for_estimated_pairs() {
    use lucidos_engine::llm::intelligence_rungs::{rung_estimates, LadderSurface};
    use std::collections::BTreeSet;

    let registry = lucidos_engine::llm::model_registry_db::migrated_test_registry();
    let catalog = rung_catalog(&registry);
    let estimates = rung_estimates();
    let estimated: BTreeSet<_> = estimates
        .pairs
        .iter()
        .map(|p| (p.model.as_str(), p.effort.as_str()))
        .collect();
    let surfaces = [
        LadderSurface::Chat,
        LadderSurface::from(CodingAgent::ClaudeCode.agent_id()),
        LadderSurface::from(CodingAgent::Codex.agent_id()),
        LadderSurface::from(CodingAgent::Pi.agent_id()),
        LadderSurface::from(CodingAgent::Copilot.agent_id()),
    ];
    for surface in surfaces {
        let name = surface.as_wire();
        let pairs = surface.shipped_pairs();
        let expected: BTreeSet<_> = catalog[&name.replace('-', "_")]
            .iter()
            .map(|(model, effort)| (model.as_str(), effort.as_str()))
            .filter(|pair| estimated.contains(pair))
            .collect();
        let shipped: BTreeSet<_> = pairs
            .iter()
            .map(|p| (p.model.as_str(), p.effort.as_str()))
            .collect();
        let extra: Vec<_> = shipped.difference(&expected).collect();
        let missing: Vec<_> = expected.difference(&shipped).collect();
        assert!(
            !expected.is_empty() && missing.is_empty() && extra.is_empty(),
            "{name}: missing {missing:?}, extra {extra:?}; regenerate rung_estimates.json"
        );
        assert_eq!(pairs.len(), shipped.len(), "{name}: duplicate pair");
        for p in pairs {
            for d in &p.dominators {
                assert!(
                    shipped.contains(&(d.model.as_str(), d.effort.as_str())),
                    "{name}: {}={} cites missing dominator {}={}",
                    p.model,
                    p.effort,
                    d.model,
                    d.effort
                );
            }
        }
    }
}
