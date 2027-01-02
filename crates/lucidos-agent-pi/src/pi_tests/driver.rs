#![cfg(unix)]

use std::path::PathBuf;

use super::super::agent_sandbox::Sandbox;
use super::super::pi_gate::PROOF_KEY;
use super::super::pi_parse::NO_GATE_ERROR;
use super::*;
use crate::engine::thread_events::TurnEndStatus;
use crate::llm::usage_wire::CallUsage;
use crate::runtime::CodingAgentDriver;

const NONCE: &str = "nonce-1";
const GATE_PATH: &str = "/profiles/t/lucidos-gate.ts";
const WAIT: Duration = Duration::from_secs(20);

/// An effort from Pi's menu. The driver passes it through, so any one serves.
fn effort() -> &'static str {
    crate::models::pi_effort_vocabulary()
        .first()
        .copied()
        .expect("Pi offers an effort")
}

struct Stub {
    events_rx: mpsc::UnboundedReceiver<AgentEvent>,
    input_tx: mpsc::UnboundedSender<AgentInput>,
    cancel: CancellationToken,
    keys: PiSessionKeys,
    key: PiSessionKey,
    _control_tx: mpsc::UnboundedSender<ControlRequest>,
    withdraw_tx: mpsc::UnboundedSender<WithdrawRequest>,
}

/// Run `script` under `sh` in place of pi, with the real driver around it.
fn stub(script: &str) -> Stub {
    stub_with_context(script, None)
}

fn stub_with_context(
    script: &str,
    session_context: Option<crate::runtime::agent_runtime::SessionContextBlock>,
) -> Stub {
    let mut cmd = Sandbox::unsandboxed().command("sh").unwrap();
    cmd.arg("-c")
        .arg(script)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = spawn_below_engine(&mut cmd).unwrap();
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let (input_tx, input_rx) = mpsc::unbounded_channel();
    let (control_tx, control_rx) = mpsc::unbounded_channel();
    let (withdraw_tx, withdraw_rx) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let spawn = TrackerSpawn {
        nonce: NONCE.to_string(),
        gate_path: PathBuf::from(GATE_PATH),
        worktree: PathBuf::from("/worktree"),
        resume_session_id: None,
        session_context,
        agent_version: None,
        read_only_review: false,
    };
    let keys = PiSessionKeys::default();
    let (key, calls) = keys.mint(uuid::Uuid::new_v4());
    let channels = DriverChannels {
        events_tx,
        input_rx,
        control_rx,
        withdraw_rx,
        recorder: CallRecorder {
            calls,
            reasoning_effort: Some(effort().to_string()),
            model_registry: crate::llm::model_registry::empty(),
            configured_providers: Vec::new(),
            last_provider: None,
        },
    };
    tokio::spawn(driver_task(
        child,
        Vec::new(),
        spawn,
        channels,
        cancel.clone(),
    ));
    Stub {
        events_rx,
        input_tx,
        cancel,
        keys,
        key,
        _control_tx: control_tx,
        withdraw_tx,
    }
}

