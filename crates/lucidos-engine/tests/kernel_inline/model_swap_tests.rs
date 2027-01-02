pub use super::*;

mod tests {
    use super::*;

    fn swap() -> ModelSwap {
        ModelSwap {
            requested: IntelligenceRung::new("claude-fable-5-2", "low"),
            served: "claude-opus-5-5".to_string(),
            served_effort: Some("medium".to_string()),
        }
    }

    #[test]
    fn the_message_names_the_swap_the_rungs_and_both_commands() {
        let text = model_swap_reentry_text(
            &swap(),
            &[
                IntelligenceRung::new("claude-opus-5-5", "high"),
                IntelligenceRung::new("claude-sonnet-5-5", "high"),
            ],
        );
        assert!(
            text.contains("swapped claude-fable-5-2 for claude-opus-5-5"),
            "{text}"
        );
        assert!(text.contains("runs claude-opus-5-5 at medium"), "{text}");
        assert!(
            text.contains("`claude-opus-5-5=high`, `claude-sonnet-5-5=high`"),
            "{text}"
        );
        assert!(
            text.contains("lucidos successor start --narrative .lucidos/handoff.md"),
            "{text}"
        );
        assert!(
            text.contains(
                "lucidos intelligence-ladder remove-model claude-fable-5-2 --surface claude-code"
            ),
            "{text}"
        );
    }

    #[test]
    fn with_no_other_model_on_the_ladder_the_rung_question_is_skipped() {
        let text = model_swap_reentry_text(&swap(), &[]);
        assert!(text.contains("Skip the rung question"), "{text}");
        assert!(!text.contains("successor start"), "{text}");
        assert!(text.contains("remove-model claude-fable-5-2"), "{text}");
    }
}
