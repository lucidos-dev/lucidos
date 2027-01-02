use super::*;
use crate::codex::CodexConfig;
use crate::runtime::agent_runtime::ToolCallStatus;
use crate::runtime::agent_runtime::{
    AgentEvent, AgentInput, AgentPermissionRequest, ControlRequest, InputWithdrawal,
    WithdrawRequest,
};
use crate::runtime::stub_executable::write_stub_executable;
use std::path::{Path, PathBuf};

struct StubSession {
    _tmp: tempfile::TempDir,
    requests_log: PathBuf,
    events_rx: tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
    input_tx: tokio::sync::mpsc::UnboundedSender<AgentInput>,
    control_tx: tokio::sync::mpsc::UnboundedSender<ControlRequest>,
    withdraw_tx: tokio::sync::mpsc::UnboundedSender<WithdrawRequest>,
    permission_rx: tokio::sync::mpsc::UnboundedReceiver<AgentPermissionRequest>,
    cancel: CancellationToken,
}

fn stub_script(turn_body: &str) -> String {
    format!(
        r##"#!/bin/sh
LOG="$STUB_LOG"
auth=apiKey
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"id":%s,"result":{{"userAgent":"stub/0.139.0"}}}}\n' "$id"
      ;;
    *'"method":"thread/start"'*|*'"method":"thread/resume"'*)
      printf '{{"id":%s,"result":{{"thread":{{"id":"t-1"}},"model":"gpt-5.5","modelProvider":"openai"}}}}\n' "$id"
      ;;
    *'"method":"config/read"'*)
      printf '{{"id":%s,"result":{{"config":{{"chatgpt_base_url":"https://chatgpt.com/backend-api"}}}}}}\n' "$id"
      ;;
    *'"method":"modelProvider/list"'*)
      printf '{{"id":%s,"result":{{"defaultProviderId":"openai","data":[{{"id":"openai","baseUrl":null,"settings":{{"type":"openai"}}}}]}}}}\n' "$id"
      ;;
    *'"method":"account/read"'*)
      printf '{{"id":%s,"result":{{"requiresOpenaiAuth":true,"account":{{"type":"%s"}}}}}}\n' "$id" "$auth"
      ;;
    *'"method":"turn/start"'*)
      printf '{{"id":%s,"result":{{"turn":{{"id":"turn-1","items":[],"status":"inProgress"}}}}}}\n' "$id"
      printf '{{"method":"turn/started","params":{{"threadId":"t-1","turn":{{"id":"turn-1","items":[],"status":"inProgress"}}}}}}\n'
      {turn_body}
      ;;
    *'"method":"turn/interrupt"'*)
      printf '{{"id":%s,"result":{{}}}}\n' "$id"
      printf '{{"method":"turn/completed","params":{{"threadId":"t-1","turn":{{"id":"turn-1","items":[],"status":"interrupted"}}}}}}\n'
      ;;
    *'"result":{{"decision":'*)
      # Approval answered — finish the held turn.
      printf '{{"method":"turn/completed","params":{{"threadId":"t-1","turn":{{"id":"turn-1","items":[],"status":"completed"}}}}}}\n'
      ;;
  esac
done
"##
    )
}

const STUB_SESSION_CONTEXT: &str = "SESSION CONTEXT: branch `stub-branch`";

async fn rejected_steer_is_delivered_once(error: &str, terminal_first: bool, unsupported: bool) {
    rejected_steer_policy(error, terminal_first, unsupported, false).await;
}

async fn rejected_steer_policy(
    error: &str,
    terminal_first: bool,
    unsupported: bool,
    ceiling: bool,
) {
    let finish = r#"printf '{"method":"turn/completed","params":{"threadId":"t-1","turn":{"id":"turn-1","status":"completed"}}}\n'"#;
    let body = format!("turns=$((turns+1))\n      if [ \"$turns\" -gt 1 ]; then {finish}; fi");
    let rejection =
        format!(r#"printf '{{"id":%s,"error":{{"code":-32601,"message":"{error}"}}}}\n' "$id""#);
    let live_body = if terminal_first {
        format!("{finish}\n      {rejection}")
    } else if unsupported && !ceiling {
        rejection
    } else {
        format!("{rejection}\n      {finish}")
    };
    let handler = format!(
        r#"    *'"method":"turn/steer"'*)
      case "$line" in
        *'"input":[]'*) printf '{{"id":%s,"error":{{"code":-32600,"message":"thread not found"}}}}\n' "$id" ;;
        *) {live_body} ;;
      esac
      ;;
    *'"method":"turn/start"'*)"#
    );
    let script = stub_script(&body)
        .replace("auth=apiKey", "auth=apiKey\nturns=0")
        .replace("    *'\"method\":\"turn/start\"'*)", &handler);
    let mut s = stub_driver_scripted(&script, None);
    let first = uuid::Uuid::new_v4();
    let followup = uuid::Uuid::new_v4();
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "Original work".into(),
            images: vec![],
            uuid: first,
        })
        .unwrap();
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Init {
            can_steer: true,
            ..
        }
    ));
    assert!(
        matches!(next_event(&mut s.events_rx).await, AgentEvent::InputRead { input } if input == first)
    );
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: ceiling,
            text: "Follow-up".into(),
            images: vec![],
            uuid: followup,
        })
        .unwrap();
    if unsupported {
        assert!(matches!(
            next_event(&mut s.events_rx).await,
            AgentEvent::SteerFallback {
                can_steer: false,
                interrupting,
            } if interrupting != ceiling
        ));
    }
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Result { .. }
    ));
    assert!(
        matches!(next_event(&mut s.events_rx).await, AgentEvent::InputRead { input } if input == followup)
    );
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Result { .. }
    ));
    let requests = std::fs::read_to_string(&s.requests_log).unwrap();
    assert_eq!(
        requests
            .lines()
            .filter(|line| line.contains("\"method\":\"turn/start\""))
            .count(),
        2
    );
    assert_eq!(
        requests
            .lines()
            .filter(|line| line.contains("\"method\":\"turn/steer\""))
            .count(),
        2,
        "probe plus one live attempt"
    );
    assert_eq!(
        requests.contains("\"method\":\"turn/interrupt\""),
        unsupported && !ceiling
    );
    drop(s.input_tx);
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Exited { .. }
    ));
}

#[tokio::test]
async fn turn_id_mismatch_queues_the_input_until_the_turn_finishes() {
    rejected_steer_is_delivered_once("expectedTurnId does not match active turn", false, false)
        .await;
}

#[tokio::test]
async fn terminal_before_steer_rejection_preserves_the_input() {
    rejected_steer_is_delivered_once("no active turn", true, false).await;
}

