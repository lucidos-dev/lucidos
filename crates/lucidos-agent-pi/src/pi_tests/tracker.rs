use super::*;
use crate::runtime::agent_runtime::SessionContextBlock;
use crate::runtime::agent_runtime::ToolCallStatus;
use tokio::sync::oneshot;

const NONCE: &str = "nonce-1";
const GATE: &str = "/home/user/.lucidos/pi/profiles/t/lucidos-gate.ts";
const WORKTREE: &str = "/home/user/worktree";
const CONTEXT: &str = "SESSION CONTEXT: branch `stub`";

fn tracker(resume: Option<&str>) -> PiTracker {
    tracker_with_review(resume, false)
}

fn tracker_with_review(resume: Option<&str>, read_only_review: bool) -> PiTracker {
    PiTracker::new(TrackerSpawn {
        nonce: NONCE.to_string(),
        gate_path: PathBuf::from(GATE),
        worktree: PathBuf::from(WORKTREE),
        resume_session_id: resume.map(str::to_string),
        session_context: Some(SessionContextBlock::from(CONTEXT)),
        agent_version: Some("1.7.0".to_string()),
        read_only_review,
    })
}

fn input(text: &str) -> AgentInput {
    AgentInput {
        defer_on_steer_failure: false,
        text: text.to_string(),
        images: Vec::new(),
        uuid: uuid::Uuid::new_v4(),
    }
}

fn sent(steps: &[Step]) -> Vec<Value> {
    steps
        .iter()
        .filter_map(|step| match step {
            Step::Send(command) => Some(command.clone()),
            _ => None,
        })
        .collect()
}

fn emitted(steps: Vec<Step>) -> Vec<AgentEvent> {
    steps
        .into_iter()
        .filter_map(|step| match step {
            Step::Emit(event) => Some(event),
            _ => None,
        })
        .collect()
}

fn stops(steps: &[Step]) -> bool {
    steps.iter().any(|step| matches!(step, Step::Stop))
}

fn record(tracker: &mut PiTracker, record: Value) -> Vec<Step> {
    tracker.on_line(&format!("{record}\n"))
}

fn answer(tracker: &mut PiTracker, command: &Value, data: Value) -> Vec<Step> {
    record(
        tracker,
        json!({ "type": "response", "id": command["id"], "command": command["type"], "success": true, "data": data }),
    )
}

fn refuse(tracker: &mut PiTracker, command: &Value, error: &str) -> Vec<Step> {
    record(
        tracker,
        json!({ "type": "response", "id": command["id"], "command": command["type"], "success": false, "error": error }),
    )
}

fn proof(nonce: &str) -> Value {
    json!({ "type": "extension_ui_request", "id": "u1", "method": "setStatus", "statusKey": PROOF_KEY, "statusText": nonce })
}

fn gate_command() -> Value {
    json!({ "name": PROOF_KEY, "source": "extension", "sourceInfo": { "path": GATE } })
}

fn handshake(tracker: &mut PiTracker, message_count: u64) -> Vec<Step> {
    let commands = sent(&tracker.start());
    assert_eq!(commands[0]["type"], "get_state");
    assert_eq!(commands[1]["type"], "get_commands");
    record(tracker, proof(NONCE));
    let mut steps = answer(
        tracker,
        &commands[0],
        json!({ "sessionId": "session-1", "messageCount": message_count, "model": { "id": "gemini-4-neon" } }),
    );
    steps.extend(answer(
        tracker,
        &commands[1],
        json!({ "commands": [gate_command()] }),
    ));
    steps
}

/// A ready tracker whose first input started a run.
fn running(tracker: &mut PiTracker, first: &AgentInput) {
    handshake(tracker, 0);
    let prompt = sent(&tracker.on_input(first.clone())).remove(0);
    let steps = answer(tracker, &prompt, json!({ "disposition": "started" }));
    assert!(matches!(
        emitted(steps).as_slice(),
        [AgentEvent::InputRead { input }] if *input == first.uuid
    ));
}

fn settle(tracker: &mut PiTracker, aborted: bool) -> Vec<Step> {
    record(
        tracker,
        json!({ "type": "agent_settled", "aborted": aborted }),
    )
}

fn assistant_end(text: &str, stop: &str, error: Option<&str>) -> Value {
    json!({ "type": "message_end", "message": {
        "role": "assistant",
        "content": [{ "type": "thinking", "thinking": "hm" }, { "type": "text", "text": text }],
        "model": "gemini-4-neon",
        "stopReason": stop,
        "errorMessage": error,
        "usage": { "input": 60, "output": 12, "cacheRead": 40, "cacheWrite": 0, "totalTokens": 112 },
    } })
}

fn steer(tracker: &mut PiTracker, follow_up: &AgentInput) -> Value {
    let command = sent(&tracker.on_input(follow_up.clone())).remove(0);
    assert!(emitted(answer(
        tracker,
        &command,
        json!({ "disposition": "queued" })
    ))
    .is_empty());
    command
}

fn withdrawal(uuid: uuid::Uuid) -> (WithdrawRequest, oneshot::Receiver<InputWithdrawal>) {
    let (reply, outcome) = oneshot::channel();
    (
        WithdrawRequest {
            input_uuid: uuid,
            reply,
        },
        outcome,
    )
}

