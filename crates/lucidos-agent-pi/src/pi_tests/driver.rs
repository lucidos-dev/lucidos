#![cfg(unix)]

use std::path::PathBuf;

use super::super::agent_sandbox::Sandbox;
use super::super::pi_gate::PROOF_KEY;
use super::super::pi_parse::NO_GATE_ERROR;
use super::*;
use crate::engine::thread_events::TurnEndStatus;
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
    _withdraw_tx: mpsc::UnboundedSender<WithdrawRequest>,
}

/// Run `script` under `sh` in place of pi, with the real driver around it.
fn stub(script: &str) -> Stub {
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
        session_context: None,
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
        _withdraw_tx: withdraw_tx,
    }
}

impl Stub {
    /// Report one model call, as the route does when an answer ends.
    fn route_reports(&self, input_tokens: u32, cache_read_tokens: u32, output_tokens: u32) {
        let capture = self
            .keys
            .admit(self.key.value())
            .expect("the key is live")
            .report(RouteCall {
                model: "gemini-4-neon".to_string(),
                provider: crate::llm::ProviderKind::Vertex.into(),
                usage: crate::llm::api_usage::ApiUsage {
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    ..Default::default()
                },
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
        r#"case "$c" in *'"message":"do the work"'*) echo '{"type":"agent_settled","aborted":false}';; esac"#.to_string(),
        "read d".to_string(),
    ]
    .join("; ");
    let mut pi = stub(&script);
    let input = pi.send("do the work");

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
    pi.send("do the work");

    let mut usage = Vec::new();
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
            AgentEvent::Result { .. } => break,
            _ => {}
        }
    }
    assert_eq!(
        usage,
        [(700, 300, 25), (8, 0, 2)],
        "cached input is counted apart, and each call the route saw is recorded before the Result"
    );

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
    let definitions = crate::PiDriver::new().command_definitions();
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
    let menu: Vec<&str> = pi_model_options()
        .iter()
        .map(|row| row.value.as_str())
        .collect();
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