impl Stub {
    /// Report one model call, as the route does when an answer ends.
    fn route_reports(&self, input_tokens: u32, cache_read_tokens: u32, output_tokens: u32) {
        self.route_reports_usage(CallUsage::Known(crate::engine::ApiUsage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            ..Default::default()
        }));
    }

    fn route_reports_usage(&self, usage: CallUsage) {
        let capture = self
            .keys
            .admit(self.key.value())
            .expect("the key is live")
            .report(RouteCall {
                model: "gemini-4-neon".to_string(),
                provider: crate::llm::ProviderKind::Vertex.into(),
                usage,
                served_model: None,
                duration_ms: 5,
            });
        assert!(capture.is_none(), "the driver holds the calls");
    }

    fn send(&self, text: &str) -> uuid::Uuid {
        let uuid = uuid::Uuid::new_v4();
        self.input_tx
            .send(AgentInput {
                defer_on_steer_failure: false,
                text: text.to_string(),
                images: Vec::new(),
                uuid,
            })
            .unwrap();
        uuid
    }

    /// Every event up to and including `Exited`, without the liveness pings.
    async fn until_exit(&mut self) -> Vec<AgentEvent> {
        let mut seen = Vec::new();
        loop {
            let event = tokio::time::timeout(WAIT, self.events_rx.recv())
                .await
                .expect("the driver went quiet")
                .expect("the driver closed its events before Exited");
            let last = matches!(event, AgentEvent::Exited { .. });
            if !matches!(event, AgentEvent::StreamActivity) {
                seen.push(event);
            }
            if last {
                return seen;
            }
        }
    }

    async fn next(&mut self) -> AgentEvent {
        loop {
            let event = tokio::time::timeout(WAIT, self.events_rx.recv())
                .await
                .expect("the driver went quiet")
                .expect("the driver closed its events");
            if !matches!(event, AgentEvent::StreamActivity) {
                return event;
            }
        }
    }
}

fn proof() -> String {
    format!(
        r#"echo '{{"type":"extension_ui_request","method":"setStatus","statusKey":"{PROOF_KEY}","statusText":"{NONCE}"}}'"#
    )
}

const STATE: &str = r#"read a; echo '{"type":"response","id":"l1","success":true,"data":{"sessionId":"session-a","messageCount":0,"model":{"id":"gemini-4-neon"}}}'"#;

fn commands() -> String {
    format!(
        r#"read b; echo '{{"type":"response","id":"l2","success":true,"data":{{"commands":[{{"name":"{PROOF_KEY}","source":"extension","sourceInfo":{{"path":"{GATE_PATH}"}}}}]}}}}'"#
    )
}

fn result_of(events: &[AgentEvent]) -> (&Option<String>, TurnEndStatus) {
    events
        .iter()
        .find_map(|event| match event {
            AgentEvent::Result {
                error, turn_end, ..
            } => Some((error, turn_end.as_ref().expect("turn end facts").status)),
            _ => None,
        })
        .expect("a Result")
}

fn exit_of(events: &[AgentEvent]) -> &AgentExitFacts {
    match events.last() {
        Some(AgentEvent::Exited { exit }) => exit,
        other => panic!("the last event is {other:?}, not Exited"),
    }
}

/// INVARIANT: The driver ends a failed session with SIGTERM, a grace, then SIGKILL. A
/// stub that ignores SIGTERM reads every line written before the kill.
const OUTLIVE_SIGTERM: &str = "trap '' TERM";

/// Append each further line pi is sent to `log`.
fn record_stdin(log: &Path) -> String {
    format!(
        r#"while read -r line; do printf '%s\n' "$line" >> '{}'; done"#,
        log.display()
    )
}

#[tokio::test]
async fn a_pi_that_never_proves_its_gate_gets_no_message() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("stdin.jsonl");
    let mut pi = stub(&[OUTLIVE_SIGTERM, STATE, record_stdin(&log).as_str()].join("; "));
    pi.send("do the work");
    let events = pi.until_exit().await;

    let written = std::fs::read_to_string(&log).expect("the stub recorded what pi was sent");
    let sent: Vec<String> = written
        .lines()
        .map(|line| {
            let command: serde_json::Value = serde_json::from_str(line).expect("a command");
            command["type"].as_str().unwrap_or_default().to_string()
        })
        .collect();
    assert_eq!(
        sent,
        ["get_commands"],
        "after `get_state`, pi was sent only its wire name for the command list: {written}"
    );

    let (error, status) = result_of(&events);
    assert_eq!(error.as_deref(), Some(NO_GATE_ERROR));
    assert_eq!(status, TurnEndStatus::Synthesized);
    assert!(
        !events.iter().any(|event| matches!(
            event,
            AgentEvent::Init { .. } | AgentEvent::InputRead { .. }
        )),
        "{events:?}"
    );
    assert_eq!(exit_of(&events).code, None, "the driver killed it");
}

