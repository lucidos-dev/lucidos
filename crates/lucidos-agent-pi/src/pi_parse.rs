//! What the Pi driver knows about one `pi --mode rpc` session. It reads pi's
//! records and decides what to emit and what to send, with no I/O of its own.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::Instant;

use serde_json::{json, Value};

use super::agent_runtime::{
    forwards_verbatim, AgentEvent, AgentInput, InputWithdrawal, SessionContextBlock,
    SessionContextDue, ToolCallStatus, WithdrawRequest,
};
use super::pi_gate::PROOF_KEY;
use crate::engine::thread_events::{TurnEndFacts, TurnEndStatus};
use crate::engine::types::ChatImage;
use crate::prefs::CODING_AGENT_PI_PATH;
use lucidos_pi_tools::{permission_ask, PiTool, SUBMIT_REVIEW_VERDICT_TOOL};

pub(super) const UNREQUESTED_ABORT_ERROR: &str =
    "Pi interrupted this turn. Lucidos did not ask for it. The work is incomplete.";

pub(super) const NO_GATE_ERROR: &str =
    "Pi started without the Lucidos gate, so Lucidos sent it no message.";

/// INVARIANT: pi has no protocol version. An unreadable prompt answer is the only sign
/// of a pi Lucidos was not built for, so it never passes as a finished turn.
fn unknown_disposition_error(disposition: &str) -> String {
    let answer = if disposition.is_empty() {
        "Pi answered a message without saying what it did with it.".to_string()
    } else {
        format!("Pi answered a message with `{disposition}`, which Lucidos does not know.")
    };
    format!(
        "{answer} This pi is not the one Lucidos expects. If the '{}' setting names it, \
         fix or clear that setting (Settings → Coding Agents).",
        CODING_AGENT_PI_PATH.key()
    )
}

const ABANDONED_TOOL_OUTPUT: &str = "(abandoned: the turn ended before the tool finished)";

/// INVARIANT: pi blocks on these until the client answers. The gate asks none of them,
/// so each is dismissed.
const DIALOG_METHODS: [&str; 4] = ["select", "confirm", "input", "editor"];

/// The command sources a locked-down pi may list. Anything else is foreign code.
const GATE_COMMAND_SOURCE: &str = "extension";
const SKILL_COMMAND_SOURCE: &str = "skill";

pub(super) enum Step {
    Emit(AgentEvent),
    Send(Value),
    /// Record the model calls the route has reported. `api_call_id` names the
    /// first of them, which is the call that just ended.
    ///
    /// INVARIANT: The tracker reads no usage figure. What a call used comes from the
    /// route alone, so a call pi never reports is recorded all the same.
    RecordCalls {
        api_call_id: Option<String>,
    },
    /// The session cannot go on. Every event it owed is already emitted.
    Stop,
}

pub(super) struct TrackerSpawn {
    pub nonce: String,
    pub gate_path: PathBuf,
    pub worktree: PathBuf,
    pub resume_session_id: Option<String>,
    pub session_context: Option<SessionContextBlock>,
    pub agent_version: Option<String>,
    pub read_only_review: bool,
}

enum Pending {
    State,
    Commands,
    Input {
        input: AgentInput,
        /// The input went out behind the session context block, if one was owed.
        led: bool,
    },
    ClearForAbort,
    Abort,
    ClearForWithdraw(WithdrawRequest),
}

#[derive(PartialEq)]
enum Interrupt {
    None,
    /// Asked for while a prompt command had no answer yet.
    Wanted,
    Sent,
}

struct SessionState {
    session_id: String,
    message_count: u64,
    model: Option<String>,
}

struct Turn {
    started: Instant,
    text: String,
    submitted_verdict: Option<String>,
    error: Option<String>,
    agent_messages: u32,
    steered_inputs: u32,
}

impl Turn {
    fn begin() -> Self {
        Self {
            started: Instant::now(),
            text: String::new(),
            submitted_verdict: None,
            error: None,
            agent_messages: 0,
            steered_inputs: 0,
        }
    }

