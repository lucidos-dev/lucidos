//! A real lane turn whose agent cannot reach the model, from the lane driver
//! through the session and back.

#[allow(dead_code)]
#[path = "../src/wiring/agent_drivers.rs"]
mod agent_drivers_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/agent_host.rs"]
mod agent_host_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/agent_loop.rs"]
mod agent_loop_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/agent_session.rs"]
mod agent_session_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/chat.rs"]
mod chat_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/guard.rs"]
mod guard_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/landing.rs"]
mod landing_wiring;
#[allow(dead_code)]
#[path = "../src/wiring/tools.rs"]
mod tools_wiring;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use lucidos_agent_claude_code::prefs::CODING_AGENT_CLAUDE_PATH;
use lucidos_engine::core::PreferenceStore;
use lucidos_engine::engine::continuation_reason::LANE_MODEL_RETRY_REASON;
use lucidos_engine::engine::event_bus::{BusEvent, SystemEvent};
use lucidos_engine::engine::thread_events::landing_lane::{LaneMember, RemoteLaneSource};
use lucidos_engine::engine::thread_events::{
    emit_continuation_requested_or_log, EngineReason, EventChannel, EventMeta,
};
use lucidos_engine::engine::LucidosEngine;
use lucidos_engine::runtime::agent_sandbox::LUCIDOS_BIN_NAME;
use lucidos_engine::test_support::{
    boot_mock_engine_with_drivers, run_on_engine_runtime, setup_test_db, teardown_test_db,
};
use lucidos_engine_boot::engine::spawn_request_consumer::start_spawn_dispatch;
use lucidos_event_wait::EventWaitServiceImpl;
use uuid::Uuid;

const TEST: &str = "a_lane_turn_that_never_reached_the_model_waits_and_counts_once";
const LANE_REPO: &str = "LUCIDOS_TEST_LANE_REPO";
const UNREACHABLE: &str = "Couldn't load settings from Cloud gateway https://gateway.example. \
Check your network connection, or sign in again with /login.";

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.email=t@example.com", "-c", "user.name=T"])
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_lane_turn_that_never_reached_the_model_waits_and_counts_once() {
    if std::env::var_os(LANE_REPO).is_some() {
        run_on_engine_runtime(TEST, unreachable_lane_turn_case);
    } else {
        run_from_its_own_repo();
    }
}