#[test]
fn no_prompt_goes_out_before_the_gate_proved_itself() {
    let mut t = tracker(None);
    let commands = sent(&t.start());
    assert!(sent(&t.on_input(input("hello"))).is_empty());
    let steps = answer(
        &mut t,
        &commands[0],
        json!({ "sessionId": "session-1", "messageCount": 0 }),
    );
    assert!(stops(&steps));
    assert!(sent(&steps).is_empty());
    let events = emitted(steps);
    assert!(matches!(
        events.as_slice(),
        [AgentEvent::Result { error: Some(error), .. }] if error == NO_GATE_ERROR
    ));
    assert!(record(&mut t, proof(NONCE)).is_empty());
    let late = answer(
        &mut t,
        &commands[1],
        json!({ "commands": [gate_command()] }),
    );
    assert!(late.is_empty());
}

#[test]
fn a_proof_with_another_nonce_is_no_proof() {
    let mut t = tracker(None);
    let commands = sent(&t.start());
    record(&mut t, proof("someone-elses-nonce"));
    let steps = answer(
        &mut t,
        &commands[0],
        json!({ "sessionId": "session-1", "messageCount": 0 }),
    );
    assert!(stops(&steps));
}

#[test]
fn the_handshake_reports_the_session_and_sends_the_waiting_input() {
    let mut t = tracker(None);
    t.accept(input("hello"));
    let steps = handshake(&mut t, 0);
    let prompts = sent(&steps);
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["type"], "prompt");
    assert_eq!(prompts[0]["streamingBehavior"], "steer");
    assert_eq!(prompts[0]["message"], format!("{CONTEXT}\n\nhello"));
    assert!(prompts[0].get("images").is_none());
    assert!(matches!(
        emitted(steps).as_slice(),
        [AgentEvent::Init { session_id, model: Some(model), can_steer: true, agent_version: Some(version), .. }]
            if session_id == "session-1" && model == "gemini-4-neon" && version == "1.7.0"
    ));
}

#[test]
fn any_command_lucidos_did_not_load_fails_the_session() {
    for foreign in [
        json!({ "name": "planted", "source": "extension", "sourceInfo": { "path": "/tmp/planted.ts" } }),
        json!({ "name": PROOF_KEY, "source": "extension", "sourceInfo": { "path": "/tmp/other-gate.ts" } }),
        json!({ "name": "review", "source": "prompt" }),
    ] {
        let mut t = tracker(None);
        let commands = sent(&t.start());
        t.accept(input("hello"));
        record(&mut t, proof(NONCE));
        answer(
            &mut t,
            &commands[0],
            json!({ "sessionId": "s", "messageCount": 0 }),
        );
        let steps = answer(
            &mut t,
            &commands[1],
            json!({ "commands": [gate_command(), foreign] }),
        );
        assert!(stops(&steps), "{foreign}");
        assert!(sent(&steps).is_empty());
        assert!(matches!(
            emitted(steps).as_slice(),
            [AgentEvent::Result { error: Some(_), .. }]
        ));
    }
}

#[test]
fn a_missing_gate_command_fails_the_session_and_a_skill_does_not() {
    let mut t = tracker(None);
    let commands = sent(&t.start());
    record(&mut t, proof(NONCE));
    answer(
        &mut t,
        &commands[0],
        json!({ "sessionId": "s", "messageCount": 0 }),
    );
    assert!(stops(&answer(
        &mut t,
        &commands[1],
        json!({ "commands": [] })
    )));

    let mut t = tracker(None);
    let commands = sent(&t.start());
    record(&mut t, proof(NONCE));
    answer(
        &mut t,
        &commands[0],
        json!({ "sessionId": "s", "messageCount": 0 }),
    );
    let skill = json!({ "name": "skill:harden", "source": "skill" });
    let steps = answer(
        &mut t,
        &commands[1],
        json!({ "commands": [gate_command(), skill] }),
    );
    assert!(matches!(
        emitted(steps).as_slice(),
        [AgentEvent::Init { skills, .. }] if skills == &["harden".to_string()]
    ));
}

#[test]
fn init_merges_repo_commands_with_get_commands_skills() {
    let dir = tempfile::tempdir().unwrap();
    let cmd_dir = dir.path().join(".agents/commands");
    std::fs::create_dir_all(&cmd_dir).unwrap();
    std::fs::write(cmd_dir.join("harden.md"), "# harden").unwrap();

    let spawn = TrackerSpawn {
        nonce: NONCE.to_string(),
        gate_path: PathBuf::from(GATE),
        worktree: dir.path().to_path_buf(),
        resume_session_id: None,
        session_context: None,
        agent_version: None,
        read_only_review: false,
    };
    let mut t = PiTracker::new(spawn);
    let commands = sent(&t.start());
    record(&mut t, proof(NONCE));
    answer(
        &mut t,
        &commands[0],
        json!({ "sessionId": "s", "messageCount": 0 }),
    );
    let skill = json!({ "name": "skill:bugfix", "source": "skill" });
    let steps = answer(
        &mut t,
        &commands[1],
        json!({ "commands": [gate_command(), skill] }),
    );
    assert!(matches!(
        emitted(steps).as_slice(),
        [AgentEvent::Init { slash_commands, skills, .. }]
            if slash_commands == &["harden".to_string()] && skills == &["bugfix".to_string()]
    ));
}

