pub use super::*;

mod tests {
    use super::*;
    use crate::engine::session_claim_refusal::{
        APPLY_IN_PROGRESS_MESSAGE, DISCARD_IN_PROGRESS_MESSAGE,
    };
    use crate::engine::thread_lifecycle::ChangeStateKind;
    use crate::engine::types::ChangeClaim;

    #[test]
    fn a_skipped_member_carries_its_reason_and_message() {
        let tid = uuid::Uuid::new_v4();
        assert_eq!(
            skipped_member(tid, "discard_in_progress", DISCARD_IN_PROGRESS_MESSAGE),
            serde_json::json!({
                "thread_id": tid,
                "reason": "discard_in_progress",
                "message": DISCARD_IN_PROGRESS_MESSAGE,
            })
        );
        assert!(
            !LEFT_OPEN_MESSAGE.to_lowercase().contains("lifecycle"),
            "a member left open is told in plain words, not engine internals"
        );
    }

    fn idle_row(thread_id: Uuid, is_saved: bool) -> FamilyRow {
        FamilyRow {
            thread_id,
            is_coding_agent: false,
            status: ThreadStatus::Idle.as_str().to_string(),
            archive_state: "inbox".to_string(),
            coding_agent_change_state: ChangeStateKind::None,
            coding_agent_is_external_repo: false,
            holds_live_wait: false,
            is_saved,
            is_home: false,
        }
    }

    #[test]
    fn an_agents_cascade_leaves_pinned_threads_alone() {
        let (target, pinned_child, child) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let family = [
            idle_row(target, false),
            idle_row(pinned_child, true),
            idle_row(child, false),
        ];

        let plan = plan_cascade(&family, target, true).expect("an unpinned target proceeds");
        assert_eq!(plan.to_archive, vec![target, child]);
        assert_eq!(plan.left_pinned, vec![pinned_child]);

        let plan = plan_cascade(&family, target, false).expect("the user's archive proceeds");
        assert_eq!(plan.to_archive, vec![target, pinned_child, child]);
        assert!(plan.left_pinned.is_empty());

        let pinned_target = [idle_row(target, true), idle_row(child, false)];
        let Err((status, body)) = plan_cascade(&pinned_target, target, true) else {
            panic!("an agent must not archive a pinned target");
        };
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["reason"], THREAD_PINNED);
        assert!(plan_cascade(&pinned_target, target, false).is_ok());
    }

    #[test]
    fn the_waiting_refusal_is_the_family_gates_body() {
        let thread_id = Uuid::new_v4();
        let row = crate::engine::archive_family_rules::FamilyRow {
            thread_id,
            is_coding_agent: true,
            status: ThreadStatus::WaitingForUserAnswer.as_str().to_string(),
            archive_state: "inbox".to_string(),
            coding_agent_change_state: ChangeStateKind::None,
            coding_agent_is_external_repo: false,
            holds_live_wait: false,
            is_saved: false,
            is_home: false,
        };
        let FamilyDecision::Reject { status, mut body } =
            classify_family(&[row], thread_id, FamilyVerb::Archive)
        else {
            panic!("a waiting thread must be refused");
        };
        body["message"] = gate_refusal_message(&body, thread_id).into();

        let (early_status, early_body) = waiting_rejection(thread_id, false);
        assert_eq!(early_status, status);
        assert_eq!(early_body.0, body);
        assert!(rejection_text(&(early_status, early_body)).ends_with("(parent_not_archivable)"));
    }

    #[test]
    fn each_gate_refusal_says_what_to_do() {
        let id = Uuid::new_v4();
        let message = |body: serde_json::Value| gate_refusal_message(&body, id);
        assert!(message(serde_json::json!({
            "reason": "parent_not_archivable", "parent_status": "running",
        }))
        .contains("running"));
        assert!(message(serde_json::json!({
            "reason": "parent_not_archivable", "parent_status": "waiting_for_user_answer",
        }))
        .contains("Answer or stop it first"));
        assert!(
            message(serde_json::json!({ "reason": "parent_has_pending_changes" }))
                .contains("Apply or discard")
        );
        assert!(
            message(serde_json::json!({ "reason": "parent_holds_held_proposal" }))
                .contains("Stop waiting first")
        );
        assert!(
            message(serde_json::json!({ "reason": "descendants_blocking" })).contains("sub-thread")
        );
    }

    #[test]
    fn a_claimed_target_is_a_conflict_that_names_the_holder() {
        for (holder, slug, message) in [
            (
                ChangeClaim::Apply,
                "apply_in_progress",
                APPLY_IN_PROGRESS_MESSAGE,
            ),
            (
                ChangeClaim::Discard,
                "discard_in_progress",
                DISCARD_IN_PROGRESS_MESSAGE,
            ),
        ] {
            let (status, body) = claimed_target_rejection(holder);
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(
                body.0,
                serde_json::json!({ "reason": slug, "message": message })
            );
        }
    }

    mod guard_tests {
        #[test]
        fn a_claimed_target_is_refused_before_anything_is_touched() {
            let src = crate::test_support::source_scan::read_production_source(
                &crate::test_support::source_scan::engine_source("engine/archive_family.rs"),
            );
            let body = &src[src.find("async fn archive_family(").expect("the cascade")..];
            let check = body.find("change_claim_holder(").expect("the pre-check");
            let begin = body.find(".begin()").expect("the family transaction");
            assert!(
                check < begin,
                "the claim check must run before the transaction"
            );
        }
    }
}
