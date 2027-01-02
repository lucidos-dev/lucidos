mod tool_result_split_tests {
    use super::super::{
        build_tool_result_blocks, cap_answer_images, cap_external_images, holds_answer_images,
        holds_explicitly_requested_image, holds_external_images, load_attached_images,
        parse_app_capture_marker, split_tool_result, strip_app_capture_marker, take_answer_images,
        ToolOutput, ToolResultSource, MAX_PINNED_EXPLICIT_IMAGES,
    };
    use crate::core::store::synthesize_tool_use_id;
    use crate::engine::ports::tools::{parse_image_content_marker, EXPLICIT_IMAGE_RESULT_TEXT};
    use crate::engine::ports::tools::{ExternalContent, ExternalPart};
    use crate::engine::thread_events::ToolResultOutcome;
    use crate::engine::types::ChatImage;
    use crate::llm::ContentBlock;

    const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

    fn event_id() -> uuid::Uuid {
        uuid::Uuid::parse_str("090b688b-f0dd-4fed-9047-0ad54d76b2a4").unwrap()
    }

    fn out(tool_use_id: &str, text: String) -> ToolOutput {
        ToolOutput {
            tool_use_id: tool_use_id.to_string(),
            outcome: ToolResultOutcome::Success,
            summary: None,
            text,
            event_id: Some(event_id()),
            answer_images: Vec::new(),
            source: ToolResultSource::Internal,
        }
    }

    fn tool_result_contents(blocks: &[ContentBlock]) -> Vec<&str> {
        blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::ToolResult { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect()
    }

    fn image_content_sentinel() -> String {
        format!("[IMAGE_CONTENT:image/png]\n{}", PNG_1X1)
    }

    fn app_capture_sentinel() -> String {
        format!("[APP_CAPTURE:{}]\nDOM snapshot:\n<html>hi</html>", PNG_1X1)
    }

    fn images_in(blocks: &[ContentBlock]) -> usize {
        blocks
            .iter()
            .filter(|b| matches!(b, ContentBlock::Image { .. }))
            .count()
    }

    #[test]
    fn explicit_image_sentinel_survives_to_the_model() {
        let split = split_tool_result(&image_content_sentinel());

        let parsed = parse_image_content_marker(&split.llm_text);
        assert!(
            parsed.is_some(),
            "the model-facing text must still parse as an image sentinel, got: {}",
            split.llm_text
        );
        let (media_type, b64) = parsed.unwrap();
        assert_eq!(media_type, "image/png");
        assert_eq!(b64, PNG_1X1, "the bytes must reach the model unmodified");
    }

    #[test]
    fn explicit_image_bytes_never_reach_the_event() {
        let split = split_tool_result(&image_content_sentinel());

        assert!(
            !split.event_text().contains(PNG_1X1),
            "base64 must not be persisted, got: {}",
            split.event_text()
        );
        assert!(
            split
                .event_text()
                .contains("omitted, not embedded in event"),
            "the event text must be the stub, got: {}",
            split.event_text()
        );
        assert!(split.images.is_empty());
    }

    #[test]
    fn app_capture_reaches_the_model_but_its_bytes_do_not_reach_the_event() {
        let split = split_tool_result(&app_capture_sentinel());

        let parsed = parse_app_capture_marker(&split.llm_text);
        assert!(
            parsed.is_some(),
            "the model-facing text must still parse as a capture sentinel"
        );
        assert_eq!(parsed.unwrap().0, PNG_1X1);

        assert!(
            !split.event_text().contains(PNG_1X1),
            "screenshot base64 must not be persisted, got: {}",
            split.event_text()
        );
        assert!(
            split.event_text().contains("<html>hi</html>"),
            "the DOM text is the part worth persisting, got: {}",
            split.event_text()
        );
    }

    #[test]
    fn app_capture_stub_names_the_media_type_and_size() {
        let stub = strip_app_capture_marker(&app_capture_sentinel()).expect("must match");

        assert!(stub.starts_with("[screenshot image/png, "), "got: {}", stub);
        assert!(
            stub.contains("omitted, not embedded in event]"),
            "got: {}",
            stub
        );
        assert!(
            stub.ends_with("DOM snapshot:\n<html>hi</html>"),
            "got: {}",
            stub
        );
    }

    #[test]
    fn app_capture_stub_returns_none_for_non_matching_input() {
        assert!(strip_app_capture_marker("plain tool result").is_none());
        assert!(strip_app_capture_marker("[APP_CAPTURE:abc no bracket").is_none());
    }

    #[test]
    fn generated_image_moves_its_bytes_into_the_event_images_array() {
        let split = split_tool_result(&format!("[GENERATED_IMAGE:{}]\nDone.", PNG_1X1));

        assert_eq!(split.images, vec![PNG_1X1.to_string()]);
        assert_eq!(split.llm_text, "Done.");
        assert_eq!(split.event_text(), "Done.");
    }

    #[test]
    fn malformed_generated_image_marker_passes_through() {
        let raw = "[GENERATED_IMAGE:abc no terminator";
        let split = split_tool_result(raw);

        assert_eq!(split.llm_text, raw);
        assert_eq!(split.event_text(), raw);
        assert!(split.images.is_empty());
    }

    #[test]
    fn plain_result_passes_through_on_both_sides() {
        let split = split_tool_result("total 4\ndrwxr-xr-x  2 u  staff");

        assert_eq!(split.llm_text, split.event_text());
        assert_eq!(split.llm_text, "total 4\ndrwxr-xr-x  2 u  staff");
        assert!(split.images.is_empty());
    }

    #[test]
    fn the_question_tool_s_answer_images_come_off_its_result() {
        let raw = format!(
            "[ANSWER_IMAGES:{},{}]\n{{\"Q\":\"A\"}}",
            "a".repeat(64),
            "b".repeat(64)
        );
        let (text, hashes) =
            take_answer_images(crate::llm::tool_names::ASK_USER_QUESTION, raw.clone());
        assert_eq!(hashes, vec!["a".repeat(64), "b".repeat(64)]);
        assert_eq!(text, "{\"Q\":\"A\"}");
    }

    #[test]
    fn another_tool_s_lookalike_marker_is_left_alone() {
        let raw = format!("[ANSWER_IMAGES:{}]\noutput", "a".repeat(64));
        let (text, hashes) = take_answer_images("run_bash", raw.clone());
        assert!(hashes.is_empty());
        assert_eq!(text, raw);
    }

    #[test]
    fn tool_output_images_follow_the_results() {
        let with_image = ToolOutput {
            answer_images: vec![crate::engine::types::ChatImage {
                base64: PNG_1X1.to_string(),
                mime_type: "image/png".to_string(),
            }],
            ..out("call_1", "{\"Q\":\"A\"}".to_string())
        };
        let blocks = build_tool_result_blocks(
            &[with_image, out("call_2", "plain".to_string())],
            "Results.",
        );

        assert_eq!(images_in(&blocks), 1);
        let first_image = blocks
            .iter()
            .position(|b| matches!(b, ContentBlock::Image { .. }))
            .unwrap();
        let last_result = blocks
            .iter()
            .rposition(|b| matches!(b, ContentBlock::ToolResult { .. }))
            .unwrap();
        assert!(
            first_image > last_result,
            "images must come after every result"
        );
    }

    #[test]
    fn attached_answer_omits_corrupt_image_and_keeps_good_image() {
        use base64::Engine as _;
        let tmp = tempfile::tempdir().unwrap();
        let png = base64::engine::general_purpose::STANDARD
            .decode(PNG_1X1)
            .unwrap();
        let corrupt = crate::core::blobs::write_blob_for_test(tmp.path(), &png[..24]).unwrap();
        let good = crate::core::blobs::write_blob_for_test(tmp.path(), &png).unwrap();
        let loaded = load_attached_images(tmp.path(), &[corrupt.hash, good.hash]);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].base64, PNG_1X1);
    }

    #[test]
    fn an_answer_s_images_pin_their_message() {
        let with_image = ToolOutput {
            answer_images: vec![crate::engine::types::ChatImage {
                base64: PNG_1X1.to_string(),
                mime_type: "image/png".to_string(),
            }],
            ..out("call_1", "{\"Q\":\"A\"}".to_string())
        };

        assert!(holds_answer_images(&[
            out("call_2", "plain".to_string()),
            with_image
        ]));
        assert!(!holds_answer_images(&[out("call_2", "plain".to_string())]));
    }

    #[test]
    fn redaction_reaches_both_the_model_and_the_event() {
        let mut split = split_tool_result("[PLUGIN_INSTALL_CONFIRM]{\"overwrites\":[]}");
        split.redact("Waiting for the user to confirm.".to_string());

        assert_eq!(split.llm_text, "Waiting for the user to confirm.");
        assert_eq!(split.event_text(), "Waiting for the user to confirm.");
    }

    #[test]
    fn explicit_image_output_builds_a_vision_block() {
        let split = split_tool_result(&image_content_sentinel());
        let blocks = build_tool_result_blocks(&[out("call_1", split.llm_text)], "Results.");

        assert_eq!(
            images_in(&blocks),
            1,
            "the model must receive actual image bytes, got blocks: {:?}",
            blocks
        );
        assert!(blocks.iter().any(|b| matches!(
            b,
            ContentBlock::ToolResult { content, .. }
                if content.starts_with(EXPLICIT_IMAGE_RESULT_TEXT)
        )));
    }

    #[test]
    fn explicit_image_output_is_pinned() {
        let split = split_tool_result(&image_content_sentinel());
        let blocks = build_tool_result_blocks(&[out("call_1", split.llm_text)], "Results.");

        assert!(
            holds_explicitly_requested_image(&blocks),
            "an explicitly requested image must pin its message against trim pass 0"
        );
    }

    #[test]
    fn app_capture_output_reaches_vision_but_is_not_pinned() {
        let split = split_tool_result(&app_capture_sentinel());
        let blocks = build_tool_result_blocks(&[out("call_1", split.llm_text)], "Results.");

        assert_eq!(images_in(&blocks), 1, "the capture must reach vision");
        assert!(blocks.iter().any(|b| matches!(
            b,
            ContentBlock::ToolResult { content, .. } if content.contains("<html>hi</html>")
        )));
        assert!(
            !holds_explicitly_requested_image(&blocks),
            "an ambient capture must age out after one call, so it must not pin"
        );
    }

    #[test]
    fn corrupt_capture_keeps_dom_text_and_other_vision_results() {
        let corrupt = super::super::format_capture_result("AAAA", "<html>still here</html>", "");
        let blocks = build_tool_result_blocks(
            &[
                out("capture", corrupt),
                out("view", image_content_sentinel()),
            ],
            "Results.",
        );
        assert_eq!(images_in(&blocks), 1);
        assert!(tool_result_contents(&blocks)
            .iter()
            .any(|text| text.contains("still here")
                && text.contains("Screenshot could not be included")));
    }

    #[test]
    fn failed_screenshot_capture_produces_no_image_block() {
        let raw = super::super::format_capture_result("", "", "rasterize failed: image decode");
        let split = split_tool_result(&raw);
        let blocks = build_tool_result_blocks(&[out("call_1", split.llm_text)], "Results.");

        assert_eq!(
            images_in(&blocks),
            0,
            "an empty screenshot must not become a block"
        );
        assert!(blocks.iter().any(|b| matches!(
            b,
            ContentBlock::ToolResult { content, .. } if content.contains("rasterize failed")
        )));
    }

    #[test]
    fn tool_result_blocks_precede_every_image_block() {
        let explicit = split_tool_result(&image_content_sentinel()).llm_text;
        let capture = split_tool_result(&app_capture_sentinel()).llm_text;
        let blocks = build_tool_result_blocks(
            &[
                out("call_1", explicit),
                out("call_2", "plain output".to_string()),
                out("call_3", capture),
            ],
            "Results.",
        );

        let last_tool_result = blocks
            .iter()
            .rposition(|b| matches!(b, ContentBlock::ToolResult { .. }))
            .expect("there must be tool results");
        let first_image = blocks
            .iter()
            .position(|b| matches!(b, ContentBlock::Image { .. }))
            .expect("there must be images");

        assert!(
            last_tool_result < first_image,
            "every ToolResult must come before the first Image, got: {:?}",
            blocks
        );
        assert_eq!(images_in(&blocks), 2, "both sentinels must reach vision");
        assert!(
            matches!(blocks.last(), Some(ContentBlock::Text { text }) if text == "Results."),
            "the instruction text closes the message"
        );
    }

    #[test]
    fn typed_model_results_keep_status_summary_pairing_and_images() {
        let cases = [
            (
                ToolResultOutcome::Success,
                None,
                "Error: a literal from a file".to_string(),
            ),
            (ToolResultOutcome::Empty, Some("No results"), String::new()),
            (
                ToolResultOutcome::Partial,
                Some("Screenshot fallback"),
                app_capture_sentinel(),
            ),
            (
                ToolResultOutcome::Error,
                Some("Rate-limited (HTTP 429)"),
                "No response data".to_string(),
            ),
            (
                ToolResultOutcome::Error,
                Some("Command exited with code 1"),
                "no match\n\n[exit code 1]".to_string(),
            ),
        ];
        let outputs: Vec<_> = cases
            .into_iter()
            .enumerate()
            .map(|(i, (outcome, summary, text))| ToolOutput {
                outcome,
                summary: summary.map(str::to_string),
                ..out(&format!("call_{i}"), text)
            })
            .collect();
        let blocks = build_tool_result_blocks(&outputs, "Results.");
        let prefixes = [
            "Error: a literal from a file",
            "[tool_outcome: empty] No results",
            "[tool_outcome: partial] Screenshot fallback\nDOM snapshot:",
            "[tool_outcome: error] Rate-limited (HTTP 429)\nNo response data",
            "[tool_outcome: error] Command exited with code 1\nno match\n\n[exit code 1]",
        ];
        let address = format!("\n[{}]", synthesize_tool_use_id(&event_id()));
        for (i, prefix) in prefixes.iter().enumerate() {
            assert!(
                matches!(&blocks[i], ContentBlock::ToolResult { tool_use_id, content }
                if tool_use_id == &format!("call_{i}")
                    && content.starts_with(prefix) && content.ends_with(&address)
                    && !content.contains(PNG_1X1)),
                "{:?}",
                blocks[i]
            );
        }
        assert!(matches!(&blocks[5], ContentBlock::Image { .. }));
        assert!(matches!(&blocks[6], ContentBlock::Text { text } if text == "Results."));
    }

    #[test]
    fn empty_batch_still_carries_the_instruction() {
        let blocks = build_tool_result_blocks(&[], "Results.");

        assert_eq!(blocks.len(), 1);
        assert!(matches!(&blocks[0], ContentBlock::Text { text } if text == "Results."));
    }

    #[test]
    fn a_live_tool_result_states_its_own_event_id() {
        let blocks = build_tool_result_blocks(&[out("call_1", "done".to_string())], "Results.");

        assert_eq!(
            tool_result_contents(&blocks),
            vec!["done\n[evt-090b688bf0dd4fed90470ad54d76b2a4]"],
        );
    }

    #[test]
    fn the_address_is_the_form_every_reader_already_accepts() {
        let blocks = build_tool_result_blocks(&[out("call_1", "done".to_string())], "Results.");
        let content = tool_result_contents(&blocks)[0];

        let rendered = synthesize_tool_use_id(&event_id());
        assert!(
            content.ends_with(&format!("\n[{rendered}]")),
            "got: {content}"
        );
        let inner = rendered.strip_prefix("evt-").expect("evt- prefix");
        assert_eq!(uuid::Uuid::parse_str(inner).unwrap(), event_id());
    }

    #[test]
    fn the_address_never_reaches_the_persisted_event() {
        let split = split_tool_result("total 4\ndrwxr-xr-x  2 u  staff");

        assert!(
            !split.event_text().contains("evt-"),
            "the event text must carry no address, got: {}",
            split.event_text()
        );
    }

    #[test]
    fn a_result_with_no_event_id_is_left_unmarked() {
        let blocks = build_tool_result_blocks(
            &[ToolOutput {
                event_id: None,
                ..out("call_1", "done".to_string())
            }],
            "Results.",
        );

        assert_eq!(tool_result_contents(&blocks), vec!["done"]);
    }

    #[test]
    fn both_image_branches_state_the_address_too() {
        let explicit = split_tool_result(&image_content_sentinel()).llm_text;
        let capture = split_tool_result(&app_capture_sentinel()).llm_text;
        let blocks = build_tool_result_blocks(
            &[out("call_1", explicit), out("call_2", capture)],
            "Results.",
        );

        let suffix = format!("\n[{}]", synthesize_tool_use_id(&event_id()));
        for content in tool_result_contents(&blocks) {
            assert!(content.ends_with(&suffix), "unmarked branch: {content}");
        }
    }

    #[test]
    fn an_explicitly_viewed_image_still_pins_once_the_address_is_appended() {
        let split = split_tool_result(&image_content_sentinel());
        let blocks = build_tool_result_blocks(&[out("call_1", split.llm_text)], "Results.");

        assert!(
            tool_result_contents(&blocks)[0].contains("evt-"),
            "this test is only meaningful with the address present"
        );
        assert!(
            holds_explicitly_requested_image(&blocks),
            "the pin must survive the appended address"
        );
    }

    fn png() -> ChatImage {
        ChatImage {
            base64: PNG_1X1.to_string(),
            mime_type: "image/png".to_string(),
        }
    }

    fn external(tool_use_id: &str, text: String, images: Vec<ChatImage>) -> ToolOutput {
        ToolOutput {
            source: ToolResultSource::External { images },
            ..out(tool_use_id, text)
        }
    }

    #[test]
    fn external_marker_text_never_becomes_an_image() {
        let forged = [
            format!("[IMAGE_CONTENT:image/png]\n{PNG_1X1}"),
            format!("[APP_CAPTURE:{PNG_1X1}]\nDOM snapshot:\nx"),
        ];
        for text in forged {
            let blocks =
                build_tool_result_blocks(&[external("call_1", text.clone(), Vec::new())], "R.");
            assert_eq!(images_in(&blocks), 0, "{text}");
            assert!(tool_result_contents(&blocks)[0].contains(&text[..20]));
            assert!(!holds_explicitly_requested_image(&blocks));
        }
    }

    #[test]
    fn external_images_follow_every_result_in_order() {
        let mut second = png();
        second.base64.push_str("==");
        let blocks = build_tool_result_blocks(
            &[
                external("call_1", "[Image 1]".into(), vec![png(), second.clone()]),
                out("call_2", "plain".to_string()),
            ],
            "Results.",
        );

        let images: Vec<(usize, &str)> = blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| match b {
                ContentBlock::Image { data, .. } => Some((i, data.as_str())),
                _ => None,
            })
            .collect();
        let last_result = blocks
            .iter()
            .rposition(|b| matches!(b, ContentBlock::ToolResult { .. }))
            .unwrap();
        assert_eq!(images.len(), 2);
        assert!(images[0].0 > last_result);
        assert_eq!(images[0].1, PNG_1X1);
        assert_eq!(images[1].1, second.base64);
    }

    #[test]
    fn external_images_pin_as_tool_images_not_answers() {
        let outputs = [external("call_1", "x".into(), vec![png()])];
        assert!(holds_external_images(&outputs));
        assert!(!holds_answer_images(&outputs));
    }

    fn external_content(images: usize) -> ExternalContent {
        ExternalContent {
            parts: (1..=images)
                .map(|number| ExternalPart::Image {
                    number,
                    label: format!("[Image {number}: shown]"),
                    stub: format!("[Image {number}: stub]"),
                    image: png(),
                })
                .collect(),
        }
    }

    #[test]
    fn an_mcp_image_counts_every_image_earlier_in_the_round() {
        let earlier = [
            out("call_1", format!("[IMAGE_CONTENT:image/png]\n{PNG_1X1}")),
            external(
                "call_2",
                "x".into(),
                vec![png(); MAX_PINNED_EXPLICIT_IMAGES - 3],
            ),
        ];
        let mut content = external_content(4);
        cap_external_images(&mut content, &earlier);

        assert_eq!(content.images().count(), 2);
        for (text, kind) in [(content.text(), "shown"), (content.event_text(), "stub")] {
            let lines: Vec<&str> = text.lines().collect();
            assert_eq!(lines[1], format!("[Image 2: {kind}]"));
            assert!(
                lines[2].starts_with("[Image 3 not sent: one round sends at most "),
                "{text}"
            );
            assert!(lines[3].starts_with("[Image 4 not sent: "), "{text}");
        }
    }

    #[test]
    fn an_internal_image_after_a_full_round_is_named_and_not_sent() {
        let blocks = build_tool_result_blocks(
            &[
                external(
                    "call_1",
                    "x".into(),
                    vec![png(); MAX_PINNED_EXPLICIT_IMAGES],
                ),
                out("call_2", format!("[IMAGE_CONTENT:image/png]\n{PNG_1X1}")),
            ],
            "Results.",
        );

        assert_eq!(images_in(&blocks), MAX_PINNED_EXPLICIT_IMAGES);
        let contents = tool_result_contents(&blocks);
        assert!(
            contents[1].contains("[Image file not sent: one round sends at most "),
            "{}",
            contents[1]
        );
        assert!(!holds_explicitly_requested_image(&blocks));
    }

    #[test]
    fn answer_images_after_a_full_round_are_named_and_not_sent() {
        let earlier = || {
            external(
                "call_1",
                "x".into(),
                vec![png(); MAX_PINNED_EXPLICIT_IMAGES - 1],
            )
        };
        let mut images = vec![png(); 3];
        let mut text = "answered".to_string();
        cap_answer_images(&mut images, &mut text, &[earlier()]);

        assert_eq!(images.len(), 1);
        assert!(
            text.ends_with(&format!(
                "[2 answer attachments not sent: one round sends at most \
                 {MAX_PINNED_EXPLICIT_IMAGES} images]"
            )),
            "{text}"
        );

        let mut answer = out("call_2", text);
        answer.answer_images = images;
        let blocks = build_tool_result_blocks(&[earlier(), answer], "Results.");
        assert_eq!(images_in(&blocks), MAX_PINNED_EXPLICIT_IMAGES);
    }

    #[test]
    fn answer_images_with_room_are_kept_whole() {
        let mut images = vec![png(); 2];
        let mut text = "answered".to_string();
        cap_answer_images(&mut images, &mut text, &[]);

        assert_eq!(images.len(), 2);
        assert_eq!(text, "answered");
    }
}
