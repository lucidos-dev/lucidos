#[path = "../src/wiring/agent_drivers.rs"]
mod agent_drivers;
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

#[path = "coding_executor/history_copy.rs"]
mod history_copy;

use lucidos_agent_loop::test_support::submit_saved_draft_for_test;
use lucidos_engine::core;
use lucidos_engine::core::draft_submission::{
    DraftSubmissionAuthority, DraftSubmissionReceipt, SavedDraftRow, SavedDraftSnapshot,
    SubmitDraftRequest, SAVED_DRAFT_COLS,
};
use lucidos_engine::engine::event_bus::{BusEvent, EventBus, PreparedDraftSubmission};
use lucidos_engine::engine::thread_events::{
    ActorMode, EventChannel, EventMeta, MessageOrigin, ThreadEvent,
};
use lucidos_engine::engine::thread_queue::ExecutableEntry;
use lucidos_engine::engine::thread_queue::ThreadQueueRequest;
use lucidos_engine::llm;
use lucidos_engine::runtime;
use lucidos_engine::test_support::{setup_test_db, teardown_test_db, test_db_url};
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

async fn refresh_snapshot(pool: &sqlx::PgPool, prepared: &mut PreparedDraftSubmission) {
    let raw: SavedDraftRow = sqlx::query_as(&format!(
        "SELECT {SAVED_DRAFT_COLS} FROM thread_summaries WHERE thread_id=$1"
    ))
    .bind(prepared.request.thread_id)
    .fetch_one(pool)
    .await
    .unwrap();
    prepared.snapshot = SavedDraftSnapshot::try_from(raw).unwrap();
    prepared.request.expected_revision = prepared.snapshot.draft_revision();
    prepared.request.expected_epoch = prepared.snapshot.report().compose_epoch;
}

