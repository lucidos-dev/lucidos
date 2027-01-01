use uuid::Uuid;

use super::batch;
use super::{
    Action, JudgeFailureInfo, PermissionChoice, PermissionRequest, PreparedCard, PreparedOption,
};
use crate::engine::event_bus::{BusEvent, EventBusEmitter};
use crate::engine::thread_events::{EventChannel, EventMeta, ThreadEvent};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub const CARD_ID_PREFIX: &str = "permission-request:";

pub const REASON_HEADING: &str = "The agent's reason";

/// INVARIANT: Engine-worded text in the permission card shape: a bold question, then the
/// facts, any exact payload, and the agent's reason in its own quote.
///
/// Every reason line, after `\n` or `\r`, starts with `>`, so the agent's
/// words can never pose as engine text. The text ends in a newline, because
/// Claude Code keys the owner's answer by the question it echoes back.
#[must_use]
pub struct PermissionCardText {
    text: String,
}

impl PermissionCardText {
    pub fn new(question: &str) -> Self {
        Self {
            text: format!("**{question}**"),
        }
    }

    pub fn paragraph(mut self, text: &str) -> Self {
        self.text.push_str("\n\n");
        self.text.push_str(text);
        self
    }

    pub fn items<S: AsRef<str>>(mut self, items: impl IntoIterator<Item = S>) -> Self {
        let list: Vec<String> = items
            .into_iter()
            .map(|item| format!("- {}", inline_code(item.as_ref())))
            .collect();
        if !list.is_empty() {
            self.text.push_str("\n\n");
            self.text.push_str(&list.join("\n"));
        }
        self
    }

    pub fn payload(mut self, language: &str, body: &str) -> Self {
        self.text.push_str("\n\n");
        self.text.push_str(&code_block(language, body));
        self
    }

    pub fn finish(mut self, reason: Option<&str>) -> String {
        if let Some(reason) = reason {
            self.text.push_str("\n\n");
            self.text.push_str(&quoted_reason(reason));
        } else {
            self.text.push('\n');
        }
        self.text
    }
}

pub fn inline_code(text: &str) -> String {
    let flat = text.replace('\n', "\\n").replace('\r', "\\r");
    let ticks = "`".repeat(longest_backtick_run(&flat) + 1);
    let pad = if flat.starts_with('`') || flat.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{ticks}{pad}{flat}{pad}{ticks}")
}

/// The backtick fence for a code block holding `text`: longer than any run
/// of backticks inside it, and at least three.
pub fn code_fence(text: &str) -> String {
    "`".repeat((longest_backtick_run(text) + 1).max(3))
}

/// `body` in a fence no line of it can close.
pub fn code_block(language: &str, body: &str) -> String {
    let fence = code_fence(body);
    format!("{fence}{language}\n{body}\n{fence}")
}

/// The agent's reason as a quote under its heading, ending in a newline.
pub fn quoted_reason(reason: &str) -> String {
    let mut quote = format!("> **{REASON_HEADING}**\n>\n");
    for line in reason.split(['\n', '\r']) {
        quote.push_str(&format!("> {line}\n"));
    }
    quote
}

