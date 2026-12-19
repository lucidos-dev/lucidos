use super::*;
use crate::engine::thread_events::{CodingAgent, UnproposedReason};

async fn emit(bus: &EventBus, thread_id: Uuid, event: ThreadEvent) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event,
        meta: EventMeta::NONE,
    })
    .await
    .unwrap();
}

fn reply(text: &str) -> ThreadEvent {
    ThreadEvent::ResponseGenerated {
        text: text.into(),
        images: vec![],
        model: None,
        reasoning_effort: None,
    }
}

fn withheld(reason: UnproposedReason) -> ThreadEvent {
    ThreadEvent::ProposalWithheld {
        hook_refusal: None,
        branch_name: "claude-code/test".into(),
        files: vec!["README.md".into()],
        reason,
        agent_returns: false,
    }
}

fn idled(head: &str) -> ThreadEvent {
    ThreadEvent::CodingAgentIdled {
        has_changes: true,
        is_external_repo: false,
        requires_restart: false,
        cc_session_id: None,
        coding_agent: CodingAgent::ClaudeCode,
        reason: None,
        worktree_path: None,
        worktree_head_sha: Some(head.into()),
        bg_bash_pending: false,
        turn_end: None,
    }
}

async fn reports_on(pool: &PgPool, parent_id: Uuid) -> Vec<(String, serde_json::Value)> {
    sqlx::query_as(
        "SELECT event_type, payload FROM events WHERE aggregate = 'thread' \
           AND aggregate_id = $1 AND event_type IN ('ChildThreadCompleted', 'ChildReportFiled') \
         ORDER BY sequence",
    )
    .bind(parent_id.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
}

fn wakes_of(rx: &mut tokio::sync::mpsc::UnboundedReceiver<ParentCallback>, parent: Uuid) -> usize {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|callback| callback.parent_thread_id == parent)
        .count()
}

/// The turn a sub-thread's card starts writes no start event of its own. Its
/// clean finish still owes the parent a report, filed or waking per mode.
#[tokio::test]
async fn an_integrated_child_woken_by_its_own_child_reports_its_clean_finish() {
    for (mode, wakes) in [
        (WakeMode::Wake, true),
        (WakeMode::WakeWhenAllDone, true),
        (WakeMode::NoWake, false),
    ] {
        let (pool, db_name) = setup_test_db().await;
        let (bus, mut callback_rx) = EventBus::new(pool.clone());
        let parent_id = crate::test_support::seed_coding_thread(&bus, None).await;
        let child_id = Uuid::new_v4();
        spawn_child_of(
            &bus,
            parent_id,
            child_id,
            EventChannel::CodingAgent,
            Some(mode),
        )
        .await;
        emit_cc_session_started(&bus, child_id).await;
        sqlx::query(
            "UPDATE thread_summaries SET coding_agent_integrated = TRUE WHERE thread_id = $1",
        )
        .bind(child_id)
        .execute(&pool)
        .await
        .unwrap();

        emit(&bus, child_id, reply("Hardening is underway.")).await;
        emit(&bus, child_id, withheld(UnproposedReason::HardeningMissing)).await;
        emit(&bus, child_id, idled("unhardened-head")).await;
        assert_eq!(
            wakes_of(&mut callback_rx, parent_id),
            1,
            "{mode:?}: the hold"
        );

        let reviewer_id = Uuid::new_v4();
        spawn_child_of(&bus, child_id, reviewer_id, EventChannel::Chat, None).await;
        emit(&bus, reviewer_id, reply("Review verdict: no findings.")).await;
        assert_eq!(
            wakes_of(&mut callback_rx, child_id),
            1,
            "{mode:?}: the review wakes the child"
        );

        emit_cc_session_started(&bus, child_id).await;
        sqlx::query(
            "INSERT INTO hardened_branches (repo_root, branch_name, head_sha) \
             VALUES ('/fixture', 'claude-code/test', 'hardened-head')",
        )
        .execute(&pool)
        .await
        .unwrap();
        emit(&bus, child_id, reply("Hardened and ready to merge.")).await;
        emit(
            &bus,
            child_id,
            withheld(UnproposedReason::IntegratedIntoParent),
        )
        .await;
        emit(&bus, child_id, idled("hardened-head")).await;

        let reports = reports_on(&pool, parent_id).await;
        assert_eq!(reports.len(), 2, "{mode:?}: one hold, one clean report");
        assert_eq!(reports[0].0, "ChildThreadCompleted", "{mode:?}");
        assert_eq!(reports[0].1["status"], "failure", "{mode:?}");
        let (kind, clean) = &reports[1];
        let expected_kind = if wakes {
            "ChildThreadCompleted"
        } else {
            "ChildReportFiled"
        };
        assert_eq!(kind, expected_kind, "{mode:?}");
        assert_eq!(clean["status"], "success", "{mode:?}");
        assert_eq!(
            clean["integrated_branch"]["branch_name"], "claude-code/test",
            "{mode:?}"
        );
        assert_eq!(
            clean["integrated_branch"]["head_sha"], "hardened-head",
            "{mode:?}"
        );
        assert_eq!(
            wakes_of(&mut callback_rx, parent_id),
            usize::from(wakes),
            "{mode:?}: the clean report"
        );

        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}