#[tokio::test]
async fn a_turn_runs_through_the_real_pipes() {
    let script = [
        proof(),
        STATE.to_string(),
        commands(),
        r#"read c; echo '{"type":"response","id":"l3","success":true,"data":{"disposition":"started"}}'"#.to_string(),
        r#"case "$c" in *'"images"'*) exit 8;; *'omitted'*) echo '{"type":"agent_settled","aborted":false}';; *) exit 9;; esac"#.to_string(),
        "read d".to_string(),
    ]
    .join("; ");
    let mut pi = stub(&script);
    let input = uuid::Uuid::new_v4();
    pi.input_tx
        .send(AgentInput {
            uuid: input,
            text: String::new(),
            images: vec![crate::engine::types::ChatImage {
                base64: "AAAA".into(),
                mime_type: "image/heic".into(),
            }],
            defer_on_steer_failure: false,
        })
        .unwrap();

    assert!(matches!(
        pi.next().await,
        AgentEvent::Init { session_id, can_steer: true, .. } if session_id == "session-a"
    ));
    assert!(matches!(pi.next().await, AgentEvent::InputRead { input: read } if read == input));
    match pi.next().await {
        AgentEvent::Result {
            error, turn_end, ..
        } => {
            assert_eq!(error, None);
            assert_eq!(turn_end.unwrap().status, TurnEndStatus::Completed);
        }
        other => panic!("expected the turn's Result, got {other:?}"),
    }

    pi.cancel.cancel();
    let events = pi.until_exit().await;
    assert_eq!(events.len(), 1, "a cancel adds no Result: {events:?}");
    assert_eq!(exit_of(&events).code, None);
}

#[tokio::test]
async fn a_turn_records_what_the_route_saw_and_nothing_pi_says_it_used() {
    let script = [
        proof(),
        STATE.to_string(),
        commands(),
        r#"read c; echo '{"type":"response","id":"l3","success":true,"data":{"disposition":"started"}}'"#.to_string(),
        r#"echo '{"type":"message_start","message":{"role":"assistant","content":[]}}'"#.to_string(),
        r#"echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"done"}],"model":"gemini-4-neon","stopReason":"stop","usage":{"input":60,"output":12,"cacheRead":40,"cacheWrite":0}}}'"#.to_string(),
        r#"echo '{"type":"agent_settled","aborted":false}'"#.to_string(),
        "read d".to_string(),
    ]
    .join("; ");
    let mut pi = stub(&script);
    pi.route_reports(1000, 300, 25);
    pi.route_reports(8, 0, 2);
    pi.route_reports_usage(CallUsage::CostUnknown);
    pi.send("do the work");

    let mut usage = Vec::new();
    let mut unknown_calls = 0;
    let mut billing = None;
    loop {
        match pi.next().await {
            AgentEvent::BillingObserved { attribution } => billing = Some(attribution),
            AgentEvent::Usage {
                model,
                input_tokens,
                cache_read_tokens,
                output_tokens,
                duration_ms,
                reasoning_effort,
                api_call_id,
                ..
            } => {
                assert_eq!(model.as_deref(), Some("gemini-4-neon"));
                assert_eq!(
                    billing.as_ref().map(|value| value.provider_id()),
                    Some("vertex")
                );
                assert_eq!(duration_ms, Some(5));
                assert_eq!(reasoning_effort.as_deref(), Some(effort()));
                assert!(api_call_id.is_some());
                usage.push((input_tokens, cache_read_tokens, output_tokens));
            }
            AgentEvent::UsageUnknown {
                model,
                api_call_id,
                duration_ms,
                reasoning_effort,
                ..
            } => {
                assert_eq!(model, "gemini-4-neon");
                assert_eq!(
                    billing.as_ref().map(|value| value.provider_id()),
                    Some("vertex")
                );
                assert_eq!(duration_ms, 5);
                assert_eq!(reasoning_effort.as_deref(), Some(effort()));
                assert!(uuid::Uuid::parse_str(&api_call_id).is_ok());
                unknown_calls += 1;
            }
            AgentEvent::Result { .. } => break,
            _ => {}
        }
    }
    assert_eq!(
        usage,
        [(700, 300, 25), (8, 0, 2)],
        "cached input is counted apart, and each call the route saw is recorded before the Result"
    );

    assert_eq!(unknown_calls, 1);

    pi.route_reports(5, 0, 1);
    pi.cancel.cancel();
    let events = pi.until_exit().await;
    assert!(
        matches!(
            events.as_slice(),
            [
                AgentEvent::Usage {
                    input_tokens: 5,
                    ..
                },
                AgentEvent::Exited { .. }
            ]
        ),
        "a call reported after the turn is recorded before the session ends: {events:?}"
    );
}