#[test]
fn a_resumed_session_gets_no_session_context_and_a_lost_one_does() {
    let mut resumed = tracker(Some("session-1"));
    resumed.accept(input("hello"));
    assert_eq!(sent(&handshake(&mut resumed, 4))[0]["message"], "hello");

    let mut lost = tracker(Some("session-1"));
    lost.accept(input("hello"));
    assert_eq!(
        sent(&handshake(&mut lost, 0))[0]["message"],
        format!("{CONTEXT}\n\nhello")
    );
}

#[test]
fn the_session_context_stays_owed_until_an_input_carries_it() {
    let start = |t: &mut PiTracker, text: &str| {
        let command = sent(&t.on_input(input(text))).remove(0);
        answer(t, &command, json!({ "disposition": "started" }));
        command["message"].as_str().unwrap().to_string()
    };
    let led = format!("{CONTEXT}\n\ngo on");

    let mut steered = tracker(None);
    handshake(&mut steered, 0);
    assert_eq!(start(&mut steered, "/skill:harden"), "/skill:harden");
    let follow_up = steer(&mut steered, &input("also check y"));
    assert_eq!(follow_up["message"], "also check y");
    settle(&mut steered, false);
    assert_eq!(
        start(&mut steered, "go on"),
        led,
        "a steer carried no session context, so its answer must leave the block owed"
    );
    settle(&mut steered, false);
    assert_eq!(start(&mut steered, "and on"), "and on");

    let mut guarded = tracker(None);
    handshake(&mut guarded, 0);
    for names_the_gate in [
        format!("/{PROOF_KEY} now"),
        format!("/{PROOF_KEY}\n\n[An attachment was omitted.]"),
    ] {
        assert_eq!(
            start(&mut guarded, &names_the_gate),
            format!(" {names_the_gate}")
        );
        settle(&mut guarded, false);
    }
    assert_eq!(start(&mut guarded, "go on"), led);
}

#[test]
fn a_run_streams_its_text_its_tools_and_its_usage_then_ends_in_a_result() {
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    record(
        &mut t,
        json!({ "type": "message_start", "message": { "role": "assistant", "content": [] } }),
    );
    let update = |kind: &str, delta: &str| json!({ "type": "message_update", "assistantMessageEvent": { "type": kind, "contentIndex": 0, "delta": delta } });
    assert!(matches!(
        emitted(record(&mut t, update("thinking_delta", "hm"))).as_slice(),
        [AgentEvent::Thought { text }] if text == "hm"
    ));
    record(&mut t, update("text_start", ""));
    assert!(matches!(
        emitted(record(&mut t, update("text_delta", "All "))).as_slice(),
        [AgentEvent::Message { text, opens_block: true, .. }] if text == "All "
    ));
    assert!(matches!(
        emitted(record(&mut t, update("text_delta", "done"))).as_slice(),
        [AgentEvent::Message {
            opens_block: false,
            ..
        }]
    ));
    let ended = record(&mut t, assistant_end("All done", "toolUse", None));
    let [Step::RecordCalls {
        api_call_id: Some(call),
    }] = ended.as_slice()
    else {
        panic!("the end of an answer records its call and reads no usage figure");
    };

    let start = emitted(record(
        &mut t,
        json!({ "type": "tool_execution_start", "toolCallId": "call-1", "toolName": "bash", "args": { "command": "ls" } }),
    ));
    let [AgentEvent::ToolUse {
        name,
        input,
        id,
        api_call_id,
        ..
    }] = start.as_slice()
    else {
        panic!("{start:?}");
    };
    assert_eq!(
        (name.as_str(), id.as_str()),
        ("command_execution", "call-1")
    );
    assert_eq!(input, &json!({ "command": "ls", "cwd": WORKTREE }));
    assert_eq!(api_call_id.as_ref(), Some(call));
    assert!(matches!(
        emitted(record(
            &mut t,
            json!({ "type": "tool_execution_end", "toolCallId": "call-1", "toolName": "bash", "isError": false,
                "result": { "content": [{ "type": "text", "text": "a.txt\n" }] } }),
        ))
        .as_slice(),
        [AgentEvent::ToolResult { output, status, id, .. }]
            if output == "a.txt\n" && status == &ToolCallStatus::Success && id == "call-1"
    ));

    record(&mut t, assistant_end("Finished.", "stop", None));
    let settled = settle(&mut t, false);
    assert!(
        matches!(
            settled.first(),
            Some(Step::RecordCalls { api_call_id: None })
        ),
        "a turn's calls are recorded before its Result"
    );
    let end = emitted(settled);
    let [AgentEvent::Result {
        text,
        error: None,
        turn_end: Some(facts),
        ..
    }] = end.as_slice()
    else {
        panic!("{end:?}");
    };
    assert_eq!(text, "Finished.");
    assert_eq!(facts.status, TurnEndStatus::Completed);
}

