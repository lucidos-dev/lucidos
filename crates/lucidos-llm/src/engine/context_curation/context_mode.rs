use std::collections::{HashMap, HashSet};

use uuid::Uuid;

use crate::engine::context_guidance::rendered_context_mode_prompt_at;
pub use crate::engine::context_guidance::SweepSchedule;

pub const MEMORY_SECTION: &str = "Long-term Memory";

pub const HISTORY_SECTION: &str = "Conversation History";

pub const TODO_TOOL_REFUSAL: &str =
    "Refused: there is no todo tool while self-curated context mode is on. Your \
     list lives under a [TODO] heading inside your [WORKING UNDERSTANDING] \
     block. Write the whole list there, in the same reply as your next tool \
     call. It reaches the same prompt bar the user watches.";

use lucidos_events::llm::tool_capabilities::ToolCapabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMode {
    Off,
    On,
}

impl ContextMode {
    pub fn from_capabilities(caps: &ToolCapabilities) -> Self {
        if caps.context_mode {
            ContextMode::On
        } else {
            ContextMode::Off
        }
    }

    pub fn is_on(self) -> bool {
        self == ContextMode::On
    }
}

pub fn event_address(handle: Uuid) -> String {
    crate::core::store::synthesize_tool_use_id(&handle)
}

pub const PART_SEPARATOR: &str = "\n\n";

pub struct CuratedTurn {
    pub mode: ContextMode,
    pub schedule: SweepSchedule,
    pub document: super::working_understanding::WorkingUnderstanding,
    /// INVARIANT: The thread's checklist as this turn found it. It renders inside the
    /// document's block, so the loop needs the snapshot it starts from.
    pub todo: Vec<crate::engine::thread_events::TodoItem>,
    /// INVARIANT: The *todo notes* beside that list, carried through untouched.
    ///
    /// No schema offers the field any more, so only a legacy row holds one.
    /// Re-emitting the list without it would erase what the agent wrote, which
    /// is the rule the settle path already follows.
    pub todo_notes: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sweep {
    pub removed: Vec<String>,
    pub index_map: Vec<usize>,
    pub messages_dropped: usize,
}

impl Sweep {
    pub fn remap(&self, index: usize) -> usize {
        self.index_map.get(index).copied().unwrap_or(index)
    }
}

pub fn sweep_expired_pairs(
    messages: &mut Vec<crate::llm::Message>,
    first_seen: &HashMap<String, usize>,
    round: usize,
    schedule: SweepSchedule,
) -> Sweep {
    use crate::llm::{ContentBlock, MessageContent};

    let mut sweep = Sweep::default();
    if !schedule.is_sweep_round(round) {
        return sweep;
    }

    let mut doomed: HashSet<String> = HashSet::new();
    for message in messages.iter() {
        let MessageContent::Blocks(blocks) = &message.content else {
            continue;
        };
        for block in blocks {
            let ContentBlock::ToolResult {
                tool_use_id,
                content,
            } = block
            else {
                continue;
            };
            let Some(address) = crate::engine::context::address_trailer(content) else {
                continue;
            };
            let arrived = first_seen.get(address).copied().unwrap_or(round);
            if schedule.is_past_expiry(arrived, round) {
                doomed.insert(tool_use_id.clone());
                sweep.removed.push(address.to_string());
            }
        }
    }
    if doomed.is_empty() {
        return sweep;
    }

    let mut hollowed: HashSet<usize> = HashSet::new();
    for (index, message) in messages.iter_mut().enumerate() {
        let user = message.role == "user";
        let MessageContent::Blocks(blocks) = &mut message.content else {
            continue;
        };
        let before = blocks.len();
        let orphaned_images = blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolResult { .. }))
            && blocks.iter().all(|b| match b {
                ContentBlock::ToolResult { tool_use_id, .. } => doomed.contains(tool_use_id),
                _ => true,
            });
        blocks.retain(|block| match block {
            ContentBlock::ToolUse { id, .. } => !doomed.contains(id),
            ContentBlock::ToolResult { tool_use_id, .. } => !doomed.contains(tool_use_id),
            ContentBlock::Image { .. } => !orphaned_images,
            _ => true,
        });
        let text_only = blocks.iter().all(|b| {
            matches!(
                b,
                ContentBlock::Text { .. } | ContentBlock::EngineTail { .. }
            )
        });
        if user && blocks.len() < before && text_only {
            hollowed.insert(index);
        }
    }

    sweep.index_map = vec![0; messages.len()];
    let mut kept: Vec<crate::llm::Message> = Vec::with_capacity(messages.len());
    for (old, message) in std::mem::take(messages).into_iter().enumerate() {
        let empty = matches!(&message.content, MessageContent::Blocks(blocks) if blocks.is_empty());
        if empty || hollowed.contains(&old) {
            sweep.messages_dropped += 1;
            sweep.index_map[old] = kept.len().saturating_sub(1);
            continue;
        }
        sweep.index_map[old] = kept.len();
        kept.push(message);
    }
    *messages = kept;
    sweep
}

pub fn system_prompt_section(mode: ContextMode, schedule: SweepSchedule) -> String {
    if !mode.is_on() {
        return String::new();
    }
    format!("\n\n{}", rendered_context_mode_prompt_at(schedule))
}