#[tokio::test]
async fn a_pi_that_dies_answers_the_waiting_input_with_its_stderr() {
    let mut pi = stub("read a; echo 'pi: cannot load the model file' >&2; exit 3");
    pi.send("do the work");
    let events = pi.until_exit().await;

    let (error, status) = result_of(&events);
    assert_eq!(error.as_deref(), Some("pi: cannot load the model file"));
    assert_eq!(status, TurnEndStatus::Synthesized);
    let exit = exit_of(&events);
    assert_eq!(exit.code, Some(3));
    assert_eq!(exit.stderr_tail, "pi: cannot load the model file");
    assert!(!exit.killed_by_signal);
}

#[tokio::test]
async fn a_pi_that_dies_with_no_input_waiting_reports_only_its_exit() {
    let mut pi = stub("exit 0");
    let events = pi.until_exit().await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(exit_of(&events).code, Some(0));
}

#[test]
fn the_picker_offers_every_pi_model_with_its_efforts() {
    let registry = crate::llm::model_registry_db::migrated_test_registry();
    let driver = crate::PiDriver::new().with_model_registry(registry);
    let definitions = driver.command_definitions();
    let commands = definitions.as_array().expect("array");
    let subtypes: Vec<&str> = commands
        .iter()
        .map(|command| command["subtype"].as_str().unwrap())
        .collect();
    assert_eq!(subtypes, ["set_model", "set_reasoning_effort"]);
    let rows = commands[0]["params"][0]["options"]
        .as_array()
        .expect("model options");
    let offered: Vec<&str> = rows
        .iter()
        .map(|row| row["value"].as_str().unwrap())
        .collect();
    let options = driver.model_options();
    let menu: Vec<&str> = options.iter().map(|row| row.value.as_str()).collect();
    assert_eq!(offered, menu);
    for row in rows {
        let efforts = row["reasoning_efforts"].as_array().expect("efforts");
        assert!(!efforts.is_empty(), "{row} offers no effort");
    }
}

#[test]
fn pi_skill_discovery_uses_the_repo_layout() {
    use crate::engine::thread_events::CodingAgentKind::{App, External, Lucidos};

    let worktree = tempfile::tempdir().unwrap();
    let agents = worktree.path().join(".agents/skills");
    let claude = worktree.path().join(".claude/skills");
    assert_eq!(skills_dir(worktree.path(), Lucidos), None);
    std::fs::create_dir_all(&claude).unwrap();
    std::fs::create_dir_all(&agents).unwrap();
    assert_eq!(skills_dir(worktree.path(), Lucidos), Some(agents));
    assert_eq!(skills_dir(worktree.path(), External), Some(claude.clone()));
    assert_eq!(skills_dir(worktree.path(), App), Some(claude));
}

