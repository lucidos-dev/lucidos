use super::msg_helpers::*;
use super::*;
use crate::core::changes::ChangeStatus;

#[test]
fn build_session_messages_excludes_dismissed_child_thread_completed() {
    use chrono::Utc;
    let now = Utc::now();
    let cc_event_id = Uuid::new_v4();
    let events = vec![
        EventRow {
            id: Uuid::new_v4(),
            event_type: "MessageReceived".into(),
            payload: json!({"text": "Run pipeline"}),
            created: now,
            thread_id: None,
            sequence: Some(1),
        },
        EventRow {
            id: cc_event_id,
            event_type: "ChildThreadCompleted".into(),
            payload: json!({
                "child_thread_id": Uuid::new_v4().to_string(),
                "child_thread_title": "Step 1",
                "status": "success",
                "summary": "all green",
                "pending_change_ids": [],
            }),
            created: now + chrono::Duration::seconds(1),
            thread_id: None,
            sequence: Some(2),
        },
        EventRow {
            id: Uuid::new_v4(),
            event_type: "ContextDismissed".into(),
            payload: json!({"dismissed_event_id": cc_event_id.to_string()}),
            created: now + chrono::Duration::seconds(2),
            thread_id: None,
            sequence: Some(3),
        },
    ];
    let msgs = build_session_messages(&events);
    assert!(
        !msgs
            .iter()
            .any(|m| m.content.contains("[CHILD THREAD COMPLETED]")),
        "dismissed ChildThreadCompleted must not appear in projected messages: {:?}",
        msgs.iter().map(|m| &m.content).collect::<Vec<_>>()
    );
}

#[test]
fn build_session_messages_projects_undismissed_child_thread_completed() {
    use chrono::Utc;
    let now = Utc::now();
    let child_id = Uuid::new_v4();
    let cc_event_id = Uuid::new_v4();
    let events = vec![EventRow {
        id: cc_event_id,
        event_type: "ChildThreadCompleted".into(),
        payload: json!({
            "child_thread_id": child_id.to_string(),
            "child_thread_title": "Nightly",
            "status": "success",
            "summary": "all green",
            "pending_change_ids": ["change-1"],
        }),
        created: now,
        thread_id: None,
        sequence: Some(1),
    }];
    let msgs = build_session_messages(&events);
    let cc = msgs
        .iter()
        .find(|m| m.content.contains("[CHILD THREAD COMPLETED]"))
        .expect("child thread completed message");
    assert_eq!(cc.role, "user");
    assert!(cc.content.contains("success"));
    assert!(cc.content.contains("Nightly"));
    assert!(cc.content.contains("all green"));
    assert!(cc.content.contains("change-1"));
    let expected = format!("event_id: {}", cc_event_id);
    assert!(
        cc.content.contains(&expected),
        "projection must surface the event_id; got:\n{}",
        cc.content
    );
    assert!(
        cc.content.contains("session can finish") && cc.content.contains("child subprocess"),
        "projection must carry the 'session can finish' guard rail; got:\n{}",
        cc.content
    );
}

#[test]
fn build_session_messages_projects_child_thread_stopped_as_alive() {
    use chrono::Utc;
    let child_id = Uuid::new_v4();
    let event_id = Uuid::new_v4();
    let events = vec![EventRow {
        id: event_id,
        event_type: "ChildThreadStopped".into(),
        payload: json!({
            "child_thread_id": child_id.to_string(),
            "child_thread_title": "Fix the ticket",
        }),
        created: Utc::now(),
        thread_id: None,
        sequence: Some(1),
    }];
    let msgs = build_session_messages(&events);
    let note = msgs
        .iter()
        .find(|m| m.content.contains("[CHILD THREAD STOPPED]"))
        .expect("child thread stopped message");
    assert_eq!(note.role, "user");
    for needle in [
        child_id.to_string(),
        format!("event_id: {event_id}"),
        "Fix the ticket".to_string(),
        "NOT finished".to_string(),
        "[CHILD THREAD COMPLETED]".to_string(),
        "do not roll back".to_string(),
    ] {
        assert!(
            note.content.contains(&needle),
            "missing {needle:?} in:\n{}",
            note.content
        );
    }
}