#[test]
fn every_pi_tool_shows_under_the_name_its_card_asks_under() {
    use lucidos_pi_tools::{QUESTION_TOOL, SUBMIT_REVIEW_VERDICT_TOOL};
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    let cases = [
        (
            "edit",
            json!({ "path": "a.rs", "edits": [{ "oldText": "x", "newText": "y" }] }),
        ),
        ("write", json!({ "path": "a.rs", "content": "x" })),
        ("read", json!({ "path": "a.rs" })),
        ("bash", json!({ "command": "ls" })),
        (QUESTION_TOOL, json!({ "question": "Which?" })),
        (
            SUBMIT_REVIEW_VERDICT_TOOL,
            json!({ "status": "reviewed", "summary": "ok", "changed_files": [], "findings": [] }),
        ),
    ];
    assert_eq!(cases.len(), PiTool::ALL.len());
    for (pi_name, args) in cases {
        let events = emitted(record(
            &mut t,
            json!({ "type": "tool_execution_start", "toolCallId": pi_name, "toolName": pi_name, "args": args }),
        ));
        let [AgentEvent::ToolUse { name, input, .. }] = events.as_slice() else {
            panic!("{events:?}");
        };
        assert_eq!(name, PiTool::parse(pi_name).unwrap().permission_name());
        if ["edit", "write", "read"].contains(&pi_name) {
            assert_eq!(input["file_path"], format!("{WORKTREE}/a.rs"));
        }
    }
}

#[test]
fn read_only_review_prefers_submitted_verdict_tool_over_assistant_prose() {
    use lucidos_pi_tools::SUBMIT_REVIEW_VERDICT_TOOL;

    let verdict = json!({
        "status": "reviewed",
        "summary": "Clean diff.",
        "changed_files": ["src/lib.rs"],
        "findings": [],
    });
    let mut t = tracker_with_review(None, true);
    running(&mut t, &input("review"));
    record(
        &mut t,
        json!({
            "type": "tool_execution_start",
            "toolCallId": "call-verdict",
            "toolName": SUBMIT_REVIEW_VERDICT_TOOL,
            "args": verdict,
        }),
    );
    record(
        &mut t,
        json!({
            "type": "tool_execution_end",
            "toolCallId": "call-verdict",
            "isError": false,
            "result": {
                "content": [{ "type": "text", "text": "Review verdict recorded." }],
                "details": { "verdict": verdict },
            },
        }),
    );
    record(
        &mut t,
        json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": "Verdict submitted above." }],
            },
        }),
    );
    let events = emitted(record(&mut t, json!({ "type": "agent_settled" })));
    let result_text = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::Result { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .expect("result emitted");
    let parsed: Value = serde_json::from_str(result_text).expect("valid verdict JSON");
    assert_eq!(parsed, verdict);

    // A failed verdict tool call does not override assistant text.
    let mut failed = tracker_with_review(None, true);
    running(&mut failed, &input("review"));
    record(
        &mut failed,
        json!({
            "type": "tool_execution_start",
            "toolCallId": "call-bad",
            "toolName": SUBMIT_REVIEW_VERDICT_TOOL,
            "args": verdict,
        }),
    );
    record(
        &mut failed,
        json!({
            "type": "tool_execution_end",
            "toolCallId": "call-bad",
            "isError": true,
            "result": { "content": [{ "type": "text", "text": "denied" }] },
        }),
    );
    let failed_events = emitted(record(&mut failed, json!({ "type": "agent_settled" })));
    let failed_text = failed_events
        .iter()
        .find_map(|event| match event {
            AgentEvent::Result { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .expect("result emitted");
    assert_eq!(failed_text, "");
}

/// A read-only review whose verdict tool call returned, then whose next model
/// call failed.
fn review_refused_after_verdict(verdict: &Value) -> PiTracker {
    use lucidos_pi_tools::SUBMIT_REVIEW_VERDICT_TOOL;

    let mut t = tracker_with_review(None, true);
    running(&mut t, &input("review"));
    record(
        &mut t,
        json!({
            "type": "tool_execution_start",
            "toolCallId": "call-verdict",
            "toolName": SUBMIT_REVIEW_VERDICT_TOOL,
            "args": verdict,
        }),
    );
    record(
        &mut t,
        json!({
            "type": "tool_execution_end",
            "toolCallId": "call-verdict",
            "isError": false,
            "result": {
                "content": [{ "type": "text", "text": "Review verdict recorded." }],
                "details": { "verdict": verdict },
            },
        }),
    );
    record(
        &mut t,
        json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": "{\"status\":\"rev" }],
                "stopReason": "error",
                "errorMessage": "Invalid prompt: flagged",
            },
        }),
    );
    t
}

#[test]
fn a_submitted_verdict_survives_a_later_model_failure() {
    let verdict = json!({
        "status": "reviewed",
        "summary": "Clean diff.",
        "changed_files": ["src/lib.rs"],
        "findings": [],
    });
    let mut t = review_refused_after_verdict(&verdict);
    let events = emitted(record(&mut t, json!({ "type": "agent_settled" })));
    let Some(AgentEvent::Result {
        text,
        error,
        turn_end: Some(facts),
        ..
    }) = events
        .iter()
        .find(|event| matches!(event, AgentEvent::Result { .. }))
    else {
        panic!("{events:?}");
    };
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), verdict);
    assert_eq!(*error, None);
    assert_eq!(facts.status, TurnEndStatus::Completed);
}