    fn facts(&self, status: TurnEndStatus) -> TurnEndFacts {
        TurnEndFacts {
            agent_messages: self.agent_messages,
            steered_inputs: self.steered_inputs,
            ..TurnEndFacts::of_status(status)
        }
    }
}

struct Call {
    id: String,
    opens_block: bool,
}

pub(super) struct PiTracker {
    spawn: TrackerSpawn,
    next_id: u64,
    pending: HashMap<String, Pending>,
    proof_seen: bool,
    state: Option<SessionState>,
    skills: Option<Vec<String>>,
    ready: bool,
    stopped: bool,
    session_context: SessionContextDue,
    /// Accepted from the engine, not yet sent to pi.
    queue: VecDeque<AgentInput>,
    /// True while the driver holds inputs (being fitted or queued behind a fit)
    /// that have not yet entered `queue`, so `fail()` still answers them.
    driver_pending_inputs: bool,
    /// Queued inside pi during a run, not yet shown to the model.
    steered: VecDeque<AgentInput>,
    input_in_command: bool,
    clearing: bool,
    refused_mid_turn: bool,
    interrupt: Interrupt,
    deferred_withdraws: Vec<WithdrawRequest>,
    turn: Option<Turn>,
    call: Option<Call>,
    open_tools: Vec<String>,
    pending_verdict: Option<(String, Value)>,
}

impl PiTracker {
    pub(super) fn new(spawn: TrackerSpawn) -> Self {
        let session_context = SessionContextDue::for_spawn(
            spawn.resume_session_id.as_deref(),
            spawn.session_context.as_ref(),
        );
        Self {
            spawn,
            next_id: 1,
            pending: HashMap::new(),
            proof_seen: false,
            state: None,
            skills: None,
            ready: false,
            stopped: false,
            session_context,
            queue: VecDeque::new(),
            driver_pending_inputs: false,
            steered: VecDeque::new(),
            input_in_command: false,
            clearing: false,
            refused_mid_turn: false,
            interrupt: Interrupt::None,
            deferred_withdraws: Vec::new(),
            turn: None,
            call: None,
            open_tools: Vec::new(),
            pending_verdict: None,
        }
    }

    pub(super) fn set_driver_pending_inputs(&mut self, pending: bool) {
        self.driver_pending_inputs = pending;
    }

    pub(super) fn is_ready(&self) -> bool {
        self.ready
    }

    pub(super) fn set_fitted_session_context(&mut self, context: SessionContextBlock) {
        let needs_context = self.spawn.resume_session_id.is_none()
            || (self.ready
                && self
                    .state
                    .as_ref()
                    .is_some_and(|state| state.message_count == 0));
        self.spawn.session_context = Some(context);
        if needs_context {
            self.session_context =
                SessionContextDue::for_spawn(None, self.spawn.session_context.as_ref());
        }
    }

    /// INVARIANT: pi writes the gate's proof before it answers a command. So the answer
    /// to the first command settles whether the gate is active.
    pub(super) fn start(&mut self) -> Vec<Step> {
        let mut out = Vec::new();
        self.send(&mut out, Pending::State, json!({ "type": "get_state" }));
        self.send(
            &mut out,
            Pending::Commands,
            json!({ "type": "get_commands" }),
        );
        out
    }

    /// Take `input` without sending it. The driver uses it for inputs that
    /// raced a failure, so the failure still answers them.
    pub(super) fn accept(&mut self, input: AgentInput) {
        self.queue.push_back(input);
    }

    pub(super) fn on_input(&mut self, input: AgentInput) -> Vec<Step> {
        let mut out = Vec::new();
        self.accept(input);
        self.pump(&mut out);
        out
    }

    pub(super) fn is_idle(&self) -> bool {
        self.turn.is_none() && !self.input_in_command
    }

    pub(super) fn on_interrupt(&mut self) -> Vec<Step> {
        let mut out = Vec::new();
        if self.interrupt == Interrupt::None {
            self.begin_interrupt(&mut out);
        }
        out
    }

    pub(super) fn on_withdraw(&mut self, request: WithdrawRequest) -> Vec<Step> {
        let mut out = Vec::new();
        self.withdraw(&mut out, request);
        out
    }