#[test]
fn usage_event_preserves_served_model_when_upstream_reports_one() {
    use crate::engine::thread_events::billing_provider::BillingProvider;
    use crate::engine::ApiUsage;
    use crate::llm::usage_wire::CallUsage;
    use crate::pi_session_keys::RouteCall;

    let call = RouteCall {
        model: "requested-model".to_string(),
        provider: BillingProvider::Openai,
        usage: CallUsage::Known(ApiUsage {
            input_tokens: 10,
            output_tokens: 4,
            ..ApiUsage::default()
        }),
        served_model: Some("served-model".to_string()),
        duration_ms: 42,
    };
    let AgentEvent::Usage { model, .. } =
        crate::pi::usage_event(call, "call-1".to_string(), None, None)
    else {
        panic!("expected AgentEvent::Usage");
    };
    assert_eq!(model.as_deref(), Some("served-model"));
}

#[test]
fn call_recorder_preserves_registered_context_window_when_upstream_echoes_wire_model() {
    use crate::engine::thread_events::billing_provider::BillingProvider;
    use crate::engine::ApiUsage;
    use crate::llm::model_registry::{self, ModelRouting, ProviderKind, RouteEntry};
    use crate::llm::usage_wire::CallUsage;
    use crate::pi_session_keys::RouteCall;

    let mut route = RouteEntry::new(ProviderKind::OpenRouter, "google/gemini-3.8-flash");
    route.context_window = Some(1_048_576);
    let registry = model_registry::empty();
    registry.write().unwrap().insert(
        "gemini-3.8-flash".to_string(),
        ModelRouting {
            routes: vec![route],
            ..ModelRouting::default()
        },
    );
    let keys = PiSessionKeys::default();
    let (_key, calls) = keys.mint(uuid::Uuid::new_v4());
    let mut recorder = CallRecorder {
        calls,
        reasoning_effort: None,
        model_registry: registry,
        configured_providers: vec![ProviderKind::OpenRouter],
        last_provider: None,
    };
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    recorder.emit(
        vec![
            RouteCall {
                model: "gemini-3.8-flash".to_string(),
                provider: BillingProvider::OpenRouter,
                usage: CallUsage::Known(ApiUsage {
                    input_tokens: 100,
                    output_tokens: 20,
                    ..ApiUsage::default()
                }),
                served_model: Some("google/gemini-3.8-flash".to_string()),
                duration_ms: 50,
            },
            RouteCall {
                model: "gemini-3.8-flash".to_string(),
                provider: BillingProvider::OpenRouter,
                usage: CallUsage::CostUnknown,
                served_model: Some("google/gemini-3.8-flash".to_string()),
                duration_ms: 50,
            },
        ],
        Some("call-or".to_string()),
        &events_tx,
    );
    let _billing = events_rx.try_recv().unwrap();
    let AgentEvent::Usage {
        model,
        context_window,
        ..
    } = events_rx.try_recv().unwrap()
    else {
        panic!("expected AgentEvent::Usage");
    };
    assert_eq!(model.as_deref(), Some("google/gemini-3.8-flash"));
    assert_eq!(context_window, Some(1_048_576));

    let AgentEvent::UsageUnknown {
        model: unknown_model,
        context_window: unknown_window,
        ..
    } = events_rx.try_recv().unwrap()
    else {
        panic!("expected AgentEvent::UsageUnknown");
    };
    assert_eq!(unknown_model, "google/gemini-3.8-flash");
    assert_eq!(unknown_window, Some(1_048_576));
}