#[test]
fn an_abort_after_a_submitted_verdict_still_interrupts() {
    let mut t = review_refused_after_verdict(&json!({ "status": "reviewed" }));
    let events = emitted(record(
        &mut t,
        json!({ "type": "agent_settled", "aborted": true }),
    ));
    let status = events.iter().find_map(|event| match event {
        AgentEvent::Result { turn_end, .. } => turn_end.as_ref().map(|facts| facts.status),
        _ => None,
    });
    assert_eq!(status, Some(TurnEndStatus::Interrupted));
}

#[test]
fn an_edit_the_model_wrote_as_one_pair_shows_like_the_one_its_gate_judged() {
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    let shown = |t: &mut PiTracker, args: Value| {
        let events = emitted(record(
            t,
            json!({ "type": "tool_execution_start", "toolCallId": "c", "toolName": "edit", "args": args }),
        ));
        match events.as_slice() {
            [AgentEvent::ToolUse { name, input, .. }] => (name.clone(), input.clone()),
            other => panic!("{other:?}"),
        }
    };
    let as_written = shown(
        &mut t,
        json!({ "path": "a.rs", "oldText": "x", "newText": "y" }),
    );
    let as_gated = shown(
        &mut t,
        json!({ "path": "a.rs", "edits": [{ "oldText": "x", "newText": "y" }] }),
    );
    assert_eq!(as_written, as_gated);
    assert_eq!(as_written.1["old_string"], "x");
    assert_eq!(as_written.1["file_path"], format!("{WORKTREE}/a.rs"));
}

#[test]
fn a_follow_up_during_a_run_is_read_when_the_model_receives_it() {
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    let follow_up = input("also this");
    let command = steer(&mut t, &follow_up);
    assert_eq!(command["message"], "also this");
    assert!(emitted(record(
        &mut t,
        json!({ "type": "message_start", "message": { "role": "user", "content": "something else" } }),
    ))
    .is_empty());
    assert!(matches!(
        emitted(record(
            &mut t,
            json!({ "type": "message_start", "message": { "role": "user", "content": [{ "type": "text", "text": "also this" }] } }),
        ))
        .as_slice(),
        [AgentEvent::InputRead { input }] if *input == follow_up.uuid
    ));
    let end = emitted(settle(&mut t, false));
    assert!(matches!(
        end.as_slice(),
        [AgentEvent::Result { turn_end: Some(facts), .. }] if facts.steered_inputs == 1
    ));
}

#[test]
fn one_input_command_is_outstanding_at_a_time() {
    let mut t = tracker(None);
    handshake(&mut t, 0);
    let first = sent(&t.on_input(input("one"))).remove(0);
    assert!(sent(&t.on_input(input("two"))).is_empty());
    let next = sent(&answer(&mut t, &first, json!({ "disposition": "started" })));
    assert_eq!(next.len(), 1);
    assert_eq!(next[0]["message"], "two");
}

#[test]
fn a_stop_clears_pis_queue_before_it_aborts_and_keeps_the_cleared_input() {
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    let follow_up = input("also this");
    steer(&mut t, &follow_up);

    let clear = sent(&t.on_interrupt());
    assert_eq!(clear.len(), 1);
    assert_eq!(clear[0]["type"], "clear_queue");
    assert!(sent(&t.on_interrupt()).is_empty());
    let abort = sent(&answer(
        &mut t,
        &clear[0],
        json!({ "steering": ["also this"], "followUp": [] }),
    ));
    assert_eq!(abort.len(), 1);
    assert_eq!(abort[0]["type"], "abort");
    assert!(sent(&answer(&mut t, &abort[0], Value::Null)).is_empty());

    let steps = settle(&mut t, true);
    let resent = sent(&steps);
    assert_eq!(resent.len(), 1);
    assert_eq!(resent[0]["message"], "also this");
    let events = emitted(steps);
    assert!(matches!(
        events.as_slice(),
        [AgentEvent::Result { error: None, turn_end: Some(facts), .. }]
            if facts.status == TurnEndStatus::Interrupted
    ));
}

#[test]
fn a_stop_waits_for_the_answer_to_an_input_command() {
    let mut t = tracker(None);
    handshake(&mut t, 0);
    let prompt = sent(&t.on_input(input("go"))).remove(0);
    assert!(sent(&t.on_interrupt()).is_empty());
    let steps = answer(&mut t, &prompt, json!({ "disposition": "started" }));
    assert_eq!(sent(&steps)[0]["type"], "clear_queue");
}

#[test]
fn a_stop_that_loses_to_the_turns_own_end_aborts_nothing() {
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    let clear = sent(&t.on_interrupt()).remove(0);
    assert_eq!(clear["type"], "clear_queue");
    let next = input("next");
    assert!(sent(&t.on_input(next.clone())).is_empty());

    let settled = settle(&mut t, false);
    let prompt = sent(&settled).remove(0);
    assert_eq!(prompt["message"], "next");
    assert!(matches!(
        emitted(settled).as_slice(),
        [AgentEvent::Result { error: None, turn_end: Some(facts), .. }]
            if facts.status == TurnEndStatus::Completed
    ));

    let late = answer(&mut t, &clear, json!({ "steering": [], "followUp": [] }));
    assert!(
        sent(&late).is_empty(),
        "an abort sent now would stop the next prompt: {:?}",
        sent(&late)
    );
    assert!(matches!(
        emitted(answer(&mut t, &prompt, json!({ "disposition": "started" }))).as_slice(),
        [AgentEvent::InputRead { input }] if *input == next.uuid
    ));

    let clear = sent(&t.on_interrupt()).remove(0);
    let abort = sent(&answer(
        &mut t,
        &clear,
        json!({ "steering": [], "followUp": [] }),
    ));
    assert_eq!(abort.len(), 1, "a Stop for the next turn still aborts it");
    assert_eq!(abort[0]["type"], "abort");
}

