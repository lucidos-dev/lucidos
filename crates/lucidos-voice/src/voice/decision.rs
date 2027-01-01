//! What is waiting on the user on one thread, as one thing a caller can settle.
//!
//! Five surfaces resolve to a fixed set of choices: a question card, a
//! *permission request*, and a permission card in each of its three lanes. This module reads them as one
//! [`OpenDecision`] and settles one by a choice id. It lives under `voice/`
//! because the union exists for the talker, and nothing else consumes it.
//!
//! An issued id identifies a choice. The caller must also name it.
//!
//! **A change in review is deliberately absent.** It is the union's fourth
//! shape, and it waits on the Apply surface being rebuilt in
//! `docs/plans/2026-08-30-a-thread-acts-in-its-own-subtree.md`.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

use super::{clip, READ_ALOUD_CHARS};
use crate::engine::open_question::{question_from_open_cards, OpenRequest};
use crate::engine::permission::legacy::{self, LegacyCard, LegacyLane, LegacyPick};
use crate::engine::permission::menu::{normalized_choice, normalized_spoken_choice};
use crate::engine::question_park_sql::open_cards;
type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub const UNKNOWN: &str =
    "I could not check the open cards. Ask the caller to retry. Do not claim success.";
use crate::engine::thread_events::{AnswerKind, MessageOrigin, QuestionOption};
use crate::engine::LucidosEngine;

/// Which surface a decision came from.
///
/// The lane decides where a resolution goes, and it is the first half of every
/// id, so two lanes can never issue the same string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionKind {
    /// A question card. The only shape that also takes the caller's own words.
    Question,
    /// The Lucidos Agent's command guard paused a bash or python call.
    CommandPermission,
    /// The Lucidos Agent paused an MCP server tool call.
    McpPermission,
    /// A coding agent asked before a tool call.
    ///
    /// Reachable during a call only through a destination flip. `api::voice`
    /// refuses to place one on a coding-agent thread (ADR 0165). But a thread
    /// can move to a coding agent while a call is already up. Rare, and not
    /// dead: a caller on that thread still hears the card.
    CodingAgentPermission,
    /// A *permission request* (ADR 0664). The talker reads it back but never
    /// settles it. `awaited` when an agent prepared it, so the agent's question
    /// tool waits on the answer. `words_answer` when the caller's own transcript
    /// settles it, through `permission::words`. Otherwise only a tap does.
    PermissionRequest { awaited: bool, words_answer: bool },
}

impl DecisionKind {
    /// The lane's half of every id it issues.
    const fn tag(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::CommandPermission => "command",
            Self::McpPermission => "mcp",
            Self::CodingAgentPermission => "agent",
            Self::PermissionRequest { .. } => "permission",
        }
    }

    /// Whether a decision of this kind parks the thread's doer.
    ///
    /// Every card an agent is blocked inside does, a permission request the
    /// agent prepared included. One the engine raised itself does not: no agent
    /// waits on it. A *change* in review
    /// would answer false too, and this module deliberately cannot read it. The
    /// match is exhaustive, so adding it has to answer this question.
    pub const fn parks_the_doer(self) -> bool {
        match self {
            Self::Question
            | Self::CommandPermission
            | Self::McpPermission
            | Self::CodingAgentPermission => true,
            Self::PermissionRequest { awaited, .. } => awaited,
        }
    }

    /// The kind a tool-permission card's lane reads as.
    const fn of_lane(lane: LegacyLane) -> Self {
        match lane {
            LegacyLane::Command => Self::CommandPermission,
            LegacyLane::Mcp => Self::McpPermission,
            LegacyLane::CodingAgent => Self::CodingAgentPermission,
        }
    }
}

/// What settling one choice does. Private: nothing outside decides that.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Act {
    /// Answer the question card this choice came from.
    Answer {
        tool_use_id: String,
        answer: AnswerKind,
    },
    /// Answer it with the caller's own words, which only the call holds.
    TheirWords { tool_use_id: String },
    /// Only the independent owner transcript can settle permissions.
    Heard,
}

/// One thing the caller may say back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionChoice {
    /// What the talker hands back to settle the decision. Issued here, and
    /// nowhere else.
    pub id: String,
    /// What the talker reads out.
    pub label: String,
    /// A sentence of detail, where the surface carried one.
    pub description: Option<String>,
    act: Act,
}

