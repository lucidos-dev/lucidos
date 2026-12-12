use lucidos_diagnostic_log::{
    bundle::{Note, ReportContext, MAX_NOTE_CHARS},
    sanitize::register_secret_values,
    Destination, Fragment, Line,
};
use uuid::Uuid;

#[test]
fn owner_note_preserves_text_except_registered_secrets() {
    let secret = "registered-diagnostic-note-value";
    register_secret_values([secret.into()]);
    let text = format!("  First line\n\nSecond line: {secret}\t☀ ");
    let note = Note::new(&text).unwrap();
    assert_eq!(note.as_str(), text.replace(secret, "[REDACTED]"));
    assert_eq!(
        serde_json::to_value(note).unwrap(),
        text.replace(secret, "[REDACTED]")
    );
    assert!(Note::new(&"☀".repeat(MAX_NOTE_CHARS)).is_ok());
    assert!(Note::new(&"☀".repeat(MAX_NOTE_CHARS + 1)).is_err());
}

#[test]
fn report_context_carries_only_ids() {
    let id = Uuid::nil();
    let context = ReportContext {
        thread_id: id,
        failed_event_id: Some(id),
    };
    assert_eq!(
        serde_json::to_value(context).unwrap(),
        serde_json::json!({
            "thread_id": id, "failed_event_id": id,
        })
    );
    let context = ReportContext {
        thread_id: id,
        failed_event_id: None,
    };
    assert_eq!(
        serde_json::to_value(context).unwrap(),
        serde_json::json!({"thread_id": id})
    );
}

#[test]
fn maintainer_timeline_counts_text_and_hides_custom_tool_names() {
    let secret = "registered-diagnostic-timeline-value";
    register_secret_values([secret.into()]);
    let line = Line::typed(
        "thread event",
        vec![
            Fragment::literal("ToolCall "),
            Fragment::private_tool_name("CUSTOM_TOOL_MARKER"),
            Fragment::literal(" "),
            Fragment::value(
                &lucidos_diagnostic_log::private("hello 🌱"),
                "hello 🌱".into(),
            ),
            Fragment::literal(" "),
            Fragment::value(&lucidos_diagnostic_log::private(secret), secret.into()),
        ],
    );
    let maintainer = line.render(Destination::Maintainer);
    assert_eq!(
        maintainer,
        format!(
            "ToolCall <tool> <text 7 chars> <text {} chars>",
            secret.len()
        )
    );
    let owner = line.render(Destination::Owner);
    assert_eq!(owner, "ToolCall CUSTOM_TOOL_MARKER hello 🌱 [REDACTED]");
}