#[test]
fn an_abort_lucidos_did_not_ask_for_is_an_error() {
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    assert!(matches!(
        emitted(settle(&mut t, true)).as_slice(),
        [AgentEvent::Result { error: Some(error), .. }] if error == UNREQUESTED_ABORT_ERROR
    ));
}

#[test]
fn an_idle_stop_sends_nothing() {
    let mut t = tracker(None);
    handshake(&mut t, 0);
    assert!(t.on_interrupt().is_empty());
    assert_eq!(sent(&t.on_input(input("go"))).len(), 1);
}

#[test]
fn an_input_pi_never_saw_is_withdrawn_without_a_command() {
    let mut t = tracker(None);
    let waiting = input("wait");
    t.accept(waiting.clone());
    let (request, mut outcome) = withdrawal(waiting.uuid);
    assert!(t.on_withdraw(request).is_empty());
    assert_eq!(outcome.try_recv().unwrap(), InputWithdrawal::Withdrawn);
    assert!(sent(&handshake(&mut t, 0)).is_empty());
}

#[test]
fn a_queued_follow_up_is_withdrawn_and_the_others_are_queued_again() {
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    let (dropped, kept) = (input("drop me"), input("keep me"));
    steer(&mut t, &dropped);
    steer(&mut t, &kept);

    let (request, mut outcome) = withdrawal(dropped.uuid);
    let clear = sent(&t.on_withdraw(request));
    assert_eq!(clear[0]["type"], "clear_queue");
    assert!(outcome.try_recv().is_err());
    let steps = answer(
        &mut t,
        &clear[0],
        json!({ "steering": ["drop me", "keep me"], "followUp": [] }),
    );
    assert_eq!(outcome.try_recv().unwrap(), InputWithdrawal::Withdrawn);
    let resent = sent(&steps);
    assert_eq!(resent.len(), 1);
    assert_eq!(resent[0]["message"], "keep me");
}

#[test]
fn a_follow_up_the_model_already_received_cannot_be_withdrawn() {
    let mut t = tracker(None);
    let first = input("go");
    running(&mut t, &first);
    let (request, mut outcome) = withdrawal(first.uuid);
    assert!(t.on_withdraw(request).is_empty());
    assert_eq!(outcome.try_recv().unwrap(), InputWithdrawal::AlreadyRead);

    let raced = input("too late");
    steer(&mut t, &raced);
    let (request, mut outcome) = withdrawal(raced.uuid);
    let clear = sent(&t.on_withdraw(request));
    let steps = answer(&mut t, &clear[0], json!({ "steering": [], "followUp": [] }));
    assert_eq!(outcome.try_recv().unwrap(), InputWithdrawal::AlreadyRead);
    assert!(sent(&steps).is_empty());
}

#[test]
fn a_refused_clear_refuses_the_withdraw() {
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    let follow_up = input("also this");
    steer(&mut t, &follow_up);
    let (request, mut outcome) = withdrawal(follow_up.uuid);
    let clear = sent(&t.on_withdraw(request));
    refuse(&mut t, &clear[0], "busy");
    assert!(matches!(
        outcome.try_recv().unwrap(),
        InputWithdrawal::Refused(_)
    ));
}

#[test]
fn a_failed_model_call_fails_the_turn_and_a_later_answer_clears_it() {
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    record(&mut t, assistant_end("", "error", Some("scripted refusal")));
    assert!(matches!(
        emitted(settle(&mut t, false)).as_slice(),
        [AgentEvent::Result { error: Some(error), turn_end: Some(facts), .. }]
            if error == "scripted refusal" && facts.status == TurnEndStatus::Failed
    ));

    let retry = sent(&t.on_input(input("again"))).remove(0);
    answer(&mut t, &retry, json!({ "disposition": "started" }));
    record(&mut t, assistant_end("", "error", Some("overloaded")));
    record(&mut t, assistant_end("Recovered.", "stop", None));
    assert!(matches!(
        emitted(settle(&mut t, false)).as_slice(),
        [AgentEvent::Result { text, error: None, .. }] if text == "Recovered."
    ));
}

#[test]
fn a_prompt_pi_rejects_while_idle_is_rejected_with_its_reason() {
    let mut t = tracker(None);
    handshake(&mut t, 0);
    let rejected = input("go");
    let prompt = sent(&t.on_input(rejected.clone())).remove(0);
    let events = emitted(refuse(&mut t, &prompt, "No API key found"));
    assert!(matches!(
        events.as_slice(),
        [AgentEvent::InputRejected { input }, AgentEvent::Result { error: Some(error), .. }]
            if *input == rejected.uuid && error.contains("No API key found")
    ));
}

