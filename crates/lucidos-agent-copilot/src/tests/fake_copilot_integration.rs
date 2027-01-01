//! End-to-end Rust driver integration tests against the protocol-4 fake Copilot
//! binary (`crates/lucidos-app/e2e/fake-copilot/copilot.mjs`).
//!
//! Exercises the real `copilot-sdk` v2.0.10 stdio JSON-RPC client, `CopilotRuntime`,
//! `model_discovery::probe_copilot_models`, `CopilotToolGate` (`preToolUse` +
//! `onPermissionRequest`), `CopilotQuestionHandler` (`onUserInputRequest`),
//! `ask_side_question` (`sessions.fork`), and `resumeSession`.

use std::path::PathBuf;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::core::secret_store::{GitHubCopilotOAuthToken, Secret};
use crate::engine::event_bus::EventBus;
use crate::engine::start_failure::ResumeFailed;
use crate::engine::thread_events::billing_provider::{
    BillingAttribution, BillingEvidenceSource, BillingProvider,
};
use crate::engine::thread_events::CodingAgentKind;
use crate::model_discovery::probe_copilot_models_in_root;
use crate::runtime::agent_run_marker::AgentRun;
use crate::runtime::agent_runtime::{AgentEvent, AgentInput, AgentQuestionReply, SpawnArgs};
use crate::runtime::agent_sandbox::Sandbox;
use crate::runtime_driver::{CopilotRuntime, StartupBudget};
use crate::side_question::ask_side_question_in_root;
use crate::test_support::{setup_test_db, teardown_test_db};

fn fake_copilot_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../lucidos-app/e2e/fake-copilot/copilot.mjs")
        .canonicalize()
        .expect("fake-copilot/copilot.mjs must exist")
}

async fn seed_copilot_account(pool: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO github_copilot_accounts
            (singleton, enterprise_domain, github_login, oauth_token, signed_in_at, updated_at)
         VALUES (TRUE, NULL, 'octocat', $1, NOW(), NOW())",
    )
    .bind(Secret::<GitHubCopilotOAuthToken>::new(
        "gho_fake_integration_token".to_string(),
    ))
    .execute(pool)
    .await
    .unwrap();
}

struct FakeCopilotEnv {
    worktree: PathBuf,
    workspace: PathBuf,
    thread_id: Uuid,
    binary_override: String,
    user_env_vars: Vec<(String, String)>,
}

impl FakeCopilotEnv {
    fn spawn_args<'a>(
        &'a self,
        model: Option<&'a str>,
        effort: Option<&'a str>,
        resume_session_id: Option<&'a str>,
    ) -> SpawnArgs<'a> {
        SpawnArgs {
            restore_generation: None,
            worktree_path: &self.worktree,
            coding_agent_kind: CodingAgentKind::Lucidos,
            workspace_path: &self.workspace,
            allowed_tools: None,
            system_prompt: None,
            session_context: None,
            resume_session_id,
            model,
            reasoning_effort: effort,
            thread_id: self.thread_id,
            spawning_event_id: None,
            repo_name: Some("Lucidos"),
            interactive: true,
            user_env_vars: &self.user_env_vars,
            build_slot_class: lucidos_build_slot::SlotClass::Ordinary,
            account_pin: None,
            binary_override: Some(&self.binary_override),
            permission_mode: None,
            additional_directories: &[],
            auto_compact: None,
            keep_alive: false,
            agent_run: AgentRun::unrecorded(),
            sandbox: Sandbox::unsandboxed(),
            read_only_review: false,
            approved_billing_provider: None,
        }
    }
}

