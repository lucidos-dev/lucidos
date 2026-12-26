//! Whether a Claude Code session's progress notes reach the user.
//!
//! An always-thinking model writes its prose before a tool call into a
//! `thinking` block. The block carries text only when the request sets
//! `thinking.display: "updates"`. Claude Code sets it for current models, but
//! nothing at spawn says whether it did: a HIPAA org, the beta switch in a
//! settings file and a provider that rejects the setting all leave the block
//! empty. The agent's own context still holds the text it wrote there.
//!
//! So a session starts on the hidden rule and the stream proves the notes: the
//! parser promotes the session when a `thinking` block carries text
//! (`CcStreamState`). Nothing in the stream proves them hidden, because an
//! empty block is also the model's own reasoning. ADR 0608.
//!
//! A temporary measure: `docs/temporary-measures.md` § "Claude Code's progress
//! notes start hidden".

use crate::llm::anthropic_wire::{thinking_mode, ThinkingMode};
pub use lucidos_core::runtime::NotesVisibility;
use lucidos_core::runtime::{forwards_verbatim, AgentInput};
use lucidos_engine::runtime::SpawnArgs;

/// INVARIANT: The verdict for a session about to spawn on `spawn_model`. Only a model the
/// registry knows to think adaptively without always thinking starts shown: its
/// prose before a tool call is a `text` block, which always shows. An
/// always-thinking model and an unknown one start hidden.
pub fn notes_visibility(spawn_model: Option<&str>) -> NotesVisibility {
    match spawn_model.and_then(thinking_mode) {
        Some(ThinkingMode::OffByDefault | ThinkingMode::OnByDefault) => NotesVisibility::Shown,
        Some(ThinkingMode::AlwaysOn) | None => NotesVisibility::Hidden,
    }
}

/// The notes reminder this spawn owes its first input, if any.
pub(crate) fn owed_notes_reminder(args: &SpawnArgs<'_>) -> NotesReminderDue {
    let mut due = NotesReminderDue::for_spawn(args.resume_session_id, args.model);
    if args.keep_alive {
        due.skip_first_input();
    }
    due
}

/// What the Claude Code driver still owes its agent about whether its notes
/// reach the user. A resumed session on a model that starts hidden owes a
/// reset, because its transcript may hold an earlier promotion. The first note
/// that arrives owes a promotion in its place. Like `SessionContextDue`, it
/// leads the next input that takes a prefix.
#[derive(Debug, Default)]
pub(crate) struct NotesReminderDue {
    owed: Option<&'static str>,
    /// The input that carried the last reminder, until the agent reads it.
    carried: Option<(uuid::Uuid, &'static str)>,
    skip_first_input: bool,
}

impl NotesReminderDue {
    pub fn for_spawn(resume_session_id: Option<&str>, model: Option<&str>) -> Self {
        match (resume_session_id, notes_visibility(model)) {
            (Some(_), NotesVisibility::Hidden) => Self {
                owed: Some(lucidos_engine::runtime::agent_notes::NOTES_HIDDEN_AGAIN_REMINDER),
                ..Self::default()
            },
            _ => Self::default(),
        }
    }

    /// The first input goes verbatim, as a keep-alive nudge must.
    pub fn skip_first_input(&mut self) {
        self.skip_first_input = true;
    }

    /// The first note arrived. A reset owed now is stale, so this replaces it.
    pub fn promoted(&mut self) {
        self.owed = Some(lucidos_engine::runtime::agent_notes::NOTES_NOW_SHOWN_REMINDER);
        self.carried = None;
    }

    /// The agent dropped `input_uuid`. Its reminder is owed again, unless a
    /// newer one is owed already.
    pub fn withdrawn(&mut self, input_uuid: uuid::Uuid) {
        if let Some((uuid, reminder)) = self.carried {
            if uuid == input_uuid {
                self.carried = None;
                self.owed.get_or_insert(reminder);
            }
        }
    }

    /// `input` behind the reminder when one is owed and `input` takes a
    /// prefix. The reminder and `skip_first_input` stay unchanged until
    /// [`Self::delivered`].
    pub fn led(&self, mut input: AgentInput) -> AgentInput {
        if self.skip_first_input || forwards_verbatim(&input.text) {
            return input;
        }
        if let Some(reminder) = self.owed {
            input.text = if input.text.is_empty() {
                reminder.to_string()
            } else {
                format!("{reminder}\n\n{}", input.text)
            };
        }
        input
    }

    /// The agent took `input`, as [`Self::led`] shaped it.
    pub fn delivered(&mut self, input: &AgentInput) {
        if std::mem::take(&mut self.skip_first_input) || forwards_verbatim(&input.text) {
            return;
        }
        if let Some(reminder) = self.owed.take() {
            self.carried = Some((input.uuid, reminder));
        }
    }

    /// [`Self::led`], then [`Self::delivered`]: test shorthand for a driver
    /// that hands the input over immediately.
    #[cfg(test)]
    pub fn lead(&mut self, input: AgentInput) -> AgentInput {
        let input = self.led(input);
        self.delivered(&input);
        input
    }
}

#[cfg(test)]
#[path = "notes_tests.rs"]
mod tests;