#[test]
fn call_recorder_uses_serving_route_context_window_not_default_route() {
    use crate::engine::thread_events::billing_provider::BillingProvider;
    use crate::engine::ApiUsage;
    use crate::llm::model_registry::{self, ModelRouting, ProviderKind, RouteEntry};
    use crate::llm::usage_wire::CallUsage;
    use crate::pi_session_keys::RouteCall;

    let mut copilot = RouteEntry::new(ProviderKind::GitHubCopilot, "gemini-4-neon");
    copilot.context_window = Some(1_048_576);
    let mut vertex = RouteEntry::new(ProviderKind::Vertex, "gemini-4-neon");
    vertex.context_window = Some(500_000);
    let registry = model_registry::empty();
    registry.write().unwrap().insert(
        "gemini-4-neon".to_string(),
        ModelRouting {
            routes: vec![copilot, vertex],
            ..ModelRouting::default()
        },
    );
    let keys = PiSessionKeys::default();
    let (_key, calls) = keys.mint(uuid::Uuid::new_v4());
    let mut recorder = CallRecorder {
        calls,
        reasoning_effort: None,
        model_registry: registry,
        configured_providers: vec![ProviderKind::GitHubCopilot, ProviderKind::Vertex],
        last_provider: None,
    };
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    recorder.emit(
        vec![RouteCall {
            model: "gemini-4-neon".to_string(),
            provider: BillingProvider::Vertex,
            usage: CallUsage::Known(ApiUsage {
                input_tokens: 100,
                output_tokens: 20,
                ..ApiUsage::default()
            }),
            served_model: Some("gemini-4-neon".to_string()),
            duration_ms: 50,
        }],
        Some("call-vtx".to_string()),
        &events_tx,
    );
    let _billing = events_rx.try_recv().unwrap();
    let AgentEvent::Usage { context_window, .. } = events_rx.try_recv().unwrap() else {
        panic!("expected AgentEvent::Usage");
    };
    assert_eq!(context_window, Some(500_000));
}

#[test]
fn call_recorder_resolves_anthropic_subscription_and_newly_configured_serving_provider() {
    use crate::engine::thread_events::billing_provider::BillingProvider;
    use crate::engine::ApiUsage;
    use crate::llm::model_registry::{self, ModelRouting, ProviderKind, RouteEntry};
    use crate::llm::usage_wire::CallUsage;
    use crate::pi_session_keys::RouteCall;

    let mut openrouter_claude = RouteEntry::new(ProviderKind::OpenRouter, "anthropic/claude-opus");
    openrouter_claude.context_window = Some(200_000);
    let mut anthropic_claude = RouteEntry::new(ProviderKind::Anthropic, "claude-opus");
    anthropic_claude.context_window = Some(1_000_000);

    let mut openrouter_gemini =
        RouteEntry::new(ProviderKind::OpenRouter, "google/gemini-3.8-flash");
    openrouter_gemini.context_window = Some(500_000);
    let mut copilot_gemini = RouteEntry::new(ProviderKind::GitHubCopilot, "gemini-3.8-flash");
    copilot_gemini.context_window = Some(1_048_576);

    let registry = model_registry::empty();
    {
        let mut guard = registry.write().unwrap();
        guard.insert(
            "claude-opus".to_string(),
            ModelRouting {
                preferred: Some(ProviderKind::OpenRouter),
                routes: vec![openrouter_claude, anthropic_claude],
                ..ModelRouting::default()
            },
        );
        guard.insert(
            "gemini-3.8-flash".to_string(),
            ModelRouting {
                routes: vec![openrouter_gemini, copilot_gemini],
                ..ModelRouting::default()
            },
        );
    }

    let keys = PiSessionKeys::default();
    let (_key, calls) = keys.mint(uuid::Uuid::new_v4());
    let mut recorder = CallRecorder {
        calls,
        reasoning_effort: None,
        model_registry: registry,
        configured_providers: vec![ProviderKind::OpenRouter],
        last_provider: None,
    };
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    recorder.emit(
        vec![
            RouteCall {
                model: "claude-opus".to_string(),
                provider: BillingProvider::AnthropicSubscription,
                usage: CallUsage::Known(ApiUsage {
                    input_tokens: 100,
                    output_tokens: 20,
                    ..ApiUsage::default()
                }),
                served_model: Some("claude-opus".to_string()),
                duration_ms: 50,
            },
            RouteCall {
                model: "gemini-3.8-flash".to_string(),
                provider: BillingProvider::GithubCopilot,
                usage: CallUsage::Known(ApiUsage {
                    input_tokens: 100,
                    output_tokens: 20,
                    ..ApiUsage::default()
                }),
                served_model: Some("gemini-3.8-flash-001".to_string()),
                duration_ms: 50,
            },
        ],
        None,
        &events_tx,
    );

    let _billing1 = events_rx.try_recv().unwrap();
    let AgentEvent::Usage {
        context_window: claude_window,
        ..
    } = events_rx.try_recv().unwrap()
    else {
        panic!("expected AgentEvent::Usage");
    };
    assert_eq!(claude_window, Some(1_000_000));

    let _billing2 = events_rx.try_recv().unwrap();
    let AgentEvent::Usage {
        context_window: gemini_window,
        ..
    } = events_rx.try_recv().unwrap()
    else {
        panic!("expected AgentEvent::Usage");
    };
    assert_eq!(gemini_window, Some(1_048_576));
}