    /// The session ended with `reason`. Answers every input the engine still
    /// waits on, then stops.
    pub(super) fn fail(&mut self, reason: String) -> Vec<Step> {
        let mut out = Vec::new();
        if self.stopped {
            return out;
        }
        self.stopped = true;
        self.close_open_tools(&mut out);
        let turn = self.turn.take();
        let owed = turn.is_some()
            || self.input_in_command
            || !self.queue.is_empty()
            || !self.steered.is_empty()
            || self.driver_pending_inputs;
        if owed {
            let turn = turn.unwrap_or_else(Turn::begin);
            out.push(Step::Emit(AgentEvent::Result {
                text: turn.text.clone(),
                duration_ms: elapsed_ms(turn.started),
                error: Some(reason),
                provider_error: None,
                turn_end: Some(turn.facts(TurnEndStatus::Synthesized)),
            }));
        }
        out.push(Step::Stop);
        out
    }

    pub(super) fn on_line(&mut self, line: &str) -> Vec<Step> {
        let mut out = Vec::new();
        if self.stopped {
            return out;
        }
        let Ok(record) = serde_json::from_str::<Value>(line.trim_end()) else {
            crate::log_legacy!("[Pi] dropping an unreadable record");
            return out;
        };
        match str_of(&record, "type") {
            "response" => self.on_response(&mut out, &record),
            "extension_ui_request" => self.on_ui_request(&mut out, &record),
            kind if self.ready => self.on_session_event(&mut out, kind, &record),
            _ => {}
        }
        out
    }

    fn send(&mut self, out: &mut Vec<Step>, pending: Pending, mut command: Value) {
        let id = format!("l{}", self.next_id);
        self.next_id += 1;
        command["id"] = Value::from(id.clone());
        self.pending.insert(id, pending);
        out.push(Step::Send(command));
    }

    fn pump(&mut self, out: &mut Vec<Step>) {
        let held = !self.ready
            || self.stopped
            || self.input_in_command
            || self.clearing
            || self.refused_mid_turn
            || self.interrupt != Interrupt::None;
        if held {
            return;
        }
        let Some(mut input) = self.queue.pop_front() else {
            return;
        };
        // INVARIANT: Only an input that starts a run takes the session context. Decided
        // before the gate guard, which makes a command name read as plain text.
        let led = self.turn.is_none() && !forwards_verbatim(&input.text);
        if led {
            input = self.session_context.led(input);
        }
        input.text = guarded_text(&input.text);
        let mut command = prompt_command(&input.text, &input.images);
        command["streamingBehavior"] = "steer".into();
        self.input_in_command = true;
        self.send(out, Pending::Input { input, led }, command);
    }

    fn on_ui_request(&mut self, out: &mut Vec<Step>, record: &Value) {
        let method = str_of(record, "method");
        if method == "setStatus"
            && str_of(record, "statusKey") == PROOF_KEY
            && str_of(record, "statusText") == self.spawn.nonce
        {
            self.proof_seen = true;
        } else if DIALOG_METHODS.contains(&method) {
            out.push(Step::Send(json!({
                "type": "extension_ui_response",
                "id": record.get("id").cloned().unwrap_or(Value::Null),
                "cancelled": true,
            })));
        }
    }

    fn on_response(&mut self, out: &mut Vec<Step>, record: &Value) {
        let Some(pending) = self.pending.remove(str_of(record, "id")) else {
            return;
        };
        let success = record.get("success").and_then(Value::as_bool) == Some(true);
        let error = str_of(record, "error").to_string();
        let data = record.get("data").cloned().unwrap_or(Value::Null);
        match pending {
            Pending::State => self.on_state(out, success, &error, &data),
            Pending::Commands => self.on_commands(out, success, &error, &data),
            Pending::Input { input, led } => {
                // INVARIANT: The block stays owed until pi takes the input that carried
                // it. A steer or a command carried none.
                if success && led {
                    self.session_context.delivered(&input);
                }
                self.on_input_answer(out, input, success, &error, &data);
            }
            Pending::ClearForAbort => {
                self.requeue_cleared(&data);
                // INVARIANT: A settle resets `interrupt` and sends the next prompt. An
                // abort written after it would stop that prompt, not the turn Stop meant.
                if self.interrupt == Interrupt::Sent {
                    self.send(out, Pending::Abort, json!({ "type": "abort" }));
                }
            }
            Pending::Abort => {
                if !success {
                    crate::log_legacy!("[Pi] abort refused: {}", error);
                }
            }
            Pending::ClearForWithdraw(request) => {
                self.on_withdraw_cleared(request, success, &error, &data);
                self.clearing = false;
                self.settle_deferred(out);
            }
        }
    }

