use serde::Deserialize;

use crate::engine::thread_events::{OptionDomainEvent, QuestionOption};

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedQuestion {
    pub question: String,
    pub header: Option<String>,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
}

pub fn synth_question_id(outer: &str, index: usize) -> String {
    format!("{outer}#q{index}")
}

pub fn parse_ask_user_question_inputs(
    input: &serde_json::Value,
) -> Result<Vec<ParsedQuestion>, String> {
    let Some(arr) = input.get("questions").and_then(|q| q.as_array()) else {
        return Ok(Vec::new());
    };
    arr.iter().map(parse_one_question).collect()
}

/// INVARIANT: The question text for one entry, trimmed. Reads ONLY the `question` field —
/// the `header` chip-label is supplementary, never a substitute. Returns
/// `None` when `question` is absent or whitespace-only, so
/// `walk_question_batch` rejects the batch up front and bounces it back to the
/// model to re-ask. The tool schema marks `question` `required`, but
/// tool-call schemas are advisory (the model can still omit it — that was the
/// "(no question text)" bug), so the engine is the actual gate.
pub fn question_text(q: &serde_json::Value) -> Option<String> {
    non_blank_field(q, "question")
}

fn non_blank_field(q: &serde_json::Value, field: &str) -> Option<String> {
    q.get(field)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_one_question(q: &serde_json::Value) -> Result<ParsedQuestion, String> {
    let question = question_text(q).unwrap_or_default();
    let options = q
        .get("options")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, opt)| {
            let prefixed =
                strip_quiet_label_prefix(opt.get("label").and_then(|v| v.as_str()).unwrap_or("?"));
            let quiet =
                prefixed.quiet || opt.get("quiet").and_then(|v| v.as_bool()).unwrap_or(false);
            let non_empty = |field: &str| {
                opt.get(field)
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| s.to_string())
            };
            let emits = opt
                .get("emits")
                .filter(|value| !value.is_null())
                .map(OptionDomainEvent::deserialize)
                .transpose()
                .map_err(|error| format!("Invalid emits on option {}: {error}", i + 1))?;
            Ok(lift_widget_embed(QuestionOption {
                id: format!("opt-{}", i),
                label: prefixed.label,
                description: non_empty("description"),
                preview: non_empty("preview"),
                widget: None,
                quiet,
                quiet_reply: prefixed.reply.or_else(|| non_empty("quiet_reply")),
                emits,
            }))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let multi_select = q
        .get("multiSelect")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Ok(ParsedQuestion {
        question,
        header: non_blank_field(q, "header"),
        options,
        multi_select,
    })
}

/// INVARIANT: The label prefix that marks a *quiet option* when a native
/// question tool refuses extra fields beyond label, description and preview.
/// The mark rides in the label as `[quiet: <reply>]`, carrying the required
/// *quiet reply*. Bare `[quiet]` is still parsed as quiet with `reply: None`
/// so `check_quiet_options` can refuse it cleanly. Chat and MCP question tools
/// take `quiet` and `quiet_reply` fields instead.
pub const QUIET_LABEL_PREFIX: &str = "[quiet]";

const QUIET_REPLY_PREFIX: &str = "[quiet:";

pub struct QuietLabel {
    pub label: String,
    pub quiet: bool,
    pub reply: Option<String>,
}

pub fn strip_quiet_label_prefix(label: &str) -> QuietLabel {
    let trimmed = label.trim_start();
    let marked = |rest: &str, reply: Option<&str>| QuietLabel {
        label: rest.trim_start().to_string(),
        quiet: true,
        reply: reply
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(String::from),
    };
    if let Some(rest) = trimmed.strip_prefix(QUIET_LABEL_PREFIX) {
        return marked(rest, None);
    }
    if let Some((reply, rest)) = trimmed
        .strip_prefix(QUIET_REPLY_PREFIX)
        .and_then(|after| after.split_once(']'))
    {
        return marked(rest, Some(reply));
    }
    QuietLabel {
        label: label.to_string(),
        quiet: false,
        reply: None,
    }
}

fn lift_widget_embed(
    mut option: crate::engine::thread_events::QuestionOption,
) -> crate::engine::thread_events::QuestionOption {
    use crate::engine::widget_embed::{scan, without_embeds};
    let in_description = option.description.as_deref().map(scan).unwrap_or_default();
    let in_preview = option.preview.as_deref().map(scan).unwrap_or_default();
    let (field, matches) = match (in_description.len(), in_preview.len()) {
        (1, 0) => (&mut option.description, in_description),
        (0, 1) => (&mut option.preview, in_preview),
        _ => return option,
    };
    let Ok(embed) = matches[0].embed.clone() else {
        return option;
    };
    *field = field
        .as_deref()
        .and_then(|text| without_embeds(text, &matches));
    option.widget = Some(embed);
    option
}