async fn open_turn(pool: &sqlx::PgPool, caller: Uuid, origin: MessageOrigin) -> Uuid {
    EventBus::new(pool.clone())
        .0
        .emit(BusEvent::Thread {
            thread_id: caller,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode: None,
                text: "instruction".into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: None,
                spawning_event_id: None,
                mode: origin.mode(),
                model: None,
                reasoning_effort: None,
                origin: Some(origin),
            },
            meta: EventMeta {
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
        .await
        .unwrap()
        .unwrap()
        .event_id
}

async fn fixture(pool: &sqlx::PgPool) -> PreparedDraftSubmission {
    let thread = Uuid::new_v4();
    let caller = Uuid::new_v4();
    let instruction_event_id = open_turn(
        pool,
        caller,
        MessageOrigin::Device {
            device_id: "test-owner".into(),
        },
    )
    .await;
    sqlx::query("INSERT INTO thread_summaries (thread_id,title,source,message_count,last_activity,has_response,compose_text) VALUES ($1,'Saved draft','chat',0,now(),false,'saved text')")
        .bind(thread).execute(pool).await.unwrap();
    let sql = format!("SELECT {SAVED_DRAFT_COLS} FROM thread_summaries WHERE thread_id=$1");
    let raw: SavedDraftRow = sqlx::query_as(&sql)
        .bind(thread)
        .fetch_one(pool)
        .await
        .unwrap();
    let snapshot = SavedDraftSnapshot::try_from(raw).unwrap();
    let request = SubmitDraftRequest {
        thread_id: thread,
        expected_revision: snapshot.draft_revision(),
        expected_epoch: snapshot.report().compose_epoch,
        retry_key: Uuid::new_v4(),
    };
    let actor = MessageOrigin::Api {
        user_agent: None,
        mode: ActorMode::Agent,
        source_thread_id: Some(caller),
        emitting_trigger_id: None,
    };
    let queue_request = ThreadQueueRequest::AgentChat {
        hook_args: Default::default(),
        user_addressing: None,
        message: "saved text".into(),
        thread_id: thread,
        depth: 0,
        event_id: Some(Uuid::new_v4().to_string()),
        image_hashes: vec![],
        device_id: None,
        app_context: None,
        file_context: None,
        url_context: None,
        conflict_change_id: None,
        model: None,
        reasoning_effort: None,
        provider: None,
        use_coding_agent: Some(false),
        repo_id: None,
        cc_model: None,
        coding_agent: None,
        title: None,
        mode: ActorMode::Human,
        origin: None,
        parent_thread_id: None,
        spawning_event_id: None,
        wake_mode: None,
        app_id: None,
        integrated: false,
        review: None,
        spawning_trigger_id: None,
    };
    PreparedDraftSubmission {
        request,
        snapshot,
        queue_request,
        actor,
        authority: DraftSubmissionAuthority::StandingInstruction {
            instruction_event_id,
        },
    }
}

async fn new_coding_test_engine(
    workspace: &std::path::Path,
    db: &str,
) -> Arc<lucidos_engine::engine::LucidosEngine> {
    let model_registry = llm::model_registry::empty();
    let drivers = agent_drivers::builtin_drivers(&model_registry);
    let engine = Arc::new(
        lucidos_engine_boot::construction::construct_engine(
            workspace.to_path_buf(),
            &test_db_url(db),
            llm::ProviderBuildContext {
                default_model: "mock".into(),
                model_is_mock: true,
                vertex_project_id: String::new(),
                vertex_location: llm::vertex_defaults::location_handle(String::new()),
                vertex_token_cache: None,
                model_registry,
                not_served: Default::default(),
                claude_gateway_access: None,
                chatgpt_plan_access: None,
                github_copilot_token_cache: None,
            },
            Arc::new(agent_host_wiring::EngineAgentHost),
            Box::new(lucidos_llm_providers::engine::provider_adapters::ProviderAdapters::default()),
            Arc::new(lucidos_runtime::LocalAgentBackend),
            drivers,
            None,
            None,
        )
        .await
        .unwrap(),
    );
    engine.set_self_arc(&engine);
    let _event_wait = lucidos_event_wait::EventWaitServiceImpl::register(&engine).await;
    chat_wiring::register(&engine);
    agent_session_wiring::register(&engine);
    agent_loop_wiring::register(&engine);
    engine
}

fn stub_cli_path(home: &std::path::Path) -> std::path::PathBuf {
    home.join(".local/bin/lucidos")
}

fn capture_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache")
}

const FAKE_CODEX: &str = r##"#!/usr/bin/env node
const { createInterface } = require('node:readline');
const { appendFileSync, readFileSync } = require('node:fs');
if (process.argv.includes('--version')) { console.log('codex-cli 0.139.0'); process.exit(0); }
const send = (frame) => console.log(JSON.stringify(frame));
let pendingTurnTimer;
let hookConfig;
createInterface({input:process.stdin}).on('line', raw => {
  const frame = JSON.parse(raw);
  const id = frame.id;
  if (frame.method === 'initialize') send({id,result:{userAgent:'synthetic-codex/0.139.0'}});
  else if (frame.method === 'thread/start' || frame.method === 'thread/resume') {
    hookConfig = frame.params.config.hooks;
    send({id,result:{thread:{id:'synthetic-session'},model:'gpt-5.5',modelProvider:'openai'}});
  } else if (frame.method === 'hooks/list') {
    const group = hookConfig?.PreToolUse?.[0];
    const hook = group?.hooks?.[0];
    const [[key, state] = []] = Object.entries(hookConfig?.state ?? {});
    const hooks = hook && state ? [{
      key, eventName:'preToolUse', handlerType:hook.type, command:hook.command,
      matcher:group.matcher, async:hook.async, enabled:state.enabled,
      trustStatus:state.trusted_hash ? 'trusted' : 'untrusted'
    }] : [];
    send({id,result:{data:[{errors:[],hooks}]}});
  } else if (frame.method === 'config/read') send({id,result:{config:{chatgpt_base_url:'https://chatgpt.com/backend-api'}}});
  else if (frame.method === 'modelProvider/list') send({id,result:{defaultProviderId:'openai',data:[{id:'openai',baseUrl:null,settings:{type:'openai'}}]}});
  else if (frame.method === 'account/read') send({id,result:{requiresOpenaiAuth:true,account:{type:'chatgpt'}}});
  else if (frame.method === 'turn/start') {
    const images = frame.params.input.filter(item => item.type === 'localImage').map(item => readFileSync(item.path).toString('base64'));
    if (images.length) appendFileSync(process.env.HOME + '/.cache/coding-images-codex.jsonl', JSON.stringify(images) + '\n');
    const text = frame.params.input.filter(item => item.type === 'text').map(item => item.text).join('\n');
    const reply = /Say exactly:\s*"([^"]*)"/.exec(text)?.[1] ?? 'no synthetic reply rule';
    send({id,result:{turn:{id:'synthetic-turn',items:[],status:'inProgress'}}});
    send({method:'turn/started',params:{threadId:'synthetic-session',turn:{id:'synthetic-turn',items:[],status:'inProgress'}}});
    send({method:'item/agentMessage/delta',params:{threadId:'synthetic-session',turnId:'synthetic-turn',itemId:'message',delta:reply}});
    send({method:'item/completed',params:{threadId:'synthetic-session',turnId:'synthetic-turn',completedAtMs:1,item:{id:'message',type:'agentMessage',text:reply}}});
    send({method:'thread/tokenUsage/updated',params:{threadId:'synthetic-session',turnId:'synthetic-turn',tokenUsage:{last:{inputTokens:10,cachedInputTokens:0,outputTokens:3,reasoningOutputTokens:0,totalTokens:13},total:{inputTokens:10,cachedInputTokens:0,outputTokens:3,reasoningOutputTokens:0,totalTokens:13}}}});
    const delay = Number(/Take (\d+) seconds/.exec(text)?.[1] ?? 0) * 1000;
    pendingTurnTimer = setTimeout(() => send({method:'turn/completed',params:{threadId:'synthetic-session',turn:{id:'synthetic-turn',items:[],status:'completed'}}}), delay);
  } else if (frame.method === 'turn/interrupt') {
    clearTimeout(pendingTurnTimer);
    send({id,result:{}});
    send({method:'turn/completed',params:{threadId:'synthetic-session',turn:{id:'synthetic-turn',items:[],status:'interrupted'}}});
  } else if (id !== undefined) send({id,result:{}});
});
"##;