    fn on_state(&mut self, out: &mut Vec<Step>, success: bool, error: &str, data: &Value) {
        if !self.proof_seen {
            out.extend(self.fail(NO_GATE_ERROR.to_string()));
            return;
        }
        let session_id = str_of(data, "sessionId");
        if !success || session_id.is_empty() {
            out.extend(self.fail(format!("Pi did not report its session: {error}")));
            return;
        }
        self.state = Some(SessionState {
            session_id: session_id.to_string(),
            message_count: data
                .get("messageCount")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            model: data
                .get("model")
                .and_then(|model| model.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string),
        });
        self.finish_handshake(out);
    }

    fn on_commands(&mut self, out: &mut Vec<Step>, success: bool, error: &str, data: &Value) {
        let commands = data.get("commands").and_then(Value::as_array);
        let (true, Some(commands)) = (success, commands) else {
            out.extend(self.fail(format!("Pi did not list its commands: {error}")));
            return;
        };
        let mut skills = Vec::new();
        let mut gates = 0;
        for command in commands {
            let name = str_of(command, "name");
            let path = command
                .get("sourceInfo")
                .and_then(|info| info.get("path"))
                .and_then(Value::as_str);
            match str_of(command, "source") {
                GATE_COMMAND_SOURCE
                    if name == PROOF_KEY
                        && path.map(PathBuf::from) == Some(self.spawn.gate_path.clone()) =>
                {
                    gates += 1;
                }
                SKILL_COMMAND_SOURCE => {
                    skills.push(name.strip_prefix("skill:").unwrap_or(name).to_string());
                }
                _ => {
                    out.extend(self.fail(format!(
                        "Pi loaded `{name}`, which Lucidos did not give it. Lucidos sent it no message."
                    )));
                    return;
                }
            }
        }
        if gates != 1 {
            out.extend(self.fail(NO_GATE_ERROR.to_string()));
            return;
        }
        self.skills = Some(skills);
        self.finish_handshake(out);
    }

    fn finish_handshake(&mut self, out: &mut Vec<Step>) {
        let (Some(state), Some(skills)) = (&self.state, &self.skills) else {
            return;
        };
        if self.spawn.resume_session_id.is_some() && state.message_count == 0 {
            crate::log_legacy!("[Pi] the session to resume is gone, so a fresh one starts");
            self.session_context =
                SessionContextDue::for_spawn(None, self.spawn.session_context.as_ref());
        }
        self.ready = true;
        out.push(Step::Emit(AgentEvent::Init {
            session_id: state.session_id.clone(),
            model: state.model.clone(),
            slash_commands: crate::runtime::agent_commands::scan_repo_commands(
                &self.spawn.worktree,
            ),
            skills: skills.clone(),
            mcp_servers: None,
            agent_version: self.spawn.agent_version.clone(),
            can_steer: true,
        }));
        self.pump(out);
    }