#[test]
fn a_follow_up_refused_mid_turn_waits_and_is_sent_again() {
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    let follow_up = input("also this");
    let command = sent(&t.on_input(follow_up.clone())).remove(0);
    let steps = refuse(
        &mut t,
        &command,
        "Cannot submit a prompt while compaction is in progress.",
    );
    assert!(sent(&steps).is_empty());
    assert!(emitted(steps).is_empty());
    let resent = sent(&record(
        &mut t,
        json!({ "type": "compaction_end", "reason": "threshold", "aborted": false }),
    ));
    assert_eq!(resent.len(), 1);
    assert_eq!(resent[0]["message"], "also this");
}

#[test]
fn a_prompt_that_names_the_gate_command_is_sent_as_text() {
    let mut t = tracker(None);
    handshake(&mut t, 4);
    let mut next = |text: &str| {
        let command = sent(&t.on_input(input(text))).remove(0);
        answer(&mut t, &command, json!({ "disposition": "queued" }));
        command["message"].as_str().unwrap().to_string()
    };
    let gate = format!("/{PROOF_KEY}");
    assert_eq!(next(&gate), format!(" {gate}"));
    assert_eq!(next(&format!("{gate} now")), format!(" {gate} now"));
    assert_eq!(next(&format!("{gate}way")), format!("{gate}way"));
    assert_eq!(next("/cost"), "/cost");
}

#[test]
fn a_prompt_pi_handled_as_a_command_still_ends_its_turn() {
    let mut t = tracker(None);
    handshake(&mut t, 4);
    let handled = input("/skill:harden");
    let command = sent(&t.on_input(handled.clone())).remove(0);
    assert!(matches!(
        emitted(answer(&mut t, &command, json!({ "disposition": "handled" }))).as_slice(),
        [AgentEvent::InputRead { input }, AgentEvent::Result { error: None, .. }] if *input == handled.uuid
    ));
}

#[test]
fn a_prompt_answer_lucidos_cannot_read_fails_the_session() {
    let preference = crate::prefs::CODING_AGENT_PI_PATH.key();
    for (data, disposition) in [
        (json!({ "disposition": "deferred" }), "deferred"),
        (json!({}), ""),
    ] {
        let mut t = tracker(None);
        handshake(&mut t, 0);
        let prompt = sent(&t.on_input(input("go"))).remove(0);
        let steps = answer(&mut t, &prompt, data);
        assert!(stops(&steps), "{disposition:?} did not end the session");
        assert!(sent(&steps).is_empty());
        let events = emitted(steps);
        let [AgentEvent::Result {
            error: Some(error),
            turn_end: Some(facts),
            ..
        }] = events.as_slice()
        else {
            panic!("{events:?}");
        };
        assert_eq!(facts.status, TurnEndStatus::Synthesized);
        assert_eq!(*error, unknown_disposition_error(disposition));
        assert!(
            error.contains(disposition) && error.contains(preference),
            "{error}"
        );
    }

    let mut t = tracker(None);
    running(&mut t, &input("go"));
    let follow_up = sent(&t.on_input(input("also this"))).remove(0);
    let steps = answer(&mut t, &follow_up, json!({ "disposition": "deferred" }));
    assert!(stops(&steps));
    assert!(matches!(
        emitted(steps).as_slice(),
        [AgentEvent::Result { error: Some(_), .. }]
    ));
}

#[test]
fn images_ride_the_prompt_in_pis_shape() {
    let mut t = tracker(None);
    handshake(&mut t, 4);
    let mut with_image = input("look");
    with_image.images.push(crate::engine::types::ChatImage {
        mime_type: "image/png".to_string(),
        base64: "QUJD".to_string(),
    });
    let command = sent(&t.on_input(with_image)).remove(0);
    assert_eq!(
        command["images"],
        json!([{ "type": "image", "data": "QUJD", "mimeType": "image/png" }])
    );
}

#[test]
fn a_compaction_is_reported_and_its_summary_call_recorded() {
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    let steps = record(
        &mut t,
        json!({ "type": "compaction_end", "reason": "threshold", "aborted": false, "result": {
            "tokensBefore": 150000, "estimatedTokensAfter": 32000,
            "usage": { "input": 900, "output": 80, "cacheRead": 0, "cacheWrite": 0 },
        } }),
    );
    assert!(matches!(
        steps.as_slice(),
        [
            Step::Emit(AgentEvent::Compacted { trigger, pre_tokens: Some(150000), post_tokens: Some(32000) }),
            Step::RecordCalls { api_call_id: None },
        ] if trigger == "auto"
    ));
    assert!(matches!(
        emitted(record(
            &mut t,
            json!({ "type": "compaction_end", "reason": "manual", "aborted": true })
        ))
        .as_slice(),
        [AgentEvent::StreamActivity]
    ));
}

#[test]
fn no_usage_figure_of_pi_becomes_an_event() {
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    let mut steps = record(&mut t, assistant_end("All done", "stop", None));
    steps.extend(settle(&mut t, false));
    assert!(
        !emitted(steps)
            .iter()
            .any(|event| matches!(event, AgentEvent::Usage { .. })),
        "the route alone says what a call used"
    );
}