#[tokio::test]
async fn unsupported_live_steer_falls_back_without_losing_the_input() {
    rejected_steer_is_delivered_once("Method not found", false, true).await;
}

#[tokio::test]
async fn unsupported_probe_keeps_legacy_capability_without_using_the_version() {
    let handler = r#"    *'"method":"turn/steer"'*)
      printf '{"id":%s,"error":{"code":-32600,"message":"Invalid request: unknown variant turn/steer"}}\n' "$id"
      ;;
    *'"method":"turn/start"'*)"#;
    let script = stub_script(HAPPY_TURN_BODY)
        .replace("stub/0.139.0", "stub/999.0")
        .replace("    *'\"method\":\"turn/start\"'*)", handler);
    let mut s = stub_driver_scripted(&script, None);
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Init {
            can_steer: false,
            ..
        }
    ));
    drop(s.input_tx);
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Exited { .. }
    ));
}

#[tokio::test]
async fn mid_turn_input_steers_once_without_interrupting() {
    successful_steer(false).await;
}

#[tokio::test]
async fn a_terminal_before_steer_acceptance_waits_for_the_receipt() {
    successful_steer(true).await;
}

async fn successful_steer(terminal_first: bool) {
    let script = stub_script("").replace(
        "    *'\"method\":\"turn/start\"'*)",
        r#"    *'"method":"turn/steer"'*)
      case "$line" in
        *'"input":[]'*) printf '{"id":%s,"error":{"code":-32600,"message":"thread not found"}}\n' "$id" ;;
        *)
          printf '{"id":%s,"result":{"turnId":"turn-1"}}\n' "$id"
          printf '{"method":"item/completed","params":{"threadId":"t-1","item":{"id":"a","type":"agentMessage","phase":"final_answer","text":"Finished original work with the follow-up"}}}\n'
          printf '{"method":"turn/completed","params":{"threadId":"t-1","turn":{"id":"turn-1","status":"completed"}}}\n'
          ;;
      esac
      ;;
    *'"method":"turn/start"'*)"#,
    );
    let acknowledgement = r#"printf '{"id":%s,"result":{"turnId":"turn-1"}}\n' "$id""#;
    let terminal = r#"printf '{"method":"turn/completed","params":{"threadId":"t-1","turn":{"id":"turn-1","status":"completed"}}}\n'"#;
    let script = if terminal_first {
        script
            .replace(acknowledgement, "")
            .replace(terminal, &format!("{terminal}\n{acknowledgement}"))
    } else {
        script
    };
    let mut s = stub_driver_scripted(&script, None);
    let first = uuid::Uuid::new_v4();
    let followup = uuid::Uuid::new_v4();
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "Finish the implementation".into(),
            images: vec![
                crate::engine::types::ChatImage {
                    base64: "Qk06AAAAAAAAADYAAAAoAAAAAQAAAAEAAAABABgAAAAAAAQAAAAAAAAAAAAAAAAAAAAAAAAA/wAAAA==".into(),
                    mime_type: "image/bmp".into(),
                },
                unreadable_attachment(),
            ],
            uuid: first,
        })
        .unwrap();
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Init {
            can_steer: true,
            ..
        }
    ));
    assert!(
        matches!(next_event(&mut s.events_rx).await, AgentEvent::InputRead { input } if input == first)
    );
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: String::new(),
            images: vec![unreadable_attachment()],
            uuid: followup,
        })
        .unwrap();
    let mut reads = 0;
    let mut messages = 0;
    for _ in 0..2 {
        match next_event(&mut s.events_rx).await {
            AgentEvent::InputRead { input } if input == followup => reads += 1,
            AgentEvent::Message { .. } => messages += 1,
            other => panic!("unexpected event before receipt and terminal: {other:?}"),
        }
    }
    assert_eq!((reads, messages), (1, 1));
    let AgentEvent::Result {
        error: None,
        turn_end: Some(turn_end),
        ..
    } = next_event(&mut s.events_rx).await
    else {
        panic!("expected an error-free Result with turn-end facts");
    };
    assert_eq!(
        turn_end,
        crate::engine::thread_events::TurnEndFacts {
            status: crate::engine::thread_events::TurnEndStatus::Completed,
            final_answer: true,
            agent_messages: 1,
            steered_inputs: 1,
            last_item: Some("agentMessage".to_string()),
        },
        "the turn end records the steer Codex accepted"
    );
    let requests: Vec<serde_json::Value> = std::fs::read_to_string(&s.requests_log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r["method"] == "turn/start")
            .count(),
        1
    );
    assert!(!requests.iter().any(|r| r["method"] == "turn/interrupt"));
    let steer = requests
        .iter()
        .find(|r| r["method"] == "turn/steer" && r["params"]["expectedTurnId"] == "turn-1")
        .expect("steer targets the live turn");
    assert_eq!(steer["params"]["threadId"], "t-1");
    let start = requests
        .iter()
        .find(|r| r["method"] == "turn/start")
        .unwrap();
    let initial = start["params"]["input"].as_array().unwrap();
    assert_eq!(initial.len(), 2, "{initial:?}");
    let text = initial[0]["text"].as_str().unwrap();
    assert!(
        text.contains("Finish the implementation") && text.contains("omitted"),
        "{text}"
    );
    assert_eq!(initial[1]["type"], "localImage");
    assert!(initial[1]["path"].as_str().unwrap().ends_with(".jpg"));

    let follow_up = steer["params"]["input"].as_array().unwrap();
    assert_eq!(follow_up.len(), 1, "{follow_up:?}");
    assert_eq!(follow_up[0]["type"], "text");
    assert!(follow_up[0]["text"].as_str().unwrap().contains("omitted"));
    drop(s.input_tx);
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Exited { .. }
    ));
}

fn unreadable_attachment() -> crate::engine::types::ChatImage {
    crate::engine::types::ChatImage {
        base64: "AAAA".into(),
        mime_type: "image/heic".into(),
    }
}

fn stub_driver(turn_body: &str, resume: Option<&str>) -> StubSession {
    stub_driver_scripted(&stub_script(turn_body), resume)
}

fn stub_driver_scripted(stub: &str, resume: Option<&str>) -> StubSession {
    stub_driver_with_env(stub, resume, Vec::new())
}

fn stub_driver_with_env(
    stub: &str,
    resume: Option<&str>,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
) -> StubSession {
    stub_driver_with_timeout(stub, resume, env, HANDSHAKE_STEP_TIMEOUT)
}

fn stub_driver_with_timeout(
    stub: &str,
    resume: Option<&str>,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    handshake_step_timeout: std::time::Duration,
) -> StubSession {
    stub_driver_with_options(
        stub,
        resume,
        env,
        Some(STUB_SESSION_CONTEXT.into()),
        handshake_step_timeout,
    )
}