    fn on_input_answer(
        &mut self,
        out: &mut Vec<Step>,
        input: AgentInput,
        success: bool,
        error: &str,
        data: &Value,
    ) {
        self.input_in_command = false;
        if success {
            match str_of(data, "disposition") {
                "started" => {
                    self.turn = Some(Turn::begin());
                    out.push(Step::Emit(AgentEvent::InputRead { input: input.uuid }));
                }
                "queued" => {
                    self.turn.get_or_insert_with(Turn::begin);
                    self.steered.push_back(input);
                }
                // INVARIANT: pi ran the text as a command and starts no run for it.
                "handled" => {
                    out.push(Step::Emit(AgentEvent::InputRead { input: input.uuid }));
                    if self.turn.is_none() {
                        out.push(Step::Emit(result(
                            &Turn::begin(),
                            TurnEndStatus::Completed,
                            None,
                        )));
                    }
                }
                // INVARIANT: pi never said what it did with the input, so the input still
                // waits. `fail` answers every input that waits.
                unknown => {
                    self.queue.push_front(input);
                    out.extend(self.fail(unknown_disposition_error(unknown)));
                    return;
                }
            }
        } else if self.turn.is_some() {
            crate::log_legacy!("[Pi] a follow-up was refused mid-turn and waits: {}", error);
            self.queue.push_front(input);
            self.refused_mid_turn = true;
        } else {
            out.push(Step::Emit(AgentEvent::InputRejected { input: input.uuid }));
            out.push(Step::Emit(result(
                &Turn::begin(),
                TurnEndStatus::Failed,
                Some(format!("Pi rejected the message: {error}")),
            )));
        }
        self.settle_deferred(out);
    }

    /// Runs what waited on a command's answer: a Stop, withdraws, the next input.
    fn settle_deferred(&mut self, out: &mut Vec<Step>) {
        if self.interrupt == Interrupt::Wanted {
            self.begin_interrupt(out);
        }
        for request in std::mem::take(&mut self.deferred_withdraws) {
            self.withdraw(out, request);
        }
        self.pump(out);
    }

    fn begin_interrupt(&mut self, out: &mut Vec<Step>) {
        if self.turn.is_none() && !self.input_in_command {
            self.interrupt = Interrupt::None;
        } else if self.input_in_command || self.clearing {
            self.interrupt = Interrupt::Wanted;
        } else {
            // INVARIANT: pi's `abort` goes on to run what is still queued, so the queue is
            // cleared first.
            self.interrupt = Interrupt::Sent;
            self.send(
                out,
                Pending::ClearForAbort,
                json!({ "type": "clear_queue" }),
            );
        }
    }

    fn withdraw(&mut self, out: &mut Vec<Step>, request: WithdrawRequest) {
        if let Some(at) = self.queue.iter().position(|i| i.uuid == request.input_uuid) {
            self.queue.remove(at);
            let _ = request.reply.send(InputWithdrawal::Withdrawn);
        } else if self.input_in_command || self.clearing || self.interrupt == Interrupt::Sent {
            self.deferred_withdraws.push(request);
        } else if self.steered.iter().any(|i| i.uuid == request.input_uuid) {
            self.clearing = true;
            self.send(
                out,
                Pending::ClearForWithdraw(request),
                json!({ "type": "clear_queue" }),
            );
        } else {
            let _ = request.reply.send(InputWithdrawal::AlreadyRead);
        }
    }

    fn on_withdraw_cleared(
        &mut self,
        request: WithdrawRequest,
        success: bool,
        error: &str,
        data: &Value,
    ) {
        if !success {
            let _ = request.reply.send(InputWithdrawal::Refused(format!(
                "Pi could not take the message back: {error}"
            )));
            return;
        }
        let mut cleared = cleared_texts(data);
        let mut outcome = InputWithdrawal::AlreadyRead;
        let mut kept = VecDeque::new();
        for input in std::mem::take(&mut self.steered) {
            let was_queued = take_text(&mut cleared, &input.text);
            if input.uuid == request.input_uuid && was_queued {
                outcome = InputWithdrawal::Withdrawn;
            } else if was_queued {
                kept.push_back(input);
            } else {
                self.steered.push_back(input);
            }
        }
        self.requeue_front(kept);
        let _ = request.reply.send(outcome);
    }

    /// pi dropped these queued texts. Their inputs go back to the front of the
    /// driver's own queue, in order.
    fn requeue_cleared(&mut self, data: &Value) {
        let mut cleared = cleared_texts(data);
        let mut back = VecDeque::new();
        for input in std::mem::take(&mut self.steered) {
            if take_text(&mut cleared, &input.text) {
                back.push_back(input);
            } else {
                self.steered.push_back(input);
            }
        }
        self.requeue_front(back);
    }

    fn requeue_front(&mut self, mut inputs: VecDeque<AgentInput>) {
        while let Some(input) = inputs.pop_back() {
            self.queue.push_front(input);
        }
    }

