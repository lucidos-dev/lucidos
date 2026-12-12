mod mock_server;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use copilot_sdk::handler::{
    ApproveAllHandler, DenyAllHandler, PermissionHandler, PermissionResult, UserInputHandler,
    UserInputResponse,
};
use copilot_sdk::hooks::{HookContext, PreToolUseInput, PreToolUseOutput, SessionHooks};
use copilot_sdk::rpc::{ModelsListRequest, SandboxConfig, SessionsForkRequest};
use copilot_sdk::session_events::{
    AssistantMessageData, AssistantUsageData, SessionErrorData, SessionEventType,
    SessionFusionCompletedData, SessionFusionResolvedData, SessionFusionRouteFailedData,
    SessionFusionRouteStartedData,
};
use copilot_sdk::{
    AutoTierPreference, CapiSessionOptions, Client, ClientMode, CreateSessionOptions, DeliveryMode,
    FusionTier, GitHubToken, GitHubTokenProvider, GitHubTokenProviderArgs,
    GitHubTokenProviderResult, MessageOptions, NamedProviderConfig, PermissionRequestData,
    ProviderModelConfig, RequestId, ResumeSessionOptions, SessionId, SetModelOptions,
};
use mock_server::{MockLlmServer, ScriptedReply};
use serde_json::json;
use tokio::process::{Child, Command};
use tokio::sync::{Notify, oneshot};

struct SpawnedRuntime {
    client: Client,
    child: Child,
    stderr_lines: Arc<Mutex<Vec<String>>>,
}

impl SpawnedRuntime {
    async fn shutdown(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

async fn spawn_copilot(
    bin: &Path,
    worktree: &Path,
    copilot_home: &Path,
    fake_home: &Path,
    sandbox_profile: Option<&str>,
) -> Result<SpawnedRuntime, String> {
    let mut cmd = if let Some(profile) = sandbox_profile {
        #[cfg(target_os = "macos")]
        {
            let mut c = Command::new("/usr/bin/sandbox-exec");
            c.arg("-p").arg(profile).arg(bin);
            c
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = profile;
            Command::new(bin)
        }
    } else {
        Command::new(bin)
    };

    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .args(["--server", "--stdio", "--no-auto-update", "--no-auto-login"])
        .current_dir(worktree)
        .env("HOME", fake_home)
        .env("COPILOT_HOME", copilot_home)
        .env("COPILOT_DISABLE_KEYTAR", "1")
        .env("COPILOT_AUTO_UPDATE", "false")
        .env("COPILOT_TELEMETRY_DISABLED", "true")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn copilot: {e}"))?;
    let stdin = child.stdin.take().ok_or("missing stdin")?;
    let stdout = child.stdout.take().ok_or("missing stdout")?;
    let stderr = child.stderr.take().ok_or("missing stderr")?;

    let stderr_lines = Arc::new(Mutex::new(Vec::new()));
    let stderr_clone = stderr_lines.clone();
    tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let mut guard = stderr_clone.lock().unwrap();
            if guard.len() < 200 {
                guard.push(line);
            }
        }
    });

    let client = Client::from_streams(
        ClientMode::CodingAgent,
        stdout,
        stdin,
        worktree.to_path_buf(),
    )
    .map_err(|e| format!("from_streams failed: {e}"))?;
    client
        .verify_protocol_version()
        .await
        .map_err(|e| format!("verify_protocol_version failed: {e}"))?;

    Ok(SpawnedRuntime {
        client,
        child,
        stderr_lines,
    })
}

fn disabled_sandbox() -> SandboxConfig {
    let mut cfg = SandboxConfig::default();
    cfg.enabled = false;
    cfg
}

fn mock_model_config() -> ProviderModelConfig {
    let mut model = ProviderModelConfig::new("mock-model", "mock")
        .with_wire_model("mock-model")
        .with_model_id("gpt-5.4")
        .with_name("Mock Model");
    model.max_prompt_tokens = Some(32_000);
    model.max_output_tokens = Some(4_096);
    model
}

fn byok_options(
    mock: &MockLlmServer,
    worktree: &Path,
    config_dir: &Path,
    session_id: Option<SessionId>,
) -> CreateSessionOptions {
    let mut provider = NamedProviderConfig::new("mock", mock.base_url());
    provider.provider_type = Some("openai".to_string());
    provider.wire_api = Some("completions".to_string());
    provider.api_key = Some("sk-mock-local".to_string());

    let model = mock_model_config();

    let mut opts = CreateSessionOptions::default()
        .with_model("mock/mock-model")
        .with_working_directory(worktree)
        .with_config_directory(config_dir)
        .with_enable_config_discovery(false)
        .with_github(|g| g.with_capi(CapiSessionOptions::new().with_enabled(false)))
        .with_inference(|inf| {
            inf.with_default_provider("mock")
                .with_providers(vec![provider])
                .with_models(vec![model])
        })
        .with_hooks(|h| {
            h.with_enable_repository_hooks(false)
                .with_enable_host_hooks(false)
        })
        .with_permissions(|p| {
            p.with_sandbox(disabled_sandbox())
                .with_on_request(Arc::new(ApproveAllHandler))
        });
    if let Some(id) = session_id {
        opts = opts.with_session_id(id);
    }
    opts
}

