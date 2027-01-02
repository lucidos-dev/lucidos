use serde_json::Value;

use super::legacy::{LegacyCard, LegacyLane, LegacyPick};
use super::{code_block, escaped_line, inline_code, quoted_reason};
use crate::engine::thread_events::{AllowScope, JUDGE_FAILURE_NOTICE_TITLE};

/// What one batch item shows: a sentence, then the exact text it approves, then the
/// agent's reason.
pub(super) struct ItemText {
    lead: String,
    payload: String,
    reason: String,
}

impl From<String> for ItemText {
    fn from(lead: String) -> Self {
        Self::with_payload(lead, String::new())
    }
}

/// INVARIANT: Only `\n` ends a line here, so every line gets the item's indent. A line
/// without it would leave the item, and could pose as engine text.
fn lines_ending_in_newline(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

impl ItemText {
    pub(super) fn with_payload(lead: String, payload: String) -> Self {
        Self {
            lead,
            payload: lines_ending_in_newline(&payload),
            reason: String::new(),
        }
    }

    /// The markdown list item at `position`, counted from one.
    pub(super) fn listed(&self, position: usize) -> String {
        let marker = format!("{position}. ");
        let mut text = self.lead.clone();
        if !self.payload.trim().is_empty() {
            text.push('\n');
            text.push_str(&code_block("", &self.payload));
        }
        if !self.reason.is_empty() {
            text.push_str("\n\n");
            text.push_str(&quoted_reason(&self.reason));
        }
        let indent = format!("\n{}", " ".repeat(marker.len()));
        format!("{marker}{}", text.replace('\n', &indent))
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

/// Everything a tool-permission card shows, read from its request event. The open-card
/// projection keeps no tool input, so it cannot list every changed file.
pub(super) fn tool_card_text(
    title: &str,
    option_label: &str,
    pick: LegacyPick,
    card: &LegacyCard,
    request: &Value,
) -> ItemText {
    let mut sentences = vec![format!(
        "**{title}**: answer the permission card with **{option_label}**."
    )];
    if let Some(failure) = request
        .get("judge_failure")
        .map(|failure| text(failure, "reason"))
        .filter(|reason| !reason.is_empty())
    {
        sentences.push(format!(
            "{JUDGE_FAILURE_NOTICE_TITLE}: {}",
            escaped_line(failure)
        ));
    }
    if let Some(note) = card.offer.withheld_note() {
        sentences.push(escaped_line(&note));
    }
    let (asks, payload, reason) = match card.lane {
        LegacyLane::Command => (
            escaped_line(text(request, "summary")),
            text(request, "command").to_string(),
            String::new(),
        ),
        LegacyLane::Mcp => {
            let arguments = text(request, "arguments_summary");
            let server = match text(request, "server_name") {
                "" => text(request, "server_id"),
                name => name,
            };
            (
                format!(
                    "It wants to use {} from {}.",
                    inline_code(&card.tool_name),
                    escaped_line(server)
                ),
                if arguments == "{}" { "" } else { arguments }.to_string(),
                String::new(),
            )
        }
        LegacyLane::CodingAgent => coding_agent_ask(&card.tool_name, request),
    };
    if !asks.is_empty() {
        sentences.push(asks);
    }
    if pick == LegacyPick::Session {
        if let Some(pattern) = card.offer.pattern(AllowScope::Session) {
            sentences.push(format!(
                "That allows {} for the rest of that thread.",
                inline_code(pattern)
            ));
        }
    }
    ItemText {
        reason: lines_ending_in_newline(&reason),
        ..ItemText::with_payload(sentences.join(" "), payload)
    }
}

fn coding_agent_ask(tool_name: &str, request: &Value) -> (String, String, String) {
    let input = request.get("input").unwrap_or(&Value::Null);
    let command = text(input, "command");
    match tool_name {
        "file_change" => {
            let files = changed_files(input);
            let asks = match files.len() {
                0 => "It wants to change files.".to_string(),
                1 => "It wants to change this file.".to_string(),
                n => format!("It wants to change these {n} files."),
            };
            (asks, files.join("\n"), text(input, "reason").to_string())
        }
        "command_execution" => (
            if command.is_empty() {
                "It wants to run a command.".to_string()
            } else {
                String::new()
            },
            command.to_string(),
            text(input, "reason").to_string(),
        ),
        "Bash" if !command.is_empty() => (
            String::new(),
            command.to_string(),
            text(input, "description").to_string(),
        ),
        _ => {
            let target = text(request, "summary")
                .split_once(' ')
                .map_or("", |(_, target)| target);
            (
                format!("It wants to use {}.", inline_code(tool_name)),
                target.to_string(),
                String::new(),
            )
        }
    }
}

/// One line per changed file, or none when any entry cannot be read, as on the card.
fn changed_files(input: &Value) -> Vec<String> {
    let Some(changes) = input.get("changes").and_then(Value::as_array) else {
        return Vec::new();
    };
    changes
        .iter()
        .map(|change| {
            let path = change
                .get("path")?
                .as_str()
                .filter(|path| !path.is_empty())?;
            let kind = change.get("kind").unwrap_or(&Value::Null);
            let verb = match kind.as_str().unwrap_or_else(|| text(kind, "type")) {
                "add" => "create",
                "delete" => "delete",
                _ => "change",
            };
            Some(format!("{verb} {path}"))
        })
        .collect::<Option<_>>()
        .unwrap_or_default()
}