#[test]
fn a_session_that_dies_mid_turn_closes_its_tools_and_answers_its_inputs() {
    let mut t = tracker(None);
    running(&mut t, &input("go"));
    record(
        &mut t,
        json!({ "type": "tool_execution_start", "toolCallId": "call-1", "toolName": "bash", "args": { "command": "sleep 9" } }),
    );
    let steps = t.fail("pi exited unexpectedly".to_string());
    assert!(stops(&steps));
    assert!(matches!(
        emitted(steps).as_slice(),
        [
            AgentEvent::ToolResult { status, id, .. },
            AgentEvent::Result { error: Some(error), turn_end: Some(facts), .. },
        ] if status == &ToolCallStatus::Error && id == "call-1" && error == "pi exited unexpectedly"
            && facts.status == TurnEndStatus::Synthesized
    ));
    assert!(t.fail("again".to_string()).is_empty());
    assert!(settle(&mut t, false).is_empty());
}

#[test]
fn an_idle_session_that_ends_owes_no_result() {
    let mut t = tracker(None);
    handshake(&mut t, 0);
    let steps = t.fail("pi exited".to_string());
    assert!(stops(&steps));
    assert!(emitted(steps).is_empty());
}

#[test]
fn a_dialog_pi_would_block_on_is_dismissed() {
    let mut t = tracker(None);
    handshake(&mut t, 0);
    let steps = record(
        &mut t,
        json!({ "type": "extension_ui_request", "id": "u9", "method": "confirm", "title": "Sure?" }),
    );
    assert_eq!(
        sent(&steps),
        [json!({ "type": "extension_ui_response", "id": "u9", "cancelled": true })]
    );
    assert!(sent(&record(
        &mut t,
        json!({ "type": "extension_ui_request", "id": "u10", "method": "notify", "message": "hi" }),
    ))
    .is_empty());
}

#[test]
fn an_unreadable_line_is_dropped() {
    let mut t = tracker(None);
    handshake(&mut t, 0);
    assert!(t.on_line("not json\n").is_empty());
    assert!(t.on_line("\n").is_empty());
}

#[test]
fn a_length_truncated_turn_fails_with_output_limit_error() {
    let mut t = tracker(None);
    running(&mut t, &input("edit the file"));
    record(
        &mut t,
        json!({ "type": "message_end", "message": {
            "role": "assistant",
            "content": [],
            "model": "gemini-4-neon",
            "stopReason": "length",
            "usage": { "input": 2194, "output": 16384, "cacheRead": 163000, "cacheWrite": 0 },
        } }),
    );
    let steps = settle(&mut t, false);
    assert!(matches!(
        emitted(steps).as_slice(),
        [AgentEvent::Result {
            text,
            error: Some(error),
            turn_end: Some(facts),
            ..
        }] if text.is_empty()
            && error.contains("output token limit")
            && error.contains("16384")
            && facts.status == TurnEndStatus::Failed
    ));
}

#[test]
fn a_subsequent_clean_stop_clears_an_earlier_length_error() {
    let mut t = tracker(None);
    running(&mut t, &input("continue"));
    record(&mut t, assistant_end("", "length", None));
    record(&mut t, assistant_end("All done", "stop", None));
    let steps = settle(&mut t, false);
    assert!(matches!(
        emitted(steps).as_slice(),
        [AgentEvent::Result {
            text,
            error: None,
            turn_end: Some(facts),
            ..
        }] if text == "All done" && facts.status == TurnEndStatus::Completed
    ));
}

#[test]
fn every_pi_tool_has_a_presentable_step_label() {
    let empty = json!({});
    for tool in PiTool::ALL {
        let name = tool.permission_name();
        let label = lucidos_core::core::cc_tool_label(name, &empty).unwrap_or_else(|| {
            panic!(
                "PiTool::{tool:?} ({name}) has no explicit arm in lucidos_core::core::cc_tool_label; \
                 add a presentable step label so raw tool names never appear in steps."
            )
        });
        assert!(
            !label.is_empty(),
            "PiTool::{tool:?} ({name}) produced an empty step label"
        );
        assert!(
            !label.contains('_'),
            "PiTool::{tool:?} ({name}) produced a raw snake_case step label: {label:?}"
        );
        assert!(
            label.chars().next().is_some_and(char::is_uppercase),
            "PiTool::{tool:?} ({name}) step label must be sentence-cased: {label:?}"
        );
        assert_ne!(
            label,
            tool.pi_name(),
            "PiTool::{tool:?} ({name}) echoed its raw pi_name as the step label"
        );
    }
}

#[test]
fn startup_failure_emits_error_result_while_driver_fits_input() {
    let mut t = tracker(None);
    let start_steps = t.start();
    let get_state_id = sent(&start_steps)[0]["id"].as_str().unwrap().to_string();
    t.set_driver_pending_inputs(true);
    let line = json!({
        "type": "response",
        "id": get_state_id,
        "command": "get_state",
        "success": false,
        "error": "bad startup state",
    })
    .to_string();
    let steps = t.on_line(&line);
    let events = emitted(steps);
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            AgentEvent::Result {
                error: Some(err),
                turn_end: Some(facts),
                ..
            } if err.contains("Lucidos gate") && facts.status == TurnEndStatus::Synthesized
        )),
        "expected synthesized error Result while driver holds a fitting input, got: {events:?}"
    );
}
