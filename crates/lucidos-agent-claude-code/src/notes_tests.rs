use super::*;
use NotesVisibility::{Hidden, Shown};

#[test]
fn an_always_thinking_model_starts_hidden() {
    for model in [
        "claude-opus-5-5",
        "claude-opus-5-5[1m]",
        "claude-sonnet-5-5",
        "claude-fable-5-1",
    ] {
        assert_eq!(notes_visibility(Some(model)), Hidden, "{model}");
    }
}

#[test]
fn an_unknown_model_starts_hidden() {
    for model in [None, Some(""), Some("default"), Some("claude-unreleased-9")] {
        assert_eq!(notes_visibility(model), Hidden, "{model:?}");
    }
}

#[test]
fn a_model_that_is_not_always_thinking_starts_shown() {
    for model in [
        "claude-opus-4-7",
        "claude-opus-5",
        "claude-sonnet-5[1m]",
        "claude-haiku-5-5",
    ] {
        assert_eq!(notes_visibility(Some(model)), Shown, "{model}");
    }
}

fn input(text: &str) -> crate::runtime::agent_runtime::AgentInput {
    crate::runtime::agent_runtime::AgentInput {
        defer_on_steer_failure: false,
        text: text.into(),
        images: Vec::new(),
        uuid: uuid::Uuid::new_v4(),
    }
}

/// A resumed session on a model that starts hidden owes a reset. A fresh
/// one, or one on a model that starts shown, owes nothing.
#[test]
fn only_a_resumed_hidden_session_owes_a_notes_reset() {
    let hidden = Some("claude-opus-5-5");
    let mut fresh = NotesReminderDue::for_spawn(None, hidden);
    assert_eq!(fresh.lead(input("go")).text, "go");
    let mut shown = NotesReminderDue::for_spawn(Some("sid"), Some("claude-opus-5"));
    assert_eq!(shown.lead(input("go")).text, "go");
    let mut resumed = NotesReminderDue::for_spawn(Some("sid"), hidden);
    let led = resumed.lead(input("go")).text;
    assert!(
        led.starts_with("<system-reminder>") && led.ends_with("\n\ngo"),
        "{led}"
    );
    assert_eq!(resumed.lead(input("next")).text, "next");
}

/// The reminder never rides a verbatim input, and a note that arrives
/// replaces a reset that is still owed.
#[test]
fn a_promotion_replaces_the_reset_and_skips_verbatim_inputs() {
    let mut due = NotesReminderDue::for_spawn(Some("sid"), Some("claude-opus-5-5"));
    due.promoted();
    assert_eq!(due.lead(input("/cost")).text, "/cost");
    let led = due.lead(input("go")).text;
    assert!(led.contains("now reach the user"), "{led}");
    assert!(!led.contains("hidden again"), "{led}");
    assert_eq!(due.lead(input("next")).text, "next");
}

/// A keep-alive nudge goes verbatim, so the reset waits for the next input.
#[test]
fn a_keep_alive_spawn_passes_the_reset_on() {
    let mut due = NotesReminderDue::for_spawn(Some("sid"), Some("claude-opus-5-5"));
    due.skip_first_input();
    assert_eq!(due.lead(input("keep warm")).text, "keep warm");
    let led = due.lead(input("go")).text;
    assert!(led.contains("hidden again"), "{led}");
}

/// An input the agent dropped gives its reminder back, and only that one.
#[test]
fn a_withdrawn_input_gives_its_reminder_back() {
    let mut due = NotesReminderDue::default();
    due.promoted();
    let carrier = due.lead(input("go"));
    due.withdrawn(uuid::Uuid::new_v4());
    assert_eq!(due.lead(input("other")).text, "other");
    due.withdrawn(carrier.uuid);
    let led = due.lead(input("again")).text;
    assert!(led.contains("now reach the user"), "{led}");
}

/// A promotion owed since the withdrawn input stays owed, and wins.
#[test]
fn a_withdraw_never_brings_back_a_superseded_reset() {
    let mut due = NotesReminderDue::for_spawn(Some("sid"), Some("claude-opus-5-5"));
    let carrier = due.lead(input("go"));
    due.promoted();
    due.withdrawn(carrier.uuid);
    let led = due.lead(input("again")).text;
    assert!(led.contains("now reach the user"), "{led}");
    assert_eq!(due.lead(input("next")).text, "next");
}

/// Previewing with `led` before delivery keeps the reminder owed if the input
/// is interrupted before it reaches the subprocess.
#[test]
fn led_without_delivered_keeps_reminder_and_skip_flag() {
    let mut due = NotesReminderDue::for_spawn(Some("sid"), Some("claude-opus-5-5"));
    due.skip_first_input();
    assert_eq!(due.led(input("nudge")).text, "nudge");
    // Rejected before delivery: skip_first_input is still active for the next input.
    let kept_nudge = due.lead(input("nudge2"));
    assert_eq!(kept_nudge.text, "nudge2");

    // Next input previews the reminder without consuming it.
    let preview = due.led(input("first"));
    assert!(preview.text.contains("hidden again"), "{}", preview.text);
    // Still owed on the next input after rejection.
    let delivered = due.lead(input("second"));
    assert!(
        delivered.text.contains("hidden again"),
        "{}",
        delivered.text
    );
    assert_eq!(due.lead(input("third")).text, "third");
}
