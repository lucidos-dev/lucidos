use crate::billing::{
    codex_account, codex_endpoint_checked, CodexEndpointConfig, CodexModelProvider,
    CodexProviderEndpoints, ACCOUNT_READ, BILLING_READ_TIMEOUT, MODEL_PROVIDER_LIST,
};
use crate::codex::prepare_images;
use crate::codex_app_server_parse::{parse_app_server_line, AppServerLine, AppServerTracker};
use crate::engine::side_question_policy::{
    kept_reaching_for_tools, side_question_timeout_message, SIDE_QUESTION_INSTRUCTIONS,
    SIDE_QUESTION_MAX_TURNS, SIDE_QUESTION_TOOL_REFUSAL,
};
use crate::engine::thread_events::billing_provider::BillingAttribution;
use crate::engine::types::ChatImage;
use crate::log_legacy;
use crate::runtime::agent_runtime::{AgentEvent, SessionCopyCost, SessionCopyReply, SpawnArgs};
use crate::runtime::spawn_env::{tear_down_cold_child, ColdProcessGroup};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

type Error = Box<dyn std::error::Error + Send + Sync>;

// INVARIANT: Codex scopes hook trust to this exact normalized declaration in session flags.
pub const TOOL_GUARD_COMMAND: &str = r#"printf '%s\n' '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"Side questions cannot use tools."}}'"#;

fn tool_guard() -> Value {
    json!({"type":"command", "command":TOOL_GUARD_COMMAND, "async":false, "timeout":5})
}

fn guard_config() -> Value {
    let hook = tool_guard();
    let hooks = trusted_pre_tool_hook("*", hook);
    json!({"mcp_servers":{}, "web_search":"disabled",
        "features":{"hooks":true,"shell_tool":false,"apps":false,"plugins":false,
            "image_generation":false,"browser_use":false,
            "computer_use":false},
        "hooks":hooks})
}

pub(super) fn trusted_pre_tool_hook(matcher: &str, hook: Value) -> Value {
    let hash = trusted_hash("pre_tool_use", matcher, &hook);
    json!({"PreToolUse":[{"matcher":matcher,"hooks":[hook]}],
        "state":{(GUARD_KEY):{"enabled":true,"trusted_hash":hash}}})
}

/// What Codex compares before it runs the hook of `event` in session flags.
pub(super) fn trusted_hash(event: &str, matcher: &str, hook: &Value) -> String {
    // INVARIANT: Codex hashes sorted JSON after TOML normalization; optional nulls are absent.
    let mut identity = json!({"event_name":event, "matcher":matcher, "hooks":[hook]});
    identity.sort_all_objects();
    format!(
        "sha256:{:x}",
        Sha256::digest(identity.to_string().as_bytes())
    )
}

pub const GUARD_KEY: &str = "/<session-flags>/config.toml:pre_tool_use:0:0";

/// The key of the hook that explains a refused write after a command.
pub const REFUSAL_KEY: &str = "/<session-flags>/config.toml:post_tool_use:0:0";

pub(super) fn listed_hooks(result: &Value) -> Result<Vec<&Value>, Error> {
    let invalid = || -> Error {
        "Codex returned an unverifiable hook list. Update Codex and try again.".into()
    };
    let entries = result["data"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or_else(invalid)?;
    let mut hooks = Vec::new();
    for entry in entries {
        if !entry["errors"].as_array().is_some_and(Vec::is_empty) {
            return Err(invalid());
        }
        hooks.extend(entry["hooks"].as_array().ok_or_else(invalid)?);
    }
    Ok(hooks)
}

fn fork_hook_config(result: &Value) -> Result<Value, Error> {
    let mut config = guard_config();
    for hook in listed_hooks(result)? {
        let key = hook["key"]
            .as_str()
            .filter(|key| !key.is_empty())
            .ok_or("Codex returned a hook without a key. Update Codex and try again.")?;
        let managed = hook["isManaged"]
            .as_bool()
            .ok_or("Codex returned a hook without policy metadata. Update Codex and try again.")?;
        if !managed && key != GUARD_KEY {
            config["hooks"]["state"][key] = json!({"enabled":false});
        }
    }
    Ok(config)
}

pub(super) fn is_trusted_pre_tool_hook(hook: &Value, matcher: &str, command: &str) -> bool {
    hook["key"] == GUARD_KEY
        && hook["eventName"] == "preToolUse"
        && hook["handlerType"] == "command"
        && hook["command"] == command
        && hook["matcher"] == matcher
        && hook["async"] == false
        && hook["enabled"] == true
        && matches!(hook["trustStatus"].as_str(), Some("trusted" | "managed"))
}

fn verify_fork_hooks(result: &Value) -> Result<(), Error> {
    let mut guard_found = false;
    for hook in listed_hooks(result)? {
        let guard = is_trusted_pre_tool_hook(hook, "*", TOOL_GUARD_COMMAND);
        guard_found |= guard;
        if hook["key"] != GUARD_KEY && hook["enabled"] != false && hook["isManaged"] != true {
            let source = hook["source"].as_str().unwrap_or("unknown");
            return Err(format!(
                "Codex cannot disable a side-question hook from {source}. Update Codex and try again."
            ).into());
        }
    }
    if guard_found {
        Ok(())
    } else {
        Err("Codex cannot verify the side-question tool guard. Update Codex and try again.".into())
    }
}

fn fork_params(session: &str, cwd: &std::path::Path, model: Option<&str>) -> Value {
    json!({"threadId":session, "ephemeral":true, "excludeTurns":true,
        "cwd":cwd, "model":model.filter(|m| *m != "default"),
        "sandbox":"read-only", "approvalPolicy":"never",
        "config":guard_config()})
}

fn is_tool_item(item: &Value) -> bool {
    !matches!(
        item["type"].as_str(),
        Some("agentMessage" | "userMessage" | "reasoning" | "plan" | "contextCompaction")
    )
}

async fn send(out: &mut (impl tokio::io::AsyncWrite + Unpin), value: Value) -> Result<(), Error> {
    out.write_all(format!("{value}\n").as_bytes()).await?;
    out.flush().await?;
    Ok(())
}

async fn request(
    out: &mut (impl tokio::io::AsyncWrite + Unpin),
    id: u64,
    method: &str,
    params: Value,
) -> Result<(), Error> {
    send(
        out,
        json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}),
    )
    .await
}

