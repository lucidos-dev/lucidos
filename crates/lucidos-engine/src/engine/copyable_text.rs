/// Full guidance for the Lucidos Agent and app worktrees.
pub const COPYABLE_TEXT: &str = "COPYABLE TEXT: Wrap text the user will copy or paste elsewhere \
    in `<copy>...</copy>`: suggested messages, drafted replies, prompts, commands, URLs, keys, \
    IDs, and instructions for another session. On a question card, put it in the card's \
    `question` text, not in option labels, descriptions, or previews: only `question` renders \
    copy buttons. The UI adds a copy button, so never substitute blockquotes or fenced code \
    blocks. Never wrap your own explanations, headings, or code blocks that already have one.";

pub const COPYABLE_TEXT_COMPACT: &str = "COPYABLE TEXT: Wrap text the user will paste in \
    `<copy>...</copy>` in your reply or the card's `question`, not fenced code.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_copyable_text_keeps_the_reply_and_card_contract() {
        for required in ["<copy>...</copy>", "reply", "`question`", "not fenced code"] {
            assert!(
                COPYABLE_TEXT_COMPACT.contains(required),
                "missing {required}"
            );
        }
        assert!(COPYABLE_TEXT_COMPACT.len() <= 160);
    }

    #[test]
    fn copyable_text_covers_suggested_messages_and_forbids_substitutes() {
        for required in [
            "COPYABLE TEXT:",
            "<copy>...</copy>",
            "question card",
            "card's `question` text",
            "not in option labels, descriptions, or previews",
            "suggested messages",
            "drafted replies",
            "commands",
            "URLs",
            "blockquotes or fenced code blocks",
        ] {
            assert!(COPYABLE_TEXT.contains(required), "missing {required}");
        }
    }
}