    fn on_session_event(&mut self, out: &mut Vec<Step>, kind: &str, record: &Value) {
        match kind {
            "message_start" => self.on_message_start(out, record),
            "message_update" => self.on_message_update(out, record),
            "message_end" => self.on_message_end(out, record),
            "tool_execution_start" => {
                let id = str_of(record, "toolCallId").to_string();
                let raw_tool_name = str_of(record, "toolName");
                let args = record.get("args").cloned().unwrap_or(Value::Null);
                if self.spawn.read_only_review && raw_tool_name == SUBMIT_REVIEW_VERDICT_TOOL {
                    self.pending_verdict = Some((id.clone(), args.clone()));
                }
                let (name, input) = canonical_tool(raw_tool_name, &args, &self.spawn.worktree);
                self.open_tools.push(id.clone());
                out.push(Step::Emit(AgentEvent::ToolUse {
                    name,
                    input,
                    id,
                    parent_tool_use_id: None,
                    api_call_id: self.call.as_ref().map(|call| call.id.clone()),
                }));
            }
            "tool_execution_end" => {
                let id = str_of(record, "toolCallId").to_string();
                self.open_tools.retain(|open| *open != id);
                let failed = record.get("isError").and_then(Value::as_bool) == Some(true);
                if self
                    .pending_verdict
                    .as_ref()
                    .is_some_and(|(pending_id, _)| pending_id == &id)
                {
                    let (_, args) = self.pending_verdict.take().expect("checked is_some_and");
                    if !failed {
                        let verdict = record
                            .pointer("/result/details/verdict")
                            .filter(|v| !v.is_null())
                            .unwrap_or(&args);
                        if let Some(turn) = &mut self.turn {
                            turn.submitted_verdict = Some(verdict.to_string());
                        }
                    }
                }
                out.push(Step::Emit(AgentEvent::ToolResult {
                    output: content_text(record.get("result").and_then(|r| r.get("content"))),
                    status: ToolCallStatus::from_is_error(failed),
                    id,
                    parent_tool_use_id: None,
                }));
            }
            "compaction_end" => {
                self.on_compaction_end(out, record);
                self.resume_after_refusal(out);
            }
            "turn_end" => {
                out.push(Step::Emit(AgentEvent::StreamActivity));
                self.resume_after_refusal(out);
            }
            "agent_settled" => {
                let aborted = record.get("aborted").and_then(Value::as_bool) == Some(true);
                self.settle(out, aborted);
            }
            _ => out.push(Step::Emit(AgentEvent::StreamActivity)),
        }
    }

    fn resume_after_refusal(&mut self, out: &mut Vec<Step>) {
        if std::mem::take(&mut self.refused_mid_turn) {
            self.pump(out);
        }
    }

    fn on_message_start(&mut self, out: &mut Vec<Step>, record: &Value) {
        let message = record.get("message").unwrap_or(&Value::Null);
        match str_of(message, "role") {
            "assistant" => {
                if let Some(turn) = &mut self.turn {
                    turn.agent_messages = turn.agent_messages.saturating_add(1);
                }
                self.call = Some(Call {
                    id: uuid::Uuid::new_v4().to_string(),
                    opens_block: false,
                });
                out.push(Step::Emit(AgentEvent::StreamActivity));
            }
            "user" => {
                let shown = content_text(message.get("content"));
                let delivered = self
                    .steered
                    .iter()
                    .position(|input| shown.contains(&input.text));
                if let Some(input) = delivered.and_then(|at| self.steered.remove(at)) {
                    if let Some(turn) = &mut self.turn {
                        turn.steered_inputs = turn.steered_inputs.saturating_add(1);
                    }
                    out.push(Step::Emit(AgentEvent::InputRead { input: input.uuid }));
                }
            }
            _ => {}
        }
    }