fn stub_driver_with_options(
    stub: &str,
    resume: Option<&str>,
    mut env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    session_context: Option<crate::runtime::agent_runtime::SessionContextBlock>,
    handshake_step_timeout: std::time::Duration,
) -> StubSession {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let requests_log = tmp.path().join("requests.log");
    let script = tmp.path().join("codex-stub.sh");
    write_stub_executable(&script, stub);

    env.push(("STUB_LOG".into(), requests_log.clone().into_os_string()));
    let config = CodexConfig {
        codex_bin: script.into_os_string(),
        worktree_path: tmp.path().to_path_buf(),
        image_scratch: Some(tmp.path().to_owned()),
        system_prompt: Some("SYSPROMPT".into()),
        session_context,
        model: None,
        reasoning_effort: None,
        sandbox_writable_roots: Vec::new(),
        sandbox: crate::runtime::agent_sandbox::Sandbox::unsandboxed(),
        login_shell: true,
        env_removed: Vec::new(),
        env,
    };
    let (events_tx, events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (input_tx, input_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control_tx, control_rx) = tokio::sync::mpsc::unbounded_channel();
    let (withdraw_tx, withdraw_rx) = tokio::sync::mpsc::unbounded_channel();
    let (permission_tx, permission_rx) = tokio::sync::mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    tokio::spawn(app_server_driver_task_with_timeout(
        config,
        resume.map(str::to_string),
        events_tx,
        input_rx,
        control_rx,
        withdraw_rx,
        permission_tx,
        cancel.clone(),
        handshake_step_timeout,
    ));
    StubSession {
        _tmp: tmp,
        requests_log,
        events_rx,
        input_tx,
        control_tx,
        withdraw_tx,
        permission_rx,
        cancel,
    }
}

#[tokio::test]
async fn standing_deny_hook_must_be_verified_before_the_first_turn() {
    let handler = r#"    *'"method":"hooks/list"'*)
      printf '{"id":%s,"result":{"data":[]}}\n' "$id"
      ;;
    *'"method":"turn/start"'*)"#;
    let script = stub_script("").replace("    *'\"method\":\"turn/start\"'*)", handler);
    let mut session = stub_driver_with_env(
        &script,
        None,
        vec![("LUCIDOS_THREAD_ID".into(), "test".into())],
    );
    session
        .input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "First turn".into(),
            images: vec![],
            uuid: uuid::Uuid::new_v4(),
        })
        .unwrap();
    let mut refused = false;
    loop {
        match next_event(&mut session.events_rx).await {
            AgentEvent::Result { error, .. } => {
                assert!(error
                    .unwrap()
                    .contains("could not verify the standing deny hook"));
                refused = true;
            }
            AgentEvent::Exited { .. } => break,
            _ => {}
        }
    }
    assert!(refused);
    let requests = std::fs::read_to_string(&session.requests_log).unwrap();
    assert!(requests.contains("\"method\":\"hooks/list\""));
    assert!(!requests.contains("\"method\":\"turn/start\""));
}

async fn next_event(rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>) -> AgentEvent {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let event = rx.recv().await.expect("events channel open");
            if !matches!(event, AgentEvent::BillingObserved { .. }) {
                break event;
            }
        }
    })
    .await
    .expect("event within 30s")
}

#[tokio::test]
async fn effective_account_and_config_are_observed_before_usage_on_resume() {
    let mut s = stub_driver(HAPPY_TURN_BODY, Some("t-1"));
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "ping".into(),
            images: vec![],
            uuid: uuid::Uuid::new_v4(),
        })
        .unwrap();
    let mut provider = None;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            match s.events_rx.recv().await.expect("open") {
                AgentEvent::BillingObserved { attribution } => {
                    provider = Some(attribution.provider_id())
                }
                AgentEvent::Usage { .. } => break,
                _ => {}
            }
        }
    })
    .await
    .expect("usage arrives");
    assert_eq!(provider, Some("openai"));
    let requests = logged_requests(&s.requests_log);
    let position = |method: &str| {
        requests
            .iter()
            .position(|line| line.contains(method))
            .unwrap()
    };
    assert!(position("account/read") < position("turn/start"));
    assert!(position("config/read") < position("turn/start"));
    assert!(position("modelProvider/list") < position("turn/start"));
    s.cancel.cancel();
}

#[tokio::test]
async fn codex_resume_startup_snapshot_precedes_new_process_billing_without_losing_counts() {
    let branch = r#"    *'"method":"thread/start"'*|*'"method":"thread/resume"'*)"#;
    let startup = r#"      printf '{"method":"thread/tokenUsage/updated","params":{"threadId":"t-1","turnId":"old-turn","tokenUsage":{"last":{"inputTokens":10,"cachedInputTokens":4,"outputTokens":2}}}}\n'"#;
    let script = stub_script(HAPPY_TURN_BODY)
        .replace(branch, &format!("{branch}\n{startup}"))
        .replace("auth=apiKey", "auth=chatgpt");
    let mut s = stub_driver_scripted(&script, Some("t-1"));
    let first = next_event(&mut s.events_rx).await;
    assert!(matches!(first, AgentEvent::UsageRestored { snapshot }
        if snapshot.input_tokens == 6 && snapshot.cache_read_tokens == 4
            && snapshot.output_tokens == 2));
    assert_eq!(
        billing_for_next_turn(&mut s).await.provider_id(),
        "chatgpt-plan"
    );
    s.cancel.cancel();
}

async fn billing_for_next_turn(
    s: &mut StubSession,
) -> crate::runtime::billing_provider::BillingAttribution {
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "ping".into(),
            images: vec![],
            uuid: uuid::Uuid::new_v4(),
        })
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let mut billing = None;
        loop {
            match s.events_rx.recv().await.expect("open") {
                AgentEvent::BillingObserved { attribution } => billing = Some(attribution),
                AgentEvent::Usage { .. } => {
                    return billing.expect("fresh observation precedes usage")
                }
                _ => {}
            }
        }
    })
    .await
    .expect("usage arrives even without billing support")
}

#[tokio::test]
async fn billing_is_reobserved_for_each_turn_after_account_changes() {
    let script = stub_script(HAPPY_TURN_BODY)
        .replace("LOG=", "reads=0\nLOG=")
        .replace("*'\"method\":\"account/read\"'*)", "*'\"method\":\"account/read\"'*)\nreads=$((reads + 1))\n[ \"$reads\" -lt 2 ] || auth=chatgpt");
    let mut s = stub_driver_scripted(&script, None);
    let first = billing_for_next_turn(&mut s).await;
    let second = billing_for_next_turn(&mut s).await;
    s.cancel.cancel();
    assert_eq!(first.provider_id(), "openai");
    assert_eq!(second.provider_id(), "chatgpt-plan");
    let requests = logged_requests(&s.requests_log);
    assert_eq!(
        requests
            .iter()
            .filter(|line| line.contains("modelProvider/list"))
            .count(),
        2
    );
}