/// INVARIANT: The fork uses the same executable, environment and outer sandbox as its main session.
/// No protocol switch can select a persistent resume for this path.
pub async fn ask_side_question(
    args: SpawnArgs<'_>,
    question: &str,
    images: &[ChatImage],
    deadline: tokio::time::Instant,
) -> Result<SessionCopyReply, Error> {
    let session = args
        .resume_session_id
        .ok_or("This thread has no Codex session to ask yet")?;
    if let Some(path) = args.binary_override {
        crate::runtime::spawn_env::resolve_binary_override(
            path,
            "Codex (`codex`)",
            crate::prefs::CODING_AGENT_CODEX_PATH.key(),
        )?;
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let binary = crate::codex::resolve_codex_binary(
        home.as_deref(),
        args.binary_override.map(std::path::Path::new),
    )?;
    let mut cmd = args.sandbox.command(&binary)?;
    cmd.arg("app-server")
        .current_dir(args.worktree_path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let (env, removed) = crate::codex::baked_lucidos_env(
        &args,
        crate::runtime::lucidos_cli::lucidos_cli_dir(),
        &args.sandbox,
    );
    for key in removed {
        cmd.env_remove(key);
    }
    for (key, value) in env {
        cmd.env(key, value);
    }
    let secrets = crate::runtime::spawn_env::command_secret_values(&cmd);
    let child = crate::runtime::spawn_env::spawn_below_engine(&mut cmd).map_err(|error| {
        format!("Could not start Codex at {}: {error}. Install Codex or set its executable path in Settings.", binary.to_string_lossy())
    })?;
    ask_child(
        child,
        fork_params(session, args.worktree_path, args.model),
        question,
        images,
        args.sandbox.thread_scratch(),
        args.model,
        args.reasoning_effort,
        secrets,
        deadline,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn ask_child(
    mut child: tokio::process::Child,
    mut fork: Value,
    question: &str,
    images: &[ChatImage],
    scratch: Option<&std::path::Path>,
    model: Option<&str>,
    effort: Option<&str>,
    secrets: Vec<String>,
    deadline: tokio::time::Instant,
) -> Result<SessionCopyReply, Error> {
    let group = ColdProcessGroup(child.id());
    let stderr = child
        .stderr
        .take()
        .map(|pipe| crate::runtime::spawn_env::StderrTail::spawn(pipe, secrets));
    let mut input = child.stdin.take().ok_or("Codex stdin missing")?;
    let mut lines = BufReader::new(child.stdout.take().ok_or("Codex stdout missing")?).lines();
    let mut resolved_model = model.map(str::to_owned);
    let mut usage = crate::engine::ApiUsage::default();
    let mut seen_usage = false;
    let mut billing = BillingAttribution::default();
    let exchange = async {
        let images = prepare_images(images, scratch).await;
        if let Some(error) = &images.write_error {
            return Err(error.clone().into());
        }
        request(&mut input, 1, "initialize", json!({"clientInfo":{"name":"lucidos-side-question","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}})).await?;
        let mut thread = String::new();
        let mut tracker = AppServerTracker::default();
        let mut turns = 0;
        let mut refused = false;
        let mut tool_completed = false;
        let mut turn_id = String::new();
        let mut model_provider = None;
        let mut endpoints = CodexEndpointConfig::Unknown;
        let mut account = None;
        let mut providers = None;
        let mut billing_deadline: Option<tokio::time::Instant> = None;
        loop {
            if billing_deadline.is_some_and(|until| {
                (account.is_some() && providers.is_some()) || tokio::time::Instant::now() >= until
            }) {
                billing_deadline = None;
                if let Some((account, providers)) = account.take().zip(providers) {
                    billing = codex_endpoint_checked(account, endpoints.is_default(providers));
                }
                tracker = AppServerTracker::new(Some(thread.clone()));
                tracker.begin_turn(effort.map(str::to_owned));
                turns += 1;
                let text = images
                    .text_with_omissions(&format!("{SIDE_QUESTION_INSTRUCTIONS}\n\n{question}"));
                request(
                    &mut input,
                    3,
                    "turn/start",
                    super::codex_app_server::build_turn_start_params(
                        &thread,
                        &text,
                        &images.paths,
                        model,
                        effort,
                    ),
                )
                .await?;
            }
            let line = tokio::select! {
                line = lines.next_line() => line?,
                () = async {
                    if let Some(until) = billing_deadline {
                        tokio::time::sleep_until(until).await;
                    }
                }, if billing_deadline.is_some() => continue,
            }
            .ok_or("Codex exited before answering the side question")?;
            match parse_app_server_line(&line) {
                AppServerLine::Response {
                    id: 8,
                    result,
                    error,
                } => {
                    if billing_deadline.is_some() {
                        account = Some(if error.is_none() {
                            codex_account(model_provider, &result)
                        } else {
                            BillingAttribution::default()
                        });
                    }
                }
                AppServerLine::Response {
                    id: 9,
                    result,
                    error,
                } => {
                    if billing_deadline.is_some() {
                        providers = Some(if error.is_none() {
                            CodexProviderEndpoints::read(&result)
                        } else {
                            CodexProviderEndpoints::Unavailable
                        });
                    }
                }
                AppServerLine::Response {
                    id: 4,
                    error: Some(error),
                    ..
                } => {
                    log_legacy!("[CodexSideQuestion] turn/interrupt rejected: {}", error);
                }
                AppServerLine::Response {
                    id,
                    error: Some(error),
                    ..
                } => {
                    let message = if matches!(id, 2 | 5 | 6 | 7) {
                        format!("Codex could not create an ephemeral side-question fork. Update Codex and try again. {error}")
                    } else {
                        format!("Codex side question failed: {error}")
                    };
                    return Err::<SessionCopyReply, Error>(message.into());
                }
                AppServerLine::Response { id: 1, .. } => {
                    send(&mut input, json!({"jsonrpc":"2.0","method":"initialized"})).await?;
                    request(&mut input, 5, "config/read", json!({"cwd": fork["cwd"]})).await?;
                }
                AppServerLine::Response { id: 5, result, .. } => {
                    endpoints = CodexEndpointConfig::read(&result);
                    // INVARIANT: Empty tables merge with inherited config; each server needs an explicit disable.
                    let servers = result["config"]["mcp_servers"]
                        .as_object()
                        .ok_or("Codex returned no MCP configuration; update Codex and try again")?;
                    fork["config"]["mcp_servers"] = Value::Object(
                        servers
                            .keys()
                            .map(|name| (name.clone(), json!({"enabled":false})))
                            .collect(),
                    );
                    request(&mut input, 7, "hooks/list", json!({"cwds":[fork["cwd"]]})).await?;
                }
                AppServerLine::Response { id: 7, result, .. } => {
                    let mut config = fork_hook_config(&result)?;
                    config["mcp_servers"] = fork["config"]["mcp_servers"].clone();
                    fork["config"] = config;
                    request(&mut input, 2, "thread/fork", fork.clone()).await?;
                }
                AppServerLine::Response { id: 2, result, .. } => {
                    thread = result["thread"]["id"]
                        .as_str()
                        .ok_or("Codex fork returned no thread id")?
                        .to_owned();
                    if thread == fork["threadId"].as_str().unwrap_or_default() {
                        return Err("Codex returned the original session instead of a fork".into());
                    }
                    resolved_model = result["model"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| resolved_model.clone());
                    model_provider = CodexModelProvider::from_thread_response(&result);
                    request(&mut input, 6, "hooks/list", json!({"threadId":thread})).await?;
                }
                AppServerLine::Response { id: 6, result, .. } => {
                    verify_fork_hooks(&result)?;
                    let now = tokio::time::Instant::now();
                    if model_provider == Some(CodexModelProvider::OpenAi) {
                        billing_deadline = Some(now + BILLING_READ_TIMEOUT);
                        request(&mut input, 8, ACCOUNT_READ, json!({"refreshToken":false})).await?;
                        request(&mut input, 9, MODEL_PROVIDER_LIST, json!({})).await?;
                    } else {
                        billing = codex_account(model_provider, &Value::Null);
                        billing_deadline = Some(now);
                    }
                }
                AppServerLine::Response { id: 3, result, .. } => {
                    turn_id = result["turn"]["id"].as_str().unwrap_or_default().to_owned();
                }
                AppServerLine::ServerRequest { id, method, .. } => {
                    if method.ends_with("/requestApproval") {
                        send(&mut input, json!({"id":id,"result":{"decision":"decline"}})).await?;
                    } else {
                        send(&mut input, json!({"id":id,"error":{"code":-32601,"message":SIDE_QUESTION_TOOL_REFUSAL}})).await?;
                    }
                    if !refused {
                        refused = true;
                        request(
                            &mut input,
                            4,
                            "turn/interrupt",
                            json!({"threadId":thread,"turnId":turn_id}),
                        )
                        .await?;
                    }
                }
                AppServerLine::Notification { method, params } => {
                    if params["threadId"].as_str().is_some_and(|id| id != thread) {
                        continue;
                    }
                    if method == "turn/started" {
                        turn_id = params["turn"]["id"].as_str().unwrap_or_default().to_owned();
                    }
                    let declined = matches!(
                        params["item"]["type"].as_str(),
                        Some("commandExecution" | "fileChange")
                    ) && params["item"]["status"] == "declined";
                    if method == "item/completed" && is_tool_item(&params["item"]) && !declined {
                        tool_completed = true;
                    }
                    if matches!(method.as_str(), "item/started" | "item/completed")
                        && is_tool_item(&params["item"])
                        && !refused
                    {
                        refused = true;
                        request(
                            &mut input,
                            4,
                            "turn/interrupt",
                            json!({"threadId":thread,"turnId":turn_id}),
                        )
                        .await?;
                    }
                    // INVARIANT: The fork is fresh, so every snapshot is this question's
                    // spend, even one the tracker cannot tie to the turn.
                    for event in tracker.map_notification(&method, &params, 0) {
                        let counts = match event {
                            AgentEvent::Usage {
                                input_tokens,
                                output_tokens,
                                cache_read_tokens,
                                cache_creation_tokens,
                                ..
                            } => Some((
                                input_tokens,
                                output_tokens,
                                cache_read_tokens,
                                cache_creation_tokens,
                            )),
                            AgentEvent::UsageUnscoped { snapshot } => Some((
                                snapshot.input_tokens,
                                snapshot.output_tokens,
                                snapshot.cache_read_tokens,
                                snapshot.cache_creation_tokens,
                            )),
                            _ => None,
                        };
                        if let Some((
                            input_tokens,
                            output_tokens,
                            cache_read_tokens,
                            cache_creation_tokens,
                        )) = counts
                        {
                            seen_usage = true;
                            usage.input_tokens = usage.input_tokens.saturating_add(
                                input_tokens
                                    .saturating_add(cache_read_tokens)
                                    .saturating_add(cache_creation_tokens),
                            );
                            usage.output_tokens = usage.output_tokens.saturating_add(output_tokens);
                            usage.cache_read_tokens =
                                usage.cache_read_tokens.saturating_add(cache_read_tokens);
                            usage.cache_creation_tokens = usage
                                .cache_creation_tokens
                                .saturating_add(cache_creation_tokens);
                        }
                    }
                    if method == "turn/completed" {
                        if tool_completed || !refused || turns >= SIDE_QUESTION_MAX_TURNS {
                            let answer = if tool_completed {
                                Err("Codex completed a tool during a side question; no answer was accepted. Update Codex and try again.".into())
                            } else if refused {
                                Err(kept_reaching_for_tools("Codex"))
                            } else if params["turn"]["status"] != "completed" {
                                Err(format!("Codex side question failed: {}", params["turn"]))
                            } else {
                                let text = tracker.turn_text();
                                if text.trim().is_empty() {
                                    Err("Codex returned no answer".into())
                                } else {
                                    Ok(text)
                                }
                            };
                            return Ok(SessionCopyReply {
                                answer,
                                model: resolved_model.clone(),
                                cost: SessionCopyCost::Cli {
                                    usage: seen_usage.then_some(usage),
                                    billing: billing.clone(),
                                },
                            });
                        }
                        turns += 1;
                        refused = false;
                        tracker.begin_turn(effort.map(str::to_owned));
                        request(
                            &mut input,
                            3,
                            "turn/start",
                            super::codex_app_server::build_turn_start_params(
                                &thread,
                                SIDE_QUESTION_TOOL_REFUSAL,
                                &[],
                                model,
                                effort,
                            ),
                        )
                        .await?;
                    }
                }
                _ => {}
            }
        }
    };
    let result = tokio::time::timeout_at(deadline, exchange)
        .await
        .unwrap_or_else(|_| Err(side_question_timeout_message("Codex").into()));
    tear_down_cold_child(group, &mut child, "Codex side question").await;
    let stderr_text = match stderr {
        Some(stderr) => stderr.finish().await,
        None => String::new(),
    };
    let result = result.map_err(|error| -> Error {
        if stderr_text.is_empty() {
            error
        } else {
            format!("{error}: {stderr_text}").into()
        }
    });
    match result {
        Err(error) if seen_usage => Ok(SessionCopyReply {
            answer: Err(error.to_string()),
            model: resolved_model,
            cost: SessionCopyCost::Cli {
                usage: Some(usage),
                billing,
            },
        }),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn stub(
        body: &str,
        timeout: std::time::Duration,
    ) -> (Result<SessionCopyReply, Error>, String) {
        stub_with_images(body, timeout, &[]).await
    }

    async fn stub_with_images(
        body: &str,
        timeout: std::time::Duration,
        images: &[ChatImage],
    ) -> (Result<SessionCopyReply, Error>, String) {
        stub_with_hook_lists(
            body,
            timeout,
            json!({"id":5,"result":{"config":{
                "chatgpt_base_url":"https://chatgpt.com/backend-api",
                "mcp_servers":{"inherited":{"enabled":true}}
            }}}),
            default_pre_fork_hooks(),
            valid_guard(),
            images,
        )
        .await
    }

    fn default_pre_fork_hooks() -> Value {
        json!({"id":7,"result":{"data":[{"errors":[],"hooks":[{"key":"user","isManaged":false}]}]}})
    }

    async fn stub_with_config(
        body: &str,
        timeout: std::time::Duration,
        config_reply: Value,
    ) -> (Result<SessionCopyReply, Error>, String) {
        stub_with_guard(body, timeout, config_reply, valid_guard()).await
    }

    fn valid_guard() -> Value {
        json!({"id":6,"result":{"data":[{"errors":[],"hooks":[{
            "eventName":"preToolUse","command":TOOL_GUARD_COMMAND,"matcher":"*",
            "handlerType":"command","async":false,"enabled":true,"trustStatus":"trusted",
            "key":GUARD_KEY,"isManaged":false
        }]}]}})
    }

    async fn stub_with_guard(
        body: &str,
        timeout: std::time::Duration,
        config_reply: Value,
        guard_reply: Value,
    ) -> (Result<SessionCopyReply, Error>, String) {
        stub_with_hook_lists(
            body,
            timeout,
            config_reply,
            default_pre_fork_hooks(),
            guard_reply,
            &[],
        )
        .await
    }

    async fn stub_with_hook_lists(
        body: &str,
        timeout: std::time::Duration,
        config_reply: Value,
        pre_reply: Value,
        guard_reply: Value,
        images: &[ChatImage],
    ) -> (Result<SessionCopyReply, Error>, String) {
        let guard_reply = guard_reply.to_string().replace('\'', "'\"'\"'");
        let pre_reply = pre_reply.to_string().replace('\'', "'\"'\"'");
        let pre_case = format!("*'\"id\":7'*) printf '%s\\n' '{pre_reply}' ;;");
        let guard_case =
            format!("*'\"method\":\"hooks/list\"'*) printf '%s\\n' '{guard_reply}' ;;");
        let body = body.replace(
            "  case \"$line\" in",
            &format!(r#"  case "$line" in
    {guard_case}
    *'"method":"account/read"'*) printf '%s\n' '{{"id":8,"result":{{"requiresOpenaiAuth":true,"account":{{"type":"chatgpt"}}}}}}' ;;
    *'"method":"modelProvider/list"'*) printf '%s\n' '{{"id":9,"result":{{"defaultProviderId":"openai","data":[{{"id":"openai","baseUrl":null,"settings":{{"type":"openai"}}}}]}}}}' ;;"#),
        );
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("requests");
        let script = format!(
            r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$SQ_LOG"
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{{"id":1,"result":{{}}}}' ;;
    {pre_case}
    {guard_case}
    *'"method":"config/read"'*) printf '%s\n' '{config_reply}' ;;
    *'"method":"thread/fork"'*) {body} ;;
  esac
done
"#
        );
        let mut cmd = crate::runtime::agent_sandbox::Sandbox::unsandboxed()
            .command("/bin/sh")
            .unwrap();
        cmd.args(["-c", &script])
            .env("SQ_LOG", &log)
            .env("OPENAI_API_KEY", "side-question-test-secret")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let secrets = crate::runtime::spawn_env::command_secret_values(&cmd);
        let child = crate::runtime::spawn_env::spawn_below_engine(&mut cmd).unwrap();
        let result = ask_child(
            child,
            fork_params("main", dir.path(), None),
            "question",
            images,
            Some(dir.path()),
            None,
            None,
            secrets,
            tokio::time::Instant::now() + timeout,
        )
        .await;
        (result, std::fs::read_to_string(log).unwrap_or_default())
    }

    #[tokio::test]
    async fn old_cli_and_child_exit_settle() {
        let (error, log) = stub_with_config(
            "break",
            std::time::Duration::from_secs(3),
            json!({"id":5,"error":{"code":-32600,"message":"unknown variant config/read"}}),
        )
        .await;
        assert!(error.unwrap_err().to_string().contains("Update Codex"));
        assert!(!log.contains("thread/fork"));
        let (error, _) = stub(r#"printf '%s\n' '{"id":2,"error":{"code":-32600,"message":"unknown variant thread/fork"}}'"#, std::time::Duration::from_secs(3)).await;
        assert!(error.unwrap_err().to_string().contains("Update Codex"));
        let (error, _) = stub("break", std::time::Duration::from_secs(3)).await;
        assert!(error.unwrap_err().to_string().contains("exited"));
    }

    #[tokio::test]
    async fn unverifiable_pre_fork_hooks_never_fork() {
        for reply in [
            json!({"id":7,"error":{"message":"hooks unavailable"}}),
            json!({"id":7,"result":{}}),
            json!({"id":7,"result":{"data":[{"errors":[],"hooks":[{"key":"user"}]}]}}),
        ] {
            let (error, log) = stub_with_hook_lists(
                "break",
                std::time::Duration::from_secs(3),
                json!({"id":5,"result":{"config":{"mcp_servers":{}}}}),
                reply,
                valid_guard(),
                &[],
            )
            .await;
            assert!(error.unwrap_err().to_string().contains("Update Codex"));
            assert!(log.contains("hooks/list"));
            assert!(!log.contains("thread/fork"));
        }
    }

    #[tokio::test]
    async fn child_exit_reports_masked_stderr() {
        let (error, _) = stub(
            r#"printf '%s\n' "invalid config: $OPENAI_API_KEY" >&2; break"#,
            std::time::Duration::from_secs(3),
        )
        .await;
        let message = error.unwrap_err().to_string();
        assert!(message.contains("invalid config"), "{message}");
        assert!(!message.contains("side-question-test-secret"), "{message}");
    }

    #[tokio::test]
    async fn deadline_settles_a_silent_child() {
        let (error, _) = stub(":", std::time::Duration::from_millis(100)).await;
        assert!(error.unwrap_err().to_string().contains("did not answer"));
    }

    #[tokio::test]
    async fn answer_with_mixed_attachments_reports_resolved_model_usage_and_billing() {
        let body = r#"
printf '%s\n' '{"id":2,"result":{"thread":{"id":"fork"},"model":"resolved","modelProvider":"openai"}}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$SQ_LOG"
  case "$line" in
    *'"method":"turn/start"'*)
      printf '%s\n' '{"id":3,"result":{"turn":{"id":"turn"}}}'
      printf '%s\n' '{"method":"item/started","params":{"threadId":"fork","item":{"type":"contextCompaction","id":"compact"}}}'
      printf '%s\n' '{"method":"item/completed","params":{"threadId":"fork","item":{"type":"plan","id":"plan","text":"Answer directly"}}}'
      printf '%s\n' '{"method":"item/completed","params":{"threadId":"fork","item":{"type":"agentMessage","id":"answer","text":"Forty two"}}}'
      printf '%s\n' '{"method":"thread/tokenUsage/updated","params":{"threadId":"fork","tokenUsage":{"last":{"inputTokens":100,"cachedInputTokens":30,"cacheWriteInputTokens":10,"outputTokens":5}}}}'
      printf '%s\n' '{"method":"thread/tokenUsage/updated","params":{"threadId":"fork","tokenUsage":{"last":{"inputTokens":25,"cachedInputTokens":5,"cacheWriteInputTokens":2,"outputTokens":3}}}}'
      printf '%s\n' '{"method":"turn/completed","params":{"threadId":"fork","turn":{"id":"turn","status":"completed"}}}' ;;
  esac
done
"#;
        let images = [
            crate::engine::types::ChatImage {
                base64: "Qk06AAAAAAAAADYAAAAoAAAAAQAAAAEAAAABABgAAAAAAAQAAAAAAAAAAAAAAAAAAAAAAAAA/wAAAA==".into(),
                mime_type: "image/bmp".into(),
            },
            crate::engine::types::ChatImage {
                base64: "not valid base64".into(),
                mime_type: "image/heic".into(),
            },
        ];
        let (reply, log) = stub_with_images(body, std::time::Duration::from_secs(3), &images).await;
        let reply = reply.unwrap();
        assert_eq!(reply.answer.unwrap(), "Forty two");
        let turn = log
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|request| request["method"] == "turn/start")
            .unwrap();
        let input = turn["params"]["input"].as_array().unwrap();
        assert_eq!(input.len(), 2, "{input:?}");
        let text = input[0]["text"].as_str().unwrap();
        assert!(
            text.contains("question") && text.contains("omitted"),
            "{text}"
        );
        assert_eq!(input[1]["type"], "localImage");
        assert!(input[1]["path"].as_str().unwrap().ends_with(".jpg"));
        assert_eq!(reply.model.as_deref(), Some("resolved"));
        let SessionCopyCost::Cli { usage, billing } = reply.cost else {
            panic!("expected CLI usage");
        };
        assert_eq!(billing.provider_id(), "chatgpt-plan");
        assert!(log.find("account/read").unwrap() < log.find("turn/start").unwrap());
        assert!(log.find("modelProvider/list").unwrap() < log.find("turn/start").unwrap());
        let usage = usage.unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.cache_read_tokens,
                usage.cache_creation_tokens,
                usage.output_tokens
            ),
            (125, 35, 12, 8)
        );
        let requests: Vec<Value> = log
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let fork_request = requests
            .iter()
            .find(|v| v["method"] == "thread/fork")
            .unwrap();
        assert_eq!(
            fork_request["params"]["config"]["hooks"]["state"]["user"]["enabled"],
            false
        );
        assert!(!log.contains("turn/interrupt"));
        assert!(log.contains("thread/fork"));
        assert!(!log.contains("thread/resume"));
        let fork: Value = log
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|value| value["method"] == "thread/fork")
            .unwrap();
        assert_eq!(
            fork["params"]["config"]["mcp_servers"]["inherited"]["enabled"],
            false
        );
    }

    #[tokio::test]
    async fn usage_and_billing_survive_an_exchange_error() {
        let body = r#"
printf '%s\n' '{"id":2,"result":{"thread":{"id":"fork","modelProvider":"openai"},"model":"resolved"}}'
while IFS= read -r line; do
  case "$line" in
    *'"method":"turn/start"'*)
      printf '%s\n' '{"method":"thread/tokenUsage/updated","params":{"threadId":"fork","tokenUsage":{"last":{"inputTokens":100,"cachedInputTokens":30,"outputTokens":5}}}}'
      break ;;
  esac
done
break
"#;
        let (reply, _) = stub(body, std::time::Duration::from_secs(3)).await;
        let reply = reply.unwrap();
        assert!(reply.answer.unwrap_err().contains("exited"));
        assert_eq!(reply.model.as_deref(), Some("resolved"));
        let SessionCopyCost::Cli { usage, billing } = reply.cost else {
            panic!("expected CLI usage");
        };
        assert_eq!(billing.provider_id(), "chatgpt-plan");
        let usage = usage.unwrap();
        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.cache_read_tokens, 30);
        assert_eq!(usage.output_tokens, 5);
    }

    #[tokio::test]
    async fn tools_are_declined_interrupted_and_capped() {
        let body = r#"
printf '%s\n' '{"id":2,"result":{"thread":{"id":"fork"}}}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$SQ_LOG"
  case "$line" in
    *'"method":"turn/start"'*)
      printf '%s\n' '{"id":3,"result":{"turn":{"id":"turn"}}}'
      printf '%s\n' '{"method":"item/started","params":{"threadId":"fork","item":{"type":"commandExecution","id":"tool"}}}'
      printf '%s\n' '{"id":"approval","method":"item/commandExecution/requestApproval","params":{}}' ;;
    *'"method":"turn/interrupt"'*)
      printf '%s\n' '{"method":"item/completed","params":{"threadId":"fork","item":{"type":"commandExecution","id":"tool","status":"declined"}}}'
      printf '%s\n' '{"method":"item/completed","params":{"threadId":"fork","item":{"type":"fileChange","id":"patch","status":"declined"}}}'
      printf '%s\n' '{"method":"turn/completed","params":{"threadId":"fork","turn":{"id":"turn","status":"interrupted"}}}'
      printf '%s\n' '{"id":4,"error":{"code":-32600,"message":"turn already finished"}}' ;;
  esac