    fn on_message_update(&mut self, out: &mut Vec<Step>, record: &Value) {
        let update = record.get("assistantMessageEvent").unwrap_or(&Value::Null);
        let delta = str_of(update, "delta");
        let event = match str_of(update, "type") {
            "text_start" => {
                if let Some(call) = &mut self.call {
                    call.opens_block = true;
                }
                AgentEvent::StreamActivity
            }
            "text_delta" if !delta.is_empty() => AgentEvent::Message {
                role: "assistant".to_string(),
                text: delta.to_string(),
                opens_block: self
                    .call
                    .as_mut()
                    .is_some_and(|call| std::mem::take(&mut call.opens_block)),
            },
            "thinking_delta" if !delta.is_empty() => AgentEvent::Thought {
                text: delta.to_string(),
            },
            _ => AgentEvent::StreamActivity,
        };
        out.push(Step::Emit(event));
    }

    fn on_message_end(&mut self, out: &mut Vec<Step>, record: &Value) {
        let message = record.get("message").unwrap_or(&Value::Null);
        if str_of(message, "role") != "assistant" {
            return;
        }
        out.push(Step::RecordCalls {
            api_call_id: self.call.as_ref().map(|call| call.id.clone()),
        });
        if let Some(turn) = &mut self.turn {
            turn.text = content_text(message.get("content"));
            turn.error = assistant_message_error(message);
        }
    }

    fn on_compaction_end(&mut self, out: &mut Vec<Step>, record: &Value) {
        let Some(result) = record.get("result").filter(|result| result.is_object()) else {
            out.push(Step::Emit(AgentEvent::StreamActivity));
            return;
        };
        let trigger = match str_of(record, "reason") {
            "manual" => "manual",
            _ => "auto",
        };
        out.push(Step::Emit(AgentEvent::Compacted {
            trigger: trigger.to_string(),
            pre_tokens: result.get("tokensBefore").and_then(Value::as_u64),
            post_tokens: result.get("estimatedTokensAfter").and_then(Value::as_u64),
        }));
        out.push(Step::RecordCalls { api_call_id: None });
    }

    fn settle(&mut self, out: &mut Vec<Step>, aborted: bool) {
        let Some(mut turn) = self.turn.take() else {
            return;
        };
        self.close_open_tools(out);
        // INVARIANT: pi runs everything it still holds queued before it settles.
        for input in std::mem::take(&mut self.steered) {
            turn.steered_inputs = turn.steered_inputs.saturating_add(1);
            out.push(Step::Emit(AgentEvent::InputRead { input: input.uuid }));
        }
        let asked = std::mem::replace(&mut self.interrupt, Interrupt::None) != Interrupt::None;
        let (status, error) = match (aborted, turn.error.take()) {
            (true, _) if asked => (TurnEndStatus::Interrupted, None),
            (true, _) => (
                TurnEndStatus::Interrupted,
                Some(UNREQUESTED_ABORT_ERROR.to_string()),
            ),
            // INVARIANT: A submitted verdict is the review's whole answer, so a
            // model call that fails after it does not fail the review.
            (false, Some(error)) if turn.submitted_verdict.is_none() => {
                (TurnEndStatus::Failed, Some(error))
            }
            (false, _) => (TurnEndStatus::Completed, None),
        };
        out.push(Step::RecordCalls { api_call_id: None });
        out.push(Step::Emit(result(&turn, status, error)));
        self.call = None;
        self.refused_mid_turn = false;
        self.settle_deferred(out);
    }

    fn close_open_tools(&mut self, out: &mut Vec<Step>) {
        self.pending_verdict = None;
        for id in std::mem::take(&mut self.open_tools) {
            out.push(Step::Emit(AgentEvent::ToolResult {
                output: ABANDONED_TOOL_OUTPUT.to_string(),
                status: ToolCallStatus::Error,
                id,
                parent_tool_use_id: None,
            }));
        }
    }
}

fn result(turn: &Turn, status: TurnEndStatus, error: Option<String>) -> AgentEvent {
    let text = if status == TurnEndStatus::Completed && error.is_none() {
        turn.submitted_verdict
            .clone()
            .unwrap_or_else(|| turn.text.clone())
    } else {
        turn.text.clone()
    };
    AgentEvent::Result {
        text,
        duration_ms: elapsed_ms(turn.started),
        error,
        provider_error: None,
        turn_end: Some(turn.facts(status)),
    }
}

fn message_output_tokens(message: &Value) -> Option<u64> {
    message
        .get("usage")
        .and_then(|u| u.get("output"))
        .and_then(Value::as_u64)
        .filter(|&tokens| tokens > 0)
}

