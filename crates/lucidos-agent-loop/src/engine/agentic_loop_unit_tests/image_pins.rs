mod image_pin_tests {
    use super::super::{
        holds_explicitly_requested_image, push_explicit_image_pin, MAX_PINNED_EXPLICIT_IMAGES,
    };
    use crate::engine::ports::tools::EXPLICIT_IMAGE_RESULT_TEXT;
    use crate::llm::{ContentBlock, Message, MessageContent};

    fn tool_result(content: &str) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: "t1".to_string(),
            content: content.to_string(),
        }
    }

    fn image_block() -> ContentBlock {
        ContentBlock::Image {
            source_type: "base64".to_string(),
            media_type: "image/png".to_string(),
            data: "abc".to_string(),
        }
    }

    #[test]
    fn recognises_an_explicitly_requested_image() {
        let blocks = vec![
            tool_result(EXPLICIT_IMAGE_RESULT_TEXT),
            image_block(),
            ContentBlock::Text {
                text: "Results above.".to_string(),
            },
        ];
        assert!(holds_explicitly_requested_image(&blocks));
    }

    #[test]
    fn does_not_recognise_an_ambient_capture() {
        let blocks = vec![tool_result("Habit Tracker\nStreak: 4 days"), image_block()];
        assert!(!holds_explicitly_requested_image(&blocks));
    }

    #[test]
    fn does_not_recognise_a_plain_tool_result() {
        let blocks = vec![tool_result("files: a, b, c")];
        assert!(!holds_explicitly_requested_image(&blocks));
    }

    fn round_with_images(count: usize) -> Message {
        let mut blocks = vec![tool_result("x")];
        blocks.extend(std::iter::repeat_with(image_block).take(count));
        Message {
            role: "user".to_string(),
            content: MessageContent::Blocks(blocks),
        }
    }

    #[test]
    fn pins_are_capped_and_release_oldest_first() {
        let messages: Vec<Message> = (0..(MAX_PINNED_EXPLICIT_IMAGES + 3))
            .map(|_| round_with_images(1))
            .collect();
        let mut pins = Vec::new();
        for idx in 0..messages.len() {
            push_explicit_image_pin(&mut pins, idx, &messages);
        }

        assert_eq!(
            pins.len(),
            MAX_PINNED_EXPLICIT_IMAGES,
            "pinned explicit images must stay bounded no matter how long the turn runs"
        );
        let expected: Vec<usize> = (3..(MAX_PINNED_EXPLICIT_IMAGES + 3)).collect();
        assert_eq!(
            pins, expected,
            "the most recent pins must survive; the oldest are released"
        );
    }

    #[test]
    fn pins_below_the_cap_are_all_kept() {
        let messages: Vec<Message> = (0..3).map(|_| round_with_images(1)).collect();
        let mut pins = Vec::new();
        for idx in 0..3 {
            push_explicit_image_pin(&mut pins, idx, &messages);
        }
        assert_eq!(pins, vec![0, 1, 2]);
    }

    #[test]
    fn the_budget_counts_images_not_rounds() {
        let messages = vec![
            round_with_images(3),
            round_with_images(4),
            round_with_images(MAX_PINNED_EXPLICIT_IMAGES - 4),
        ];
        let mut pins = Vec::new();
        for idx in 0..messages.len() {
            push_explicit_image_pin(&mut pins, idx, &messages);
        }
        assert_eq!(
            pins,
            vec![1, 2],
            "the oldest round goes once images exceed the cap"
        );
    }

    #[test]
    fn the_newest_pin_stays_even_over_budget() {
        let messages = vec![
            round_with_images(1),
            round_with_images(MAX_PINNED_EXPLICIT_IMAGES + 1),
        ];
        let mut pins = Vec::new();
        for idx in 0..messages.len() {
            push_explicit_image_pin(&mut pins, idx, &messages);
        }
        assert_eq!(pins, vec![1]);
    }
}