#[tokio::test]
async fn fake_copilot_end_to_end_discovery_turn_permissions_question_and_side_question() {
    let (pool, db) = setup_test_db().await;
    seed_copilot_account(&pool).await;

    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    let worktree = tmp.path().join("wt");
    let copilot_root = tmp.path().join("copilot-root");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&copilot_root).unwrap();

    let env = FakeCopilotEnv {
        worktree,
        workspace,
        thread_id: Uuid::new_v4(),
        binary_override: fake_copilot_path().to_string_lossy().into_owned(),
        user_env_vars: vec![("FAKE_COPILOT_REQUIRE_TOKEN".to_string(), "1".to_string())],
    };

    // 1. Model discovery over real copilot-sdk JSON-RPC.
    let cache =
        probe_copilot_models_in_root(&pool, env.spawn_args(None, None, None), Some(&copilot_root))
            .await
            .expect("probe_copilot_models must succeed against fake-copilot");
    assert_eq!(cache.fusion_tiers, vec!["medium", "high", "max"]);
    assert!(!cache.models.is_empty());

    // 2. Spawn live Fusion High session, send prompt with unregistered sub-model, tool call, and ask_user.
    let (bus, _rx) = EventBus::new(pool.clone());
    let runtime = CopilotRuntime::new(bus, crate::llm::model_registry_db::migrated_test_registry());
    let cancel = CancellationToken::new();
    let mut agent = runtime
        .spawn_with_budget(
            env.spawn_args(Some("fusion"), Some("high"), None),
            cancel.clone(),
            StartupBudget::STANDARD,
            Some(&copilot_root),
        )
        .await
        .expect("CopilotRuntime::spawn must succeed against fake-copilot");

    let mut perm_rx = agent.permission_rx.take().expect("permission_rx");
    let mut question_rx = agent.question_rx.take().expect("question_rx");

    // Expect Init + BillingObserved immediately.
    let init = tokio::time::timeout(Duration::from_secs(5), agent.events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let session_id = match init {
        AgentEvent::Init { session_id, .. } => session_id,
        other => panic!("expected Init, got {other:?}"),
    };
    let billing = tokio::time::timeout(Duration::from_secs(5), agent.events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        billing,
        AgentEvent::BillingObserved { attribution }
        if attribution == BillingAttribution::known(
            BillingProvider::GithubCopilot,
            BillingEvidenceSource::CopilotAccount,
        )
    ));

    let user_input = |text: &str| AgentInput {
        defer_on_steer_failure: false,
        text: text.to_string(),
        images: Vec::new(),
        uuid: Uuid::new_v4(),
    };

    // Turn 1: Fusion with unregistered MAI-Code-2 usage sub-call.
    agent
        .input_tx
        .send(user_input("hello [copilot:fusion-unregistered]"))
        .unwrap();

    let mut saw_message = String::new();
    let mut saw_unregistered_usage = false;
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), agent.events_rx.recv())
            .await
            .expect("timed out waiting for turn 1 event")
            .expect("events_rx closed");
        match ev {
            AgentEvent::Message { text, .. } => saw_message.push_str(&text),
            AgentEvent::Usage {
                model: Some(ref m),
                reported_cost_micro_usd: Some(_),
                context_window: Some(272_000),
                ..
            } if m == "MAI-Code-2" => {
                saw_unregistered_usage = true;
            }
            AgentEvent::Result { error: None, .. } => break,
            AgentEvent::Result {
                error: Some(err), ..
            } => panic!("turn 1 failed: {err}"),
            _ => {}
        }
    }
    assert!(
        saw_message.contains("Fusion orchestration complete"),
        "{saw_message}"
    );
    assert!(saw_unregistered_usage, "expected MAI-Code-2 usage event");

    // Turn 2: Tool execution gated through permission_rx (approve once, no double prompt).
    agent
        .input_tx
        .send(user_input("run command [copilot:bash]"))
        .unwrap();

    let perm_task = tokio::spawn(async move {
        let req = tokio::time::timeout(Duration::from_secs(10), perm_rx.recv())
            .await
            .expect("timed out waiting for permission request")
            .expect("perm_rx closed");
        assert_eq!(req.tool_name, "bash");
        let _ = req.respond.send(true);
        perm_rx
    });

    let mut turn2_text = String::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), agent.events_rx.recv())
            .await
            .expect("timed out waiting for turn 2 event")
            .expect("events_rx closed");
        match ev {
            AgentEvent::Message { text, .. } => turn2_text.push_str(&text),
            AgentEvent::Result { error: None, .. } => break,
            AgentEvent::Result {
                error: Some(err), ..
            } => panic!("turn 2 failed: {err}"),
            _ => {}
        }
    }
    let _perm_rx = perm_task.await.unwrap();
    assert!(turn2_text.contains("Tool succeeded"), "{turn2_text}");

    // Turn 3: ask_user bridged through question_rx.
    agent
        .input_tx
        .send(user_input("ask me [copilot:question]"))
        .unwrap();

    let q_task = tokio::spawn(async move {
        let req = tokio::time::timeout(Duration::from_secs(10), question_rx.recv())
            .await
            .expect("timed out waiting for question request")
            .expect("question_rx closed");
        assert!(req.question.contains("Fusion tier"), "{}", req.question);
        let _ = req.respond.send(AgentQuestionReply::Answered {
            answer: "High".into(),
            was_freeform: false,
        });
    });

    let mut turn3_text = String::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), agent.events_rx.recv())
            .await
            .expect("timed out waiting for turn 3 event")
            .expect("events_rx closed");
        match ev {
            AgentEvent::Message { text, .. } => turn3_text.push_str(&text),
            AgentEvent::Result { error: None, .. } => break,
            AgentEvent::Result {
                error: Some(err), ..
            } => panic!("turn 3 failed: {err}"),
            _ => {}
        }
    }
    q_task.await.unwrap();
    assert!(turn3_text.contains("User answered: High"), "{turn3_text}");

    // Tear down active session before testing side question & resume.
    cancel.cancel();
    while let Ok(Some(ev)) =
        tokio::time::timeout(Duration::from_secs(5), agent.events_rx.recv()).await
    {
        if matches!(ev, AgentEvent::Exited { .. }) {
            break;
        }
    }

    // 3. Side question forks persisted session and answers read-only.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let side = ask_side_question_in_root(
        &pool,
        &crate::llm::model_registry_db::migrated_test_registry(),
        env.spawn_args(Some("fusion"), Some("high"), Some(&session_id)),
        "Quick question?",
        &[],
        deadline,
        Some(&copilot_root),
    )
    .await
    .expect("ask_side_question must succeed against fake-copilot");
    let side_answer = side.answer.expect("side question answer");
    assert!(side_answer.contains("Copilot says hello"), "{side_answer}");

    // 4. Resume persisted session across restart.
    let cancel2 = CancellationToken::new();
    let mut resumed = runtime
        .spawn_with_budget(
            env.spawn_args(Some("fusion"), Some("high"), Some(&session_id)),
            cancel2.clone(),
            StartupBudget::STANDARD,
            Some(&copilot_root),
        )
        .await
        .expect("resumeSession must succeed against fake-copilot");
    let init2 = tokio::time::timeout(Duration::from_secs(5), resumed.events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        init2,
        AgentEvent::Init { session_id: ref sid, .. } if sid == &session_id
    ));
    cancel2.cancel();

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn fake_copilot_startup_timeout_and_cancellation_fail_cleanly() {
    let (pool, db) = setup_test_db().await;
    seed_copilot_account(&pool).await;

    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    let worktree = tmp.path().join("wt");
    let copilot_root = tmp.path().join("copilot-root");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&copilot_root).unwrap();

    let env = FakeCopilotEnv {
        worktree,
        workspace,
        thread_id: Uuid::new_v4(),
        binary_override: fake_copilot_path().to_string_lossy().into_owned(),
        user_env_vars: vec![(
            "FAKE_COPILOT_CREATE_DELAY_MS".to_string(),
            "3000".to_string(),
        )],
    };

    let (bus, _rx) = EventBus::new(pool.clone());
    let runtime = CopilotRuntime::new(bus, crate::llm::model_registry_db::migrated_test_registry());

    // 1. Slow session.create exceeding its own budget fails with a startup error naming it.
    // The handshake keeps the standard budget, so a slow runner cannot fail it first.
    let err = match runtime
        .spawn_with_budget(
            env.spawn_args(Some("fusion"), Some("high"), None),
            CancellationToken::new(),
            StartupBudget::with_session(Duration::from_secs(1)),
            Some(&copilot_root),
        )
        .await
    {
        Ok(_) => panic!("expected create_session timeout"),
        Err(err) => err,
    };
    assert!(
        err.to_string()
            .contains("Copilot session did not start within 1s"),
        "unexpected timeout error: {err}"
    );

    // 2. Cancelling mid-startup aborts promptly without waiting for the long timeout.
    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel_trigger.cancel();
    });
    let started = std::time::Instant::now();
    let cancel_err = match runtime
        .spawn_with_budget(
            env.spawn_args(Some("fusion"), Some("high"), None),
            cancel,
            StartupBudget::STANDARD,
            Some(&copilot_root),
        )
        .await
    {
        Ok(_) => panic!("expected startup cancellation"),
        Err(err) => err,
    };
    assert!(
        cancel_err.to_string().contains("Copilot startup cancelled"),
        "unexpected cancel error: {cancel_err}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancellation should abort promptly, took {:?}",
        started.elapsed()
    );

    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_session_copilot_cannot_resume_is_reported_as_a_failed_resume() {
    let (pool, db) = setup_test_db().await;
    seed_copilot_account(&pool).await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = |name: &str| {
        let path = tmp.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    };
    let copilot_root = dir("copilot-root");
    let env = FakeCopilotEnv {
        worktree: dir("wt"),
        workspace: dir("ws"),
        thread_id: Uuid::new_v4(),
        binary_override: fake_copilot_path().to_string_lossy().into_owned(),
        user_env_vars: vec![(
            "FAKE_COPILOT_RESUME_ERROR".to_string(),
            "no such session".to_string(),
        )],
    };
    let (bus, _rx) = EventBus::new(pool.clone());
    let runtime = CopilotRuntime::new(bus, crate::llm::model_registry_db::migrated_test_registry());

    let err = runtime
        .spawn_with_budget(
            env.spawn_args(Some("fusion"), Some("high"), Some("pruned")),
            CancellationToken::new(),
            StartupBudget::STANDARD,
            Some(&copilot_root),
        )
        .await
        .err()
        .expect("the resume fails");
    assert!(err.is::<ResumeFailed>(), "{err}");
    assert!(err.to_string().contains("no such session"), "{err}");

    pool.close().await;
    teardown_test_db(&db).await;
}