#[tokio::test]
async fn billing_timeout_and_custom_endpoint_never_inherit_openai() {
    for script in [
        stub_script(HAPPY_TURN_BODY).replace("account/read", "unsupported-account-read"),
        stub_script(HAPPY_TURN_BODY)
            .replace("modelProvider/list", "unsupported-model-provider-list"),
        stub_script(HAPPY_TURN_BODY).replace("config/read", "unsupported-config-read"),
        stub_script(HAPPY_TURN_BODY).replace(
            r#"https://chatgpt.com/backend-api"#,
            r#"https://example.com/v1"#,
        ),
        stub_script(HAPPY_TURN_BODY)
            .replace(r#""baseUrl":null"#, r#""baseUrl":"https://example.com/v1""#),
    ] {
        let mut s = stub_driver_scripted(&script, Some("t-1"));
        let billing = billing_for_next_turn(&mut s).await;
        s.cancel.cancel();
        assert_eq!(billing.provider_id(), "unknown");
    }
}

#[tokio::test]
async fn a_late_account_reply_cannot_relabel_usage_after_the_timeout() {
    let body = format!(
        r#"printf '{{"id":%s,"result":{{"requiresOpenaiAuth":true,"account":{{"type":"apiKey"}}}}}}\n' "$late_id"
{HAPPY_TURN_BODY}"#
    );
    let script = stub_script(&body).replace(
        r#"printf '{"id":%s,"result":{"requiresOpenaiAuth":true,"account":{"type":"%s"}}}\n' "$id" "$auth""#,
        "late_id=$id",
    );
    assert!(
        script.contains("late_id=$id"),
        "stub replacement must match"
    );
    let mut s = stub_driver_scripted(&script, None);
    let billing = billing_for_next_turn(&mut s).await;
    s.cancel.cancel();
    assert_eq!(billing.provider_id(), "unknown");
}

#[tokio::test]
async fn a_late_provider_reply_cannot_relabel_usage_after_the_timeout() {
    let response = r#"printf '{"id":%s,"result":{"defaultProviderId":"openai","data":[{"id":"openai","baseUrl":null,"settings":{"type":"openai"}}]}}\n' "$id""#;
    let body = format!("{}\n{HAPPY_TURN_BODY}", response.replace("$id", "$late_id"));
    let script = stub_script(&body).replacen(response, "late_id=$id", 1);
    assert!(
        script.contains("late_id=$id"),
        "stub replacement must match"
    );
    let mut s = stub_driver_scripted(&script, None);
    let billing = billing_for_next_turn(&mut s).await;
    s.cancel.cancel();
    assert_eq!(billing.provider_id(), "unknown");
}

fn logged_requests(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

const HAPPY_TURN_BODY: &str = r#"printf '{"method":"item/agentMessage/delta","params":{"threadId":"t-1","turnId":"turn-1","itemId":"i1","delta":"po"}}\n'
      printf '{"method":"item/agentMessage/delta","params":{"threadId":"t-1","turnId":"turn-1","itemId":"i1","delta":"ng"}}\n'
      printf '{"method":"item/completed","params":{"threadId":"t-1","turnId":"turn-1","completedAtMs":1,"item":{"id":"i1","type":"agentMessage","text":"pong"}}}\n'
      printf '{"method":"thread/tokenUsage/updated","params":{"threadId":"t-1","turnId":"turn-1","tokenUsage":{"last":{"inputTokens":10,"cachedInputTokens":4,"outputTokens":2,"reasoningOutputTokens":0,"totalTokens":12},"total":{"inputTokens":10,"cachedInputTokens":4,"outputTokens":2,"reasoningOutputTokens":0,"totalTokens":12}}}}\n'
      printf '{"method":"turn/completed","params":{"threadId":"t-1","turn":{"id":"turn-1","items":[],"status":"completed"}}}\n'"#;

#[tokio::test]
async fn handshake_turn_streams_deltas_and_results_then_exits_on_close() {
    let mut s = stub_driver(HAPPY_TURN_BODY, None);
    let ping = uuid::Uuid::new_v4();
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "ping".into(),
            images: vec![],
            uuid: ping,
        })
        .expect("send input");

    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Init { session_id, model: Some(m), .. }
            if session_id == "t-1" && m == "gpt-5.5"
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::InputRead { input } if input == ping
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Message { text, .. } if text == "po"
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Message { text, .. } if text == "ng"
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Usage {
            input_tokens: 6,
            cache_read_tokens: 4,
            output_tokens: 2,
            ..
        }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Result { text, error: None, .. } if text == "pong"
    ));

    drop(s.input_tx);
    drop(s.control_tx);
    let exited = next_event(&mut s.events_rx).await;
    assert!(matches!(exited, AgentEvent::Exited { .. }));
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), s.events_rx.recv())
            .await
            .expect("channel should close")
            .is_none(),
        "events channel must close after Exited"
    );

    let requests = logged_requests(&s.requests_log);
    assert!(requests[0].contains(r#""method":"initialize""#));
    assert!(
        requests
            .iter()
            .any(|r| r.contains(r#""method":"initialized""#)),
        "initialized notification must follow the initialize response"
    );
    let thread_req = requests
        .iter()
        .find(|r| r.contains(r#""method":"thread/start""#))
        .expect("fresh session must thread/start");
    assert!(
        thread_req.contains("SYSPROMPT"),
        "developerInstructions must carry the engine system prompt"
    );
    assert!(
        thread_req.contains(r#""approvalPolicy":"on-request""#),
        "approval policy must be on-request"
    );
    let turn_req = requests
        .iter()
        .find(|r| r.contains(r#""method":"turn/start""#))
        .expect("turn/start sent");
    assert!(turn_req.contains("ping"));
    assert!(
        turn_req.contains(STUB_SESSION_CONTEXT),
        "a fresh thread's first turn carries the session context"
    );
}

const SUB_AGENT_TURN_END_BODY: &str = r#"printf '{"method":"item/started","params":{"threadId":"t-1","turnId":"turn-1","item":{"id":"c1","type":"commandExecution","command":"./harden.sh","commandActions":[],"cwd":"/wt","status":"inProgress"}}}\n'
      printf '{"method":"turn/completed","params":{"threadId":"t-sub","turn":{"id":"turn-sub","items":[],"status":"completed"}}}\n'
      printf '{"method":"item/completed","params":{"threadId":"t-1","turnId":"turn-1","item":{"id":"c1","type":"commandExecution","command":"./harden.sh","commandActions":[],"cwd":"/wt","status":"completed","aggregatedOutput":"ok","exitCode":0}}}\n'
      printf '{"method":"turn/completed","params":{"threadId":"t-1","turn":{"id":"turn-1","items":[],"status":"completed"}}}\n'"#;

#[tokio::test]
async fn a_sub_agents_turn_end_does_not_end_the_session_turn() {
    let mut s = stub_driver(SUB_AGENT_TURN_END_BODY, None);
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "go".into(),
            images: vec![],
            uuid: uuid::Uuid::new_v4(),
        })
        .expect("send input");

    let mut seen = Vec::new();
    loop {
        let ev = next_event(&mut s.events_rx).await;
        let done = matches!(ev, AgentEvent::Result { .. });
        seen.push(ev);
        if done {
            break;
        }
    }
    assert!(
        seen.iter().any(|e| matches!(
            e,
            AgentEvent::ToolResult { id, status, .. } if id == "c1" && status == &ToolCallStatus::Success
        )),
        "the command must finish normally, not as abandoned: {seen:?}"
    );
    assert!(
        !seen.iter().any(|e| matches!(
            e,
            AgentEvent::ToolResult { status, .. } if status == &ToolCallStatus::Error
        )),
        "no abandoned tool result: {seen:?}"
    );
}

#[tokio::test]
async fn resume_uses_thread_resume_with_stored_id() {
    let mut s = stub_driver(HAPPY_TURN_BODY, Some("sid-9"));
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "follow up".into(),
            images: vec![],
            uuid: uuid::Uuid::new_v4(),
        })
        .unwrap();
    for _ in 0..5 {
        let _ = next_event(&mut s.events_rx).await;
    }
    let requests = logged_requests(&s.requests_log);
    let resume_req = requests
        .iter()
        .find(|r| r.contains(r#""method":"thread/resume""#))
        .expect("resume must use thread/resume");
    assert!(resume_req.contains(r#""threadId":"sid-9""#));
    assert!(
        !requests
            .iter()
            .any(|r| r.contains(r#""method":"thread/start""#)),
        "resume must not start a fresh thread"
    );
    assert!(
        !requests.iter().any(|r| r.contains(STUB_SESSION_CONTEXT)),
        "a resumed thread already holds its session context"
    );
    s.cancel.cancel();
}

#[tokio::test]
async fn approval_round_trip_accept_reaches_the_child() {
    let turn_body = r#"printf '{"id":100,"method":"item/commandExecution/requestApproval","params":{"threadId":"t-1","turnId":"turn-1","itemId":"i7","command":"sudo ls","cwd":"/wt","startedAtMs":1}}\n'"#;
    let mut s = stub_driver(turn_body, None);
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "go".into(),
            images: vec![],
            uuid: uuid::Uuid::new_v4(),
        })
        .unwrap();

    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Init { .. }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::InputRead { .. }
    ));

    let req = tokio::time::timeout(std::time::Duration::from_secs(30), s.permission_rx.recv())
        .await
        .expect("permission request within 30s")
        .expect("permission channel open");
    assert_eq!(req.id, "i7");
    assert_eq!(req.tool_name, "command_execution");
    assert_eq!(req.input["command"], "sudo ls");
    req.respond.send(true).expect("driver waits for decision");

    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Result { error: None, .. }
    ));
    let requests = logged_requests(&s.requests_log);
    let decision = requests
        .iter()
        .find(|r| r.contains(r#""decision":"accept""#))
        .expect("accept decision must reach the child");
    assert!(
        decision.contains(r#""id":100"#),
        "decision must answer the server request's id; got {decision}"
    );
    s.cancel.cancel();
}

#[tokio::test]
async fn approval_gated_item_started_does_not_emit_tool_use_until_acceptance() {
    let turn_body = r#"printf '{"id":100,"method":"item/commandExecution/requestApproval","params":{"threadId":"t-1","turnId":"turn-1","itemId":"i7","command":"sudo ls","cwd":"/wt","startedAtMs":1}}\n'
      printf '{"method":"item/started","params":{"threadId":"t-1","turnId":"turn-1","startedAtMs":2,"item":{"id":"i7","type":"commandExecution","command":"sudo ls","commandActions":[],"cwd":"/wt","status":"inProgress"}}}\n'"#;
    let mut s = stub_driver(turn_body, None);
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "go".into(),
            images: vec![],
            uuid: uuid::Uuid::new_v4(),
        })
        .unwrap();

    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Init { .. }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::InputRead { .. }
    ));
    let req = tokio::time::timeout(std::time::Duration::from_secs(30), s.permission_rx.recv())
        .await
        .expect("permission request within 30s")
        .expect("permission channel open");

    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), s.events_rx.recv())
            .await
            .is_err(),
        "item/started while the approval card is pending must not emit ToolUse"
    );

    req.respond.send(true).expect("driver waits for decision");
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::ToolUse { name, id, .. } if name == "command_execution" && id == "i7"
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::ToolResult { status: ToolCallStatus::Error, id, .. } if id == "i7"
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Result { error: None, .. }
    ));
    s.cancel.cancel();
}