/// Something on a thread waiting on the user, with the ways it can be settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenDecision {
    pub(crate) sequence: i64,
    /// The decision's own id. Every choice id below starts with it.
    pub id: String,
    pub kind: DecisionKind,
    /// What is being asked, in the words the surface used.
    pub prompt: String,
    /// Never empty: a decision nothing can settle is not one worth reading out.
    pub choices: Vec<DecisionChoice>,
}

/// What the "they said something else" choice is called.
///
/// A question card is issued one, and picking it sends the caller's own
/// transcript. That mirrors the screen, where the card's options sit beside a
/// prompt textarea the user can type into instead.
const THEIR_WORDS_LABEL: &str = "Something else they said";

const THEIR_WORDS_DETAIL: &str = "Send the caller's exact words for a free-text question. \
                                  On a multi-select card they can name more than one label joined by and.";

impl OpenDecision {
    /// A question card, as the talker meets it.
    ///
    /// **An id names its decision, never that decision's place in the set.**
    /// This one is built from the `tool_use_id`, which is unique and never
    /// reused. So re-reading a live card issues the same id, and a settled
    /// card's id can never land on the card replacing it. Within the card a
    /// choice IS numbered by position, which is safe only because a card's
    /// options are fixed the moment it is asked.
    ///
    /// The question itself is NEVER cut, unlike everything else read aloud. A
    /// truncated question is a different question, and the talker is about to
    /// state it as the one being asked.
    ///
    /// The choices are the card's own options plus one more, for the caller who
    /// said something they do not cover. A free-text question has only that
    /// one, which is right: it is the whole of what the card takes.
    pub fn question(
        tool_use_id: &str,
        question: &str,
        options: &[QuestionOption],
        multi_select: bool,
    ) -> Self {
        let id = format!("{}:{}", DecisionKind::Question.tag(), tool_use_id);
        // Numbered by position within THIS card, not by the option's own id,
        // which the asking agent wrote and could spell with our separator in
        // it. A card's option list is fixed once asked, so the number is stable.
        let mut choices: Vec<DecisionChoice> = options
            .iter()
            .enumerate()
            .map(|(index, option)| DecisionChoice {
                id: format!("{}#opt{}", id, index),
                label: option.label.clone(),
                description: option
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                    .map(|d| clip(d, READ_ALOUD_CHARS)),
                act: Act::Answer {
                    tool_use_id: tool_use_id.to_string(),
                    // A multi-select card is answered one option at a time out
                    // loud, because the tool takes one id. Anything wider goes
                    // through the choice below, in the caller's own words.
                    answer: if multi_select {
                        AnswerKind::MultiSelected {
                            option_ids: vec![option.id.clone()],
                            text: None,
                            image_hashes: vec![],
                        }
                    } else {
                        AnswerKind::Selected {
                            option_id: option.id.clone(),
                        }
                    },
                },
            })
            .collect();
        choices.push(DecisionChoice {
            id: format!("{}#said", id),
            label: THEIR_WORDS_LABEL.to_string(),
            description: Some(THEIR_WORDS_DETAIL.to_string()),
            act: Act::TheirWords {
                tool_use_id: tool_use_id.to_string(),
            },
        });
        Self {
            sequence: 0,
            id,
            kind: DecisionKind::Question,
            prompt: question.trim().to_string(),
            choices,
        }
    }

    /// A *permission request*, as the talker meets it: every option read back,
    /// none of them pickable.
    pub(crate) fn permission_request(
        tool_use_id: &str,
        question: &str,
        options: &[QuestionOption],
        request: OpenRequest,
    ) -> Self {
        let kind = DecisionKind::PermissionRequest {
            awaited: request.awaited,
            words_answer: request.words_answer,
        };
        let id = format!("{}:{}", kind.tag(), tool_use_id);
        let choices = options
            .iter()
            .enumerate()
            .map(|(index, option)| DecisionChoice {
                id: format!("{}#opt{}", id, index),
                label: option.label.clone(),
                description: option
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                    .map(str::to_string),
                act: Act::Heard,
            })
            .collect();
        Self {
            sequence: 0,
            id,
            kind,
            prompt: if request.batch {
                read_batch_aloud(question.trim())
            } else {
                question.trim().to_string()
            },
            choices,
        }
    }

    /// A tool-permission card, with every button the card draws.
    ///
    pub fn tool_permission(card: &LegacyCard) -> Self {
        let kind = DecisionKind::of_lane(card.lane);
        let id = format!("{}:{}", kind.tag(), card.request_id);
        let choices = card
            .options()
            .into_iter()
            .map(|(pick, option)| DecisionChoice {
                id: format!("{}#{}", id, choice_suffix(pick)),
                label: option.label,
                description: option.description,
                act: Act::Heard,
            })
            .collect();
        Self {
            sequence: card.sequence,
            id,
            kind,
            prompt: read_aloud(&card.question),
            choices,
        }
    }

