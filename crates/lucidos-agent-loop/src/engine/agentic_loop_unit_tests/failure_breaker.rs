mod failure_breaker_tests {
    use super::super::{
        failure_retry_fingerprint, generic_breaker_action, next_failure_streak, BreakerAction,
    };
    use crate::llm::tool_names as tn;
    use serde_json::{json, Value};

    fn failed_retry_actions(tool: &str, attempts: &[&Value]) -> Vec<BreakerAction> {
        let mut last = None;
        let mut streak = 0;
        attempts
            .iter()
            .map(|args| {
                let fingerprint = failure_retry_fingerprint(tool, args);
                streak = next_failure_streak(last.as_ref() == Some(&fingerprint), true, streak);
                last = Some(fingerprint);
                generic_breaker_action(streak)
            })
            .collect()
    }

    fn assert_edit_resets_streak(tool: &str, before: Value, after: Value) {
        use BreakerAction::{None, Warn};
        assert_eq!(
            failed_retry_actions(tool, &[&before, &before, &after, &after, &after]),
            [None, None, None, None, Warn],
            "{tool} must run the edited call"
        );
    }

    #[test]
    fn identical_failed_calls_warn_then_break() {
        use BreakerAction::{Break, None, Warn};
        for (tool, args) in [
            (tn::RUN_PYTHON, json!({"code": "print(missing)"})),
            (tn::RUN_BASH, json!({"command": "cargo build"})),
            (tn::EDIT_FILE, json!({"path": "main.py", "old_string": "x"})),
        ] {
            assert_eq!(
                failed_retry_actions(tool, &[&args; 5]),
                [None, None, Warn, Warn, Break],
                "{tool} must stop unchanged retries"
            );
        }
    }

    #[test]
    fn python_edit_with_the_same_first_line_resets_the_streak() {
        for tool in [tn::RUN_PYTHON, tn::RUN_PYTHON_BACKGROUND] {
            assert_edit_resets_streak(
                tool,
                json!({"code": "rows = load_rows()\nprint(rows['total'])"}),
                json!({"code": "rows = load_rows()\nprint(rows[0]['total'])"}),
            );
        }
    }

    #[test]
    fn shell_edit_with_the_same_first_word_resets_the_streak() {
        for tool in [tn::RUN_BASH, tn::RUN_BASH_BACKGROUND] {
            assert_edit_resets_streak(
                tool,
                json!({"command": "cargo build"}),
                json!({"command": "cargo test"}),
            );
        }
    }

    #[test]
    fn edit_file_with_a_corrected_old_string_resets_the_streak() {
        assert_edit_resets_streak(
            tn::EDIT_FILE,
            json!({"path": "main.py", "old_string": "x", "new_string": "z"}),
            json!({"path": "main.py", "old_string": "y", "new_string": "z"}),
        );
    }

    #[test]
    fn python_indent_and_multiline_string_edits_reset_the_streak() {
        for (before, after) in [
            (
                "if ready:\n    run()\n    finish()",
                "if ready:\n    run()\nfinish()",
            ),
            ("text = '''header\n# line\n'''", "text = '''header\n'''"),
        ] {
            assert_edit_resets_streak(
                tn::RUN_PYTHON,
                json!({"code": before}),
                json!({"code": after}),
            );
        }
    }

    #[test]
    fn bash_quoted_spaces_and_command_separators_reset_the_streak() {
        for (before, after) in [
            ("printf '%s' 'a  b'", "printf '%s' 'a b'"),
            ("echo first\necho second", "echo first echo second"),
        ] {
            assert_edit_resets_streak(
                tn::RUN_BASH,
                json!({"command": before}),
                json!({"command": after}),
            );
        }
    }

    #[test]
    fn object_key_order_does_not_reset_the_streak() {
        use BreakerAction::{None, Warn};
        let before: Value = serde_json::from_str(r#"{"z":[{"b":2,"a":1}],"a":"x"}"#).unwrap();
        let after: Value = serde_json::from_str(r#"{"a":"x","z":[{"a":1,"b":2}]}"#).unwrap();
        assert_eq!(
            failed_retry_actions(tn::EDIT_FILE, &[&before, &before, &after]),
            [None, None, Warn]
        );
    }

    #[test]
    fn fingerprint_includes_the_tool_name() {
        let args = json!({"code": "print(missing)"});
        assert_ne!(
            failure_retry_fingerprint(tn::RUN_PYTHON, &args),
            failure_retry_fingerprint(tn::RUN_PYTHON_BACKGROUND, &args)
        );
    }

    fn run_same_key(outcomes: &[bool]) -> Vec<BreakerAction> {
        let mut streak = 0usize;
        let mut last_call_was_error = false;
        let mut actions = Vec::new();
        for (i, &failed) in outcomes.iter().enumerate() {
            let is_repeat = i > 0;
            streak = next_failure_streak(is_repeat, last_call_was_error, streak);
            let action = generic_breaker_action(streak);
            actions.push(action);
            if action == BreakerAction::None {
                last_call_was_error = failed;
            }
        }
        actions
    }

    #[test]
    fn successful_repetition_never_trips() {
        let actions = run_same_key(&[false; 10]);
        assert!(actions.iter().all(|a| *a == BreakerAction::None));
    }

    #[test]
    fn three_consecutive_failures_warn() {
        let actions = run_same_key(&[true, true, true]);
        assert_eq!(
            actions,
            vec![
                BreakerAction::None,
                BreakerAction::None,
                BreakerAction::Warn
            ]
        );
    }

    #[test]
    fn five_consecutive_failures_break() {
        let actions = run_same_key(&[true, true, true, true, true]);
        assert_eq!(
            actions,
            vec![
                BreakerAction::None,
                BreakerAction::None,
                BreakerAction::Warn,
                BreakerAction::Warn,
                BreakerAction::Break,
            ]
        );
    }

    #[test]
    fn success_midstreak_resets() {
        let with_success = run_same_key(&[true, false, true, true]);
        assert!(
            with_success.iter().all(|a| *a == BreakerAction::None),
            "a mid-streak success (that executes) must reset the failure streak: {with_success:?}"
        );

        let all_fail = run_same_key(&[true, true, true, true]);
        assert_eq!(
            all_fail,
            vec![
                BreakerAction::None,
                BreakerAction::None,
                BreakerAction::Warn,
                BreakerAction::Warn,
            ]
        );
    }

    #[test]
    fn non_repeat_resets_streak() {
        assert_eq!(next_failure_streak(false, true, 2), 1);
        assert_eq!(generic_breaker_action(1), BreakerAction::None);
    }

    #[test]
    fn streak_grows_only_on_failing_repeat() {
        assert_eq!(next_failure_streak(true, true, 4), 5);
        assert_eq!(next_failure_streak(true, false, 4), 1);
        assert_eq!(next_failure_streak(false, true, 4), 1);
        assert_eq!(next_failure_streak(false, false, 4), 1);
    }

    #[test]
    fn action_thresholds_at_boundaries() {
        assert_eq!(generic_breaker_action(0), BreakerAction::None);
        assert_eq!(generic_breaker_action(2), BreakerAction::None);
        assert_eq!(generic_breaker_action(3), BreakerAction::Warn);
        assert_eq!(generic_breaker_action(4), BreakerAction::Warn);
        assert_eq!(generic_breaker_action(5), BreakerAction::Break);
        assert_eq!(generic_breaker_action(100), BreakerAction::Break);
    }

    #[test]
    fn break_threshold_far_below_the_default_tool_call_cap() {
        assert!(5.0 < crate::core::prefs::MAX_TOOL_CALLS.default_number());
    }

    #[test]
    fn the_round_backstop_leaves_room_for_every_bounded_non_tool_path() {
        use super::super::{
            MAX_PROSE_QUESTION_NUDGE, MAX_QUESTION_REASK, MAX_TODO_WAKE_NUDGE, NON_TOOL_ROUND_SLACK,
        };
        const BREAKER_WARNINGS: usize = 3;
        const BOUNDED: usize =
            MAX_QUESTION_REASK + MAX_PROSE_QUESTION_NUDGE + MAX_TODO_WAKE_NUDGE + BREAKER_WARNINGS;
        const { assert!(NON_TOOL_ROUND_SLACK >= 10 * BOUNDED) };
        const { assert!(NON_TOOL_ROUND_SLACK <= 1_000) };
    }

    #[test]
    fn the_loop_ends_a_turn_at_the_round_backstop() {
        let run = include_str!("../agentic_loop/run.rs");
        assert!(run.contains("rounds > max_tool_calls.saturating_add(NON_TOOL_ROUND_SLACK)"));
        assert!(run.contains("Some(round_backstop_message(rounds))"));
    }
}