#[tokio::test]
async fn approval_deny_sends_decline() {
    let turn_body = r#"printf '{"id":100,"method":"item/commandExecution/requestApproval","params":{"threadId":"t-1","turnId":"turn-1","itemId":"i8","command":"rm -rf /","cwd":"/wt","startedAtMs":1}}\n'"#;
    let mut s = stub_driver(turn_body, None);
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "go".into(),
            images: vec![],
            uuid: uuid::Uuid::new_v4(),
        })
        .unwrap();
    let _ = next_event(&mut s.events_rx).await;
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::InputRead { .. }
    ));
    let req = tokio::time::timeout(std::time::Duration::from_secs(30), s.permission_rx.recv())
        .await
        .expect("permission request within 30s")
        .expect("permission channel open");
    req.respond.send(false).expect("driver waits");
    let _ = next_event(&mut s.events_rx).await;
    let requests = logged_requests(&s.requests_log);
    assert!(
        requests
            .iter()
            .any(|r| r.contains(r#""decision":"decline""#)),
        "deny must reach the child as decline"
    );
    s.cancel.cancel();
}

async fn withdraw(s: &StubSession, input_uuid: uuid::Uuid) -> InputWithdrawal {
    let (reply, answer) = tokio::sync::oneshot::channel();
    s.withdraw_tx
        .send(WithdrawRequest { input_uuid, reply })
        .expect("driver alive");
    tokio::time::timeout(std::time::Duration::from_secs(10), answer)
        .await
        .expect("withdraw answered within 10s")
        .expect("driver answered")
}

fn input(text: &str) -> AgentInput {
    AgentInput {
        defer_on_steer_failure: false,
        text: text.into(),
        images: vec![],
        uuid: uuid::Uuid::new_v4(),
    }
}

#[tokio::test]
async fn withdraw_drops_a_queued_input_and_refuses_the_one_in_flight() {
    let turn_body = r#"printf '{"method":"item/started","params":{"threadId":"t-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"i9","type":"commandExecution","command":"sleep 99","commandActions":[],"cwd":"/wt","status":"inProgress"}}}\n'"#;
    let mut s = stub_driver(turn_body, None);
    let running = input("running");
    s.input_tx.send(running.clone()).unwrap();
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Init { .. }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::InputRead { .. }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::ToolUse { .. }
    ));

    let queued = input("queued report");
    s.input_tx.send(queued.clone()).unwrap();
    assert_eq!(withdraw(&s, queued.uuid).await, InputWithdrawal::Withdrawn);
    assert_eq!(
        withdraw(&s, running.uuid).await,
        InputWithdrawal::AlreadyRead
    );

    s.control_tx.send(ControlRequest::Interrupt).unwrap();
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::ToolResult { .. }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Result { .. }
    ));

    let next = input("next");
    s.input_tx.send(next.clone()).unwrap();
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::InputRead { input } if input == next.uuid
    ));
    let requests = logged_requests(&s.requests_log);
    assert!(
        !requests.iter().any(|r| r.contains("queued report")),
        "a withdrawn input must never reach turn/start: {requests:?}"
    );
    s.cancel.cancel();
}

