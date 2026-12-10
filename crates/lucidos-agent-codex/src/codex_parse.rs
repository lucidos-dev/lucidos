use crate::engine::thread_events::{ProviderError, TurnEndFacts, TurnEndStatus};
use crate::runtime::agent_runtime::{AgentEvent, ToolCallStatus};

#[derive(Debug, Clone, PartialEq)]
pub(super) enum CodexLine {
    ThreadStarted {
        thread_id: String,
    },
    TurnStarted,
    TurnCompleted {
        input_tokens: u64,
        cached_input_tokens: u64,
        cache_write_input_tokens: u64,
        output_tokens: u64,
    },
    TurnFailed {
        message: String,
        provider_error: Option<ProviderError>,
    },
    /// INVARIANT: Top-level `error` event. May be transient ("Reconnecting… 1/5") —
    /// the tracker records it but only the driver decides whether it ends
    /// the turn (it does only when the process dies without a terminal).
    StreamError {
        message: String,
        provider_error: Option<ProviderError>,
    },
    Item {
        phase: ItemPhase,
        id: String,
        kind: ItemKind,
    },
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ItemPhase {
    Started,
    Updated,
    Completed,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum ItemKind {
    AgentMessage {
        text: String,
    },
    Reasoning {
        text: String,
    },
    CommandExecution {
        command: String,
        aggregated_output: String,
        exit_code: Option<i64>,
        status: String,
    },
    FileChange {
        changes: serde_json::Value,
        status: String,
    },
    McpToolCall {
        server: String,
        tool: String,
        arguments: serde_json::Value,
        result: serde_json::Value,
        error: Option<String>,
        status: String,
    },
    WebSearch {
        query: String,
    },
    TodoList {
        items: serde_json::Value,
    },
    Error {
        message: String,
    },
    Unknown {
        item_type: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CodexInput {
    pub(super) uncached: u32,
    pub(super) read: u32,
    pub(super) written: u32,
}

impl CodexInput {
    pub(super) fn of_total(total: u32, read: u32, written: u32) -> Self {
        let read = read.min(total);
        let written = written.min(total - read);
        Self {
            uncached: total - read - written,
            read,
            written,
        }
    }

    pub(super) fn total(self) -> u32 {
        self.uncached + self.read + self.written
    }
}

fn str_field(v: &serde_json::Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string()
}

pub(super) fn parse_codex_line(line: &str) -> CodexLine {
    let line = line.trim();
    if line.is_empty() {
        return CodexLine::Other;
    }
    let val: serde_json::Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => return CodexLine::Other,
    };
    let event_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match event_type {
        "thread.started" => CodexLine::ThreadStarted {
            thread_id: str_field(&val, "thread_id"),
        },
        "turn.started" => CodexLine::TurnStarted,
        "turn.completed" => {
            let usage = val.get("usage").cloned().unwrap_or(serde_json::Value::Null);
            let u64_field = |key: &str| usage.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
            CodexLine::TurnCompleted {
                input_tokens: u64_field("input_tokens"),
                cached_input_tokens: u64_field("cached_input_tokens"),
                cache_write_input_tokens: u64_field("cache_write_input_tokens"),
                output_tokens: u64_field("output_tokens"),
            }
        }
        "turn.failed" => CodexLine::TurnFailed {
            message: val
                .get("error")
                .map(|e| str_field(e, "message"))
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "turn failed".to_string()),
            provider_error: val
                .get("error")
                .and_then(crate::codex_error::from_codex_error),
        },
        "error" => CodexLine::StreamError {
            message: str_field(&val, "message"),
            provider_error: crate::codex_error::from_codex_error(&val),
        },
        "item.started" | "item.updated" | "item.completed" => {
            let phase = match event_type {
                "item.started" => ItemPhase::Started,
                "item.updated" => ItemPhase::Updated,
                _ => ItemPhase::Completed,
            };
            let Some(item) = val.get("item") else {
                return CodexLine::Other;
            };
            let id = str_field(item, "id");
            let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let kind = match item_type {
                "agent_message" => ItemKind::AgentMessage {
                    text: str_field(item, "text"),
                },
                "reasoning" => ItemKind::Reasoning {
                    text: str_field(item, "text"),
                },
                "command_execution" => ItemKind::CommandExecution {
                    command: str_field(item, "command"),
                    aggregated_output: str_field(item, "aggregated_output"),
                    exit_code: item.get("exit_code").and_then(|v| v.as_i64()),
                    status: str_field(item, "status"),
                },
                "file_change" => ItemKind::FileChange {
                    changes: item
                        .get("changes")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                    status: str_field(item, "status"),
                },
                "mcp_tool_call" => ItemKind::McpToolCall {
                    server: str_field(item, "server"),
                    tool: str_field(item, "tool"),
                    arguments: item
                        .get("arguments")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                    result: item
                        .get("result")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                    error: item.get("error").and_then(|v| v.as_str()).map(String::from),
                    status: str_field(item, "status"),
                },
                "web_search" => ItemKind::WebSearch {
                    query: str_field(item, "query"),
                },
                "todo_list" => ItemKind::TodoList {
                    items: item
                        .get("items")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                },
                "error" => ItemKind::Error {
                    message: str_field(item, "message"),
                },
                other => ItemKind::Unknown {
                    item_type: other.to_string(),
                },
            };
            CodexLine::Item { phase, id, kind }
        }
        _ => CodexLine::Other,
    }
}

pub(super) fn tool_status(status: &str) -> ToolCallStatus {
    ToolCallStatus::from_is_error(matches!(status, "failed" | "declined"))
}

pub(super) fn command_result_output(
    mut output: String,
    exit_code: Option<i64>,
    status: &str,
) -> String {
    if status == "declined" {
        return if output.is_empty() {
            "Permission refused".into()
        } else {
            format!("Permission refused\n\n{output}")
        };
    }
    // INVARIANT: A killed or abandoned command may not report an exit code.
    // Never synthesize a successful exit for an unknown status.
    if output.is_empty() {
        return match exit_code {
            Some(code) => format!("exit_code: {code}"),
            None => "exit_code: unknown".into(),
        };
    }
    if let Some(code) = exit_code.filter(|&code| code != 0 && status == "failed") {
        use std::fmt::Write;
        write!(output, "\n\nexit_code: {code}").expect("writing to String cannot fail");
    }
    output
}

#[derive(Debug, Default)]
pub(super) struct TurnTracker {
    pub session_id: Option<String>,
    init_emitted: bool,
    /// INVARIANT: Assistant text accumulated this turn — becomes `Result.text` so the
    /// engine's empty-result (stale-resume) detection sees what streamed.
    agent_texts: Vec<String>,
    last_todo_items: Option<serde_json::Value>,
    pub last_error: Option<String>,
    pub last_provider_error: Option<ProviderError>,
    pub turn_terminal_seen: bool,
    /// INVARIANT: Tool-use ids emitted without a matching result yet. Codex abandons
    /// in-flight items when a turn fails or is interrupted (openai/codex
    /// #14691) — the engine's `tools_in_flight` counter would then stay
    /// positive and permanently disarm its hang watchdog. Drained into
    /// synthetic closing `ToolResult`s at every turn boundary.
    open_tool_ids: Vec<String>,
    turn_effort: Option<String>,
}

impl TurnTracker {
    pub fn new(session_id: Option<String>) -> Self {
        Self {
            session_id,
            ..Self::default()
        }
    }

    pub fn begin_turn(&mut self, effort: Option<String>) {
        self.turn_effort = effort;
        self.agent_texts.clear();
        self.last_error = None;
        self.last_provider_error = None;
        self.turn_terminal_seen = false;
        self.open_tool_ids.clear();
    }

    pub fn turn_text(&self) -> String {
        self.agent_texts.join("\n\n")
    }

    /// INVARIANT: Close every tool call still in flight with an error `ToolResult`.
    /// Called at each turn boundary (clean terminal, synthesized failure,
    /// interrupt) so the engine's paired tool counter re-arms its watchdog.
    pub fn close_open_tools(&mut self) -> Vec<AgentEvent> {
        std::mem::take(&mut self.open_tool_ids)
            .into_iter()
            .map(|id| AgentEvent::ToolResult {
                output: "(abandoned — turn ended before the tool finished)".to_string(),
                status: ToolCallStatus::Error,
                id,
                parent_tool_use_id: None,
            })
            .collect()
    }

    pub fn map_line(&mut self, line: CodexLine, turn_duration_ms: u64) -> Vec<AgentEvent> {
        match line {
            CodexLine::ThreadStarted { thread_id } => {
                self.session_id = Some(thread_id.clone());
                if self.init_emitted {
                    return Vec::new();
                }
                self.init_emitted = true;
                vec![AgentEvent::Init {
                    session_id: thread_id,
                    model: None,
                    slash_commands: Vec::new(),
                    skills: Vec::new(),
                    mcp_servers: None,
                    agent_version: None,
                    can_steer: false,
                }]
            }
            CodexLine::TurnStarted => Vec::new(),
            CodexLine::TurnCompleted {
                input_tokens,
                cached_input_tokens,
                cache_write_input_tokens,
                output_tokens,
            } => {
                self.turn_terminal_seen = true;
                let clamp = |v: u64| crate::llm::clamp_provider_token_count(v, "Codex");
                let input = CodexInput::of_total(
                    clamp(input_tokens),
                    clamp(cached_input_tokens),
                    clamp(cache_write_input_tokens),
                );
                let mut events = self.close_open_tools();
                if input.total() > 0 || output_tokens > 0 {
                    events.push(AgentEvent::Usage {
                        model: None,
                        input_tokens: input.uncached,
                        output_tokens: clamp(output_tokens),
                        cache_read_tokens: input.read,
                        cache_creation_tokens: input.written,
                        cache_creation_1h_tokens: None,
                        parent_tool_use_id: None,
                        api_call_id: None,
                        duration_ms: None,
                        reasoning_effort: self.turn_effort.clone(),
                        reported_cost_micro_usd: None,
                        context_window: None,
                    });
                }
                events.push(AgentEvent::Result {
                    text: self.turn_text(),
                    duration_ms: turn_duration_ms,
                    error: None,
                    provider_error: None,
                    turn_end: Some(TurnEndFacts::of_status(TurnEndStatus::Completed)),
                });
                events
            }
            CodexLine::TurnFailed {
                message,
                provider_error,
            } => {
                self.turn_terminal_seen = true;
                let mut events = self.close_open_tools();
                events.push(AgentEvent::Result {
                    text: self.turn_text(),
                    duration_ms: turn_duration_ms,
                    error: Some(message),
                    provider_error: provider_error.or_else(|| self.last_provider_error.take()),
                    turn_end: Some(TurnEndFacts::of_status(TurnEndStatus::Failed)),
                });
                events
            }
            CodexLine::StreamError {
                message,
                provider_error,
            } => {
                // INVARIANT: Possibly transient (reconnects) — record, don't terminate.
                // The driver promotes it to a failed Result only when the
                // process exits without a turn terminal.
                self.last_error = Some(message);
                self.last_provider_error = provider_error;
                Vec::new()
            }
            CodexLine::Item { phase, id, kind } => self.map_item(phase, id, kind),
            CodexLine::Other => Vec::new(),
        }
    }

    fn map_item(&mut self, phase: ItemPhase, id: String, kind: ItemKind) -> Vec<AgentEvent> {
        match kind {
            ItemKind::AgentMessage { text } => {
                if phase != ItemPhase::Completed || text.is_empty() {
                    return Vec::new();
                }
                self.agent_texts.push(text.clone());
                vec![AgentEvent::Message {
                    role: "assistant".to_string(),
                    text,
                    opens_block: true,
                }]
            }
            ItemKind::Reasoning { text } => {
                if phase != ItemPhase::Completed || text.is_empty() {
                    return Vec::new();
                }
                vec![AgentEvent::Thought { text }]
            }
            ItemKind::CommandExecution {
                command,
                aggregated_output,
                exit_code,
                status,
            } => match phase {
                ItemPhase::Started => {
                    self.open_tool_ids.push(id.clone());
                    vec![AgentEvent::ToolUse {
                        name: "command_execution".to_string(),
                        input: serde_json::json!({ "command": command }),
                        id,
                        parent_tool_use_id: None,
                        api_call_id: None,
                    }]
                }
                ItemPhase::Updated => Vec::new(),
                ItemPhase::Completed => {
                    self.open_tool_ids.retain(|open| open != &id);
                    vec![AgentEvent::ToolResult {
                        output: command_result_output(aggregated_output, exit_code, &status),
                        status: tool_status(&status),
                        id,
                        parent_tool_use_id: None,
                    }]
                }
            },
            ItemKind::FileChange { changes, status } => {
                if phase != ItemPhase::Completed {
                    return Vec::new();
                }
                vec![
                    AgentEvent::ToolUse {
                        name: "file_change".to_string(),
                        input: serde_json::json!({ "changes": changes }),
                        id: id.clone(),
                        parent_tool_use_id: None,
                        api_call_id: None,
                    },
                    AgentEvent::ToolResult {
                        output: status.clone(),
                        status: tool_status(&status),
                        id,
                        parent_tool_use_id: None,
                    },
                ]
            }
            ItemKind::McpToolCall {
                server,
                tool,
                arguments,
                result,
                error,
                status,
            } => {
                let name = format!("mcp__{}__{}", server, tool);
                match phase {
                    ItemPhase::Started => {
                        self.open_tool_ids.push(id.clone());
                        vec![AgentEvent::ToolUse {
                            name,
                            input: arguments,
                            id,
                            parent_tool_use_id: None,
                            api_call_id: None,
                        }]
                    }
                    ItemPhase::Updated => Vec::new(),
                    ItemPhase::Completed => {
                        self.open_tool_ids.retain(|open| open != &id);
                        vec![AgentEvent::ToolResult {
                            output: error.unwrap_or_else(|| result.to_string()),
                            status: tool_status(&status),
                            id,
                            parent_tool_use_id: None,
                        }]
                    }
                }
            }
            ItemKind::WebSearch { query } => {
                if phase != ItemPhase::Completed {
                    return Vec::new();
                }
                vec![
                    AgentEvent::ToolUse {
                        name: "web_search".to_string(),
                        input: serde_json::json!({ "query": query }),
                        id: id.clone(),
                        parent_tool_use_id: None,
                        api_call_id: None,
                    },
                    AgentEvent::ToolResult {
                        output: String::new(),
                        status: ToolCallStatus::Success,
                        id,
                        parent_tool_use_id: None,
                    },
                ]
            }
            ItemKind::TodoList { items } => {
                if self.last_todo_items.as_ref() == Some(&items) {
                    return Vec::new();
                }
                self.last_todo_items = Some(items.clone());
                vec![
                    AgentEvent::ToolUse {
                        name: "todo_list".to_string(),
                        input: serde_json::json!({ "items": items }),
                        id: id.clone(),
                        parent_tool_use_id: None,
                        api_call_id: None,
                    },
                    AgentEvent::ToolResult {
                        output: String::new(),
                        status: ToolCallStatus::Success,
                        id,
                        parent_tool_use_id: None,
                    },
                ]
            }
            ItemKind::Error { message } => {
                self.last_error = Some(message);
                self.last_provider_error = None;
                Vec::new()
            }
            ItemKind::Unknown { item_type } => {
                crate::log_legacy!("[Codex] Unrecognized item type: {}", item_type);
                Vec::new()
            }
        }
    }
}