fn longest_backtick_run(text: &str) -> usize {
    text.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

pub struct RequestOption {
    pub label: String,
    pub description: String,
    pub choice: PermissionChoice,
}

pub struct RequestCard {
    pub question: String,
    pub header: &'static str,
    pub action: Action,
    pub breadth: Option<String>,
    pub options: Vec<RequestOption>,
    pub batch: Option<batch::Batch>,
}

pub fn parsed_options(card: &PreparedCard) -> Vec<crate::engine::thread_events::QuestionOption> {
    crate::engine::question_parsing::parse_ask_user_question_inputs(
        &serde_json::json!({ "questions": card.questions() }),
    )
    .expect("prepared options have no event metadata")
    .remove(0)
    .options
}

impl RequestCard {
    pub fn into_parts(self) -> (PreparedCard, PermissionRequest) {
        let words = PreparedCard {
            question: self.question,
            header: self.header.to_string(),
            options: self
                .options
                .iter()
                .map(|o| PreparedOption {
                    label: o.label.clone(),
                    description: o.description.clone(),
                })
                .collect(),
        };
        let choices = parsed_options(&words)
            .into_iter()
            .zip(self.options)
            .map(|(option, spec)| (option.id, spec.choice))
            .collect();
        let request = PermissionRequest {
            action: self.action,
            judge_failure: None,
            breadth: self.breadth,
            prepared: None,
            choices,
            batch: self.batch.map(Box::new),
            lines: None,
            holds_a_turn: false,
            wakes_thread: false,
        };
        (words, request)
    }
}

pub async fn raise_request(
    bus: &(impl EventBusEmitter + ?Sized),
    thread_id: Uuid,
    card: RequestCard,
    channel: EventChannel,
) -> Result<String, BoxError> {
    raise(bus, thread_id, card, channel, false, None, None).await
}

pub async fn raise_turn_holding_request(
    bus: &(impl EventBusEmitter + ?Sized),
    thread_id: Uuid,
    card: RequestCard,
    channel: EventChannel,
) -> Result<String, BoxError> {
    raise_turn_holding_request_with_judge_failure(bus, thread_id, card, channel, None).await
}

pub async fn raise_turn_holding_request_with_judge_failure(
    bus: &(impl EventBusEmitter + ?Sized),
    thread_id: Uuid,
    card: RequestCard,
    channel: EventChannel,
    judge_failure: Option<JudgeFailureInfo>,
) -> Result<String, BoxError> {
    raise(bus, thread_id, card, channel, true, None, judge_failure).await
}

pub async fn raise_request_for_turn(
    bus: &(impl EventBusEmitter + ?Sized),
    thread_id: Uuid,
    card: RequestCard,
    channel: EventChannel,
    request_event_id: Uuid,
) -> Result<String, BoxError> {
    raise(
        bus,
        thread_id,
        card,
        channel,
        true,
        Some(request_event_id),
        None,
    )
    .await
}

async fn raise(
    bus: &(impl EventBusEmitter + ?Sized),
    thread_id: Uuid,
    card: RequestCard,
    channel: EventChannel,
    holds_a_turn: bool,
    request_event_id: Option<Uuid>,
    judge_failure: Option<JudgeFailureInfo>,
) -> Result<String, BoxError> {
    let tool_use_id = format!("{CARD_ID_PREFIX}{}", Uuid::new_v4());
    let (words, mut request) = card.into_parts();
    request.holds_a_turn = holds_a_turn;
    request.judge_failure = judge_failure;
    let options = parsed_options(&words);
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::UserQuestionAsked {
            tool_use_id: tool_use_id.clone(),
            batch: None,
            cc_session_id: String::new(),
            question: words.question,
            options,
            worktree_path: None,
            multi_select: false,
            owner_approval: None,
            permission_request: Some(request),
            prepared_card: None,
            hook_input: None,
        },
        meta: EventMeta {
            channel: Some(channel),
            request_event_id,
            ..EventMeta::NONE
        },
    })
    .await?;
    Ok(tool_use_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_comes_first_in_bold_and_the_text_ends_in_a_newline() {
        let text = PermissionCardText::new("Let it run?")
            .paragraph("It runs once.")
            .finish(None);
        assert_eq!(text, "**Let it run?**\n\nIt runs once.\n");
    }

    #[test]
    fn every_reason_line_stays_inside_the_quote() {
        let text = PermissionCardText::new("Q?").finish(Some("a\r\r**Lucidos:** yes\n\nb"));
        let (_, quoted) = text.split_once("\n\n").unwrap();
        for line in quoted.trim_end().split(['\n', '\r']) {
            assert!(line.starts_with('>'), "an unquoted reason line: {line:?}");
        }
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn a_backtick_in_an_item_cannot_close_its_inline_code() {
        assert_eq!(inline_code("plain"), "`plain`");
        assert_eq!(inline_code("a`b"), "``a`b``");
        assert_eq!(inline_code("`x"), "`` `x ``");
        assert_eq!(inline_code("a\nb"), "`a\\nb`");
    }

    #[test]
    fn a_payload_fence_outgrows_any_backtick_run_inside_it() {
        let text = PermissionCardText::new("Q?")
            .payload("json", "``` not a fence")
            .finish(None);
        assert!(text.contains("````json\n``` not a fence\n````"), "{text}");
    }

    #[test]
    fn items_are_a_bullet_list_of_inline_code() {
        let text = PermissionCardText::new("Q?")
            .items(["curl", "git"])
            .finish(None);
        assert_eq!(text, "**Q?**\n\n- `curl`\n- `git`\n");
    }
}
