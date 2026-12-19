use crate::llm::provider::ToolDefinition;
use crate::llm::{ContentBlock, Message, MessageContent};

pub fn estimate_tokens_from_chars(chars: usize) -> usize {
    chars.saturating_mul(2) / 5
}

pub const RESPONSE_TOKEN_RESERVE: usize = 8_000;

pub fn agent_context_char_budget(context_window: usize) -> usize {
    let usable_tokens = context_window.saturating_sub(RESPONSE_TOKEN_RESERVE);
    usable_tokens.saturating_mul(3) / 2
}

pub fn agent_context_char_budget_for(model: &str, context_window: usize) -> usize {
    match crate::llm::model_registry::unified_output_limit(model) {
        Some(reserve) => context_window.saturating_sub(reserve).saturating_mul(3) / 2,
        None => agent_context_char_budget(context_window),
    }
}

pub const TOOL_DEF_OVERHEAD_CHARS: usize = 100;

pub fn tool_definitions_chars(tools: &[ToolDefinition]) -> usize {
    tools
        .iter()
        .map(|t| {
            t.name.len()
                + t.description.len()
                + t.parameters.to_string().len()
                + TOOL_DEF_OVERHEAD_CHARS
        })
        .sum()
}

pub const IMAGE_BUDGET_TOKEN_ESTIMATE: usize = 1_600;

pub fn estimate_message_chars(message: &Message) -> usize {
    match &message.content {
        MessageContent::Text(s) => s.len(),
        MessageContent::Blocks(blocks) => blocks
            .iter()
            .map(|b| match b {
                ContentBlock::Text { text }
                | ContentBlock::EngineTail { text }
                | ContentBlock::MemoryView { text }
                | ContentBlock::StableContext { text } => text.len(),
                ContentBlock::ToolUse {
                    id, name, input, ..
                } => id.len() + name.len() + input.to_string().len(),
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                } => tool_use_id.len() + content.len(),
                ContentBlock::Image { .. } => IMAGE_BUDGET_TOKEN_ESTIMATE * 3 / 2,
            })
            .sum(),
    }
}

pub fn request_chars(system_prompt: &str, messages: &[Message], tools: &[ToolDefinition]) -> usize {
    system_prompt.chars().count()
        + messages.iter().map(estimate_message_chars).sum::<usize>()
        + tool_definitions_chars(tools)
}

pub fn truncate_head_tail(content: &str, max_chars: usize) -> String {
    if content.len() <= max_chars {
        return content.to_string();
    }
    let chars: Vec<char> = content.chars().collect();
    if chars.len() <= max_chars {
        return content.to_string();
    }
    let total = chars.len();
    let head_len = max_chars * 3 / 4;
    let tail_len = max_chars / 4;
    let head: String = chars[..head_len].iter().collect();
    let tail: String = chars[total - tail_len..].iter().collect();
    let omitted = total - head_len - tail_len;
    format!(
        "{}\n\n... ({} chars omitted) ...\n\n{}",
        head, omitted, tail
    )
}