#[tokio::test]
async fn session_context_images_are_fitted_before_sending_to_pi() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("prompt.jsonl");
    let script = [
        proof(),
        STATE.to_string(),
        commands(),
        format!(
            r#"read c; printf '%s\n' "$c" > '{}'; echo '{{"type":"response","id":"l3","success":true,"data":{{"disposition":"started"}}}}'; echo '{{"type":"agent_settled","aborted":false}}'"#,
            log.display()
        ),
        "read d".to_string(),
    ]
    .join("; ");
    let context = crate::runtime::agent_runtime::SessionContextBlock {
        text: "Earlier message".into(),
        images: vec![
            crate::engine::types::ChatImage {
                base64:
                    "Qk06AAAAAAAAADYAAAAoAAAAAQAAAAEAAAABABgAAAAAAAQAAAAAAAAAAAAAAAAAAAAAAAAA/wAAAA=="
                        .into(),
                mime_type: "image/bmp".into(),
            },
            crate::engine::types::ChatImage {
                base64: "AAAA".into(),
                mime_type: "image/heic".into(),
            },
        ],
    };
    let mut pi = stub_with_context(&script, Some(context));
    pi.send("follow-up");
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let event = tokio::time::timeout_at(deadline, pi.events_rx.recv())
            .await
            .expect("timed out waiting for Result")
            .expect("channel closed");
        if matches!(event, AgentEvent::Result { .. }) {
            break;
        }
    }
    pi.cancel.cancel();
    let _ = pi.until_exit().await;

    let prompt_line = std::fs::read_to_string(&log).expect("prompt was recorded");
    let parsed: serde_json::Value = serde_json::from_str(prompt_line.trim()).unwrap();
    let images = parsed["images"].as_array().expect("fitted images array");
    assert_eq!(images.len(), 1);
    assert_eq!(images[0]["mimeType"], "image/jpeg");
    let message = parsed["message"].as_str().unwrap();
    assert!(message.contains("Earlier message"), "{message}");
    assert!(
        message.contains("[1 unreadable image attachment(s) omitted.]"),
        "{message}"
    );
    assert!(message.contains("follow-up"), "{message}");
}