#[tokio::test]
async fn interrupt_sends_turn_interrupt_and_turn_ends_canceled() {
    let turn_body = r#"printf '{"method":"item/started","params":{"threadId":"t-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"i9","type":"commandExecution","command":"sleep 99","commandActions":[],"cwd":"/wt","status":"inProgress"}}}\n'"#;
    let mut s = stub_driver(turn_body, None);
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "go".into(),
            images: vec![],
            uuid: uuid::Uuid::new_v4(),
        })
        .unwrap();
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Init { .. }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::InputRead { .. }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::ToolUse { .. }
    ));

    s.control_tx.send(ControlRequest::Interrupt).unwrap();

    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::ToolResult {
            status: ToolCallStatus::Error,
            ..
        }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Result { error: None, .. }
    ));
    let requests = logged_requests(&s.requests_log);
    let interrupt_req = requests
        .iter()
        .find(|r| r.contains(r#""method":"turn/interrupt""#))
        .expect("interrupt must ride the protocol, not a kill");
    assert!(interrupt_req.contains(r#""turnId":"turn-1""#));
    s.cancel.cancel();
}

#[tokio::test]
async fn child_death_mid_turn_synthesizes_failed_result() {
    let turn_body = r#"printf '{"method":"item/started","params":{"threadId":"t-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"i10","type":"commandExecution","command":"x","commandActions":[],"cwd":"/wt","status":"inProgress"}}}\n'
      exit 7"#;
    let mut s = stub_driver(turn_body, None);
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "go".into(),
            images: vec![],
            uuid: uuid::Uuid::new_v4(),
        })
        .unwrap();
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Init { .. }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::InputRead { .. }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::ToolUse { .. }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::ToolResult {
            status: ToolCallStatus::Error,
            ..
        }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Result { error: Some(_), .. }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Exited { .. }
    ));
}

#[tokio::test]
async fn an_unrequested_interrupt_fails_the_turn() {
    let turn_body = r#"printf '{"method":"turn/completed","params":{"threadId":"t-1","turn":{"id":"turn-1","items":[],"status":"interrupted"}}}\n'"#;
    let mut s = stub_driver(turn_body, None);
    s.input_tx.send(input("go")).unwrap();
    let error = loop {
        if let AgentEvent::Result { error, .. } = next_event(&mut s.events_rx).await {
            break error;
        }
    };
    assert_eq!(
        error.as_deref(),
        Some(crate::codex::UNREQUESTED_INTERRUPT_ERROR)
    );
    s.cancel.cancel();
}

#[tokio::test]
async fn cancellation_kills_session_and_emits_exited() {
    let mut s = stub_driver(HAPPY_TURN_BODY, None);
    s.cancel.cancel();
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Exited { .. }
    ));
}

#[tokio::test]
async fn stale_resume_falls_back_to_fresh_thread() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let requests_log = tmp.path().join("requests.log");
    let script = tmp.path().join("codex-stub.sh");
    write_stub_executable(
        &script,
        r##"#!/bin/sh
LOG="$STUB_LOG"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"id":%s,"result":{"userAgent":"stub/0.139.0"}}\n' "$id"
      ;;
    *'"method":"thread/resume"'*)
      printf '{"id":%s,"error":{"code":-32600,"message":"thread not found: sid-dead"}}\n' "$id"
      ;;
    *'"method":"thread/start"'*)
      printf '{"id":%s,"result":{"thread":{"id":"t-fresh"},"model":"gpt-5.5"}}\n' "$id"
      ;;
    *'"method":"turn/start"'*)
      printf '{"id":%s,"result":{"turn":{"id":"turn-1","items":[],"status":"inProgress"}}}\n' "$id"
      printf '{"method":"item/completed","params":{"threadId":"t-fresh","turnId":"turn-1","completedAtMs":1,"item":{"id":"i1","type":"agentMessage","text":"recovered"}}}\n'
      printf '{"method":"turn/completed","params":{"threadId":"t-fresh","turn":{"id":"turn-1","items":[],"status":"completed"}}}\n'
      ;;
  esac