#[test]
fn build_session_messages_projects_a_filed_report_with_its_note() {
    use chrono::Utc;
    let child_id = Uuid::new_v4();
    let change_id = Uuid::new_v4();
    let events = vec![EventRow {
        id: Uuid::new_v4(),
        event_type: "ChildReportFiled".into(),
        payload: json!({
            "child_thread_id": child_id.to_string(),
            "child_thread_title": "Check the venue",
            "status": "success",
            "summary": "It opens at nine.",
            "pending_change_ids": [change_id.to_string()],
        }),
        created: Utc::now(),
        thread_id: None,
        sequence: Some(1),
    }];
    assert_eq!(super::build::reported_change_ids(&events), vec![change_id]);
    let msgs = build_session_messages(&events);
    let report = msgs
        .iter()
        .find(|m| m.content.contains("[CHILD THREAD REPORT FILED]"))
        .expect("filed report message");
    assert_eq!(report.role, "user");
    for needle in [
        child_id.to_string(),
        "completed (success)".to_string(),
        "It opens at nine.".to_string(),
        super::build::REPORT_FILED_NOTE.trim().to_string(),
    ] {
        assert!(
            report.content.contains(&needle),
            "missing {needle:?} in:\n{}",
            report.content
        );
    }
}

#[test]
fn build_session_messages_projects_child_thread_detached_as_moved_out() {
    use chrono::Utc;
    let child_id = Uuid::new_v4();
    let events = vec![EventRow {
        id: Uuid::new_v4(),
        event_type: "ChildThreadDetached".into(),
        payload: json!({
            "child_thread_id": child_id.to_string(),
            "child_thread_title": "Fix the ticket",
        }),
        created: Utc::now(),
        thread_id: None,
        sequence: Some(1),
    }];
    let msgs = build_session_messages(&events);
    let note = msgs
        .iter()
        .find(|m| m.content.contains("[CHILD THREAD MOVED OUT]"))
        .expect("child thread moved-out message");
    assert_eq!(note.role, "user");
    for needle in [
        child_id.to_string(),
        "Fix the ticket".to_string(),
        "no longer your child".to_string(),
        "Do not wait for it or respawn it".to_string(),
    ] {
        assert!(
            note.content.contains(&needle),
            "missing {needle:?} in:\n{}",
            note.content
        );
    }
}

#[test]
fn a_canceled_card_reads_as_the_users_final_word() {
    use chrono::Utc;
    let events = vec![EventRow {
        id: Uuid::new_v4(),
        event_type: "ChildThreadCompleted".into(),
        payload: json!({
            "child_thread_id": Uuid::new_v4().to_string(),
            "status": "canceled",
            "summary": "The user archived this child thread.",
        }),
        created: Utc::now(),
        thread_id: None,
        sequence: Some(1),
    }];
    let msgs = build_session_messages(&events);
    let card = &msgs[0].content;
    assert!(card.contains(" canceled\n"), "got:\n{card}");
    assert!(!card.contains("user stop"), "got:\n{card}");
}

#[test]
fn child_completed_block_lists_sub_thread_changes_apart_from_its_own() {
    use chrono::Utc;
    let (settled_change, working_change) = (Uuid::new_v4(), Uuid::new_v4());
    let (settled_thread, working_thread) = (Uuid::new_v4(), Uuid::new_v4());
    let row = |payload: serde_json::Value| EventRow {
        id: Uuid::new_v4(),
        event_type: "ChildThreadCompleted".into(),
        payload,
        created: Utc::now(),
        thread_id: None,
        sequence: Some(1),
    };
    let block = format_child_thread_completed_block(
        &row(json!({
            "child_thread_id": Uuid::new_v4().to_string(),
            "child_thread_title": "orchestrator",
            "status": "success",
            "summary": "handed over",
            "sub_thread_pending_changes": [
                {
                    "change_id": settled_change,
                    "thread_id": settled_thread,
                    "thread_title": "milestone 9b",
                    "thread_unsettled": false,
                },
                {
                    "change_id": working_change,
                    "thread_id": working_thread,
                    "thread_unsettled": true,
                },
            ],
        })),
        &ChangeStatuses::new(),
    );
    assert!(
        block.contains("Pending changes: none\nPending changes in its sub-threads"),
        "the own line stays, and the sub-thread section follows it; got:\n{block}"
    );
    assert!(
        block.contains(&format!(
            "- {settled_change} from sub-thread \"milestone 9b\" ({settled_thread}): settled"
        )),
        "got:\n{block}"
    );
    assert!(
        block.contains(&format!(
            "- {working_change} from sub-thread \"untitled\" ({working_thread}): still working"
        )),
        "got:\n{block}"
    );

    let plain = format_child_thread_completed_block(
        &row(json!({
            "child_thread_id": Uuid::new_v4().to_string(),
            "status": "success",
            "summary": "done",
        })),
        &ChangeStatuses::new(),
    );
    assert!(!plain.contains("sub-threads"), "got:\n{plain}");
}