#[tokio::test]
async fn pending_withdraw_drops_image_input_before_pi_receives_it() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("prompts.jsonl");
    let script = [
        proof(),
        STATE.to_string(),
        commands(),
        format!(
            r#"read c; printf '%s\n' "$c" >> '{}'; echo '{{"type":"response","id":"l3","success":true,"data":{{"disposition":"started"}}}}'; echo '{{"type":"agent_settled","aborted":false}}'"#,
            log.display()
        ),
        "read d".to_string(),
    ]
    .join("; ");
    let mut pi = stub(&script);

    let withdrawn = AgentInput {
        uuid: uuid::Uuid::new_v4(),
        text: "drop-me".into(),
        images: vec![crate::engine::types::ChatImage {
            base64:
                "Qk06AAAAAAAAADYAAAAoAAAAAQAAAAEAAAABABgAAAAAAAQAAAAAAAAAAAAAAAAAAAAAAAAA/wAAAA=="
                    .into(),
            mime_type: "image/bmp".into(),
        }],
        defer_on_steer_failure: false,
    };
    let withdrawn_uuid = withdrawn.uuid;
    pi.input_tx.send(withdrawn).unwrap();
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    pi.withdraw_tx
        .send(WithdrawRequest {
            input_uuid: withdrawn_uuid,
            reply: reply_tx,
        })
        .unwrap();
    pi.send("keep-me");

    let outcome = tokio::time::timeout(WAIT, reply_rx)
        .await
        .expect("withdraw reply")
        .expect("channel open");
    assert_eq!(
        outcome,
        crate::runtime::agent_runtime::InputWithdrawal::Withdrawn
    );

    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let event = tokio::time::timeout_at(deadline, pi.events_rx.recv())
            .await
            .expect("timed out waiting for Result")
            .expect("channel closed");
        if matches!(event, AgentEvent::Result { .. }) {
            break;
        }
    }
    pi.cancel.cancel();
    let _ = pi.until_exit().await;

    let prompt_line = std::fs::read_to_string(&log).expect("kept prompt recorded");
    assert!(prompt_line.contains("keep-me"), "{prompt_line}");
    assert!(!prompt_line.contains("drop-me"), "{prompt_line}");
}

#[tokio::test]
async fn live_route_fingerprint_detects_cross_family_and_same_family_provider_drift() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/unused")
        .unwrap();
    let registry = crate::llm::model_registry_db::migrated_test_registry();
    let driver = crate::driver::PiDriver::new().with_model_registry(registry.clone());

    let openai_routes = crate::runtime::intelligence_ladder::ModelRoutes {
        registry: registry.clone(),
        configured: vec![crate::llm::ProviderKind::OpenAi],
        provider: None,
    };
    let openrouter_routes = crate::runtime::intelligence_ladder::ModelRoutes {
        registry: registry.clone(),
        configured: vec![crate::llm::ProviderKind::OpenRouter],
        provider: None,
    };
    let fp_openai = driver
        .live_route_fingerprint(&pool, &openai_routes, Some("gpt-6.2-sol"), Some("xhigh"))
        .await;
    let fp_openrouter = driver
        .live_route_fingerprint(
            &pool,
            &openrouter_routes,
            Some("gpt-6.2-sol"),
            Some("xhigh"),
        )
        .await;
    assert_ne!(
        fp_openai, fp_openrouter,
        "OpenAI -> OpenRouter drift must change the live route fingerprint"
    );

    // Same-family drift: ClaudeGateway vs GitHubCopilot on claude-opus-5-5 (both Anthropic wire family).
    let gateway_routes = crate::runtime::intelligence_ladder::ModelRoutes {
        registry: registry.clone(),
        configured: vec![crate::llm::ProviderKind::ClaudeGateway],
        provider: None,
    };
    let copilot_routes = crate::runtime::intelligence_ladder::ModelRoutes {
        registry,
        configured: vec![crate::llm::ProviderKind::GitHubCopilot],
        provider: None,
    };
    let fp_gateway = driver
        .live_route_fingerprint(
            &pool,
            &gateway_routes,
            Some("claude-opus-5-5"),
            Some("high"),
        )
        .await;
    let fp_copilot = driver
        .live_route_fingerprint(
            &pool,
            &copilot_routes,
            Some("claude-opus-5-5"),
            Some("high"),
        )
        .await;
    assert_ne!(
        fp_gateway, fp_copilot,
        "same-family ClaudeGateway -> GitHubCopilot drift must change the live route fingerprint"
    );
}
