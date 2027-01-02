use super::collect_dismissed_event_ids;
use crate::core::EventRow;
use crate::engine::thread_events::{annotate_tool_result, ToolResultOutcome};
use serde::Deserialize;

pub const RESUME_VERBATIM_TOOL_TAIL: usize = 3;

pub fn synthesize_tool_use_id(tool_called_event_id: &uuid::Uuid) -> String {
    format!("evt-{}", tool_called_event_id.simple())
}

pub fn with_event_address(content: String, event_id: Option<&uuid::Uuid>) -> String {
    match event_id {
        Some(id) => format!("{content}\n[{}]", synthesize_tool_use_id(id)),
        None => content,
    }
}

pub fn parse_event_address(raw: &str) -> Option<uuid::Uuid> {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix("evt-").unwrap_or(trimmed);
    uuid::Uuid::parse_str(stripped).ok()
}

pub fn tool_called_event_id_of(result_payload: &serde_json::Value) -> Option<uuid::Uuid> {
    result_payload
        .get("tool_called_event_id")
        .and_then(|v| v.as_str())
        .and_then(|s| uuid::Uuid::parse_str(s).ok())
}

/// INVARIANT: One reconstructed `(ToolCalled, ToolResult)` pair, with the originating
/// `ToolCalled` event id preserved so the caller can deduplicate the
/// stringified `[tools: ...]` summary on the same assistant turn.
///
/// `result.is_none()` marks a synthetic stub for an orphan `ToolCalled` —
/// the originating call has no matching `ToolResult` event in the stream
/// (engine crash mid-tool, projection race, etc.). The builder still emits
/// both messages so every assistant `tool_use` block has a paired user
/// `tool_result` block on the wire — the alternative (silently dropping the
/// pair) yields a Claude API 400.
pub struct ResumeToolPair {
    pub tool_called_event_id: uuid::Uuid,
    pub tool_name: String,
    pub args: serde_json::Value,
    pub result: Option<String>,
    outcome: Option<ToolResultOutcome>,
    summary: Option<String>,
    legacy_success: bool,
}

impl ResumeToolPair {
    pub fn succeeded(&self) -> bool {
        self.outcome
            .map_or(self.legacy_success, ToolResultOutcome::is_success)
    }
}

pub(crate) use crate::llm::validate::ORPHAN_TOOL_RESULT_STUB;

/// INVARIANT: Walk events chronologically, pairing every `ToolCalled` with its matching
/// `ToolResult` and surfacing any leftover `ToolCalled` as an orphan
/// (`result == None`). Each call reserves a slot in chronological position
/// so the downstream N-window logic sees the same ordering whether a slot
/// is paired or orphaned. Never silently drops — see
/// [`crate::llm::validate::validate_tool_use_pairing`] for why.
pub fn collect_tool_pairs_chronological(events: &[EventRow]) -> Vec<ResumeToolPair> {
    let mut slots: Vec<ResumeToolPair> = Vec::new();
    let mut pending: Vec<(usize, String)> = Vec::new();

    for event in events {
        match event.event_type.as_str() {
            "ToolCalled" => {
                let tool_name = event
                    .payload
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let args = event
                    .payload
                    .get("args")
                    .cloned()
                    .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
                let slot_idx = slots.len();
                slots.push(ResumeToolPair {
                    tool_called_event_id: event.id,
                    tool_name: tool_name.clone(),
                    args,
                    result: None,
                    outcome: None,
                    summary: None,
                    legacy_success: false,
                });
                pending.push((slot_idx, tool_name));
            }
            "ToolResult" => {
                let result_name = event
                    .payload
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let idx = match tool_called_event_id_of(&event.payload) {
                    // INVARIANT: A parallel run answers in completion order, so only the
                    // id pairs it. An id whose call is not pending pairs
                    // nothing: guessing would hand it to another call.
                    Some(call_id) => pending
                        .iter()
                        .position(|(slot_idx, _)| slots[*slot_idx].tool_called_event_id == call_id),
                    None => pending
                        .iter()
                        .rposition(|(_, n)| n == result_name)
                        .or_else(|| pending.len().checked_sub(1)),
                };
                if let Some(i) = idx {
                    let (slot_idx, _) = pending.remove(i);
                    let result = event
                        .payload
                        .get("result")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if let Some(slot) = slots.get_mut(slot_idx) {
                        slot.result = Some(result);
                        slot.outcome = event
                            .payload
                            .get("outcome")
                            .and_then(|value| ToolResultOutcome::deserialize(value).ok());
                        slot.summary = event.payload["summary"].as_str().map(str::to_string);
                        slot.legacy_success = event.payload["success"].as_bool().unwrap_or(true);
                    }
                }
            }
            _ => {}
        }
    }

    slots
}