/// INVARIANT: An engine lands into the checkout above its executable. The child runs
/// from a repository of its own, so no lane worktree ever reaches this checkout.
fn run_from_its_own_repo() {
    let exe = std::env::current_exe().unwrap();
    let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
    let repo = dir.path().canonicalize().unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::create_dir(repo.join("scripts")).unwrap();
    std::fs::write(repo.join("scripts/web-dev.sh"), "").unwrap();
    std::fs::write(repo.join(".gitignore"), "/bin/\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "seed"]);
    std::fs::create_dir(repo.join("bin")).unwrap();
    let linked = repo.join("bin/lane-test");
    std::fs::hard_link(&exe, &linked).unwrap();
    // INVARIANT: The CLI sits beside the engine, as in a packaged build. A runner
    // with no `lucidos` on PATH must still start the agent.
    executable(
        &repo.join("bin").join(LUCIDOS_BIN_NAME),
        "#!/bin/sh\nexit 1\n",
    );

    let home = tempfile::tempdir().unwrap();
    let output = Command::new(&linked)
        .args(["--exact", TEST, "--ignored", "--nocapture"])
        .env("LUCIDOS_TEST_ENGINE_CHILD", TEST)
        .env(LANE_REPO, &repo)
        .env("HOME", home.path())
        .env_remove("LUCIDOS_CLI_BIN")
        .env_remove("LUCIDOS_GATEWAY_DATA")
        .current_dir(&repo)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn boot(db: &str) -> (Arc<LucidosEngine>, tempfile::TempDir) {
    let (engine, workspace) = boot_mock_engine_with_drivers(
        db,
        Arc::new(agent_host_wiring::EngineAgentHost),
        |registry| agent_drivers_wiring::builtin_drivers(&registry),
    )
    .await;
    let _event_wait = EventWaitServiceImpl::register(&engine).await;
    lucidos_engine_boot::register(&engine);
    guard_wiring::register(&engine);
    tools_wiring::register(&engine);
    chat_wiring::register(&engine);
    agent_session_wiring::register(&engine);
    agent_loop_wiring::register(&engine);
    (engine, workspace)
}

fn executable(path: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn unreachable_claude(dir: &Path) -> PathBuf {
    let path = dir.join("claude");
    executable(
        &path,
        &format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo '2.1.200 (Claude Code)'; exit 0;; esac\n\
             echo \"{UNREACHABLE}\" >&2\nexit 1\n"
        ),
    );
    path
}

async fn count(pool: &sqlx::PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

const FAILED_TURNS: &str = "SELECT count(*) FROM events WHERE event_type = 'ResponseFailed'";
const MESSAGES: &str = "SELECT count(*) FROM events WHERE event_type = 'MessageReceived'";
const NOTICES: &str = "SELECT count(*) FROM notifications \
                        WHERE title = 'Landing is waiting for the AI model'";

async fn waiting_after(pool: &sqlx::PgPool, engine: &LucidosEngine, failed_turns: i64) {
    for _ in 0..600 {
        let waiting = engine.landing_lane_snapshot().waiting_for_model;
        if count(pool, FAILED_TURNS).await >= failed_turns && waiting.is_some() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let events: Vec<(String, serde_json::Value)> =
        sqlx::query_as("SELECT event_type, payload FROM events ORDER BY sequence")
            .fetch_all(pool)
            .await
            .unwrap();
    panic!("the lane never waited after {failed_turns} failed turn(s): {events:#?}");
}

async fn unreachable_lane_turn_case() {
    let (pool, db) = setup_test_db().await;
    let (engine, workspace) = boot(&db).await;
    let repo = PathBuf::from(std::env::var_os(LANE_REPO).unwrap());
    assert_eq!(engine.repo_root(), repo, "never the real checkout");

    let claude = unreachable_claude(workspace.path());
    let path = claude.to_str().unwrap();
    PreferenceStore::set_row_for_test(&pool, CODING_AGENT_CLAUDE_PATH.key(), path)
        .await
        .unwrap();

    let head = git(&repo, &["rev-parse", "main"]);
    let (batch_id, lane_thread_id) = (Uuid::new_v4(), Uuid::new_v4());
    let member = LaneMember {
        change_id: Uuid::new_v4(),
        snapshot_sha: head.clone(),
        remote: Some(RemoteLaneSource {
            oid: head.clone(),
            title: "a change".into(),
            summary: "a change".into(),
            branch: "work".into(),
            gateway: None,
        }),
    };
    engine
        .event_bus
        .emit(BusEvent::System(SystemEvent::LaneBatchStarted {
            batch_id,
            members: vec![member],
            base_sha: head,
            lane_thread_id,
        }))
        .await
        .unwrap();
    let landing = landing_wiring::register(&engine);
    landing.start_landing_lane_driver();
    landing.recover_landing_lane().await;

    waiting_after(&pool, &engine, 1).await;
    let reason = engine.landing_lane_snapshot().waiting_for_model;
    assert_eq!(reason.as_deref(), Some(UNREACHABLE));

    let (failed, callback) = tokio::sync::oneshot::channel();
    engine.agent_host().spawn_engine_coding_turn_or_else(
        &engine,
        lane_thread_id,
        "Try again.".into(),
        None,
        EngineReason::MergeConflict,
        Box::new(move |error| failed.send(error.to_string()).unwrap()),
    );
    let settled = tokio::time::timeout(Duration::from_secs(30), callback)
        .await
        .expect("the engine turn settles");
    // INVARIANT: The callback fires only when the agent died before its first
    // prompt went out. A later exit drops it, and the safety net fails the turn.
    if let Ok(error) = settled {
        assert_eq!(error, UNREACHABLE);
    }
    waiting_after(&pool, &engine, 2).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let lane = engine.landing_lane_snapshot();
    assert_eq!(
        lane.waiting_for_model.as_deref(),
        Some(UNREACHABLE),
        "a late start would have cleared the newer wait"
    );

    let messages = count(&pool, MESSAGES).await;
    start_spawn_dispatch(&engine);
    emit_continuation_requested_or_log(
        &engine.event_bus,
        lane_thread_id,
        LANE_MODEL_RETRY_REASON,
        None,
        "[Test] the lane's own retry",
    )
    .await;
    waiting_after(&pool, &engine, 3).await;
    assert_eq!(
        count(&pool, MESSAGES).await,
        messages,
        "no prompt is stored"
    );
    let failures = "SELECT count(*) FROM events \
         WHERE event_type IN ('LaneBatchFailed', 'LaneBatchFailureRequested')";
    assert_eq!(count(&pool, failures).await, 0);
    assert_eq!(count(&pool, NOTICES).await, 1);
    let retry_with_an_unreadable_image = async {
        let message = serde_json::json!({
            "type": "MessageReceived", "text": "See this.", "mode": "human",
            "user_image_hashes": ["missing"],
        });
        engine
            .event_bus
            .emit(BusEvent::Thread {
                thread_id: lane_thread_id,
                event: serde_json::from_value(message).unwrap(),
                meta: EventMeta {
                    channel: Some(EventChannel::CodingAgent),
                    ..EventMeta::NONE
                },
            })
            .await
            .unwrap();
        emit_continuation_requested_or_log(
            &engine.event_bus,
            lane_thread_id,
            LANE_MODEL_RETRY_REASON,
            None,
            "[Test] a retry that cannot start",
        )
        .await;
    };
    let branches = git(&repo, &["branch", "--list", "*lane*"]);
    assert!(!branches.is_empty(), "the lane branch stays");

    retry_with_an_unreadable_image.await;
    for _ in 0..600 {
        let waiting = engine.landing_lane_snapshot().waiting_for_model;
        if count(&pool, failures).await > 0 && waiting.is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(count(&pool, failures).await > 0, "the batch fails");
    assert_eq!(engine.landing_lane_snapshot().waiting_for_model, None);
    teardown_test_db(&db).await;
}