done
"#;
        let (reply, log) = stub(body, std::time::Duration::from_secs(3)).await;
        assert_eq!(
            reply.unwrap().answer.unwrap_err(),
            kept_reaching_for_tools("Codex")
        );
        assert_eq!(log.matches("turn/start").count(), SIDE_QUESTION_MAX_TURNS);
        assert!(log.contains("decline"));
        assert!(log.contains(SIDE_QUESTION_TOOL_REFUSAL));
        assert!(!log.contains("accept"));
    }

    #[tokio::test]
    async fn unverifiable_guard_never_starts_a_turn() {
        let mut invalid = vec![
            json!({"id":6,"error":{"message":"unknown hooks/list"}}),
            json!({"id":6,"result":{}}),
            json!({"id":6,"result":{"data":[]}}),
        ];
        for (field, value) in [
            ("enabled", json!(false)),
            ("async", json!(true)),
            ("trustStatus", json!("untrusted")),
            ("command", json!("echo allow")),
            ("matcher", json!("Bash")),
            ("handlerType", json!("prompt")),
            ("eventName", json!("postToolUse")),
        ] {
            let mut reply = valid_guard();
            reply["result"]["data"][0]["hooks"][0][field] = value;
            invalid.push(reply);
        }
        let mut errors = valid_guard();
        errors["result"]["data"][0]["errors"] = json!([{"message":"bad hook"}]);
        invalid.push(errors);
        for reply in invalid {
            let (result, log) = stub_with_guard(
                r#"printf '%s\n' '{"id":2,"result":{"thread":{"id":"fork"}}}'"#,
                std::time::Duration::from_secs(3),
                json!({"id":5,"result":{"config":{"mcp_servers":{}}}}),
                reply,
            )
            .await;
            assert!(result.unwrap_err().to_string().contains("Update Codex"));
            assert!(!log.contains("turn/start"), "{log}");
        }
    }

    #[tokio::test]
    async fn enabled_unmanaged_hooks_never_start_a_turn() {
        for extra in [
            json!({"key":"user","source":"user","enabled":true,"isManaged":false}),
            json!({"key":"unknown","source":"project","enabled":true}),
            json!({"key":"unknown","source":"plugin","isManaged":false}),
        ] {
            let source = extra["source"].as_str().unwrap();
            let mut reply = valid_guard();
            reply["result"]["data"][0]["hooks"]
                .as_array_mut()
                .unwrap()
                .push(extra.clone());
            let (result, log) = stub_with_guard(
                r#"printf '%s\n' '{"id":2,"result":{"thread":{"id":"fork"}}}'"#,
                std::time::Duration::from_secs(3),
                json!({"id":5,"result":{"config":{"mcp_servers":{}}}}),
                reply,
            )
            .await;
            let error = result.unwrap_err().to_string();
            assert!(error.contains(source), "{error}");
            assert!(error.contains("Update Codex"));
            assert!(!log.contains("turn/start"));
        }
    }

    #[test]
    fn untrusted_guard_reports_guard_verification_failure() {
        let mut reply = valid_guard();
        reply["result"]["data"][0]["hooks"][0]["trustStatus"] = json!("untrusted");
        let error = verify_fork_hooks(&reply["result"]).unwrap_err().to_string();
        assert!(error.contains("cannot verify the side-question tool guard"));
    }

    #[test]
    fn managed_and_disabled_hooks_are_allowed() {
        let mut reply = valid_guard();
        reply["result"]["data"][0]["hooks"]
            .as_array_mut()
            .unwrap()
            .extend([
                json!({"key":"policy","source":"policy","enabled":true,"isManaged":true}),
                json!({"key":"user","source":"user","enabled":false,"isManaged":false}),
            ]);
        verify_fork_hooks(&reply["result"]).unwrap();
    }

    #[tokio::test]
    async fn completed_tool_prevents_retry_and_preserves_usage() {
        let body = r#"
printf '%s\n' '{"id":2,"result":{"thread":{"id":"fork"}}}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$SQ_LOG"
  case "$line" in
    *'"method":"turn/start"'*)
      printf '%s\n' '{"method":"item/completed","params":{"threadId":"fork","item":{"type":"commandExecution","id":"fast","aggregatedOutput":"secret"}}}'
      printf '%s\n' '{"method":"thread/tokenUsage/updated","params":{"threadId":"fork","tokenUsage":{"last":{"inputTokens":10,"outputTokens":2}}}}' ;;
    *'"method":"turn/interrupt"'*)
      printf '%s\n' '{"method":"turn/completed","params":{"threadId":"fork","turn":{"id":"turn","status":"interrupted"}}}' ;;
  esac