pub fn option_embed_problem(
    option: &crate::engine::thread_events::QuestionOption,
) -> Option<String> {
    use crate::engine::widget_embed::scan;
    let left: Vec<_> = [&option.description, &option.preview]
        .into_iter()
        .flatten()
        .flat_map(|text| scan(text))
        .collect();
    if let Some(reason) = left.iter().find_map(|m| m.embed.as_ref().err()) {
        return Some(format!("its widget embed is broken: {reason}"));
    }
    let count = left.len() + usize::from(option.widget.is_some());
    (count > 1).then(|| format!("it holds {count} widget embeds; an option draws one"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholder() -> ParsedQuestion {
        ParsedQuestion {
            question: String::new(),
            header: None,
            options: Vec::new(),
            multi_select: false,
        }
    }

    #[test]
    fn question_option_emits_round_trips_through_the_parser() {
        let emits = serde_json::json!({
            "event_type": "RepositoryDecisionRecorded",
            "payload": {"decision": "approve"},
            "ref_event_id": uuid::Uuid::nil(),
            "digest": "presented-revision",
        });
        let input = serde_json::json!({
            "questions": [{
                "question": "Approve this revision?",
                "options": [{"label": "Approve", "emits": emits}],
            }],
        });
        let parsed = parse_ask_user_question_inputs(&input).unwrap();
        assert_eq!(
            serde_json::to_value(&parsed[0].options[0]).unwrap()["emits"],
            emits
        );
    }

    #[test]
    fn quiet_comes_from_the_field_or_the_label_prefix_which_is_stripped() {
        let input = serde_json::json!({
            "questions": [{
                "question": "Draft a follow-up?",
                "options": [
                    { "label": "Draft it" },
                    { "label": "Leave it", "quiet": true },
                    { "label": format!("{QUIET_LABEL_PREFIX} Not now") },
                ],
            }],
        });
        let options = &parse_ask_user_question_inputs(&input).unwrap()[0].options;
        let shape: Vec<(&str, bool)> = options
            .iter()
            .map(|o| (o.label.as_str(), o.quiet))
            .collect();
        assert_eq!(
            shape,
            [("Draft it", false), ("Leave it", true), ("Not now", true)]
        );
    }

    #[test]
    fn quiet_reply_comes_from_the_field_or_the_label_prefix() {
        let input = serde_json::json!({
            "questions": [{
                "question": "Which currency?",
                "options": [
                    { "label": "Other" },
                    { "label": "USD", "quiet": true, "quiet_reply": "USD it is." },
                    { "label": "[quiet: All set.] EUR" },
                    { "label": "[quiet:] GBP" },
                    { "label": "[quiet: no end NOK" },
                    { "label": "[quiet] SEK", "quiet_reply": "  " },
                ],
            }],
        });
        let options = &parse_ask_user_question_inputs(&input).unwrap()[0].options;
        let shape: Vec<(&str, bool, Option<&str>)> = options
            .iter()
            .map(|o| (o.label.as_str(), o.quiet, o.quiet_reply.as_deref()))
            .collect();
        assert_eq!(
            shape,
            [
                ("Other", false, None),
                ("USD", true, Some("USD it is.")),
                ("EUR", true, Some("All set.")),
                ("GBP", true, None),
                ("[quiet: no end NOK", false, None),
                ("SEK", true, None),
            ]
        );
    }

    #[test]
    fn parse_extracts_question_and_options() {
        let input = serde_json::json!({
            "questions": [{
                "question": "Should I use Postgres or SQLite?",
                "options": [
                    { "label": "Postgres", "description": "Production-grade" },
                    { "label": "SQLite" },
                ],
            }],
        });
        let parsed = parse_ask_user_question_inputs(&input).unwrap();
        assert_eq!(parsed.len(), 1);
        let q = &parsed[0];
        assert_eq!(q.question, "Should I use Postgres or SQLite?");
        assert_eq!(q.options.len(), 2);
        assert_eq!(q.options[0].id, "opt-0");
        assert_eq!(q.options[0].label, "Postgres");
        assert_eq!(
            q.options[0].description.as_deref(),
            Some("Production-grade")
        );
        assert_eq!(q.options[1].id, "opt-1");
        assert_eq!(q.options[1].label, "SQLite");
        assert!(
            q.options[1].description.is_none(),
            "missing description must round-trip as None, not empty string"
        );
        assert!(!q.multi_select, "absence of multiSelect defaults to false");
    }

    #[test]
    fn parse_keeps_an_option_preview_and_drops_a_blank_one() {
        let input = serde_json::json!({
            "questions": [{
                "question": "Which one should I build?",
                "options": [
                    { "label": "D", "preview": "![D](artifacts/variant-d.png)" },
                    { "label": "C", "preview": "  \n" },
                    { "label": "B" },
                ],
            }],
        });
        let options = &parse_ask_user_question_inputs(&input).unwrap()[0].options;
        assert_eq!(
            options[0].preview.as_deref(),
            Some("![D](artifacts/variant-d.png)")
        );
        assert!(
            options[1].preview.is_none(),
            "a blank preview is no preview"
        );
        assert!(options[2].preview.is_none());
    }

    #[test]
    fn parse_returns_empty_for_missing_questions_array() {
        let parsed = parse_ask_user_question_inputs(&serde_json::json!({})).unwrap();
        assert!(
            parsed.is_empty(),
            "missing questions array yields no parsed questions"
        );
    }

    #[test]
    fn parse_keeps_question_text_and_header_separate() {
        let input = serde_json::json!({
            "questions": [{
                "question": "Which approach?",
                "header": "Approach",
                "options": [{"label": "A"}, {"label": "B"}],
            }],
        });
        let parsed = parse_ask_user_question_inputs(&input).unwrap();
        assert_eq!(parsed[0].question, "Which approach?");
        assert_eq!(parsed[0].header.as_deref(), Some("Approach"));
    }

    #[test]
    fn parse_yields_empty_question_when_question_absent_even_with_header() {
        let input = serde_json::json!({
            "questions": [{
                "header": "Esc-during-confirm",
                "options": [{"label": "A"}, {"label": "B"}],
            }],
        });
        let parsed = parse_ask_user_question_inputs(&input).unwrap();
        assert_eq!(parsed.len(), 1);
        assert!(
            parsed[0].question.is_empty(),
            "header must not be salvaged into the question text"
        );
    }

    #[test]
    fn parse_treats_whitespace_only_question_as_empty() {
        let input = serde_json::json!({
            "questions": [{
                "question": "   ",
                "header": "Next step",
                "options": [{"label": "A"}, {"label": "B"}],
            }],
        });
        let parsed = parse_ask_user_question_inputs(&input).unwrap();
        assert!(
            parsed[0].question.is_empty(),
            "whitespace-only question is treated as absent (not salvaged from header)"
        );
    }

    #[test]
    fn parse_yields_empty_question_when_question_absent() {
        let input = serde_json::json!({"questions": [{"options": []}]});
        let parsed = parse_ask_user_question_inputs(&input).unwrap();
        assert_eq!(parsed, vec![placeholder()]);
        assert!(parsed[0].question.is_empty());
    }

    #[test]
    fn parse_filters_empty_descriptions() {
        let input = serde_json::json!({
            "questions": [{
                "question": "Pick one",
                "options": [{ "label": "A", "description": "" }],
            }],
        });
        let parsed = parse_ask_user_question_inputs(&input).unwrap();
        assert!(
            parsed[0].options[0].description.is_none(),
            "empty description string must be normalized to None"
        );
    }

    #[test]
    fn parse_extracts_multi_select() {
        let input_true = serde_json::json!({
            "questions": [{
                "question": "Pick many:",
                "multiSelect": true,
                "options": [{"label": "A"}, {"label": "B"}],
            }],
        });
        assert!(
            parse_ask_user_question_inputs(&input_true).unwrap()[0].multi_select,
            "multiSelect:true should round-trip"
        );

        let input_false = serde_json::json!({
            "questions": [{"question": "?", "multiSelect": false, "options": []}],
        });
        assert!(!parse_ask_user_question_inputs(&input_false).unwrap()[0].multi_select);

        let input_missing = serde_json::json!({
            "questions": [{"question": "?", "options": []}],
        });
        assert!(
            !parse_ask_user_question_inputs(&input_missing).unwrap()[0].multi_select,
            "missing multiSelect defaults to false"
        );
    }

    #[test]
    fn parse_extracts_all_questions_in_order() {
        let input = serde_json::json!({
            "questions": [
                {
                    "question": "Where should it live?",
                    "multiSelect": false,
                    "options": [
                        {"label": "New page"},
                        {"label": "Existing page"},
                    ],
                },
                {
                    "question": "Pick filters",
                    "multiSelect": true,
                    "options": [
                        {"label": "Date"},
                        {"label": "Product"},
                    ],
                },
                {
                    "question": "Commit strategy?",
                    "options": [{"label": "Squash"}],
                },
            ],
        });
        let parsed = parse_ask_user_question_inputs(&input).unwrap();
        assert_eq!(parsed.len(), 3, "all three questions must parse");
        assert_eq!(parsed[0].question, "Where should it live?");
        assert!(!parsed[0].multi_select);
        assert_eq!(parsed[0].options.len(), 2);
        assert_eq!(parsed[0].options[0].id, "opt-0");
        assert_eq!(parsed[0].options[0].label, "New page");

        assert_eq!(parsed[1].question, "Pick filters");
        assert!(
            parsed[1].multi_select,
            "second question's multiSelect must be honored independently"
        );
        assert_eq!(parsed[1].options.len(), 2);
        assert_eq!(parsed[1].options[0].id, "opt-0");
        assert_eq!(parsed[1].options[1].id, "opt-1");

        assert_eq!(parsed[2].question, "Commit strategy?");
        assert!(
            !parsed[2].multi_select,
            "absent multiSelect on third defaults to false"
        );
        assert_eq!(parsed[2].options.len(), 1);
    }
}
