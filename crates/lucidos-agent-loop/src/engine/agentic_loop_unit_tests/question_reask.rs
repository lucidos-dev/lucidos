mod question_reask_tests {
    use super::super::{
        can_run_another_round, question_reask_at_turn_end, question_reask_cause,
        reply_ends_in_a_question, until_interrupted, QuestionReaskCause, QuestionReaskInputs,
        MAX_PROSE_QUESTION_NUDGE, MAX_QUESTION_REASK, NON_TOOL_ROUND_SLACK,
    };

    fn clean() -> QuestionReaskInputs {
        QuestionReaskInputs {
            ask_failed_last_iter: false,
            leaked_as_text: false,
            ends_in_a_question: false,
            human_can_answer: true,
            reask_forced: 0,
            prose_nudges_forced: 0,
        }
    }

    #[test]
    fn no_force_when_no_cause_holds() {
        assert_eq!(question_reask_cause(clean()), None);
        assert_eq!(
            question_reask_cause(QuestionReaskInputs {
                reask_forced: MAX_QUESTION_REASK - 1,
                ..clean()
            }),
            None
        );
    }

    #[test]
    fn forces_while_budget_remains() {
        for forced in 0..MAX_QUESTION_REASK {
            assert_eq!(
                question_reask_cause(QuestionReaskInputs {
                    ask_failed_last_iter: true,
                    reask_forced: forced,
                    ..clean()
                }),
                Some(QuestionReaskCause::CallRejected),
                "a rejected call should force at forced={forced}"
            );
            assert_eq!(
                question_reask_cause(QuestionReaskInputs {
                    leaked_as_text: true,
                    reask_forced: forced,
                    ..clean()
                }),
                Some(QuestionReaskCause::LeakedAsText),
                "a leaked tag should force at forced={forced}"
            );
        }
    }

    #[test]
    fn a_rejected_call_wins_over_a_leaked_tag() {
        assert_eq!(
            question_reask_cause(QuestionReaskInputs {
                ask_failed_last_iter: true,
                leaked_as_text: true,
                ..clean()
            }),
            Some(QuestionReaskCause::CallRejected)
        );
    }

    #[test]
    fn stops_forcing_at_cap() {
        for inputs in [
            QuestionReaskInputs {
                ask_failed_last_iter: true,
                reask_forced: MAX_QUESTION_REASK,
                ..clean()
            },
            QuestionReaskInputs {
                leaked_as_text: true,
                reask_forced: MAX_QUESTION_REASK,
                ..clean()
            },
            QuestionReaskInputs {
                ask_failed_last_iter: true,
                leaked_as_text: true,
                reask_forced: MAX_QUESTION_REASK + 5,
                ..clean()
            },
        ] {
            assert_eq!(question_reask_cause(inputs), None, "{inputs:?}");
        }
    }

    #[test]
    fn the_budget_is_shared_so_the_causes_cannot_alternate_past_the_cap() {
        let mut forced = 0;
        while question_reask_cause(QuestionReaskInputs {
            ask_failed_last_iter: forced % 2 == 0,
            leaked_as_text: forced % 2 == 1,
            reask_forced: forced,
            ..clean()
        })
        .is_some()
        {
            forced += 1;
        }
        assert_eq!(forced, MAX_QUESTION_REASK);
    }

    #[tokio::test]
    async fn a_broken_call_outranks_prose_and_does_not_lead_to_a_second_diagnosis() {
        for (reask_forced, expected) in [(0, Some(QuestionReaskCause::CallRejected)), (1, None)] {
            let inputs = QuestionReaskInputs {
                ends_in_a_question: true,
                ask_failed_last_iter: reask_forced == 0,
                reask_forced,
                ..clean()
            };
            assert_eq!(
                question_reask_at_turn_end(
                    inputs,
                    || false,
                    async { panic!("malformed-card handling requires no wake probe") },
                    async { panic!("malformed-card handling requires no judge") },
                )
                .await,
                expected
            );
        }
    }

    #[test]
    fn the_caller_resolves_the_audience_and_a_trigger_is_the_only_exception() {
        let call_site = include_str!("../../../../lucidos-chat/src/engine/chat/process/run.rs");
        assert!(
            call_site
                .lines()
                .any(|l| l.trim() == "human_can_answer: !is_trigger,"),
            "run_agentic_loop's `human_can_answer` argument must stay the \
             trigger test, or the prose nudge silently changes who it fires for"
        );
    }

    #[test]
    fn the_detector_reads_the_end_of_the_reply() {
        assert!(reply_ends_in_a_question("Want me to apply both?"));
        assert!(reply_ends_in_a_question("Want me to apply both?\n\n  "));
        assert!(!reply_ends_in_a_question("Applied both."));
        assert!(!reply_ends_in_a_question(""));
        assert!(!reply_ends_in_a_question(
            "Why did it fail? The frame is sandboxed."
        ));
    }

    #[tokio::test]
    async fn a_judged_handoff_and_punctuation_share_one_nudge() {
        let judged = std::cell::Cell::new(false);
        assert_eq!(
            question_reask_at_turn_end(clean(), || false, async { false }, async {
                judged.set(true);
                true
            })
            .await,
            Some(QuestionReaskCause::AskedInProse)
        );
        assert!(judged.get());

        for ends_in_a_question in [true, false] {
            let used = QuestionReaskInputs {
                ends_in_a_question,
                prose_nudges_forced: MAX_PROSE_QUESTION_NUDGE,
                ..clean()
            };
            assert_eq!(
                question_reask_at_turn_end(used, || false, async { false }, async {
                    panic!("a used nudge must not ask the judge again")
                })
                .await,
                None
            );
        }
    }

    #[tokio::test]
    async fn punctuation_does_not_call_the_judge() {
        let input = QuestionReaskInputs {
            ends_in_a_question: true,
            ..clean()
        };
        assert_eq!(
            question_reask_at_turn_end(input, || false, async { false }, async {
                panic!("punctuation is the fast path")
            })
            .await,
            Some(QuestionReaskCause::AskedInProse)
        );
    }

    #[tokio::test]
    async fn an_unanswerable_interrupted_or_covered_turn_does_not_call_the_judge() {
        for (interactive, stopped, injected, covered) in [
            (false, false, false, false),
            (true, true, false, false),
            (true, false, true, false),
            (true, false, false, true),
        ] {
            for ends_in_a_question in [true, false] {
                let input = QuestionReaskInputs {
                    human_can_answer: interactive,
                    ends_in_a_question,
                    ..clean()
                };
                assert_eq!(
                    question_reask_at_turn_end(
                        input,
                        || stopped || injected,
                        async { covered },
                        async { panic!("an excluded turn must not call the judge") },
                    )
                    .await,
                    None
                );
            }
        }
    }

    #[tokio::test]
    async fn a_no_or_failed_judgment_does_not_nudge() {
        assert_eq!(
            question_reask_at_turn_end(clean(), || false, async { false }, async { false }).await,
            None
        );
    }

    #[tokio::test]
    async fn an_interruption_during_judgment_wins_over_a_yes() {
        let interrupted = std::cell::Cell::new(false);
        assert_eq!(
            question_reask_at_turn_end(clean(), || interrupted.get(), async { false }, async {
                interrupted.set(true);
                true
            })
            .await,
            None
        );
    }

    #[tokio::test]
    async fn a_followup_wakeup_aborts_an_inflight_judgment_immediately() {
        use crate::tokio_util::sync::CancellationToken;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::sync::Notify;

        let cancel = CancellationToken::new();
        let notify = Arc::new(Notify::new());
        let pending = Arc::new(AtomicUsize::new(0));
        let notify_bg = notify.clone();
        let pending_bg = pending.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            pending_bg.fetch_add(1, Ordering::Release);
            notify_bg.notify_waiters();
        });
        let outcome = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            until_interrupted(
                &cancel,
                Some((notify.clone(), pending.clone())),
                || false,
                std::future::pending::<bool>(),
            ),
        )
        .await
        .expect("follow-up must interrupt a hung judgment without waiting");
        assert_eq!(outcome, None);

        // Already-pending count short-circuits before polling the future.
        let outcome = until_interrupted(&cancel, Some((notify, pending)), || false, async {
            panic!("pending follow-up must skip polling the judgment")
        })
        .await;
        assert_eq!(outcome, None);
    }

    #[test]
    fn another_round_requires_both_tool_and_round_budget() {
        assert!(can_run_another_round(1, 0, 2));
        assert!(can_run_another_round(2, 1, 2));
        assert!(!can_run_another_round(2, 2, 2));
        assert!(!can_run_another_round(2, 3, 2));
        assert!(can_run_another_round(1 + NON_TOOL_ROUND_SLACK, 0, 2));
        assert!(!can_run_another_round(2 + NON_TOOL_ROUND_SLACK, 0, 2));
    }

    #[test]
    fn each_cause_names_its_own_problem() {
        let rejected = QuestionReaskCause::CallRejected.instruction();
        let leaked = QuestionReaskCause::LeakedAsText.instruction();
        let prose = QuestionReaskCause::AskedInProse.instruction();
        assert!(rejected.contains("rejected because a question object"));
        assert!(!rejected.contains("`<ask_user_question>` tag"));
        assert!(leaked.contains("typed an `<ask_user_question>` tag"));
        assert!(!leaked.contains("rejected"));
        assert!(prose.contains("wait for the user without a card"));
        assert!(prose.contains("confirmation"));
        assert!(prose.contains("one card per step"));
        assert!(!prose.contains("rejected"));
        assert!(!prose.contains("`<ask_user_question>` tag"));
        for text in [rejected, leaked, prose] {
            assert!(
                text.contains("ask_user_question"),
                "every instruction must name the tool to re-call"
            );
        }
    }

    #[test]
    fn the_prose_nudge_routes_open_ended_questions_to_cards() {
        let prose = QuestionReaskCause::AskedInProse.instruction();
        assert!(prose.contains("zero or one option for an open-ended question"));
    }

    #[test]
    fn declining_the_nudge_keeps_the_draft_and_the_reason_stays_private() {
        let prose = QuestionReaskCause::AskedInProse.instruction();
        assert!(prose.contains("stays as your answer"));
        assert!(prose.contains("The user never sees that line"));
        assert!(
            !prose.contains("ask it again"),
            "the draft is already on screen, so a repeat shows it twice"
        );
    }

    #[test]
    fn every_cause_logs_a_distinct_reason() {
        let reasons = [
            QuestionReaskCause::CallRejected.retry_reason(),
            QuestionReaskCause::LeakedAsText.retry_reason(),
            QuestionReaskCause::AskedInProse.retry_reason(),
        ];
        for (i, a) in reasons.iter().enumerate() {
            assert!(!a.is_empty());
            for b in &reasons[i + 1..] {
                assert_ne!(a, b, "two causes log the same reason");
            }
        }
    }

    #[test]
    fn caps_are_bounded_and_below_the_default_tool_call_cap() {
        const { assert!(MAX_QUESTION_REASK >= 1) };
        assert!((MAX_QUESTION_REASK as f64) < crate::core::prefs::MAX_TOOL_CALLS.default_number());
        const { assert!(MAX_PROSE_QUESTION_NUDGE >= 1) };
        const { assert!(MAX_PROSE_QUESTION_NUDGE <= MAX_QUESTION_REASK) };
    }
}
