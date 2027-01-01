use super::*;

#[test]
fn extracts_both_markers_in_either_order() {
    for tail in [
        "<!-- read:no -->\n<!-- commit: fix: save 🌱 -->",
        "<!-- commit: fix: save 🌱 -->\r\n\r\n <!-- read: no -->",
    ] {
        let text = format!("Done.\n\n{tail}\n \r\n");
        let (prose, markers) = extract_trailing_markers(&text);
        assert_eq!(prose, "Done.");
        assert_eq!(markers.read, Some(ReadMarker::No));
        assert_eq!(markers.commit, Some("fix: save 🌱"));
    }
}

#[test]
fn only_the_last_marker_of_each_kind_decides() {
    let text = "<!-- read:no -->\n<!-- commit: first -->\n<!-- read:yes -->\n<!-- commit: last -->";
    assert_eq!(
        extract_trailing_markers(text),
        (
            "",
            TurnMarkers {
                read: Some(ReadMarker::Yes),
                commit: Some("last"),
            }
        )
    );
}

#[test]
fn leaves_examples_prose_and_unrecognized_comments_alone() {
    for text in [
        "Explain <!-- read:yes --> now.",
        "Use `<!-- read:yes -->`",
        "<!-- read:yes -->\nThe actual reply.",
        "  > <!-- commit: example -->",
        "    <!-- read:yes -->",
        "```html\n<!-- read:yes -->\n```",
        "~~~\n<!-- commit: example -->",
        "- ```html\n  <!-- read:yes -->",
        "1. ~~~\n   <!-- commit: example -->",
        "<!-- read:yes -->\n<!",
        "````\n```\n<!-- read:yes -->",
        "```\n~~~\n<!-- read:yes -->",
        "<!-- read:maybe -->",
        "<!-- commit: -->",
        "<!-- commit: first --> <!-- ordinary comment -->",
        "<!-- read:yes --> more text",
        "prose with trailing spaces  \n",
    ] {
        assert_eq!(
            extract_trailing_markers(text),
            (text, TurnMarkers::default())
        );
    }
}

#[test]
fn extracts_a_real_marker_after_a_fenced_example() {
    let prose = "```html\n<!-- read:no -->\n````";
    let text = format!("{prose}\n<!-- read:yes -->");
    assert_eq!(strip_trailing_markers(&text), prose);
    assert_eq!(
        extract_trailing_markers(&text).1.read,
        Some(ReadMarker::Yes)
    );

    let list = "- ```\n  <!-- read:no -->";
    let text = format!("{list}\n<!-- read:yes -->");
    assert_eq!(strip_trailing_markers(&text), list);
}

#[test]
fn holds_back_every_prefix_of_a_trailer() {
    let prose = "Færdig 🌱.";
    let suffix = "\r\n\n<!-- commit: fix: 🌱 -->\r\n  <!-- read:yes -->\n";
    for len in suffix.char_indices().map(|(i, _)| i).chain([suffix.len()]) {
        let text = format!("{prose}{}", &suffix[..len]);
        assert_eq!(streaming_holdback_index(&text), prose.len(), "{text:?}");
    }
}

#[test]
fn a_recognizable_interrupted_suffix_is_hidden_without_deciding() {
    for text in [
        "Done.\n<!-- commit: fix: save -->\n<!-- read:y",
        "Done.\n  <!-- commit: fix: sa",
    ] {
        assert_eq!(
            extract_trailing_markers(text),
            ("Done.", TurnMarkers::default())
        );
    }
}

#[test]
fn releases_ordinary_text_when_a_suffix_cannot_be_a_trailer() {
    let ambiguous = "Example:\n<!-- read:yes -->\n<!";
    assert_eq!(streaming_holdback_index(ambiguous), "Example:".len());
    let ordinary = format!("{ambiguous}DOCTYPE html>");
    assert_eq!(streaming_holdback_index(&ordinary), ordinary.len());
    let fenced = "```\n<!-- commit: illustrated -->";
    assert_eq!(streaming_holdback_index(fenced), fenced.len());
}

#[test]
fn releases_fences_and_indented_code_without_waiting_for_the_next_line() {
    for text in ["```\n<!-- read:", "    <!-- read:", "~", "```", "I <3 pi"] {
        assert_eq!(streaming_holdback_index(text), text.len());
    }
}