    pub(super) fn names_option(&self, spoken: &str) -> bool {
        let said = self.said(spoken);
        !said.is_empty()
            && self
                .choices
                .iter()
                .any(|choice| normalized_choice(&choice.label) == said)
    }

    /// The caller's words, normalized against this decision's labels.
    fn said(&self, spoken: &str) -> String {
        normalized_spoken_choice(spoken, self.choices.iter().map(|c| c.label.as_str()))
    }

    pub(super) fn supports(&self, id: &str, spoken: &str) -> bool {
        let said = self.said(spoken);
        if said.is_empty() || said.ends_with('?') || self.kind != DecisionKind::Question {
            return false;
        }
        let options = &self.choices[..self.choices.len() - 1];
        if options.is_empty() {
            return self.their_words_choice() == Some(id);
        }
        if matches!(
            options[0].act,
            Act::Answer {
                answer: AnswerKind::MultiSelected { .. },
                ..
            }
        ) {
            let unique = |part: &str| {
                options
                    .iter()
                    .filter(|o| normalized_choice(&o.label) == part)
                    .count()
                    == 1
            };
            let mut valid_splits = 0usize;
            for join in [" and ", " og "] {
                let mut start = 0;
                while let Some(rel) = said[start..].find(join) {
                    let idx = start + rel;
                    let first = &said[..idx];
                    let second = &said[idx + join.len()..];
                    if first != second && unique(first) && unique(second) {
                        valid_splits += 1;
                    }
                    start = idx + 1;
                }
            }
            // An exact label that also names two options has two readings.
            let names_a_label = options.iter().any(|o| normalized_choice(&o.label) == said);
            if valid_splits > 1 || (names_a_label && valid_splits > 0) {
                return false;
            }
            if valid_splits == 1 {
                return self.their_words_choice() == Some(id);
            }
        }
        let binary = |a: &str, b: &str| {
            options.len() == 2
                && [a, b]
                    .iter()
                    .all(|word| options.iter().any(|o| normalized_choice(&o.label) == *word))
        };
        if matches!(said.as_str(), "yes" | "no" | "ja" | "nei")
            && !binary("yes", "no")
            && !binary("ja", "nei")
        {
            return false;
        }
        let ordinal = match said.as_str() {
            "option one" | "the first one" | "alternativ én" | "alternativ en" => Some(1),
            "option two" | "the second one" | "alternativ to" => Some(2),
            "option three" | "the third one" | "alternativ tre" => Some(3),
            _ => said
                .strip_prefix("option ")
                .or_else(|| said.strip_prefix("alternativ "))
                .and_then(|n| n.parse::<usize>().ok()),
        };
        let mut matches = options.iter().enumerate().filter(|(index, option)| {
            normalized_choice(&option.label) == said || ordinal == Some(index + 1)
        });
        let Some((_, choice)) = matches.next() else {
            return false;
        };
        matches.next().is_none() && (choice.id == id || self.their_words_choice() == Some(id))
    }

    /// The id of the choice that sends the caller's own words, when there is
    /// one.
    ///
    /// Only a question card is issued one, so this is also the question of
    /// whether a decision can be settled without interpreting anything. A
    /// permission card answers `None`: Allow and Deny cannot be derived from
    /// "they said something".
    ///
    /// Read by `Call::delegated`, which is the route a talker holding no
    /// answering tool reaches.
    pub fn their_words_choice(&self) -> Option<&str> {
        self.choices
            .iter()
            .find(|choice| matches!(choice.act, Act::TheirWords { .. }))
            .map(|choice| choice.id.as_str())
    }
}

/// What ends a batch prompt that lost text.
pub(super) const BATCH_TEXT_IS_CUT: &str =
    "Some of the text above is cut. The whole text is on the card on their screen. Say so.";

/// A batch as the talker reads it: every item, with each long block and quote cut.
fn read_batch_aloud(question: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut cut = false;
    let mut lines = question.lines().peekable();
    while let Some(line) = lines.next() {
        let bare = line.trim_start();
        let ticks = bare.len() - bare.trim_start_matches('`').len();
        let mut body = Vec::new();
        if ticks >= 3 {
            let fence = &bare[..ticks];
            for inner in lines.by_ref().take_while(|inner| inner.trim() != fence) {
                body.push(inner.trim_start());
            }
        } else if bare.starts_with('>') {
            body.push(bare);
            while let Some(more) = lines.next_if(|next| next.trim_start().starts_with('>')) {
                body.push(more.trim_start());
            }
        } else {
            out.push(line.to_string());
            continue;
        }
        let whole = body.join("\n");
        if whole.chars().count() > READ_ALOUD_CHARS {
            cut = true;
            out.push(clip(&whole, READ_ALOUD_CHARS));
        } else {
            out.push(whole);
        }
    }
    if cut {
        out.push(BATCH_TEXT_IS_CUT.to_string());
    }
    out.join("\n")
}