pub fn find_orphan_tool_called_ids(events: &[EventRow]) -> Vec<(uuid::Uuid, String)> {
    collect_tool_pairs_chronological(events)
        .into_iter()
        .filter(|p| p.result.is_none())
        .map(|p| (p.tool_called_event_id, p.tool_name))
        .collect()
}

pub fn build_resume_tool_blocks_with_skip_ids(
    events: &[EventRow],
    n: usize,
    loaded_knowhow_ids: &std::collections::HashSet<String>,
) -> (Vec<crate::llm::Message>, std::collections::HashSet<String>) {
    let pairs = collect_tool_pairs_chronological(events);
    let dismissed = collect_dismissed_event_ids(events);
    let pairs: Vec<ResumeToolPair> = pairs
        .into_iter()
        .filter(|p| !dismissed.contains(&p.tool_called_event_id.to_string()))
        .collect();
    if pairs.is_empty() {
        return (Vec::new(), std::collections::HashSet::new());
    }
    let tail = &pairs[pairs.len().saturating_sub(n)..];

    let mut messages: Vec<crate::llm::Message> = Vec::with_capacity(tail.len() * 2);
    let mut skip_ids: std::collections::HashSet<String> =
        std::collections::HashSet::with_capacity(tail.len());
    for p in tail {
        skip_ids.insert(p.tool_called_event_id.to_string());
        let id = synthesize_tool_use_id(&p.tool_called_event_id);
        messages.push(crate::llm::Message {
            role: "assistant".to_string(),
            content: crate::llm::MessageContent::Blocks(vec![crate::llm::ContentBlock::ToolUse {
                id: id.clone(),
                name: p.tool_name.clone(),
                input: p.args.clone(),
                // INVARIANT: Synthesized from the persisted ToolCalled event; the original
                // Gemini 3 thought signature is not stored in the event payload,
                // so we omit it here. The model only enforces signatures within
                // the active turn (newest user message → now), so older history
                // pairs don't need them.
                thought_signature: None,
            }]),
        });
        // INVARIANT: Orphans (`result: None`) emit a synthetic stub so every assistant
        // tool_use block has its paired user tool_result on the wire.
        // Anthropic 400s otherwise — see thread b101c3d7 repro.
        let content = match &p.result {
            None => ORPHAN_TOOL_RESULT_STUB.to_string(),
            Some(result) => {
                let body = knowhow_body_stub(p, result, loaded_knowhow_ids);
                annotate_tool_result(
                    p.outcome.unwrap_or(ToolResultOutcome::Success),
                    p.summary.as_deref(),
                    body.as_deref().unwrap_or(result),
                )
            }
        };
        messages.push(crate::llm::Message {
            role: "user".to_string(),
            content: crate::llm::MessageContent::Blocks(vec![
                crate::llm::ContentBlock::ToolResult {
                    tool_use_id: id,
                    // INVARIANT: The trailer the live turn appends, on the rebuilt pair
                    // too. Without it the panel cannot see a resumed result.
                    // The model could then neither keep one open nor watch one
                    // expire, on any round after the first.
                    content: with_event_address(content, Some(&p.tool_called_event_id)),
                },
            ]),
        });
    }
    (messages, skip_ids)
}

fn knowhow_body_stub(
    pair: &ResumeToolPair,
    result: &str,
    loaded_knowhow_ids: &std::collections::HashSet<String>,
) -> Option<String> {
    if pair.tool_name != crate::llm::tool_names::LOAD_KNOWHOW
        || !pair.succeeded()
        || crate::core::pref_domain::is_knowhow_not_found_body(result)
    {
        return None;
    }
    let doc_id = pair.args.get("id").and_then(|v| v.as_str())?;
    Some(if loaded_knowhow_ids.contains(doc_id) {
        format!(
            "Loaded. The body of `{doc_id}` is in the [LOADED KNOWHOW] section of this turn's user message."
        )
    } else {
        format!(
            "Unloaded. `{doc_id}` left the [LOADED KNOWHOW] section. Call load_knowhow again if you need it."
        )
    })
}