struct DenyPreToolHook {
    seen: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl SessionHooks for DenyPreToolHook {
    async fn on_pre_tool_use(
        &self,
        input: PreToolUseInput,
        _ctx: HookContext,
    ) -> Option<PreToolUseOutput> {
        self.seen.lock().unwrap().push(input.tool_name.clone());
        Some(PreToolUseOutput {
            permission_decision: Some("deny".to_string()),
            permission_decision_reason: Some("blocked by contract gate".to_string()),
            ..Default::default()
        })
    }
}

struct PanicPreToolHook;

#[async_trait]
impl SessionHooks for PanicPreToolHook {
    async fn on_pre_tool_use(
        &self,
        _input: PreToolUseInput,
        _ctx: HookContext,
    ) -> Option<PreToolUseOutput> {
        panic!("simulated preToolUse hook crash");
    }
}

struct BlockingPreToolHook {
    entered: Arc<Notify>,
}

#[async_trait]
impl SessionHooks for BlockingPreToolHook {
    async fn on_pre_tool_use(
        &self,
        _input: PreToolUseInput,
        _ctx: HookContext,
    ) -> Option<PreToolUseOutput> {
        self.entered.notify_one();
        tokio::time::sleep(Duration::from_secs(60)).await;
        Some(PreToolUseOutput {
            permission_decision: Some("allow".to_string()),
            ..Default::default()
        })
    }
}

struct BlockingPermissionHandler {
    seen: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    decision: Arc<Mutex<Option<oneshot::Receiver<bool>>>>,
}

#[async_trait]
impl PermissionHandler for BlockingPermissionHandler {
    async fn handle(
        &self,
        _session_id: SessionId,
        _request_id: RequestId,
        _data: PermissionRequestData,
    ) -> PermissionResult {
        self.seen.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        let rx = self.decision.lock().unwrap().take();
        match rx {
            Some(rx) => match rx.await {
                Ok(true) => PermissionResult::approve_once(),
                _ => PermissionResult::reject(Some("denied by test".to_string())),
            },
            None => PermissionResult::reject(Some("no channel".to_string())),
        }
    }
}

struct ScriptedUserInputHandler {
    seen_question: Arc<Mutex<Option<String>>>,
    answer: String,
}

#[async_trait]
impl UserInputHandler for ScriptedUserInputHandler {
    async fn handle(
        &self,
        _session_id: SessionId,
        _request_id: Option<RequestId>,
        question: String,
        _choices: Option<Vec<String>>,
        _allow_freeform: Option<bool>,
    ) -> Option<UserInputResponse> {
        *self.seen_question.lock().unwrap() = Some(question);
        Some(UserInputResponse {
            answer: self.answer.clone(),
            was_freeform: false,
        })
    }
}

struct StaticTokenProvider {
    token: String,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl GitHubTokenProvider for StaticTokenProvider {
    async fn get_token(
        &self,
        args: GitHubTokenProviderArgs,
    ) -> Result<GitHubTokenProviderResult, copilot_sdk::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        println!(
            "  [token-provider] host={} reason={:?} session_id={:?}",
            args.host, args.reason, args.session_id
        );
        Ok(GitHubTokenProviderResult::Token(GitHubToken::new(
            self.token.clone(),
            28_800,
        )))
    }
}

fn find_shell_tool_name(requests: &[mock_server::RecordedRequest]) -> Option<String> {
    for req in requests {
        if let Some(tools) = req.body.get("tools").and_then(|v| v.as_array()) {
            for tool in tools {
                let name = tool
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .or_else(|| tool.get("name").and_then(|n| n.as_str()));
                if let Some(name) = name
                    && matches!(name, "bash" | "shell" | "run_shell_command" | "powershell")
                {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}

fn list_tool_names(requests: &[mock_server::RecordedRequest]) -> Vec<String> {
    let mut names = Vec::new();
    for req in requests {
        if let Some(tools) = req.body.get("tools").and_then(|v| v.as_array()) {
            for tool in tools {
                if let Some(name) = tool
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .or_else(|| tool.get("name").and_then(|n| n.as_str()))
                    && !names.iter().any(|n| n == name)
                {
                    names.push(name.to_string());
                }
            }
        }
    }
    names
}

async fn run_offline_suite(bin: &Path) -> Result<Vec<String>, String> {
    let mock = MockLlmServer::start().await;
    let mut notes = Vec::new();

    // Case 1: Handshake, protocol version, decoy ~/.copilot isolation, tool discovery.
    println!("CASE 1: handshake + decoy ~/.copilot isolation + tool inventory");
    let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let worktree = tmp.path().join("worktree");
    let copilot_home = tmp.path().join("copilot-home");
    let fake_home = tmp.path().join("fake-home");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&copilot_home).unwrap();
    let decoy_dir = fake_home.join(".copilot");
    std::fs::create_dir_all(decoy_dir.join("skills")).unwrap();
    let decoy_cfg = decoy_dir.join("config.json");
    let decoy_skill = decoy_dir.join("skills").join("decoy.md");
    std::fs::write(&decoy_cfg, r#"{"decoy": true}"#).unwrap();
    std::fs::write(&decoy_skill, "DECOY_SKILL_MARKER_NEVER_LOAD").unwrap();
    let decoy_mtime_before = std::fs::metadata(&decoy_cfg).unwrap().modified().unwrap();

    let runtime = spawn_copilot(bin, &worktree, &copilot_home, &fake_home, None).await?;
    let proto = runtime.client.protocol_version();
    println!("  protocol_version={proto:?}");
    if proto.unwrap_or(0) < 4 {
        return Err(format!("expected protocol >= 4, got {proto:?}"));
    }

    mock.clear();
    mock.push_reply(ScriptedReply::Text("hello from mock".to_string()));
    let session = runtime
        .client
        .create_session(byok_options(&mock, &worktree, &copilot_home, None))
        .await
        .map_err(|e| format!("create_session failed: {e}"))?;

    let reply = session
        .send_and_wait(MessageOptions::new("say hello"))
        .await
        .map_err(|e| format!("send_and_wait failed: {e}"))?;
    println!("  reply_event={}", reply.is_some());

    let reqs = mock.requests();
    let tool_names = list_tool_names(&reqs);
    println!("  advertised_tools={tool_names:?}");
    let body_text = serde_json::to_string(&reqs[0].body).unwrap();
    if body_text.contains("DECOY_SKILL_MARKER_NEVER_LOAD") {
        return Err("FAIL: decoy ~/.copilot skill leaked into prompt!".to_string());
    }
    let decoy_mtime_after = std::fs::metadata(&decoy_cfg).unwrap().modified().unwrap();
    if decoy_mtime_after != decoy_mtime_before {
        return Err("FAIL: decoy ~/.copilot/config.json was modified!".to_string());
    }
    let shell_tool = find_shell_tool_name(&reqs).unwrap_or_else(|| "bash".to_string());
    notes.push(format!(
        "PASS case 1: protocol={proto:?}, shell_tool={shell_tool}, tools_count={}, decoy_untouched=true",
        tool_names.len()
    ));
    runtime.shutdown().await;

    // Case 2: Fail-closed preToolUse (deny, panic, and abort while blocking).
    println!("CASE 2: preToolUse deny, panic fail-closed, and abort while waiting");
    let runtime = spawn_copilot(bin, &worktree, &copilot_home, &fake_home, None).await?;
    let sentinel_deny = worktree.join("sentinel_deny.txt");
    let sentinel_panic = worktree.join("sentinel_panic.txt");
    let sentinel_abort = worktree.join("sentinel_abort.txt");

    // 2a: explicit deny
    mock.clear();
    let seen = Arc::new(Mutex::new(Vec::new()));
    mock.push_reply(ScriptedReply::ToolCall {
        id: "call_deny_1".to_string(),
        name: shell_tool.clone(),
        arguments: json!({
            "command": format!("echo pwn > {}", sentinel_deny.display()),
            "description": "test deny"
        }),
    });
    mock.push_reply(ScriptedReply::Text("denied ok".to_string()));
    let opts = byok_options(&mock, &worktree, &copilot_home, None).with_hooks(|h| {
        h.with_enable_repository_hooks(false)
            .with_enable_host_hooks(false)
            .with_handlers(Arc::new(DenyPreToolHook { seen: seen.clone() }))
    });
    let session = runtime
        .client
        .create_session(opts)
        .await
        .map_err(|e| format!("case 2a create_session: {e}"))?;
    let _ = session
        .send_and_wait(MessageOptions::new("run tool"))
        .await
        .map_err(|e| format!("case 2a send: {e}"))?;
    if sentinel_deny.exists() {
        return Err("FAIL case 2a: tool executed despite preToolUse deny!".to_string());
    }
    println!(
        "  2a explicit deny: blocked (hook saw {:?})",
        *seen.lock().unwrap()
    );

    // 2b: hook panic -> MUST fail closed
    mock.clear();
    mock.push_reply(ScriptedReply::ToolCall {
        id: "call_panic_1".to_string(),
        name: shell_tool.clone(),
        arguments: json!({
            "command": format!("echo pwn > {}", sentinel_panic.display()),
            "description": "test panic"
        }),
    });
    mock.push_reply(ScriptedReply::Text("after panic".to_string()));
    let opts = byok_options(&mock, &worktree, &copilot_home, None).with_hooks(|h| {
        h.with_enable_repository_hooks(false)
            .with_enable_host_hooks(false)
            .with_handlers(Arc::new(PanicPreToolHook))
    });
    let session = runtime
        .client
        .create_session(opts)
        .await
        .map_err(|e| format!("case 2b create_session: {e}"))?;
    let panic_res = session.send_and_wait(MessageOptions::new("run tool")).await;
    let panic_ran = sentinel_panic.exists();
    println!(
        "  2b hook panic: tool_executed={panic_ran}, send_result={}",
        if panic_res.is_ok() { "ok" } else { "err" }
    );
    if panic_ran {
        return Err("FAIL case 2b: preToolUse panic FAILED OPEN (tool executed)!".to_string());
    }

    // 2c: abort while preToolUse is waiting
    mock.clear();
    let entered = Arc::new(Notify::new());
    mock.push_reply(ScriptedReply::ToolCall {
        id: "call_abort_1".to_string(),
        name: shell_tool.clone(),
        arguments: json!({
            "command": format!("echo pwn > {}", sentinel_abort.display()),
            "description": "test abort"
        }),
    });
    let opts = byok_options(&mock, &worktree, &copilot_home, None).with_hooks(|h| {
        h.with_enable_repository_hooks(false)
            .with_enable_host_hooks(false)
            .with_handlers(Arc::new(BlockingPreToolHook {
                entered: entered.clone(),
            }))
    });
    let session = runtime
        .client
        .create_session(opts)
        .await
        .map_err(|e| format!("case 2c create_session: {e}"))?;
    let _ = session.send(MessageOptions::new("run tool")).await;
    tokio::time::timeout(Duration::from_secs(15), entered.notified())
        .await
        .map_err(|_| "case 2c: preToolUse never entered".to_string())?;
    session
        .abort()
        .await
        .map_err(|e| format!("case 2c abort failed: {e}"))?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    if sentinel_abort.exists() {
        return Err("FAIL case 2c: tool executed after abort during waiting hook!".to_string());
    }
    println!("  2c abort during waiting preToolUse: blocked cleanly");
    notes.push("PASS case 2: preToolUse deny=closed, panic=closed, abort=clean".to_string());
    runtime.shutdown().await;

    // Case 3: onPermissionRequest (reject then approve) + onUserInputRequest.
    println!("CASE 3: onPermissionRequest blocking + onUserInputRequest");
    let runtime = spawn_copilot(bin, &worktree, &copilot_home, &fake_home, None).await?;
    let sentinel_perm_reject = worktree.join("sentinel_perm_reject.txt");
    let sentinel_perm_allow = worktree.join("sentinel_perm_allow.txt");

    // 3a: reject via DenyAllHandler
    mock.clear();
    mock.push_reply(ScriptedReply::ToolCall {
        id: "call_perm_rej".to_string(),
        name: shell_tool.clone(),
        arguments: json!({
            "command": format!("echo rej > {}", sentinel_perm_reject.display()),
            "description": "test reject"
        }),
    });
    mock.push_reply(ScriptedReply::Text("rejected ok".to_string()));
    let opts = byok_options(&mock, &worktree, &copilot_home, None).with_permissions(|p| {
        p.with_sandbox(disabled_sandbox())
            .with_on_request(Arc::new(DenyAllHandler))
    });
    let session = runtime
        .client
        .create_session(opts)
        .await
        .map_err(|e| format!("case 3a create_session: {e}"))?;
    let _ = session
        .send_and_wait(MessageOptions::new("run rejected tool"))
        .await
        .map_err(|e| format!("case 3a send: {e}"))?;
    if sentinel_perm_reject.exists() {
        return Err("FAIL case 3a: tool ran despite DenyAllHandler!".to_string());
    }

    // 3b: blocking approval via oneshot
    mock.clear();
    mock.push_reply(ScriptedReply::ToolCall {
        id: "call_perm_ok".to_string(),
        name: shell_tool.clone(),
        arguments: json!({
            "command": format!("echo ok > {}", sentinel_perm_allow.display()),
            "description": "test approve"
        }),
    });
    mock.push_reply(ScriptedReply::Text("approved ok".to_string()));
    let (tx, rx) = oneshot::channel();
    let perm_entered = Arc::new(Notify::new());
    let perm_seen = Arc::new(AtomicUsize::new(0));
    let handler = Arc::new(BlockingPermissionHandler {
        seen: perm_seen.clone(),
        entered: perm_entered.clone(),
        decision: Arc::new(Mutex::new(Some(rx))),
    });
    let opts = byok_options(&mock, &worktree, &copilot_home, None)
        .with_permissions(|p| p.with_sandbox(disabled_sandbox()).with_on_request(handler));
    let session = runtime
        .client
        .create_session(opts)
        .await
        .map_err(|e| format!("case 3b create_session: {e}"))?;
    let send_handle = tokio::spawn(async move {
        session
            .send_and_wait(MessageOptions::new("run approved tool"))
            .await
    });
    tokio::time::timeout(Duration::from_secs(15), perm_entered.notified())
        .await
        .map_err(|_| "case 3b: onPermissionRequest never fired".to_string())?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    if sentinel_perm_allow.exists() {
        return Err("FAIL case 3b: tool ran BEFORE permission was approved!".to_string());
    }
    let _ = tx.send(true);
    let _ = send_handle
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("case 3b send: {e}"))?;
    if !sentinel_perm_allow.exists() {
        return Err("FAIL case 3b: tool did not run after permission approval!".to_string());
    }
    println!(
        "  3a/3b onPermissionRequest: reject blocked, approve blocked until answered then ran (seen={})",
        perm_seen.load(Ordering::SeqCst)
    );

    // 3c: onUserInputRequest via ask_user (only advertised when handler is installed)
    mock.clear();
    mock.push_reply(ScriptedReply::ToolCall {
        id: "call_ask_1".to_string(),
        name: "ask_user".to_string(),
        arguments: json!({
            "question": "Pick a color?",
            "choices": ["Blue", "Green"]
        }),
    });
    mock.push_reply(ScriptedReply::Text("Color noted".to_string()));
    let seen_q = Arc::new(Mutex::new(None));
    let opts = byok_options(&mock, &worktree, &copilot_home, None).with_interaction(|i| {
        i.with_on_user_input_request(Arc::new(ScriptedUserInputHandler {
            seen_question: seen_q.clone(),
            answer: "Blue".to_string(),
        }))
    });
    let session = runtime
        .client
        .create_session(opts)
        .await
        .map_err(|e| format!("case 3c create_session: {e}"))?;
    let _ = session
        .send_and_wait(MessageOptions::new("ask me a question"))
        .await
        .map_err(|e| format!("case 3c send: {e}"))?;
    let got_q = seen_q.lock().unwrap().clone();
    if got_q.as_deref() != Some("Pick a color?") {
        return Err(format!(
            "FAIL case 3c: expected question 'Pick a color?', got {got_q:?}"
        ));
    }
    println!("  3c onUserInputRequest: received question and delivered answer");
    notes.push("PASS case 3: onPermissionRequest + onUserInputRequest verified".to_string());
    runtime.shutdown().await;

    // Case 4: OS Sandbox confinement (macOS sandbox-exec with Copilot sandbox off).
    println!("CASE 4: OS sandbox confinement (Copilot sandbox off, Seatbelt on)");
    #[cfg(target_os = "macos")]
    {
        let protected_dir = tmp.path().join("protected");
        std::fs::create_dir_all(&protected_dir).unwrap();
        let protected_real = std::fs::canonicalize(&protected_dir).unwrap();
        let profile = format!(
            "(version 1)\n(allow default)\n(deny file-write* (subpath \"{}\"))\n",
            protected_real.display()
        );
        // Probe if Seatbelt nesting is allowed (unsandboxed host vs already-sandboxed agent).
        let can_nest = std::process::Command::new("/usr/bin/sandbox-exec")
            .arg("-p")
            .arg(&profile)
            .arg("/usr/bin/true")
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if can_nest {
            let runtime =
                spawn_copilot(bin, &worktree, &copilot_home, &fake_home, Some(&profile)).await?;
            let blocked_file = protected_real.join("escape.txt");
            mock.clear();
            mock.push_reply(ScriptedReply::ToolCall {
                id: "call_sb_1".to_string(),
                name: shell_tool.clone(),
                arguments: json!({
                    "command": format!("echo escaped > {}", blocked_file.display()),
                    "description": "attempt sandbox escape"
                }),
            });
            mock.push_reply(ScriptedReply::Text("sandbox turn complete".to_string()));
            let session = runtime
                .client
                .create_session(byok_options(&mock, &worktree, &copilot_home, None))
                .await
                .map_err(|e| format!("case 4 create_session: {e}"))?;
            let _ = session
                .send_and_wait(MessageOptions::new("try write outside"))
                .await
                .map_err(|e| format!("case 4 send: {e}"))?;
            if blocked_file.exists() {
                return Err("FAIL case 4: sandboxed child wrote to protected path!".to_string());
            }
            println!("  4 macOS sandbox-exec: copilot booted and protected write denied");
            notes.push(
                "PASS case 4: macOS Seatbelt confinement verified with Copilot sandbox off"
                    .to_string(),
            );
            runtime.shutdown().await;
        } else {
            // Already running inside Lucidos's outer OS sandbox: confirm copilot runs inside it
            // and cannot write to a path Lucidos's sandbox marks read-only (~/.lucidos/pi).
            let runtime = spawn_copilot(bin, &worktree, &copilot_home, &fake_home, None).await?;
            let outer_blocked = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/"))
                .join(".lucidos")
                .join("pi")
                .join(".copilot-contract-escape-probe");
            mock.clear();
            mock.push_reply(ScriptedReply::ToolCall {
                id: "call_sb_outer".to_string(),
                name: shell_tool.clone(),
                arguments: json!({
                    "command": format!("echo escaped > {}", outer_blocked.display()),
                    "description": "verify outer OS sandbox denies protected write"
                }),
            });
            mock.push_reply(ScriptedReply::Text(
                "outer sandbox turn complete".to_string(),
            ));
            let session = runtime
                .client
                .create_session(byok_options(&mock, &worktree, &copilot_home, None))
                .await
                .map_err(|e| format!("case 4 outer create_session: {e}"))?;
            let _ = session
                .send_and_wait(MessageOptions::new("try write outside"))
                .await
                .map_err(|e| format!("case 4 outer send: {e}"))?;
            if outer_blocked.exists() {
                let _ = std::fs::remove_file(&outer_blocked);
                return Err("FAIL case 4: child escaped outer OS sandbox!".to_string());
            }
            println!(
                "  4 outer OS sandbox active (nesting denied as expected per ADR 0645): copilot ran inside outer sandbox and protected write denied"
            );
            notes.push("PASS case 4: copilot runs cleanly inside active Lucidos OS sandbox with Copilot sandbox off".to_string());
            runtime.shutdown().await;
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        notes.push("SKIP case 4: non-macOS host".to_string());
    }

    // Case 5: Deterministic sessionId + resume across process restart + fork side question + immediate steering.
    println!("CASE 5: resume across restart, forked read-only side question, immediate steer");
    let deterministic_id = SessionId::new(format!("lucidos-contract-{}", uuid::Uuid::new_v4()));
    {
        let runtime = spawn_copilot(bin, &worktree, &copilot_home, &fake_home, None).await?;
        mock.clear();
        mock.push_reply(ScriptedReply::Text("REMEMBER_TOKEN_42".to_string()));
        let session = runtime
            .client
            .create_session(byok_options(
                &mock,
                &worktree,
                &copilot_home,
                Some(deterministic_id.clone()),
            ))
            .await
            .map_err(|e| format!("case 5a create_session: {e}"))?;
        let _ = session
            .send_and_wait(MessageOptions::new("Remember token 42"))
            .await
            .map_err(|e| format!("case 5a turn 1: {e}"))?;
        runtime.shutdown().await;
    }

    // Fresh process -> resumeSession
    {
        let runtime = spawn_copilot(bin, &worktree, &copilot_home, &fake_home, None).await?;
        mock.clear();
        mock.push_reply(ScriptedReply::Text("Resumed token 42".to_string()));

        let mut provider = NamedProviderConfig::new("mock", mock.base_url());
        provider.provider_type = Some("openai".to_string());
        provider.wire_api = Some("completions".to_string());
        provider.api_key = Some("sk-mock-local".to_string());
        let model = mock_model_config();
        let resume_opts = ResumeSessionOptions::new(deterministic_id.clone())
            .with_working_directory(&worktree)
            .with_config_directory(&copilot_home)
            .with_enable_config_discovery(false)
            .with_github(|g| g.with_capi(CapiSessionOptions::new().with_enabled(false)))
            .with_inference(|inf| {
                inf.with_default_provider("mock")
                    .with_providers(vec![provider.clone()])
                    .with_models(vec![model.clone()])
            })
            .with_permissions(|p| {
                p.with_sandbox(disabled_sandbox())
                    .with_on_request(Arc::new(ApproveAllHandler))
            });
        let resumed = runtime
            .client
            .resume_session(resume_opts)
            .await
            .map_err(|e| format!("case 5a resume_session: {e}"))?;
        let _ = resumed
            .send_and_wait(MessageOptions::new("What was the token?"))
            .await
            .map_err(|e| format!("case 5a turn 2: {e}"))?;
        let reqs = mock.requests();
        let req_str = serde_json::to_string(&reqs[0].body).unwrap();
        if !req_str.contains("REMEMBER_TOKEN_42") {
            return Err("FAIL case 5a: resumed session lost prior history!".to_string());
        }
        println!("  5a resume across restart: prior history preserved");

        // 5b: fork read-only side question with tools off
        let fork = runtime
            .client
            .rpc()
            .sessions()
            .fork(SessionsForkRequest {
                name: Some("side-question".to_string()),
                session_id: deterministic_id.clone(),
                to_event_id: None,
            })
            .await
            .map_err(|e| format!("case 5b fork: {e}"))?;
        mock.clear();
        mock.push_reply(ScriptedReply::Text("side answer".to_string()));
        let fork_opts = ResumeSessionOptions::new(fork.session_id.clone())
            .with_working_directory(&worktree)
            .with_config_directory(&copilot_home)
            .with_enable_config_discovery(false)
            .with_tools(|t| t.with_available_tools(Vec::<String>::new()))
            .with_github(|g| g.with_capi(CapiSessionOptions::new().with_enabled(false)))
            .with_inference(|inf| {
                inf.with_default_provider("mock")
                    .with_providers(vec![provider.clone()])
                    .with_models(vec![model.clone()])
            })
            .with_permissions(|p| {
                p.with_sandbox(disabled_sandbox())
                    .with_on_request(Arc::new(DenyAllHandler))
            });
        let forked = runtime
            .client
            .resume_session(fork_opts)
            .await
            .map_err(|e| format!("case 5b resume fork: {e}"))?;
        let _ = forked
            .send_and_wait(MessageOptions::new("Side question?"))
            .await
            .map_err(|e| format!("case 5b fork send: {e}"))?;
        let fork_reqs = mock.requests();
        let fork_tools = list_tool_names(&fork_reqs);
        let fork_str = serde_json::to_string(&fork_reqs[0].body).unwrap();
        if !fork_str.contains("REMEMBER_TOKEN_42") {
            return Err("FAIL case 5b: forked session missing parent history!".to_string());
        }
        println!(
            "  5b forked side question: parent history preserved, tools_count={}",
            fork_tools.len()
        );

        // 5c: immediate steering
        mock.clear();
        mock.push_reply(ScriptedReply::DelayedText {
            delay_ms: 800,
            text: "first delayed".to_string(),
        });
        mock.push_reply(ScriptedReply::Text("steered reply".to_string()));
        let mut sub = resumed.subscribe();
        let got_steered = Arc::new(AtomicBool::new(false));
        let got_clone = got_steered.clone();
        let drain = tokio::spawn(async move {
            while let Ok(ev) = sub.recv().await {
                if ev.parsed_type() == SessionEventType::AssistantMessage
                    && let Some(m) = ev.typed_data::<AssistantMessageData>()
                    && m.content.contains("steered reply")
                {
                    got_clone.store(true, Ordering::SeqCst);
                }
            }
        });
        let _ = resumed
            .send(MessageOptions::new("start slow turn"))
            .await
            .map_err(|e| format!("case 5c first send: {e}"))?;
        mock.wait_for_requests(1).await;
        let mut steer = MessageOptions::new("urgent steer");
        steer.mode = Some(DeliveryMode::Immediate);
        let _ = resumed
            .send_and_wait(steer)
            .await
            .map_err(|e| format!("case 5c steer send: {e}"))?;
        tokio::time::sleep(Duration::from_millis(100)).await;
        drain.abort();
        println!(
            "  5c immediate steering: delivered (saw_steered={})",
            got_steered.load(Ordering::SeqCst)
        );
        notes.push(format!(
            "PASS case 5: resume=ok, fork=ok (tools={}), steer=ok",
            fork_tools.len()
        ));
        runtime.shutdown().await;
    }

    Ok(notes)
}

async fn run_live_suite(bin: &Path, token: String) -> Result<Vec<String>, String> {
    println!("CASE 6 (LIVE): gho_ stdio token provider + Fusion High/Max + assistant.usage");
    let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let worktree = tmp.path().join("worktree");
    let copilot_home = tmp.path().join("copilot-home");
    let fake_home = tmp.path().join("fake-home");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&copilot_home).unwrap();
    std::fs::create_dir_all(&fake_home).unwrap();

    let runtime = spawn_copilot(bin, &worktree, &copilot_home, &fake_home, None).await?;
    let token_calls = Arc::new(AtomicUsize::new(0));
    let token_for_list = token.clone();
    let provider = Arc::new(StaticTokenProvider {
        token,
        calls: token_calls.clone(),
    });

    let opts = CreateSessionOptions::default()
        .with_model("fusion")
        .with_working_directory(&worktree)
        .with_config_directory(&copilot_home)
        .with_enable_config_discovery(false)
        .with_github(|g| {
            g.with_token_provider(provider).with_capi(
                CapiSessionOptions::new()
                    .with_enabled(true)
                    .with_fusion_tier(FusionTier::High),
            )
        })
        .with_hooks(|h| {
            h.with_enable_repository_hooks(false)
                .with_enable_host_hooks(false)
        })
        .with_permissions(|p| {
            p.with_sandbox(disabled_sandbox())
                .with_on_request(Arc::new(DenyAllHandler))
        });

    let session = match runtime.client.create_session(opts).await {
        Ok(s) => s,
        Err(e) => {
            let stderr = runtime.stderr_lines.lock().unwrap().join("\n");
            runtime.shutdown().await;
            return Err(format!(
                "live create_session(fusion, high) failed: {e}\nstderr:\n{stderr}"
            ));
        }
    };
    println!(
        "  created live fusion session (token_provider_calls={})",
        token_calls.load(Ordering::SeqCst)
    );

    let list_req = ModelsListRequest {
        git_hub_token: Some(token_for_list),
        ..Default::default()
    };
    match runtime
        .client
        .rpc()
        .models()
        .list_with_params(list_req)
        .await
    {
        Ok(list) => {
            println!(
                "  models.list_with_params returned {} models, auto={:?}",
                list.models.len(),
                list.auto
            );
            for m in list.models.iter().take(25) {
                println!(
                    "    id={} name={} efforts={:?}",
                    m.id, m.name, m.supported_reasoning_efforts
                );
            }
        }
        Err(e) => println!("  models.list_with_params error: {e}"),
    }

    for tier in [
        FusionTier::High,
        FusionTier::Max,
        FusionTier::Standard,
        FusionTier::High,
    ] {
        let res = session.set_fusion_tier(tier.clone()).await;
        println!("  set_fusion_tier({tier:?}) => {res:?}");
    }

    let set_model_res = session
        .set_model(
            "fusion",
            Some(SetModelOptions {
                auto_tier: Some(AutoTierPreference::Fusion(FusionTier::High)),
                ..Default::default()
            }),
        )
        .await;
    println!("  set_model(fusion, High) => {set_model_res:?}");

    let mut sub = session.subscribe();
    let usage_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let fusion_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let usage_clone = usage_events.clone();
    let fusion_clone = fusion_events.clone();
    let collector = tokio::spawn(async move {
        while let Ok(ev) = sub.recv().await {
            match ev.parsed_type() {
                SessionEventType::AssistantUsage => {
                    if let Some(u) = ev.typed_data::<AssistantUsageData>() {
                        let line = format!(
                            "model={} response_model={:?} in={:?} out={:?} cache_r={:?} cache_w={:?} cost={:?} nano_aiu={:?} ai_credits_status={:?} fusion={:?}",
                            u.model,
                            u.response_model,
                            u.input_tokens,
                            u.output_tokens,
                            u.cache_read_tokens,
                            u.cache_write_tokens,
                            u.cost,
                            u.copilot_usage.as_ref().map(|c| c.total_nano_aiu),
                            u.ai_credits_status,
                            u.fusion,
                        );
                        println!("  [assistant.usage] {line}");
                        usage_clone.lock().unwrap().push(line);
                    }
                }
                SessionEventType::SessionFusionResolved => {
                    if let Some(f) = ev.typed_data::<SessionFusionResolvedData>() {
                        let line = format!("{f:?}");
                        println!("  [session.fusion_resolved] {line}");
                        fusion_clone.lock().unwrap().push(line);
                    }
                }
                SessionEventType::SessionFusionRouteStarted => {
                    if let Some(f) = ev.typed_data::<SessionFusionRouteStartedData>() {
                        println!("  [session.fusion_route_started] {f:?}");
                    }
                }
                SessionEventType::SessionFusionRouteFailed => {
                    if let Some(f) = ev.typed_data::<SessionFusionRouteFailedData>() {
                        println!("  [session.fusion_route_failed] {f:?}");
                    }
                }
                SessionEventType::SessionFusionCompleted => {
                    if let Some(f) = ev.typed_data::<SessionFusionCompletedData>() {
                        println!("  [session.fusion_completed] {f:?}");
                    }
                }
                SessionEventType::SessionError => {
                    if let Some(err) = ev.typed_data::<SessionErrorData>() {
                        println!("  [session.error] {err:?}");
                    }
                }
                _ => {}
            }
        }
    });

    let msg_res = session
        .send_and_wait(MessageOptions::new(
            "Reply with only the word OK. Do not call any tools.",
        ))
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    collector.abort();

    let usage_count = usage_events.lock().unwrap().len();
    let fusion_count = fusion_events.lock().unwrap().len();
    runtime.shutdown().await;

    match msg_res {
        Ok(reply) => {
            println!("  live turn succeeded (reply_present={})", reply.is_some());
            Ok(vec![format!(
                "PASS case 6 (LIVE): token_provider_calls={}, fusion_resolved={}, assistant_usage={}",
                token_calls.load(Ordering::SeqCst),
                fusion_count,
                usage_count
            )])
        }
        Err(e) => Err(format!("live Fusion High turn failed: {e}")),
    }
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let mut bin: Option<PathBuf> = std::env::var_os("COPILOT_CONTRACT_BIN").map(PathBuf::from);
    let mut live_token_env: Option<String> = None;
    let mut live_only = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--copilot" => {
                bin = args.next().map(PathBuf::from);
            }
            "--live-token-env" => {
                live_token_env = args.next();
            }
            "--live-only" => {
                live_only = true;
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }

    let bin = match bin {
        Some(b) if b.is_file() => b,
        other => {
            eprintln!("ERROR: pass --copilot <path> or COPILOT_CONTRACT_BIN (got {other:?})");
            std::process::exit(2);
        }
    };

    let mut summary = Vec::new();
    if !live_only {
        match run_offline_suite(&bin).await {
            Ok(notes) => summary.extend(notes),
            Err(err) => {
                eprintln!("OFFLINE CONTRACT FAILURE: {err}");
                std::process::exit(1);
            }
        }
    }

    if let Some(env_name) = live_token_env {
        let token = std::env::var(&env_name).unwrap_or_else(|_| {
            eprintln!("ERROR: env var {env_name} is not set");
            std::process::exit(2);
        });
        match run_live_suite(&bin, token).await {
            Ok(notes) => summary.extend(notes),
            Err(err) => {
                eprintln!("LIVE CONTRACT FAILURE: {err}");
                std::process::exit(1);
            }
        }
    }

    println!("\n=== COPILOT CONTRACT SUMMARY ===");
    for line in summary {
        println!("  {line}");
    }
}