/// A card's question as the talker reads it. The first line is the card's
/// fixed risk phrase and stays whole. The rest, a command or a tool's
/// arguments, is cut like everything else read aloud.
fn read_aloud(question: &str) -> String {
    match question.split_once('\n') {
        Some((head, rest)) => format!("{}\n{}", head.trim(), clip(rest, READ_ALOUD_CHARS)),
        None => clip(question, READ_ALOUD_CHARS),
    }
}

/// A tool-permission choice's half of its id. Stable, so a talker holding one
/// from the opening block can still use it a minute later.
const fn choice_suffix(pick: LegacyPick) -> &'static str {
    match pick {
        LegacyPick::Once => "allow-once",
        LegacyPick::Session => "allow-thread",
        LegacyPick::Narrow => "always-narrow",
        LegacyPick::Broad => "always-broad",
        LegacyPick::Deny => "deny",
    }
}

/// What one attempt to settle a decision did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// Settled, and the caller's held transcript was not what settled it.
    Settled,
    /// Settled BY the caller's own words, which are now spent. Writing them
    /// down again would put the same sentence in the thread twice.
    SettledWithTheirWords,
    /// This choice sends the caller's own words, and none have arrived yet.
    /// The transcript and the tool call come from two models on one socket, so
    /// a short fast reply really does produce the call first.
    NeedsTheirWords,
    /// Nothing was settled. The string is what the talker is told, in words it
    /// can say out loud.
    Refused(String),
}

/// What the talker is told when nothing is waiting on the id it handed back.
///
/// One note for two cases, because the engine cannot tell them apart and must
/// not guess: an id it never issued, and an id whose card settled first.
pub const NOT_WAITING: &str = "That did not answer anything. Either it was \
                               already settled, or that was not one of the \
                               choices. Tell the caller, and read them what is \
                               still open.";

/// What the talker is told when the card settled between the read and the write.
pub const SETTLED_MEANWHILE: &str = "That settled just before the answer \
                                     reached it, so nothing changed. Tell the \
                                     caller it is already done.";

/// What a call can do about what is waiting on its own thread.
///
/// A seam, for the reason `doer.rs` gives for its own: the call loop stays
/// drivable with no engine behind it, so the tests exercise a whole call with
/// no credential and no socket.
#[async_trait]
pub trait DecisionResolver: Send + Sync {
    /// Settle one decision, by a choice id this resolver issued.
    ///
    /// Bind one complete transcript to the card open when it began.
    async fn resolve(
        &self,
        thread_id: Uuid,
        choice_id: &str,
        spoken: &str,
        sequence: Option<i64>,
        actor: Option<MessageOrigin>,
    ) -> Resolution;

    async fn open(&self, thread_id: Uuid) -> Result<Vec<OpenDecision>, BoxError>;
}

/// The shipping implementation: the engine's own in-process paths.
pub struct ThreadDecisions {
    engine: Arc<LucidosEngine>,
}

impl ThreadDecisions {
    pub fn new(engine: Arc<LucidosEngine>) -> Self {
        Self { engine }
    }
}

#[async_trait]
impl DecisionResolver for ThreadDecisions {
    async fn resolve(
        &self,
        thread_id: Uuid,
        choice_id: &str,
        spoken: &str,
        sequence: Option<i64>,
        actor: Option<MessageOrigin>,
    ) -> Resolution {
        resolve(&self.engine, thread_id, choice_id, spoken, sequence, actor).await
    }

    async fn open(&self, thread_id: Uuid) -> Result<Vec<OpenDecision>, BoxError> {
        open_on(self.engine.pool(), thread_id).await
    }
}