done
"##,
    );
    let config = CodexConfig {
        codex_bin: script.into_os_string(),
        worktree_path: tmp.path().to_path_buf(),
        system_prompt: Some("SYSPROMPT".into()),
        image_scratch: None,
        session_context: Some(STUB_SESSION_CONTEXT.into()),
        model: None,
        reasoning_effort: None,
        sandbox_writable_roots: Vec::new(),
        sandbox: crate::runtime::agent_sandbox::Sandbox::unsandboxed(),
        login_shell: true,
        env_removed: Vec::new(),
        env: vec![(
            std::ffi::OsString::from("STUB_LOG"),
            requests_log.clone().into_os_string(),
        )],
    };
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (input_tx, input_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_control_tx, control_rx) = tokio::sync::mpsc::unbounded_channel();
    let (permission_tx, _permission_rx) = tokio::sync::mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    tokio::spawn(app_server_driver_task(
        config,
        Some("sid-dead".to_string()),
        events_tx,
        input_rx,
        control_rx,
        tokio::sync::mpsc::unbounded_channel().1,
        permission_tx,
        cancel.clone(),
    ));
    input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "continue please".into(),
            images: vec![],
            uuid: uuid::Uuid::new_v4(),
        })
        .unwrap();

    assert!(matches!(
        next_event(&mut events_rx).await,
        AgentEvent::Init { session_id, .. } if session_id == "t-fresh"
    ));
    assert!(matches!(
        next_event(&mut events_rx).await,
        AgentEvent::InputRead { .. }
    ));
    assert!(matches!(
        next_event(&mut events_rx).await,
        AgentEvent::Message { text, .. } if text == "recovered"
    ));
    assert!(matches!(
        next_event(&mut events_rx).await,
        AgentEvent::Result { error: None, .. }
    ));
    let requests = logged_requests(&requests_log);
    assert!(
        requests
            .iter()
            .any(|r| r.contains(r#""method":"thread/resume""#)),
        "resume must be attempted first"
    );
    assert!(
        requests
            .iter()
            .any(|r| r.contains(r#""method":"thread/start""#)),
        "fallback must start a fresh thread"
    );
    let turn_req = requests
        .iter()
        .find(|r| r.contains(r#""method":"turn/start""#))
        .expect("turn/start sent");
    assert!(
        turn_req.contains(&format!("{STUB_SESSION_CONTEXT}\\n\\ncontinue please")),
        "the fallen-back thread's first turn carries the session context: {turn_req}"
    );
    cancel.cancel();
}

#[tokio::test]
async fn a_rejected_turn_names_its_input_before_the_result() {
    let stub = r##"#!/bin/sh
LOG="$STUB_LOG"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"id":%s,"result":{"userAgent":"stub/0.139.0"}}\n' "$id"
      ;;
    *'"method":"thread/start"'*)
      printf '{"id":%s,"result":{"thread":{"id":"t-1"},"model":"gpt-5.5"}}\n' "$id"
      ;;
    *'"method":"turn/start"'*)
      printf '{"id":%s,"error":{"code":-32600,"message":"turn rejected"}}\n' "$id"
      ;;
  esac
done
"##;
    let mut s = stub_driver_scripted(stub, None);
    let rejected = uuid::Uuid::new_v4();
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "ping".into(),
            images: vec![],
            uuid: rejected,
        })
        .expect("send input");

    let mut named = false;
    loop {
        match next_event(&mut s.events_rx).await {
            AgentEvent::InputRead { .. } => panic!("a rejected turn read nothing"),
            AgentEvent::InputRejected { input } => {
                assert_eq!(input, rejected);
                named = true;
            }
            AgentEvent::Result { error, .. } => {
                assert!(error.is_some(), "the rejection is the turn's error");
                break;
            }
            _ => {}
        }
    }
    assert!(named, "the rejected input is named before the Result");

    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "again".into(),
            images: vec![],
            uuid: uuid::Uuid::new_v4(),
        })
        .expect("send input");
    while !matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Result { .. }
    ) {}
    let turns: Vec<String> = logged_requests(&s.requests_log)
        .into_iter()
        .filter(|r| r.contains(r#""method":"turn/start""#))
        .collect();
    assert_eq!(turns.len(), 2, "{turns:?}");
    for turn in &turns {
        assert!(turn.contains(STUB_SESSION_CONTEXT), "{turn}");
    }
    s.cancel.cancel();
}

#[tokio::test]
async fn a_child_that_dies_before_its_handshake_reports_its_words_and_code() {
    let mut s = stub_driver_scripted(
        "#!/bin/sh\necho 'Not signed in to https://claude-gateway.example.com' >&2\nexit 7\n",
        None,
    );
    let mut events = Vec::new();
    loop {
        let ev = next_event(&mut s.events_rx).await;
        let done = matches!(ev, AgentEvent::Exited { .. });
        events.push(ev);
        if done {
            break;
        }
    }
    assert!(
        !events.iter().any(|e| matches!(e, AgentEvent::Init { .. })),
        "no handshake means no Init: {events:?}"
    );
    let Some(AgentEvent::Exited { exit }) = events.pop() else {
        panic!("Exited is last");
    };
    assert_eq!(exit.code, Some(7));
    assert_eq!(
        exit.stderr_tail,
        "Not signed in to https://claude-gateway.example.com"
    );
    assert!(!exit.killed_by_signal);
}

#[tokio::test]
async fn the_stderr_tail_masks_the_spawns_injected_secrets() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let script = tmp.path().join("codex-stub.sh");
    write_stub_executable(
        &script,
        "#!/bin/sh\necho \"bad token $LUCIDOS_AGENT_ORIGIN_TOKEN\" >&2\nexit 1\n",
    );
    let config = CodexConfig {
        codex_bin: script.into_os_string(),
        worktree_path: tmp.path().to_path_buf(),
        image_scratch: None,
        system_prompt: None,
        session_context: None,
        model: None,
        reasoning_effort: None,
        sandbox_writable_roots: Vec::new(),
        sandbox: crate::runtime::agent_sandbox::Sandbox::unsandboxed(),
        login_shell: true,
        env_removed: Vec::new(),
        env: vec![(
            std::ffi::OsString::from(crate::core::subprocess_origin::ENV_AGENT_ORIGIN_TOKEN),
            std::ffi::OsString::from("origin-token-0123456789"),
        )],
    };
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_input_tx, input_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_control_tx, control_rx) = tokio::sync::mpsc::unbounded_channel();
    let (permission_tx, _permission_rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(app_server_driver_task(
        config,
        None,
        events_tx,
        input_rx,
        control_rx,
        tokio::sync::mpsc::unbounded_channel().1,
        permission_tx,
        CancellationToken::new(),
    ));
    loop {
        if let AgentEvent::Exited { exit } = next_event(&mut events_rx).await {
            assert_eq!(exit.stderr_tail, "bad token [REDACTED]");
            break;
        }
    }
}

#[tokio::test]
async fn context_ceiling_rejected_steer_waits_for_idle_without_interrupting() {
    rejected_steer_policy("unknown method", false, true, true).await;
    rejected_steer_policy("expected turn mismatch", false, false, true).await;
}

