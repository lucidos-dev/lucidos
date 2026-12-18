pub use super::*;

mod tests {
    use super::plain_text_body;

    #[test]
    fn plain_text_passes_through_unchanged() {
        assert_eq!(plain_text_body("Pick one"), "Pick one");
        assert_eq!(
            plain_text_body("Ship it? Yes: 3 of 4 passed."),
            "Ship it? Yes: 3 of 4 passed."
        );
    }

    #[test]
    fn a_question_card_body_reads_as_plain_text() {
        let body = "**The fix is live.** All four commits are in main.\n\n\
                    What changed:\n\n\
                    - **Block markdown:** paragraphs keep their structure.\n\
                    - **Weight:** only the last paragraph is bold.\n\n\
                    What should I do with it?";
        assert_eq!(
            plain_text_body(body),
            "The fix is live. All four commits are in main.\n\n\
             What changed:\n\n\
             • Block markdown: paragraphs keep their structure.\n\
             • Weight: only the last paragraph is bold.\n\n\
             What should I do with it?"
        );
    }

    #[test]
    fn ordered_lists_keep_their_numbers() {
        assert_eq!(plain_text_body("3. three\n4. four"), "3. three\n4. four");
    }

    #[test]
    fn links_keep_the_label_and_images_the_alt_text() {
        assert_eq!(
            plain_text_body(
                "See [the PR](https://example.com/pr/1) and ![a chart](artifacts/c.png)."
            ),
            "See the PR and a chart."
        );
    }

    #[test]
    fn headings_code_and_quotes_lose_their_markers() {
        assert_eq!(
            plain_text_body("# Build failed\n\n> run `make test`\n\n```\nexit 101\n```"),
            "Build failed\n\nrun make test\n\nexit 101"
        );
    }

    #[test]
    fn raw_html_loses_its_tags_and_keeps_its_text() {
        assert_eq!(plain_text_body("a <b>bold</b> word"), "a bold word");
        assert_eq!(plain_text_body("text<br>more"), "text\nmore");
    }

    #[test]
    fn an_html_block_keeps_its_text() {
        assert_eq!(
            plain_text_body("<p>Build failed on main</p>\nsee the log"),
            "Build failed on main\nsee the log"
        );
        assert_eq!(
            plain_text_body("<details>\n<summary>Log</summary>\nexit 101\n</details>\n\nDone."),
            "Log\nexit 101\n\nDone."
        );
    }

    #[test]
    fn strikethrough_loses_its_markers() {
        assert_eq!(plain_text_body("~~cancelled~~ moved"), "cancelled moved");
    }

    #[test]
    fn a_nested_list_adds_no_blank_line() {
        assert_eq!(plain_text_body("- a\n  - b\n- c"), "• a\n• b\n• c");
    }

    #[test]
    fn a_table_becomes_one_line_per_row() {
        assert_eq!(
            plain_text_body("| A | B |\n| --- | --- |\n| 1 | 2 |"),
            "A | B\n1 | 2"
        );
    }

    #[test]
    fn a_line_break_inside_a_paragraph_survives() {
        assert_eq!(plain_text_body("line one\nline two"), "line one\nline two");
    }

    #[test]
    fn a_settings_link_reads_as_its_route_in_plain_text() {
        let body = format!(
            "Open {} to retry.",
            lucidos_core::ports::notifications::SettingsPage::BACKUP.link()
        );
        let plain = plain_text_body(&body);
        assert_eq!(plain, "Open Settings → System → Backup to retry.");
    }
}
