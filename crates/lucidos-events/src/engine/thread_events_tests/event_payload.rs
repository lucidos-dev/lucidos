use super::*;
use serde_json::json;

#[test]
fn coding_agent_billing_wire_contract_replays_without_credentials() {
    let launch_id = uuid::Uuid::new_v4();
    for attribution in [
        json!({"status":"known", "provider":"claude-gateway", "source":"claude-initialize"}),
        json!({"status":"unresolved", "reason":"missing-evidence", "source":"unavailable"}),
    ] {
        let mut wire = json!({
            "type":"CodingAgentBillingObserved", "coding_agent":"claude-code",
            "launch_id":launch_id, "attribution":attribution,
        });
        let event: ThreadEvent = serde_json::from_value(wire.clone()).unwrap();
        assert!(event.is_persisted());
        assert_eq!(event.event_type(), "CodingAgentBillingObserved");
        wire["billing_mode"] = json!("unknown");
        assert_eq!(serde_json::to_value(event).unwrap(), wire);
    }
}

#[test]
fn trigger_retry_wire_shapes_survive_replay() {
    let thread_id = uuid::Uuid::new_v4();
    let entry_id = uuid::Uuid::new_v4();
    let fire_event_id = uuid::Uuid::new_v4();
    let deadline = "2030-01-01T12:00:00Z";
    let retry_of = json!({ "thread_id": thread_id, "deadline": deadline });
    let started: ThreadEvent = serde_json::from_value(json!({
        "type": "TriggerStarted", "trigger_id": "daily-report", "retry_of": retry_of,
    }))
    .unwrap();
    assert_eq!(serde_json::to_value(started).unwrap()["retry_of"], retry_of);

    let retries = std::iter::once(json!({
        "kind": "queued", "entry_id": entry_id, "deadline": deadline,
    }))
    .chain(
        [
            "already_retried",
            "fire_completed",
            "spawned_work",
            "too_old",
            "later_slot_due",
            "newer_fire",
            "trigger_unavailable",
            "request_unavailable",
            "already_queued",
        ]
        .map(|reason| json!({ "kind": "skipped", "reason": reason })),
    );
    for retry in retries {
        let wire = json!({
            "type": "TriggerRunInterrupted", "trigger_id": "daily-report",
            "trigger_name": "Daily report", "fire_event_id": fire_event_id, "retry": retry,
        });
        let event: ThreadEvent = serde_json::from_value(wire.clone()).unwrap();
        assert!(event.is_persisted());
        assert_eq!(event.event_type(), "TriggerRunInterrupted");
        assert_eq!(serde_json::to_value(event).unwrap(), wire);
    }
}

#[test]
fn old_trigger_started_is_not_a_retry() {
    let event: ThreadEvent = serde_json::from_value(json!({
        "type": "TriggerStarted", "trigger_id": "daily-report",
    }))
    .unwrap();
    let ThreadEvent::TriggerStarted { retry_of, .. } = event else {
        panic!("expected TriggerStarted");
    };
    assert!(retry_of.is_none());
}