done
"#;
        for status in [None, Some("completed"), Some("failed")] {
            let body = match status {
                Some(status) => body.replace(
                    "\"id\":\"fast\"",
                    &format!("\"id\":\"fast\",\"status\":\"{status}\""),
                ),
                None => body.to_owned(),
            };
            let (reply, log) = stub(&body, std::time::Duration::from_secs(3)).await;
            let reply = reply.unwrap();
            assert!(reply.answer.unwrap_err().contains("completed a tool"));
            assert_eq!(reply.cost.cli_usage().unwrap().input_tokens, 10);
            assert_eq!(log.matches("turn/start").count(), 1);
        }
    }

    #[test]
    fn inherited_hooks_are_disabled_without_disabling_policy_or_guard() {
        let result = json!({"data":[{"errors":[],"hooks":[
            {"key":"user","isManaged":false},
            {"key":"project","isManaged":false},
            {"key":"policy","isManaged":true},
            {"key":GUARD_KEY,"isManaged":false}
        ]}]});
        let config = fork_hook_config(&result).unwrap();
        assert_eq!(config["hooks"]["state"]["user"], json!({"enabled":false}));
        assert_eq!(
            config["hooks"]["state"]["project"],
            json!({"enabled":false})
        );
        assert!(config["hooks"]["state"].get("policy").is_none());
        assert_eq!(config["hooks"]["state"][GUARD_KEY]["enabled"], true);
        assert!(config["hooks"]["state"][GUARD_KEY]["trusted_hash"].is_string());
        for malformed in [
            json!({}),
            json!({"data":[]}),
            json!({"data":[{"errors":[],"hooks":[{"key":"unknown"}]}]}),
        ] {
            assert!(fork_hook_config(&malformed).is_err());
        }
    }

    #[test]
    fn fork_is_ephemeral_and_confined() {
        let request = fork_params("main", std::path::Path::new("/project"), Some("model"));
        assert_eq!(request["threadId"], "main");
        assert_eq!(request["ephemeral"], true);
        assert_eq!(request["excludeTurns"], true);
        assert_eq!(request["sandbox"], "read-only");
        assert_eq!(request["approvalPolicy"], "never");
        assert_eq!(request["config"]["mcp_servers"], json!({}));
    }

    #[test]
    fn only_conversation_items_are_allowed() {
        for kind in [
            "commandExecution",
            "fileChange",
            "mcpToolCall",
            "webSearch",
            "futureTool",
        ] {
            assert!(is_tool_item(&json!({"type": kind})));
        }
        for kind in [
            "agentMessage",
            "userMessage",
            "reasoning",
            "plan",
            "contextCompaction",
        ] {
            assert!(!is_tool_item(&json!({"type": kind})));
        }
    }
}