#[test]
fn child_completed_block_names_the_branch_an_integrated_child_hands_up() {
    let block = format_child_thread_completed_block(
        &child_report_row(json!({
            "child_thread_id": Uuid::new_v4().to_string(),
            "status": "success",
            "summary": "fixed the follow-up",
            "integrated_branch": {
                "branch_name": "claude-code/follow-up",
                "head_sha": "0123abcd",
            },
        })),
        &ChangeStatuses::new(),
    );
    assert!(
        block.contains("Integrated branch: claude-code/follow-up at 0123abcd."),
        "got:\n{block}"
    );
    assert!(
        block.contains("`git merge 0123abcd`")
            && !block.contains("`git merge claude-code/follow-up`"),
        "got:\n{block}"
    );
    assert!(block.contains("after all intended slices are integrated"));
    let plain = format_child_thread_completed_block(
        &child_report_row(json!({
            "child_thread_id": Uuid::new_v4().to_string(),
            "status": "success",
            "summary": "done",
        })),
        &ChangeStatuses::new(),
    );
    assert!(!plain.contains("Integrated branch"), "got:\n{plain}");
}

#[test]
fn never_started_child_report_has_no_thread_address_or_follow_up_instruction() {
    let reserved = Uuid::new_v4();
    let payload = json!({"child_thread_id": reserved, "child_thread_title": "Review the slice", "status": "canceled", "never_started": true});
    for kind in ["ChildThreadCompleted", "ChildReportFiled"] {
        let mut row = child_report_row(payload.clone());
        row.event_type = kind.into();
        let block = format_child_thread_completed_block(&row, &ChangeStatuses::new());
        assert!(block.contains("Review the slice"));
        assert!(block.contains("Canceled before start"));
        assert!(!block.contains(&reserved.to_string()));
        assert!(!block.contains("run_thread"));
    }
}

fn child_report_row(payload: serde_json::Value) -> EventRow {
    EventRow {
        id: Uuid::new_v4(),
        event_type: "ChildThreadCompleted".into(),
        payload,
        created: chrono::Utc::now(),
        thread_id: None,
        sequence: Some(1),
    }
}

#[test]
fn child_completed_block_names_what_became_of_each_change_since() {
    let (applied, waiting, discarded) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let sub_thread = Uuid::new_v4();
    let report = child_report_row(json!({
        "child_thread_id": Uuid::new_v4().to_string(),
        "status": "success",
        "summary": "3 commits, change pending your Apply",
        "pending_change_ids": [applied, waiting],
        "sub_thread_pending_changes": [{
            "change_id": discarded,
            "thread_id": sub_thread,
            "thread_title": "helper",
            "thread_unsettled": false,
        }],
    }));
    let statuses = ChangeStatuses::from([
        (applied, Some(ChangeStatus::Applied)),
        (waiting, Some(ChangeStatus::Pending)),
        (discarded, Some(ChangeStatus::Discarded)),
    ]);

    let block = format_child_thread_completed_block(&report, &statuses);

    assert!(
        block.contains(&format!(
            "Pending changes: {applied} (now applied), {waiting}\n"
        )),
        "an applied change says so, a pending one reads as before; got:\n{block}"
    );
    assert!(
        block.contains(&format!(
            "- {discarded} from sub-thread \"helper\" ({sub_thread}): now discarded"
        )),
        "the frozen sub-thread state gives way to the change's own; got:\n{block}"
    );
    assert!(
        block.contains(CHANGES_MOVED_ON_NOTE),
        "the card overrides the summary's stale claim; got:\n{block}"
    );

    let unchanged = format_child_thread_completed_block(&report, &ChangeStatuses::new());
    assert!(
        unchanged.contains(&format!("Pending changes: {applied}, {waiting}\n")),
        "got:\n{unchanged}"
    );
    assert!(!unchanged.contains("now "), "got:\n{unchanged}");
    assert!(
        !unchanged.contains(CHANGES_MOVED_ON_NOTE),
        "got:\n{unchanged}"
    );
}

#[tokio::test]
async fn store_built_messages_read_each_reported_change_as_it_is_now() {
    use crate::test_support::{setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let change_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO changes (id, request_id, branch_name, repo_root, status) \
         VALUES ($1, $2, 'b-applied', '/repo', 'applied')",
    )
    .bind(change_id)
    .bind(Uuid::new_v4())
    .execute(&pool)
    .await
    .expect("insert an applied change");
    let deleted_id = Uuid::new_v4();
    let events = vec![child_report_row(json!({
        "child_thread_id": Uuid::new_v4().to_string(),
        "status": "success",
        "summary": "pending your Apply",
        "pending_change_ids": [change_id, deleted_id],
    }))];

    let messages = EventStore::new(pool.clone())
        .build_messages_now(&events)
        .await;

    assert_eq!(messages.len(), 1);
    assert!(
        messages[0].content.contains(&format!(
            "Pending changes: {change_id} (now applied), {deleted_id} (now deleted)"
        )),
        "got:\n{}",
        messages[0].content
    );
    teardown_test_db(&db).await;
}