#[tokio::test]
async fn context_ceiling_withdraw_during_steer_refusal_never_starts_another_turn() {
    let handler = r#"    *'"method":"turn/steer"'*)
      case "$line" in
        *'"input":[]'*) printf '{"id":%s,"error":{"code":-32600,"message":"thread not found"}}\n' "$id" ;;
        *)
          printf '{"method":"item/completed","params":{"threadId":"t-1","turnId":"turn-1","item":{"id":"receipt","type":"agentMessage","text":"steer pending"}}}\n'
          while [ ! -f "$LOG.release" ]; do sleep 0.01; done
          printf '{"id":%s,"error":{"code":-32601,"message":"unknown method"}}\n' "$id"
          printf '{"method":"turn/completed","params":{"threadId":"t-1","turn":{"id":"turn-1","status":"completed"}}}\n'
          ;;
      esac
      ;;
    *'"method":"turn/start"'*)"#;
    let script = stub_script("").replace("    *'\"method\":\"turn/start\"'*)", handler);
    let mut s = stub_driver_scripted(&script, None);
    let running = input("work");
    s.input_tx.send(running.clone()).unwrap();
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Init {
            can_steer: true,
            ..
        }
    ));
    assert!(
        matches!(next_event(&mut s.events_rx).await, AgentEvent::InputRead { input: id } if id == running.uuid)
    );
    let mut ceiling = input("handoff");
    ceiling.defer_on_steer_failure = true;
    s.input_tx.send(ceiling.clone()).unwrap();
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Message { .. }
    ));
    assert_eq!(
        withdraw(&s, ceiling.uuid).await,
        InputWithdrawal::AlreadyRead
    );
    std::fs::write(format!("{}.release", s.requests_log.display()), "").unwrap();
    assert!(
        matches!(next_event(&mut s.events_rx).await, AgentEvent::InputRejected { input } if input == ceiling.uuid)
    );
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::SteerFallback {
            interrupting: false,
            ..
        }
    ));
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Result { .. }
    ));
    let requests = logged_requests(&s.requests_log);
    assert_eq!(
        requests
            .iter()
            .filter(|line| line.contains("\"method\":\"turn/start\""))
            .count(),
        1
    );
    assert!(!requests
        .iter()
        .any(|line| line.contains("\"method\":\"turn/interrupt\"")));
    s.cancel.cancel();
}

#[tokio::test]
async fn handshake_timeout_resets_on_each_step() {
    let script = stub_script("")
        .replace(
            r#"    *'"method":"initialize"'*)"#,
            "    *'\"method\":\"initialize\"'*)\n      sleep 2.5",
        )
        .replace(
            r#"    *'"method":"thread/start"'*|*'"method":"thread/resume"'*)"#,
            "    *'\"method\":\"thread/start\"'*|*'\"method\":\"thread/resume\"'*)\n      sleep 2.5",
        );
    // Total handshake (>=5s) exceeds the 4s per-step budget, but each step fits.
    let mut s =
        stub_driver_with_timeout(&script, None, Vec::new(), std::time::Duration::from_secs(4));
    let ev = next_event(&mut s.events_rx).await;
    assert!(
        matches!(ev, AgentEvent::Init { .. }),
        "expected Init after per-step deadline reset, got {ev:?}"
    );
    s.cancel.cancel();
}

#[tokio::test]
async fn stalled_thread_start_times_out_naming_the_step() {
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"id":%s,"result":{"userAgent":"stub/0.139.0"}}\n' "$id"
      ;;
  esac
done
"#;
    let mut s = stub_driver_with_timeout(
        script,
        None,
        Vec::new(),
        std::time::Duration::from_millis(2500),
    );
    s.input_tx.send(input("hello")).expect("send input");
    loop {
        match next_event(&mut s.events_rx).await {
            AgentEvent::Result { error, .. } => {
                let err = error.expect("expected handshake timeout error");
                assert!(
                    err.contains("Codex app-server did not complete its handshake"),
                    "unexpected error: {err}"
                );
                assert!(
                    err.contains("thread/start"),
                    "error should name the stalled step: {err}"
                );
                break;
            }
            AgentEvent::Exited { .. } => panic!("exited without Result"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn stalled_hooks_list_times_out_naming_the_step() {
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"id":%s,"result":{"userAgent":"stub/0.139.0"}}\n' "$id"
      ;;
    *'"method":"thread/start"'*)
      printf '{"id":%s,"result":{"thread":{"id":"t-1"},"model":"gpt-5.5","modelProvider":"openai"}}\n' "$id"
      ;;
  esac
done
"#;
    let mut s = stub_driver_with_timeout(
        script,
        None,
        vec![("LUCIDOS_THREAD_ID".into(), "thread-1".into())],
        std::time::Duration::from_millis(2500),
    );
    s.input_tx.send(input("hello")).expect("send input");
    loop {
        match next_event(&mut s.events_rx).await {
            AgentEvent::Result { error, .. } => {
                let err = error.expect("expected handshake timeout error");
                assert!(
                    err.contains("Codex app-server did not complete its handshake"),
                    "unexpected error: {err}"
                );
                assert!(
                    err.contains("hooks/list"),
                    "error should name the stalled step: {err}"
                );
                break;
            }
            AgentEvent::Exited { .. } => panic!("exited without Result"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn first_turn_start_attaches_session_context_images() {
    let context = crate::runtime::agent_runtime::SessionContextBlock {
        text: STUB_SESSION_CONTEXT.into(),
        images: vec![crate::engine::types::ChatImage {
            base64: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4//8/AAX+Av4N70a4AAAAAElFTkSuQmCC".into(),
            mime_type: "image/png".into(),
        }],
    };
    let mut s = stub_driver_with_options(
        &stub_script(HAPPY_TURN_BODY),
        None,
        Vec::new(),
        Some(context),
        HANDSHAKE_STEP_TIMEOUT,
    );
    s.input_tx
        .send(AgentInput {
            defer_on_steer_failure: false,
            text: "Continue from earlier image".into(),
            images: vec![],
            uuid: uuid::Uuid::new_v4(),
        })
        .unwrap();
    loop {
        if matches!(
            next_event(&mut s.events_rx).await,
            AgentEvent::Result { .. }
        ) {
            break;
        }
    }
    drop(s.input_tx);
    assert!(matches!(
        next_event(&mut s.events_rx).await,
        AgentEvent::Exited { .. }
    ));

    let log = std::fs::read_to_string(&s.requests_log).unwrap();
    let turn_start: serde_json::Value = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value["method"] == "turn/start")
        .expect("turn/start logged");
    let items = turn_start["params"]["input"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{items:?}");
    assert_eq!(items[0]["type"], "text");
    let text = items[0]["text"].as_str().unwrap();
    assert!(text.contains(STUB_SESSION_CONTEXT));
    assert!(text.contains("Continue from earlier image"));
    assert_eq!(items[1]["type"], "localImage");
    assert!(items[1]["path"].as_str().unwrap().ends_with(".png"));
}