mod guard_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
    async fn both_coding_backends_record_the_accepted_saved_input() {
        const CHILD: &str = "LUCIDOS_TEST_SAVED_CODING_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let scratch = home.path().join("tmp");
            std::fs::create_dir_all(&scratch).unwrap();
            let output = tokio::time::timeout(
                std::time::Duration::from_secs(120),
                tokio::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "--ignored",
                        "guard_tests::both_coding_backends_record_the_accepted_saved_input",
                        "--nocapture",
                    ])
                    .env(CHILD, "1")
                    .env("HOME", home.path())
                    .env("TMPDIR", &scratch)
                    .env("CLAUDE_CONFIG_DIR", home.path().join(".claude"))
                    .env("CODEX_HOME", home.path().join(".codex"))
                    .env("LUCIDOS_CLI_BIN", stub_cli_path(home.path()))
                    .env("LUCIDOS_CODEX_PROTOCOL", "app-server")
                    .env("GIT_AUTHOR_NAME", "Test User")
                    .env("GIT_AUTHOR_EMAIL", "test@example.com")
                    .env("GIT_COMMITTER_NAME", "Test User")
                    .env("GIT_COMMITTER_EMAIL", "test@example.com")
                    .env("RUST_MIN_STACK", "16777216")
                    .env_remove("LUCIDOS_GATEWAY_DATA")
                    .kill_on_drop(true)
                    .output(),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "the child must execute exactly one test: {}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        }
        install_fake_coding_binaries();
        let (pool, db) = setup_test_db().await;
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(workspace.path().join("data/apps/example")).unwrap();
        std::fs::write(
            workspace.path().join("data/apps/example/index.html"),
            "<p>Synthetic app</p>",
        )
        .unwrap();
        std::fs::write(
            workspace.path().join("data/apps/example/manifest.json"),
            r#"{"name":"Synthetic example","description":"Coding executor fixture"}"#,
        )
        .unwrap();
        let engine = new_coding_test_engine(workspace.path(), &db).await;
        lucidos_engine::engine::git_ops::git_ran_ok(
            &["add", "data/apps/example"],
            workspace.path(),
        )
        .await
        .unwrap();
        lucidos_engine::engine::git_ops::git_ran_ok(
            &["commit", "-m", "test fixture app"],
            workspace.path(),
        )
        .await
        .unwrap();
        let hashes: Vec<String> = [1, 2]
            .into_iter()
            .map(|color| {
                let image = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                    1,
                    1,
                    image::Rgba([color, 0, 0, 255]),
                ));
                let mut bytes = std::io::Cursor::new(Vec::new());
                image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
                core::blobs::write_blob_for_test(workspace.path(), &bytes.into_inner())
                    .unwrap()
                    .hash
            })
            .collect();
        let ordered = vec![hashes[1].clone(), hashes[0].clone(), hashes[1].clone()];
        let expected_images: Vec<String> = ordered
            .iter()
            .map(|hash| {
                core::blobs::read_blob_as_base64(workspace.path(), hash)
                    .unwrap()
                    .0
            })
            .collect();
        for (backend, opted_out) in [("claude-code", false), ("codex", false), ("codex", true)] {
            core::PreferenceStore::set_row_for_test(
                &pool,
                core::prefs::AGENTS_UNSANDBOXED.spec.key,
                if opted_out { "true" } else { "false" },
            )
            .await
            .unwrap();
            let expected_sandbox = if opted_out {
                "owner-opted-out"
            } else {
                match runtime::agent_sandbox::machine().await {
                    runtime::agent_sandbox::Machine::Available => "enforced",
                    runtime::agent_sandbox::Machine::Inherited => "inherited",
                    other => panic!("fake agent requires an available sandbox: {other:?}"),
                }
            };
            let mut prepared = fixture(&pool).await;
            for turn in 0..3 {
                if turn > 0 {
                    let binding: (String, String, Option<String>) = sqlx::query_as(
                        "SELECT state,source,coding_agent FROM thread_summaries WHERE thread_id=$1",
                    )
                    .bind(prepared.request.thread_id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                    assert_eq!(
                        binding,
                        ("active".into(), "coding_agent".into(), Some(backend.into()))
                    );
                }
                let reply = format!("saved-{backend}-{turn}");
                let text = if turn == 2 {
                    String::new()
                } else {
                    format!("Say exactly: \"{reply}\"")
                };
                sqlx::query("UPDATE thread_summaries SET state=$4,compose_text=$2,compose_mode='claude_code',compose_selection=$3,compose_images=$5 WHERE thread_id=$1")
                .bind(prepared.request.thread_id).bind(&text)
                .bind(json!({"scope":{"kind":"app","appId":"example"},"codingAgent":backend}))
                .bind(if turn == 0 { "composing" } else { "active" })
                .bind(json!(ordered))
                .execute(&pool).await.unwrap();
                refresh_snapshot(&pool, &mut prepared).await;
                let receipt = submit_saved_draft_for_test(
                    &engine,
                    prepared.request.clone(),
                    prepared.actor.clone(),
                    prepared.authority.clone(),
                )
                .await
                .unwrap();
                let queued: serde_json::Value =
                    sqlx::query_scalar("SELECT request FROM thread_queue WHERE id=$1")
                        .bind(receipt.queue_entry_id)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                let message_id = Uuid::parse_str(queued["event_id"].as_str().unwrap()).unwrap();
                engine
                    .clone()
                    .execute_thread_queue_entry(ExecutableEntry {
                        id: receipt.queue_entry_id,
                        request: serde_json::from_value(queued).unwrap(),
                    })
                    .await
                    .unwrap();
                tokio::time::timeout(std::time::Duration::from_secs(30), async {
                loop {
                    let finished: bool = sqlx::query_scalar("SELECT count(*) >= $2 FROM events WHERE aggregate_id=$1 AND event_type IN ('ResponseGenerated','ResponseFailed')")
                        .bind(receipt.thread_id.to_string()).bind(i64::from(turn + 1)).fetch_one(&pool).await.unwrap();
                    if finished { break; }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            }).await.expect("fake coding turn must record a durable outcome");
                let recorded: String = sqlx::query_scalar(
                    "SELECT payload->>'sandbox' FROM events WHERE aggregate_id=$1 AND event_type='SessionStarted' ORDER BY sequence DESC LIMIT 1"
                ).bind(receipt.thread_id.to_string()).fetch_one(&pool).await.unwrap();
                assert_eq!(recorded, expected_sandbox);
                let expected_provider = if backend == "codex" {
                    "chatgpt-plan"
                } else {
                    "claude-gateway"
                };
                let billing: Vec<(i64, serde_json::Value)> = sqlx::query_as(
                    "SELECT sequence,payload FROM events WHERE aggregate_id=$1 AND event_type='CodingAgentBillingObserved' ORDER BY sequence",
                ).bind(receipt.thread_id.to_string()).fetch_all(&pool).await.unwrap();
                let (observed_at, observed) = billing
                    .iter()
                    .rev()
                    .find(|(_, payload)| payload["attribution"]["status"] == "known")
                    .expect("effective CLI account is durably observed");
                assert_eq!(observed["attribution"]["provider"], expected_provider);
                assert!(observed["launch_id"].as_str().is_some());
                let captures: Vec<(i64, serde_json::Value)> = sqlx::query_as(
                    "SELECT sequence,payload FROM events WHERE aggregate_id=$1 AND event_type='ContextCaptured' AND payload->>'producer' IN ('claude_code','codex') ORDER BY sequence",
                ).bind(receipt.thread_id.to_string()).fetch_all(&pool).await.unwrap();
                assert_eq!(captures.len(), (turn + 1) as usize);
                let (captured_at, captured) = captures.last().unwrap();
                assert!(observed_at < captured_at);
                assert_eq!(captured["provider"], expected_provider);
                assert_eq!(captured["usage"]["output_tokens"], 3);
                let messages: Vec<(Uuid, serde_json::Value)> = sqlx::query_as("SELECT id,payload FROM events WHERE aggregate_id=$1 AND event_type='MessageReceived' ORDER BY sequence")
                .bind(receipt.thread_id.to_string()).fetch_all(&pool).await.unwrap();
                assert_eq!(
                    messages.len(),
                    (turn + 1) as usize,
                    "{backend}: one record per accepted input"
                );
                let recorded = messages.last().unwrap();
                assert_eq!(recorded.0, message_id);
                assert_eq!(recorded.1["text"], text);
                assert_eq!(recorded.1["origin"]["kind"], "saved_draft");
                assert!(recorded.1["device_id"].is_null());
                assert_eq!(recorded.1["user_image_hashes"], json!(ordered));
                let capture = capture_dir().join(format!("coding-images-{backend}.jsonl"));
                let captures: Vec<serde_json::Value> = std::fs::read_to_string(capture)
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                assert_eq!(captures.len(), (turn + 1) as usize);
                assert_eq!(
                    captures.last().unwrap(),
                    &json!(expected_images),
                    "{backend}: process receives exact ordered bytes, including duplicates"
                );
                let responses: Vec<String> = sqlx::query_scalar("SELECT payload->>'text' FROM events WHERE aggregate_id=$1 AND event_type='ResponseGenerated' ORDER BY sequence")
                .bind(receipt.thread_id.to_string()).fetch_all(&pool).await.unwrap();
                assert_eq!(responses.len(), (turn + 1) as usize);
                for (index, response) in responses.iter().enumerate() {
                    if index < 2 {
                        assert_eq!(response, &format!("saved-{backend}-{index}"));
                    } else {
                        assert!(
                            !response.is_empty(),
                            "image-only input reaches a completed fake turn"
                        );
                    }
                }
                let failures: Vec<serde_json::Value> = sqlx::query_scalar(
                    "SELECT payload FROM events WHERE aggregate_id=$1 AND event_type='ResponseFailed'",
                )
                .bind(receipt.thread_id.to_string())
                .fetch_all(&pool)
                .await
                .unwrap();
                assert!(failures.is_empty(), "{backend}: {failures:?}");
                assert_eq!(
                    submit_saved_draft_for_test(
                        &engine,
                        prepared.request.clone(),
                        prepared.actor.clone(),
                        prepared.authority.clone(),
                    )
                    .await
                    .unwrap(),
                    receipt
                );
                prepared.request.retry_key = Uuid::new_v4();
            }
            std::fs::remove_file(capture_dir().join(format!("coding-images-{backend}.jsonl")))
                .unwrap();
        }
        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    #[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
    async fn both_saved_coding_backends_recover_after_the_accepting_process_exits() {
        const STAGE: &str = "LUCIDOS_TEST_SAVED_CODING_RECOVERY_STAGE";
        let Ok(stage) = std::env::var(STAGE) else {
            let (pool, db) = setup_test_db().await;
            let home = tempfile::tempdir().unwrap();
            let workspace = tempfile::tempdir().unwrap();
            for stage in ["accept", "recover"] {
                let output = tokio::time::timeout(std::time::Duration::from_secs(120),
                    tokio::process::Command::new(std::env::current_exe().unwrap())
                        .args([
                            "--exact",
                            "--ignored",
                            "guard_tests::both_saved_coding_backends_recover_after_the_accepting_process_exits",
                            "--nocapture",
                        ])
                        .env(STAGE, stage)
                        .env("LUCIDOS_TEST_CODING_DB", &db)
                        .env("LUCIDOS_TEST_CODING_WORKSPACE", workspace.path())
                        .env("HOME", home.path())
                        .env("CLAUDE_CONFIG_DIR", home.path().join(".claude"))
                        .env("CODEX_HOME", home.path().join(".codex"))
                        .env("LUCIDOS_CLI_BIN", stub_cli_path(home.path()))
                    .env("LUCIDOS_CODEX_PROTOCOL", "app-server")
                        .env("GIT_AUTHOR_NAME", "Test User").env("GIT_AUTHOR_EMAIL", "test@example.com")
                        .env("GIT_COMMITTER_NAME", "Test User").env("GIT_COMMITTER_EMAIL", "test@example.com")
                        .env("RUST_MIN_STACK", "16777216")
                        .env_remove("LUCIDOS_GATEWAY_DATA")
                        .kill_on_drop(true).output(),
                ).await.unwrap().unwrap();
                assert!(
                    output.status.success(),
                    "{stage}: {}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(
                    String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                    "{stage}: the child must execute exactly one test: {}",
                    String::from_utf8_lossy(&output.stdout)
                );
            }
            pool.close().await;
            teardown_test_db(&db).await;
            return;
        };
        let workspace =
            std::path::PathBuf::from(std::env::var_os("LUCIDOS_TEST_CODING_WORKSPACE").unwrap());
        let db = std::env::var("LUCIDOS_TEST_CODING_DB").unwrap();
        if stage == "accept" {
            install_fake_coding_binaries();
            std::fs::create_dir_all(workspace.join("data/apps/example")).unwrap();
            std::fs::write(
                workspace.join("data/apps/example/manifest.json"),
                r#"{"name":"Synthetic recovery app"}"#,
            )
            .unwrap();
            std::fs::write(
                workspace.join("data/apps/example/index.html"),
                "<p>Synthetic recovery</p>",
            )
            .unwrap();
        }
        let engine = new_coding_test_engine(&workspace, &db).await;
        let pool = engine.pool();
        let cases_path = workspace.join(".lucidos/coding-recovery.json");
        if stage == "accept" {
            lucidos_engine::engine::git_ops::git_ran_ok(&["add", "data/apps/example"], &workspace)
                .await
                .unwrap();
            lucidos_engine::engine::git_ops::git_ran_ok(
                &["commit", "-m", "test recovery fixture app"],
                &workspace,
            )
            .await
            .unwrap();
            let mut policy = engine.thread_queue.policy().await;
            policy.max_concurrent_coding_agent = 0;
            engine.thread_queue.set_policy(policy, None).await.unwrap();
            let mut cases = Vec::new();
            for backend in ["claude-code", "codex"] {
                let mut prepared = fixture(pool).await;
                let text = format!("Say exactly: \"recovered-{backend}\"");
                sqlx::query("UPDATE thread_summaries SET state='composing',compose_text=$2,compose_mode='claude_code',compose_selection=$3 WHERE thread_id=$1")
                    .bind(prepared.request.thread_id).bind(&text)
                    .bind(json!({"scope":{"kind":"app","appId":"example"},"codingAgent":backend}))
                    .execute(pool).await.unwrap();
                refresh_snapshot(pool, &mut prepared).await;
                let receipt = submit_saved_draft_for_test(
                    &engine,
                    prepared.request.clone(),
                    prepared.actor.clone(),
                    prepared.authority.clone(),
                )
                .await
                .unwrap();
                let queued: serde_json::Value =
                    sqlx::query_scalar("SELECT request FROM thread_queue WHERE id=$1")
                        .bind(receipt.queue_entry_id)
                        .fetch_one(pool)
                        .await
                        .unwrap();
                cases.push(json!({"backend":backend,"request":prepared.request,"actor":prepared.actor,"authority":prepared.authority,"receipt":receipt,"message_id":queued["event_id"],"text":text}));
            }
            let messages: i64 = sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type='MessageReceived' AND payload->'origin'->>'kind'='saved_draft'").fetch_one(pool).await.unwrap();
            assert_eq!(
                messages, 0,
                "accepting process exits before recording or dispatch"
            );
            std::fs::write(cases_path, serde_json::to_vec(&cases).unwrap()).unwrap();
            return;
        }
        assert_eq!(stage, "recover");
        let cases: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(cases_path).unwrap()).unwrap();
        engine.thread_queue.begin_boot_recovery();
        engine.thread_queue.recover_persisted_entries().await;
        let mut policy = engine.thread_queue.policy().await;
        policy.max_concurrent_coding_agent = 2;
        engine.thread_queue.set_policy(policy, None).await.unwrap();
        engine.thread_queue.start_draining();
        tokio::time::timeout(std::time::Duration::from_secs(40), async {
            loop {
                let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_queue")
                    .fetch_one(pool)
                    .await
                    .unwrap();
                if pending == 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("fresh process drains both accepted coding inputs");
        for case in cases {
            let receipt: DraftSubmissionReceipt =
                serde_json::from_value(case["receipt"].clone()).unwrap();
            let message: serde_json::Value =
                sqlx::query_scalar("SELECT payload FROM events WHERE id=$1")
                    .bind(Uuid::parse_str(case["message_id"].as_str().unwrap()).unwrap())
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(message["text"], case["text"]);
            assert_eq!(message["origin"]["kind"], "saved_draft");
            let responses: Vec<Option<String>> = sqlx::query_scalar("SELECT payload->>'text' FROM events WHERE aggregate_id=$1 AND event_type='ResponseGenerated'")
                .bind(receipt.thread_id.to_string()).fetch_all(pool).await.unwrap();
            assert_eq!(
                responses,
                vec![Some(format!(
                    "recovered-{}",
                    case["backend"].as_str().unwrap()
                ))]
            );
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM events WHERE aggregate_id=$1 AND event_type='MessageReceived'",
            )
            .bind(receipt.thread_id.to_string())
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(count, 1);
            sqlx::query("UPDATE thread_summaries SET compose_text='newer after recovery',compose_epoch=compose_epoch+1 WHERE thread_id=$1").bind(receipt.thread_id).execute(pool).await.unwrap();
            let replay = submit_saved_draft_for_test(
                &engine,
                serde_json::from_value(case["request"].clone()).unwrap(),
                serde_json::from_value(case["actor"].clone()).unwrap(),
                serde_json::from_value(case["authority"].clone()).unwrap(),
            )
            .await
            .unwrap();
            assert_eq!(replay, receipt);
            let draft: String =
                sqlx::query_scalar("SELECT compose_text FROM thread_summaries WHERE thread_id=$1")
                    .bind(receipt.thread_id)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(draft, "newer after recovery");
        }
    }

    #[tokio::test]
    #[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
    async fn saved_coding_followups_preserve_live_backend_routing_and_identity() {
        const CHILD: &str = "LUCIDOS_TEST_SAVED_CODING_LIVE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let output = tokio::time::timeout(std::time::Duration::from_secs(120),
                tokio::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "--ignored",
                        "guard_tests::saved_coding_followups_preserve_live_backend_routing_and_identity",
                        "--nocapture",
                    ])
                    .env(CHILD, "1").env("HOME", home.path())
                    .env("CLAUDE_CONFIG_DIR", home.path().join(".claude")).env("CODEX_HOME", home.path().join(".codex"))
                    .env("LUCIDOS_CLI_BIN", stub_cli_path(home.path()))
                    .env("LUCIDOS_CODEX_PROTOCOL", "app-server")
                    .env("GIT_AUTHOR_NAME", "Test User").env("GIT_AUTHOR_EMAIL", "test@example.com")
                    .env("GIT_COMMITTER_NAME", "Test User").env("GIT_COMMITTER_EMAIL", "test@example.com")
                    .env("RUST_MIN_STACK", "16777216").env_remove("LUCIDOS_GATEWAY_DATA")
                    .kill_on_drop(true).output(),
            ).await.unwrap().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "the child must execute exactly one test: {}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        }
        install_fake_coding_binaries();
        let (pool, db) = setup_test_db().await;
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(workspace.path().join("data/apps/example")).unwrap();
        std::fs::write(
            workspace.path().join("data/apps/example/manifest.json"),
            r#"{"name":"Synthetic live app"}"#,
        )
        .unwrap();
        std::fs::write(
            workspace.path().join("data/apps/example/index.html"),
            "<p>Synthetic live input</p>",
        )
        .unwrap();
        let engine = new_coding_test_engine(workspace.path(), &db).await;
        lucidos_engine::engine::git_ops::git_ran_ok(
            &["add", "data/apps/example"],
            workspace.path(),
        )
        .await
        .unwrap();
        lucidos_engine::engine::git_ops::git_ran_ok(
            &["commit", "-m", "test live fixture app"],
            workspace.path(),
        )
        .await
        .unwrap();
        let edited = workspace.path().join("data/artifacts/edited.md");
        let kept_edits = || {
            let log = std::process::Command::new("git")
                .args(["log", "--format=%s", "--", "data/artifacts/edited.md"])
                .current_dir(workspace.path())
                .output()
                .unwrap();
            let log = String::from_utf8(log.stdout).unwrap();
            log.matches("before a command runs").count()
        };
        for (round, backend) in ["claude-code", "codex"].into_iter().enumerate() {
            let mut prepared = fixture(&pool).await;
            std::fs::write(&edited, format!("an edit before the first {backend} turn")).unwrap();
            let old_text = format!("Take 60 seconds. Say exactly: \"old-{backend}\"");
            sqlx::query("UPDATE thread_summaries SET state='composing',compose_text=$2,compose_mode='claude_code',compose_selection=$3 WHERE thread_id=$1")
                .bind(prepared.request.thread_id).bind(old_text).bind(json!({"scope":{"kind":"app","appId":"example"},"codingAgent":backend})).execute(&pool).await.unwrap();
            refresh_snapshot(&pool, &mut prepared).await;
            let first = submit_saved_draft_for_test(
                &engine,
                prepared.request.clone(),
                prepared.actor.clone(),
                prepared.authority.clone(),
            )
            .await
            .unwrap();
            let queued: serde_json::Value =
                sqlx::query_scalar("SELECT request FROM thread_queue WHERE id=$1")
                    .bind(first.queue_entry_id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let old_id = Uuid::parse_str(queued["event_id"].as_str().unwrap()).unwrap();
            let old_engine = engine.clone();
            let old = tokio::spawn(async move {
                old_engine
                    .execute_thread_queue_entry(ExecutableEntry {
                        id: first.queue_entry_id,
                        request: serde_json::from_value(queued).unwrap(),
                    })
                    .await
            });
            tokio::time::timeout(std::time::Duration::from_secs(15), async {
                loop {
                    let read: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM events WHERE aggregate_id=$1 AND event_type='CodingAgentInputRead' AND payload->>'input_event_id'=$2)")
                        .bind(prepared.request.thread_id.to_string()).bind(old_id.to_string()).fetch_one(&pool).await.unwrap();
                    if read { break; }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            }).await.expect("fake coding process reads the first input before the redirect");
            assert_eq!(kept_edits(), round * 2 + 1, "{backend} first turn");
            std::fs::write(&edited, format!("an edit before the next {backend} turn")).unwrap();
            let text = format!("Say exactly: \"new-{backend}\"");
            sqlx::query("UPDATE thread_summaries SET compose_text=$2,compose_mode='claude_code',compose_selection=$3 WHERE thread_id=$1")
                .bind(prepared.request.thread_id).bind(&text).bind(json!({"scope":{"kind":"app","appId":"example"},"codingAgent":backend})).execute(&pool).await.unwrap();
            prepared.request.retry_key = Uuid::new_v4();
            refresh_snapshot(&pool, &mut prepared).await;
            let next = submit_saved_draft_for_test(
                &engine,
                prepared.request,
                prepared.actor,
                prepared.authority,
            )
            .await
            .unwrap();
            let queued: serde_json::Value =
                sqlx::query_scalar("SELECT request FROM thread_queue WHERE id=$1")
                    .bind(next.queue_entry_id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let next_id = Uuid::parse_str(queued["event_id"].as_str().unwrap()).unwrap();
            tokio::time::timeout(
                std::time::Duration::from_secs(30),
                engine.clone().execute_thread_queue_entry(ExecutableEntry {
                    id: next.queue_entry_id,
                    request: serde_json::from_value(queued).unwrap(),
                }),
            )
            .await
            .expect("saved follow-up interrupts the held coding turn")
            .unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(10), old)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let terminal: (i64, String) = sqlx::query_as("SELECT sequence,event_type FROM events WHERE aggregate_id=$1 AND event_type IN ('ResponseCanceled','ResponseGenerated','ResponseFailed') AND payload->>'request_event_id'=$2 ORDER BY sequence LIMIT 1")
                .bind(next.thread_id.to_string()).bind(old_id.to_string()).fetch_one(&pool).await.unwrap();
            assert_eq!(
                terminal.1,
                if backend == "codex" {
                    "ResponseCanceled"
                } else {
                    "ResponseGenerated"
                }
            );
            let recorded: (i64, serde_json::Value) =
                sqlx::query_as("SELECT sequence,payload FROM events WHERE id=$1")
                    .bind(next_id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            if backend == "codex" {
                assert!(
                    terminal.0 < recorded.0,
                    "Codex redirect records the old terminal before the new message"
                );
            } else {
                assert!(
                    recorded.0 < terminal.0,
                    "Claude Code forwards the accepted input while the old turn is live"
                );
            }
            assert_eq!(kept_edits(), round * 2 + 2, "{backend} next turn");
            assert_eq!(recorded.1["text"], text);
            assert_eq!(recorded.1["origin"]["kind"], "saved_draft");
            let replies: Vec<(i64, String)> = sqlx::query_as("SELECT sequence,payload->>'text' FROM events WHERE aggregate_id=$1 AND event_type='ResponseGenerated' ORDER BY sequence")
                .bind(next.thread_id.to_string()).fetch_all(&pool).await.unwrap();
            let expected = if backend == "claude-code" {
                vec![format!("old-{backend}"), format!("new-{backend}")]
            } else {
                vec![format!("new-{backend}")]
            };
            assert_eq!(
                replies
                    .iter()
                    .map(|(_, text)| text.clone())
                    .collect::<Vec<_>>(),
                expected
            );
            assert!(replies.last().unwrap().0 > recorded.0);
            let reads: i64 = sqlx::query_scalar("SELECT count(*) FROM events WHERE aggregate_id=$1 AND event_type='CodingAgentInputRead' AND payload->>'input_event_id'=$2")
                .bind(next.thread_id.to_string()).bind(next_id.to_string()).fetch_one(&pool).await.unwrap();
            assert_eq!(
                reads, 1,
                "the process reads the accepted follow-up identity exactly once"
            );
            let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM events WHERE aggregate_id=$1 AND event_type='MessageReceived' ORDER BY sequence").bind(next.thread_id.to_string()).fetch_all(&pool).await.unwrap();
            assert_eq!(ids, vec![old_id, next_id]);
        }
        pool.close().await;
        teardown_test_db(&db).await;
    }

    fn install_fake_coding_binaries() {
        use std::os::unix::fs::PermissionsExt;
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        std::fs::create_dir_all(capture_dir()).unwrap();
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(stub_cli_path(&home), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(stub_cli_path(&home), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let claude = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../lucidos-app/e2e/fake-claude-code/claude.mjs"
        ));
        let claude = claude.replace(
            "models: MODELS, commands: []",
            "models: MODELS, commands: [], account: { apiProvider: 'gateway' }",
        );
        let capture = r#"import { appendFileSync } from 'node:fs';
let capturedInput = '';
let observedFollowup = false;
if (!process.argv.includes('--version')) process.stdin.on('data', chunk => {
  capturedInput += chunk.toString();
  let end;
  while ((end = capturedInput.indexOf('\n')) >= 0) {
    const line = capturedInput.slice(0, end); capturedInput = capturedInput.slice(end + 1);
    const frame = JSON.parse(line);
    if (frame.type === 'user' && JSON.stringify(frame.message).includes('new-claude-code')) observedFollowup = true;
    if (frame.type === 'user' && Array.isArray(frame.message?.content)) {
      const images = frame.message.content.filter(item => item.type === 'image').map(item => item.source.data);
      if (images.length) appendFileSync(process.env.HOME + '/.cache/coding-images-claude-code.jsonl', JSON.stringify(images) + '\n');
    }
  }
});
"#;
        let claude = claude.replace(
            "export const FAKE_VERSION",
            &(capture.to_string() + "export const FAKE_VERSION"),
        );
        let claude = claude.replace(
            "const timer = setTimeout(() => done(false), delayMs);",
            "const timer = delayMs === 60000 ? setInterval(() => { if (observedFollowup) { clearInterval(timer); done(false); } }, 20) : setTimeout(() => done(false), delayMs);",
        );
        std::fs::write(bin.join("fake-claude.mjs"), claude).unwrap();
        std::os::unix::fs::symlink(bin.join("fake-claude.mjs"), bin.join("claude")).unwrap();
        std::fs::write(bin.join("codex"), FAKE_CODEX).unwrap();
        for name in ["claude", "codex"] {
            std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
    }
}