/// Everything waiting on the user on this thread, in lane order: the question
/// card, then the newest card in each tool-permission lane.
///
/// Read every lane from one snapshot. A failed read leaves all lanes unknown.
pub async fn open_on(pool: &sqlx::PgPool, thread_id: Uuid) -> Result<Vec<OpenDecision>, BoxError> {
    let cards = open_cards(pool, thread_id).await?;
    let mut open = Vec::new();
    if let Some(q) = question_from_open_cards(&cards) {
        let mut decision = match q.permission_request {
            Some(request) => {
                OpenDecision::permission_request(&q.tool_use_id, &q.question, &q.options, request)
            }
            None => OpenDecision::question(&q.tool_use_id, &q.question, &q.options, q.multi_select),
        };
        decision.sequence = q.sequence;
        open.push(decision);
    }
    let cards = legacy::cards_from_projection(thread_id, &cards);
    for lane in [
        LegacyLane::Command,
        LegacyLane::Mcp,
        LegacyLane::CodingAgent,
    ] {
        // Newest first, so the first card in a lane is its newest.
        if let Some(card) = cards.iter().find(|card| card.lane == lane) {
            open.push(OpenDecision::tool_permission(card));
        }
    }
    Ok(open)
}

/// Settle one decision, by a choice id the engine issued.
///
/// It re-reads what is open first. An id nobody issued and an id whose card has
/// settled are then refused by the same rule. No held set can go stale behind a
/// card the user answered on screen.
pub async fn resolve(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    choice_id: &str,
    spoken: &str,
    sequence: Option<i64>,
    actor: Option<MessageOrigin>,
) -> Resolution {
    let Ok(open) = open_on(engine.pool(), thread_id).await else {
        return Resolution::Refused(UNKNOWN.into());
    };
    let Some((_, act)) = choice_in(&open, choice_id) else {
        return Resolution::Refused(NOT_WAITING.to_string());
    };

    if matches!(act, Act::Heard) {
        return Resolution::Refused(PERMISSION_REQUEST_HEARD.into());
    }
    let [card] = open.as_slice() else {
        return Resolution::Refused(
            "More than one card is open. Ask the caller to choose on screen.".into(),
        );
    };
    if Some(card.sequence) != sequence {
        return Resolution::Refused(
            "No fresh answer for that card. Ask the caller to repeat.".into(),
        );
    }
    if spoken.is_empty() {
        return Resolution::NeedsTheirWords;
    }
    if !card.supports(choice_id, spoken) {
        return Resolution::Refused("Nothing was settled. Ask the caller to name one option explicitly or answer on screen.".into());
    }
    match act {
        Act::Answer {
            tool_use_id,
            answer,
        } => answered(engine, thread_id, &tool_use_id, answer, actor).await,
        Act::TheirWords { tool_use_id } => {
            let text = spoken.trim();
            // The caller's transcript, word for word. A paraphrase would be a
            // different answer, and the talker may state no fact it was not
            // given (ADR 0149).
            let answer = AnswerKind::FreeText {
                text: text.to_string(),
                image_hashes: vec![],
            };
            match answered(engine, thread_id, &tool_use_id, answer, actor).await {
                Resolution::Settled => Resolution::SettledWithTheirWords,
                other => other,
            }
        }
        Act::Heard => Resolution::Refused(PERMISSION_REQUEST_HEARD.to_string()),
    }
}

/// What the talker is told when it picks an option only the caller's own
/// words settle.
pub const PERMISSION_REQUEST_HEARD: &str = "That did not answer it. Lucidos \
                                            settles this from what the caller \
                                            says themselves. Read them the \
                                            choices and let them say one.";

/// What an id names, among what is open right now.
///
/// `None` is BOTH refusals in one rule: an id the engine never issued is not
/// here, and neither is one whose card has since settled. Split out so a test
/// can state each without an engine behind it.
fn choice_in(open: &[OpenDecision], choice_id: &str) -> Option<(DecisionKind, Act)> {
    open.iter().find_map(|decision| {
        decision
            .choices
            .iter()
            .find(|choice| choice.id == choice_id)
            .map(|choice| (decision.kind, choice.act.clone()))
    })
}

/// Route a question answer through the one path every other channel takes.
async fn answered(
    engine: &Arc<LucidosEngine>,
    thread_id: Uuid,
    tool_use_id: &str,
    answer: AnswerKind,
    actor: Option<MessageOrigin>,
) -> Resolution {
    use crate::engine::agent_question::{answer_pending_question, AnswerResult};
    match answer_pending_question(engine, thread_id, tool_use_id.to_string(), answer, actor).await {
        AnswerResult::Resumed => Resolution::Settled,
        AnswerResult::Conflict(why) => {
            log_legacy!("[Voice] A spoken answer did not land: {}", why);
            Resolution::Refused(SETTLED_MEANWHILE.to_string())
        }
    }
}

#[cfg(test)]
#[path = "decision_tests.rs"]
mod tests;