#[test]
fn claude_code_idled_has_changes_serialization() {
    let event = ThreadEvent::CodingAgentIdled {
        has_changes: true,
        is_external_repo: false,
        requires_restart: false,
        cc_session_id: None,
        coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
        reason: None,
        worktree_path: None,
        worktree_head_sha: None,
        bg_bash_pending: false,
        turn_end: None,
    };
    let serialized = serde_json::to_value(&event).unwrap();
    assert_eq!(serialized["type"], "CodingAgentIdled");
    assert_eq!(serialized["has_changes"], true);

    let event2 = ThreadEvent::CodingAgentIdled {
        has_changes: false,
        is_external_repo: false,
        requires_restart: false,
        cc_session_id: None,
        coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
        reason: None,
        worktree_path: None,
        worktree_head_sha: None,
        bg_bash_pending: false,
        turn_end: None,
    };
    let serialized2 = serde_json::to_value(&event2).unwrap();
    assert_eq!(serialized2["type"], "CodingAgentIdled");
    assert!(
        serialized2.get("has_changes").is_none(),
        "false has_changes should be skipped"
    );

    let old_format: ThreadEvent = serde_json::from_str(r#"{"type":"CodingAgentIdled"}"#).unwrap();
    match old_format {
        ThreadEvent::CodingAgentIdled { has_changes, .. } => assert!(!has_changes),
        _ => panic!("wrong variant"),
    }
}

#[test]
fn settings_changed_row_with_a_permission_mode_still_reads() {
    let row = json!({
        "type": "CodingAgentSettingsChanged",
        "model": "sonnet",
        "permission_mode": "plan",
        "cc_session_id": "sid-1",
    });
    match serde_json::from_value::<ThreadEvent>(row).unwrap() {
        ThreadEvent::CodingAgentSettingsChanged {
            model,
            cc_session_id,
            ..
        } => {
            assert_eq!(model.as_deref(), Some("sonnet"));
            assert_eq!(cc_session_id.as_deref(), Some("sid-1"));
        }
        other => panic!("wrong variant: {other:?}"),
    }
}

#[test]
fn tool_called_description_serialization() {
    let event = ThreadEvent::ToolCalled {
        name: "read_file".into(),
        args: json!({"path": "test.txt"}),
        description: "Reading test.txt...".into(),
    };
    let serialized = serde_json::to_value(&event).unwrap();
    assert_eq!(serialized["description"], "Reading test.txt...");

    let event2 = ThreadEvent::ToolCalled {
        name: "read_file".into(),
        args: json!({"path": "test.txt"}),
        description: String::new(),
    };
    let serialized2 = serde_json::to_value(&event2).unwrap();
    assert!(
        serialized2.get("description").is_none(),
        "empty description should be skipped"
    );
}

#[test]
fn tool_called_backward_compat_no_description() {
    let old_format: ThreadEvent = serde_json::from_str(
        r#"{"type":"ToolCalled","name":"read_file","args":{"path":"test.txt"}}"#,
    )
    .unwrap();
    match old_format {
        ThreadEvent::ToolCalled {
            name, description, ..
        } => {
            assert_eq!(name, "read_file");
            assert!(
                description.is_empty(),
                "missing description should default to empty string"
            );
        }
        _ => panic!("wrong variant"),
    }
}

#[test]
fn cc_tool_called_description_serialization() {
    let event = ThreadEvent::CodingAgentToolCalled {
        name: "Read".into(),
        args: json!({"file_path": "/src/main.rs"}),
        description: "Read main.rs".into(),
        coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
        tool_use_id: String::new(),
        parent_tool_use_id: None,
        api_call_id: None,
    };
    let serialized = serde_json::to_value(&event).unwrap();
    assert_eq!(serialized["description"], "Read main.rs");

    let event2 = ThreadEvent::CodingAgentToolCalled {
        name: "Read".into(),
        args: json!({}),
        description: String::new(),
        coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
        tool_use_id: String::new(),
        parent_tool_use_id: None,
        api_call_id: None,
    };
    let serialized2 = serde_json::to_value(&event2).unwrap();
    assert!(serialized2.get("description").is_none());
}

#[test]
fn cc_tool_called_result_tool_use_id_round_trip() {
    let call = ThreadEvent::CodingAgentToolCalled {
        name: "Bash".into(),
        args: json!({"command": "ls"}),
        description: "ls".into(),
        coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
        tool_use_id: "toolu_42".into(),
        parent_tool_use_id: None,
        api_call_id: None,
    };
    let serialized = serde_json::to_value(&call).unwrap();
    assert_eq!(serialized["tool_use_id"], "toolu_42");

    let call_no_id = ThreadEvent::CodingAgentToolCalled {
        name: "Bash".into(),
        args: json!({}),
        description: String::new(),
        coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
        tool_use_id: String::new(),
        parent_tool_use_id: None,
        api_call_id: None,
    };
    assert!(serde_json::to_value(&call_no_id)
        .unwrap()
        .get("tool_use_id")
        .is_none());

    let legacy: ThreadEvent =
        serde_json::from_str(r#"{"type":"CodingAgentToolResult","name":"","result":"ok"}"#)
            .unwrap();
    match legacy {
        ThreadEvent::CodingAgentToolResult {
            tool_use_id,
            success,
            outcome,
            summary,
            ..
        } => {
            assert!(tool_use_id.is_empty());
            assert!(success);
            assert_eq!(outcome, None);
            assert_eq!(summary, None);
        }
        _ => panic!("wrong variant"),
    }
}

#[test]
fn cc_tool_called_parent_tool_use_id_round_trip() {
    let sub_call = ThreadEvent::CodingAgentToolCalled {
        name: "Bash".into(),
        args: json!({}),
        description: String::new(),
        coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
        tool_use_id: "toolu_1".into(),
        parent_tool_use_id: Some("toolu_agent".into()),
        api_call_id: None,
    };
    let serialized = serde_json::to_value(&sub_call).unwrap();
    assert_eq!(serialized["parent_tool_use_id"], "toolu_agent");
    let read_back: ThreadEvent = serde_json::from_value(serialized).unwrap();
    assert!(matches!(
        read_back,
        ThreadEvent::CodingAgentToolCalled { parent_tool_use_id: Some(ref p), .. } if p == "toolu_agent"
    ));

    let own_call = ThreadEvent::CodingAgentToolCalled {
        name: "Bash".into(),
        args: json!({}),
        description: String::new(),
        coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
        tool_use_id: "toolu_1".into(),
        parent_tool_use_id: None,
        api_call_id: None,
    };
    assert!(serde_json::to_value(&own_call)
        .unwrap()
        .get("parent_tool_use_id")
        .is_none());
}

#[test]
fn cc_tool_called_api_call_id_round_trip() {
    let call = ThreadEvent::CodingAgentToolCalled {
        name: "Bash".into(),
        args: json!({}),
        description: String::new(),
        coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
        tool_use_id: "toolu_1".into(),
        parent_tool_use_id: None,
        api_call_id: Some("msg_1".into()),
    };
    let serialized = serde_json::to_value(&call).unwrap();
    assert_eq!(serialized["api_call_id"], "msg_1");
    let read_back: ThreadEvent = serde_json::from_value(serialized).unwrap();
    assert!(matches!(
        read_back,
        ThreadEvent::CodingAgentToolCalled { api_call_id: Some(ref id), .. } if id == "msg_1"
    ));

    let legacy: ThreadEvent = serde_json::from_str(
        r#"{"type":"CodingAgentToolCalled","name":"Bash","args":{},"tool_use_id":"t"}"#,
    )
    .unwrap();
    assert!(matches!(
        legacy,
        ThreadEvent::CodingAgentToolCalled {
            api_call_id: None,
            ..
        }
    ));
    assert!(serde_json::to_value(&legacy)
        .unwrap()
        .get("api_call_id")
        .is_none());
}

#[test]
fn legacy_rows_without_parent_tool_use_id_read_as_top_level() {
    let result: ThreadEvent = serde_json::from_str(
        r#"{"type":"CodingAgentToolResult","name":"Bash","result":"ok","tool_use_id":"t"}"#,
    )
    .unwrap();
    assert!(matches!(
        result,
        ThreadEvent::CodingAgentToolResult {
            parent_tool_use_id: None,
            ..
        }
    ));
    let call: ThreadEvent =
        serde_json::from_str(r#"{"type":"CodingAgentToolCalled","name":"Read","args":{}}"#)
            .unwrap();
    assert!(matches!(
        call,
        ThreadEvent::CodingAgentToolCalled {
            parent_tool_use_id: None,
            ..
        }
    ));
    let text: ThreadEvent =
        serde_json::from_str(r#"{"type":"CodingAgentTextStreamed","text":"hi"}"#).unwrap();
    assert!(matches!(
        text,
        ThreadEvent::CodingAgentTextStreamed {
            parent_tool_use_id: None,
            progress_note: false,
            ..
        }
    ));
}

#[test]
fn cc_text_progress_note_round_trips_and_is_omitted_on_prose() {
    let event = |progress_note| ThreadEvent::CodingAgentTextStreamed {
        text: "I mapped the flow.".into(),
        coding_agent: crate::engine::thread_events::CodingAgent::ClaudeCode,
        parent_tool_use_id: None,
        progress_note,
    };
    let note = serde_json::to_value(event(true)).unwrap();
    assert_eq!(note["progress_note"], true);
    assert!(matches!(
        serde_json::from_value(note).unwrap(),
        ThreadEvent::CodingAgentTextStreamed {
            progress_note: true,
            ..
        }
    ));
    let prose = serde_json::to_value(event(false)).unwrap();
    assert!(prose.get("progress_note").is_none());
}

#[test]
fn cc_tool_called_backward_compat_no_description() {
    let old_format: ThreadEvent =
        serde_json::from_str(r#"{"type":"CodingAgentToolCalled","name":"Read","args":{}}"#)
            .unwrap();
    match old_format {
        ThreadEvent::CodingAgentToolCalled {
            name, description, ..
        } => {
            assert_eq!(name, "Read");
            assert!(description.is_empty());
        }
        _ => panic!("wrong variant"),
    }
}

#[test]
fn message_received_with_image_hashes() {
    let event = ThreadEvent::MessageReceived {
        provider: None,
        reaction_event_id: None,
        voice_session_id: None,
        wake_mode: None,
        text: "look at this".into(),
        user_image_hashes: vec!["abcd1234".into(), "ef567890".into()],
        device_id: Some("phone-1".into()),
        image_description: Some("a cat".into()),
        parent_thread_id: None,
        spawning_event_id: None,
        mode: ActorMode::Human,
        model: None,
        reasoning_effort: None,
        origin: None,
    };
    let payload = event.to_payload(&EventMeta::NONE);
    assert_eq!(payload["text"], "look at this");
    assert_eq!(payload["user_image_hashes"][0], "abcd1234");
    assert_eq!(payload["user_image_hashes"][1], "ef567890");
    assert!(
        payload.get("images").is_none(),
        "legacy `images` field must not appear in the new shape"
    );
    assert_eq!(payload["device_id"], "phone-1");
    assert_eq!(payload["image_description"], "a cat");
}

#[test]
fn message_received_without_optional_fields() {
    let event = ThreadEvent::MessageReceived {
        provider: None,
        reaction_event_id: None,
        voice_session_id: None,
        wake_mode: None,
        text: "hello".into(),
        user_image_hashes: vec![],
        device_id: None,
        image_description: None,
        parent_thread_id: None,
        spawning_event_id: None,
        mode: ActorMode::Human,
        model: None,
        reasoning_effort: None,
        origin: None,
    };
    let payload = event.to_payload(&EventMeta::NONE);
    assert_eq!(payload["text"], "hello");
    assert!(
        payload.get("user_image_hashes").is_none(),
        "empty user_image_hashes should be skipped"
    );
    assert!(
        payload.get("device_id").is_none(),
        "None device_id should be skipped"
    );
}

#[test]
fn trigger_started_with_details() {
    let event = ThreadEvent::TriggerStarted {
        retry_of: None,
        provider: None,
        trigger_id: "t-1".into(),
        trigger_name: Some("daily-report".into()),
        prompt: Some("Run the daily report".into()),
        invocation: Some(TriggerInvocation::Schedule),
        origin: None,
        go_to_review: false,
        model: None,
        reasoning_effort: None,
        continue_key: None,
    };
    let payload = event.to_payload(&EventMeta::NONE);
    assert_eq!(payload["trigger_id"], "t-1");
    assert_eq!(payload["trigger_name"], "daily-report");
    assert_eq!(payload["prompt"], "Run the daily report");
    assert_eq!(payload["invocation"]["kind"], "Schedule");
}

#[test]
fn trigger_started_event_invocation_serializes_event_type_and_id() {
    let event_id = uuid::Uuid::new_v4();
    let event = ThreadEvent::TriggerStarted {
        retry_of: None,
        provider: None,
        trigger_id: "t-2".into(),
        trigger_name: Some("sleep-import".into()),
        prompt: Some("Import overnight sleep data".into()),
        invocation: Some(TriggerInvocation::Event {
            event_type: "DataImported".into(),
            event_id: Some(event_id),
            thread_id: None,
        }),
        origin: None,
        go_to_review: false,
        model: None,
        reasoning_effort: None,
        continue_key: None,
    };
    let payload = event.to_payload(&EventMeta::NONE);
    assert_eq!(payload["invocation"]["kind"], "Event");
    assert_eq!(payload["invocation"]["event_type"], "DataImported");
    assert_eq!(payload["invocation"]["event_id"], event_id.to_string());
}

#[test]
fn trigger_started_legacy_task_id_alias_deserializes() {
    let json = r#"{"type":"TriggerStarted","task_id":"old","task_name":"legacy"}"#;
    let event: ThreadEvent = serde_json::from_str(json).unwrap();
    match event {
        ThreadEvent::TriggerStarted {
            trigger_id,
            trigger_name,
            ..
        } => {
            assert_eq!(trigger_id, "old");
            assert_eq!(trigger_name.as_deref(), Some("legacy"));
        }
        _ => panic!("expected TriggerStarted"),
    }
}

#[test]
fn change_proposed_new_format() {
    let event = ThreadEvent::ChangeProposed {
        content: Default::default(),
        change_id: "c-1".into(),
        description: Some("Fix the bug".into()),
        files: vec!["src/main.rs".into()],
        requires_restart: true,
        origin: None,
        commit_sha: None,
        branch_name: String::new(),
        repo_root: String::new(),
        hardened: false,
        incomplete: false,
        set_aside: false,
        path: String::new(),
        diff: String::new(),
    };
    let payload = event.to_payload(&EventMeta::NONE);
    assert_eq!(payload["change_id"], "c-1");
    assert_eq!(payload["description"], "Fix the bug");
    assert_eq!(payload["requires_restart"], true);
    assert!(payload.get("path").is_none());
    assert!(payload.get("diff").is_none());
    assert!(
        payload.get("incomplete").is_none(),
        "incomplete=false (the common case) must skip serialization to keep \
             new event payloads byte-compatible with pre-field DB rows"
    );
}

#[test]
fn response_failed_reads_old_rows_and_round_trips_agent_exit() {
    let old: ThreadEvent =
        serde_json::from_value(json!({ "type": "ResponseFailed", "error": "boom" })).unwrap();
    assert!(matches!(
        old,
        ThreadEvent::ResponseFailed {
            agent_exit: None,
            provider_error: None,
            ..
        }
    ));
    assert_eq!(
        serde_json::to_value(&old).unwrap(),
        json!({ "type": "ResponseFailed", "error": "boom" }),
        "no agent_exit means no new key on the wire"
    );

    let exit = ThreadEvent::ResponseFailed {
        error: "could not load settings".into(),
        spend_cap: None,
        agent_exit: Some(CodingAgentExit {
            stage: CodingAgentExitStage::Startup,
            code: Some(1),
        }),
        provider_error: None,
    };
    let wire = serde_json::to_value(&exit).unwrap();
    assert_eq!(wire["agent_exit"], json!({ "stage": "startup", "code": 1 }));
    assert!(wire.get("provider_error").is_none());
    let read_back = serde_json::from_value::<ThreadEvent>(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(&read_back).unwrap(), wire);
}

#[test]
fn a_failure_with_a_provider_error_round_trips_and_an_old_row_still_reads() {
    let blocked = ThreadEvent::ResponseFailed {
        error: "This request was blocked by our safety systems.".into(),
        spend_cap: None,
        agent_exit: None,
        provider_error: Some(ProviderError {
            code: "misalignment_policy_violation".into(),
            detail: None,
            status: None,
        }),
    };
    let wire = serde_json::to_value(&blocked).unwrap();
    assert_eq!(
        wire["provider_error"],
        json!({ "code": "misalignment_policy_violation" })
    );
    let read_back = serde_json::from_value::<ThreadEvent>(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(&read_back).unwrap(), wire);

    let old_row = json!({ "type": "ResponseFailed", "error": "boom" });
    let ThreadEvent::ResponseFailed { provider_error, .. } =
        serde_json::from_value::<ThreadEvent>(old_row).unwrap()
    else {
        panic!("expected ResponseFailed");
    };
    assert_eq!(provider_error, None);
}

#[test]
fn change_content_wire_contract_and_legacy_default() {
    use crate::engine::thread_events::ChangeContent;
    for event_type in ["ChangeProposed", "ChangeApplied"] {
        let legacy: ThreadEvent = serde_json::from_value(json!({"type": event_type})).unwrap();
        assert_eq!(serde_json::to_value(legacy).unwrap()["content"], "code");
        let event: ThreadEvent =
            serde_json::from_value(json!({"type": event_type, "content": "plan-only"})).unwrap();
        match &event {
            ThreadEvent::ChangeProposed { content, .. }
            | ThreadEvent::ChangeApplied { content, .. } => {
                assert_eq!(*content, ChangeContent::PlanOnly)
            }
            _ => unreachable!(),
        }
        assert_eq!(serde_json::to_value(event).unwrap()["content"], "plan-only");
    }
}

#[test]
fn change_apply_failed_accepts_legacy_rows_without_landing_metadata() {
    let event: ThreadEvent = serde_json::from_value(json!({
        "type": "ChangeApplyFailed", "change_id": "change", "error": "merge refused",
    }))
    .unwrap();
    let wire = serde_json::to_value(event).unwrap();
    assert!(wire.get("pre_merge_sha").is_none());
    assert!(wire.get("post_merge_sha").is_none());
    assert!(wire.get("landing_merge_sha").is_none());
}

#[test]
fn change_apply_requested_accepts_legacy_rows_without_attempt_or_commit_sha() {
    let event: ThreadEvent = serde_json::from_value(json!({
        "type": "ChangeApplyRequested",
        "change_id": "change-1",
        "branch_name": "claude-code/test",
        "repo_root": "/repo",
    }))
    .unwrap();
    match &event {
        ThreadEvent::ChangeApplyRequested {
            attempt,
            commit_sha,
            snapshot_sha,
            files,
            batch_id,
            ..
        } => {
            assert_eq!(*attempt, 0);
            assert!(commit_sha.is_none());
            assert!(snapshot_sha.is_none());
            assert!(files.is_none());
            assert!(batch_id.is_none());
        }
        other => panic!("unexpected variant: {other:?}"),
    }
    let wire = serde_json::to_value(event).unwrap();
    assert_eq!(wire["attempt"], 0);
    assert!(wire.get("commit_sha").is_none());
    assert!(wire.get("batch_id").is_none());
}

#[test]
fn change_apply_answered_round_trips_and_tolerates_unknown_status() {
    use crate::engine::thread_events::ApplyAnswerStatus;
    let event = ThreadEvent::ChangeApplyAnswered {
        change_id: "change-1".into(),
        status: ApplyAnswerStatus::Queued,
        request_sequence: Some(42),
    };
    let wire = serde_json::to_value(&event).unwrap();
    assert_eq!(wire["type"], "ChangeApplyAnswered");
    assert_eq!(wire["change_id"], "change-1");
    assert_eq!(wire["status"], "queued");
    assert_eq!(wire["request_sequence"], 42);

    let future: ThreadEvent = serde_json::from_value(json!({
        "type": "ChangeApplyAnswered",
        "change_id": "change-1",
        "status": "brand_new_status",
    }))
    .unwrap();
    match future {
        ThreadEvent::ChangeApplyAnswered {
            change_id,
            status,
            request_sequence,
        } => {
            assert_eq!(change_id, "change-1");
            assert_eq!(status, ApplyAnswerStatus::Unknown);
            assert_eq!(request_sequence, None);
        }
        other => panic!("unexpected variant: {other:?}"),
    }
}