fn model_error_message(message: &Value) -> String {
    match str_of(message, "errorMessage") {
        "" => "Pi's model call failed".to_string(),
        reported => reported.to_string(),
    }
}

/// Error text for an assistant `message_end` payload, or `None` when the
/// model finished cleanly.
fn assistant_message_error(message: &Value) -> Option<String> {
    match str_of(message, "stopReason") {
        "error" => Some(model_error_message(message)),
        "length" => Some(match message_output_tokens(message) {
            Some(tokens) => format!(
                "The model hit its output token limit ({tokens} tokens) before finishing its response. Send a message to continue in smaller steps."
            ),
            None => "The model hit its output token limit before finishing its response. Send a message to continue in smaller steps.".to_string(),
        }),
        _ => None,
    }
}

/// Error text for a side-question `message_end` payload. A side question is
/// one-shot, so a `length` stop keeps any partial text instead of failing.
pub(super) fn side_question_message_error(message: &Value, text: &str) -> Option<String> {
    match str_of(message, "stopReason") {
        "error" => Some(model_error_message(message)),
        "length" if text.trim().is_empty() => Some(match message_output_tokens(message) {
            Some(tokens) => {
                format!("The model hit its output token limit ({tokens} tokens) before answering.")
            }
            None => "The model hit its output token limit before answering.".to_string(),
        }),
        _ => None,
    }
}

fn elapsed_ms(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

pub(super) fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The text of a message or a tool result: a plain string, or its text blocks.
pub(super) fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| str_of(block, "type") == "text")
            .map(|block| str_of(block, "text"))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn cleared_texts(data: &Value) -> Vec<String> {
    ["steering", "followUp"]
        .iter()
        .filter_map(|key| data.get(key).and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn take_text(texts: &mut Vec<String>, text: &str) -> bool {
    match texts.iter().position(|candidate| candidate == text) {
        Some(at) => {
            texts.remove(at);
            true
        }
        None => false,
    }
}

pub(super) fn prompt_command(text: &str, images: &[ChatImage]) -> Value {
    let text = if text.is_empty() && images.is_empty() {
        "[No message text or readable image attachments.]"
    } else {
        text
    };
    let mut command = json!({ "type": "prompt", "message": text });
    if !images.is_empty() {
        command["images"] = images.iter().map(|image| {
            json!({ "type": "image", "data": image.base64, "mimeType": image.mime_type })
        }).collect();
    }
    command
}

/// INVARIANT: pi runs a prompt that starts with `/<command>` as that command. The gate's
/// own command is the only one registered, and a leading space makes it text.
fn guarded_text(text: &str) -> String {
    let first_word = text.split(char::is_whitespace).next().unwrap_or_default();
    if first_word == format!("/{PROOF_KEY}") {
        format!(" {text}")
    } else {
        text.to_string()
    }
}

/// The name and input a tool step shows: the ones its permission card asks under.
fn canonical_tool(pi_name: &str, args: &Value, worktree: &std::path::Path) -> (String, Value) {
    let Some(tool) = PiTool::parse(pi_name) else {
        return (pi_name.to_string(), args.clone());
    };
    match permission_ask(tool, &as_the_gate_sees(tool, args), worktree) {
        Ok(Some(ask)) => (ask.tool_name.to_string(), ask.input),
        _ => (tool.permission_name().to_string(), args.clone()),
    }
}

/// INVARIANT: pi's start record carries an edit as the model wrote it. The gate sees
/// it after pi folded a lone pair into `edits`. A contract case pins both shapes.
fn as_the_gate_sees(tool: PiTool, args: &Value) -> Value {
    let lone_pair = matches!(tool, PiTool::Edit) && args.get("edits").is_none();
    match (lone_pair, args.get("oldText"), args.get("newText")) {
        (true, Some(old), Some(new)) => json!({
            "path": args.get("path"),
            "edits": [{ "oldText": old, "newText": new }],
        }),
        _ => args.clone(),
    }
}

#[cfg(test)]
#[path = "pi_tests/tracker.rs"]
mod tests;
