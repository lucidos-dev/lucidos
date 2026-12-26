use crate::workspace_operation::{
    OperationKind, ReadKind, ReadRequest, WorkspaceOperation, WorkspaceOperationClaim,
};
use crate::{Claim, StampKey};
use std::collections::BTreeMap;

#[test]
fn envelopes_bind_the_nonce_routing_identity_and_complete_operation() {
    use crate::workspace_operation::{OperationEnvelope, RoutingRequest};
    let envelope = OperationEnvelope {
        request: RoutingRequest {
            via: None,
            to: Some("target".into()),
            operation: WorkspaceOperation::Read {
                request: read(ReadKind::ThreadMessages, Some("thread-1")),
            },
        },
        caller_gateway: "source-gateway".into(),
        caller_workspace: "source".into(),
        caller_thread_id: "caller-thread".into(),
        verdict: String::new(),
        nonce: "request-1".into(),
    };
    let key = StampKey::generate().unwrap();
    let digest = envelope.digest().unwrap();
    let stamp = key.sign(Claim::WorkspaceOperation(envelope.claim(&digest)), 100);
    assert!(key.verify(
        &stamp,
        Claim::WorkspaceOperation(envelope.claim(&digest)),
        100
    ));
    let original = serde_json::to_value(&envelope).unwrap();
    for (pointer, replacement) in [
        ("/nonce", "request-2"),
        ("/caller_gateway", "forged"),
        ("/caller_workspace", "forged"),
        ("/caller_thread_id", "forged"),
        ("/verdict", "allowed"),
        ("/request/to", "other-target"),
        ("/request/via", "other-gateway"),
        ("/request/via", "local"),
        ("/request/operation/request/thread_id", "other-thread"),
    ] {
        let mut changed = original.clone();
        *changed.pointer_mut(pointer).unwrap() = replacement.into();
        let changed: OperationEnvelope = serde_json::from_value(changed).unwrap();
        let digest = changed.digest().unwrap();
        assert!(
            !key.verify(
                &stamp,
                Claim::WorkspaceOperation(changed.claim(&digest)),
                100
            ),
            "{pointer}"
        );
    }
}

fn read(kind: ReadKind, thread: Option<&str>) -> ReadRequest {
    ReadRequest {
        kind,
        thread_id: thread.map(str::to_owned),
        query: BTreeMap::new(),
    }
}

#[test]
fn read_routes_are_closed_and_cannot_escape_the_thread_path() {
    assert_eq!(
        read(ReadKind::ThreadMessages, Some("thread-1"))
            .path()
            .unwrap(),
        "/api/v1/threads/thread-1/messages"
    );
    for thread in [
        None,
        Some("../secrets"),
        Some("a%2fb"),
        Some("a?b"),
        Some(""),
    ] {
        assert!(read(ReadKind::ThreadMessages, thread).path().is_err());
    }
    assert!(read(ReadKind::Threads, Some("thread-1")).path().is_err());
    let mut request = read(ReadKind::ThreadMessages, Some("thread-1"));
    request.query.insert("path".into(), "/secrets".into());
    assert!(request.path().is_err());
}

#[test]
fn wire_operations_reject_unknown_fields_kinds_and_non_object_spawn_bodies() {
    for json in [
        r#"{"kind":"delete-thread","body":{}}"#,
        r#"{"kind":"spawn","body":[],"method":"GET"}"#,
        r#"{"kind":"spawn","body":[]}"#,
        r#"{"kind":"read","request":{"kind":"thread-messages","thread_id":"thread-1","path":"/secrets"}}"#,
    ] {
        assert!(serde_json::from_str::<WorkspaceOperation>(json).is_err());
    }
}

#[test]
fn event_filters_are_preserved_but_thread_cannot_be_overridden_in_query() {
    let mut request = read(ReadKind::Events, Some("thread-1"));
    request
        .query
        .insert("before_event_id".into(), "evt-before".into());
    request.query.insert("limit".into(), "10".into());
    let pairs = request.query_pairs().unwrap();
    assert!(pairs.contains(&("thread_id".into(), "thread-1".into())));
    assert!(pairs.contains(&("before_event_id".into(), "evt-before".into())));
    request.query.insert("thread_id".into(), "thread-2".into());
    assert!(request.query_pairs().is_err());
    let mut ladder = read(ReadKind::IntelligenceLadder, Some("thread-1"));
    ladder.query.insert("surface".into(), "codex".into());
    assert!(ladder.path().is_err());
}

#[test]
fn routed_batch_reads_preserve_only_their_allowed_query_keys() {
    for (kind, path, pairs) in [
        (
            ReadKind::Events,
            "/api/v1/events/query",
            &[
                ("thread_ids", "a,b"),
                ("event_types", "First,Second"),
                ("after_restore", "true"),
            ][..],
        ),
        (
            ReadKind::Threads,
            "/api/v1/threads/list",
            &[("parents", "a,b")][..],
        ),
        (
            ReadKind::ThreadsCount,
            "/api/v1/threads/count",
            &[("parents", "a,b")][..],
        ),
        (
            ReadKind::ThreadsLiveness,
            "/api/v1/threads/liveness",
            &[("ids", "a,b")][..],
        ),
    ] {
        let mut request = read(kind, None);
        request.query = pairs
            .iter()
            .map(|&(key, value)| (key.into(), value.into()))
            .collect();
        assert_eq!(request.path().unwrap(), path);
        assert_eq!(
            request
                .query_pairs()
                .unwrap()
                .into_iter()
                .collect::<BTreeMap<_, _>>(),
            request.query
        );
        request.query.insert("thread_id".into(), "other".into());
        assert!(request.path().is_err());
    }
    assert!(read(ReadKind::ThreadsLiveness, Some("thread-1"))
        .path()
        .is_err());
}

#[test]
fn argument_digest_is_canonical_and_covers_nested_values_array_order_and_kind() {
    let operation = |json: &str| serde_json::from_str::<WorkspaceOperation>(json).unwrap();
    let a = operation(
        r#"{"kind":"spawn","body":{"message":"hello","nested":{"a":1,"b":2},"items":[1,2]}}"#,
    );
    let b = operation(
        r#"{"body":{"items":[1,2],"nested":{"b":2,"a":1},"message":"hello"},"kind":"spawn"}"#,
    );
    assert_eq!(a.digest().unwrap(), b.digest().unwrap());
    for other in [
        r#"{"kind":"spawn","body":{"message":"hello","nested":{"a":1,"b":3},"items":[1,2]}}"#,
        r#"{"kind":"spawn","body":{"message":"hello","nested":{"a":1,"b":2},"items":[2,1]}}"#,
        r#"{"kind":"read","request":{"kind":"threads"}}"#,
    ] {
        assert_ne!(a.digest().unwrap(), operation(other).digest().unwrap());
    }
}

#[test]
fn operation_stamps_bind_every_routing_provenance_argument_and_verdict_field() {
    let key = StampKey::generate().unwrap();
    let operation = WorkspaceOperationClaim {
        kind: OperationKind::Read,
        routing_gateway: "gateway-a",
        target_workspace: "notes@cloud",
        caller_gateway: "gateway-b",
        caller_workspace: "source",
        caller_thread_id: "thread-1",
        arguments_digest: "digest-1",
        verdict: "",
    };
    let stamp = key.sign(Claim::WorkspaceOperation(operation), 1_000);
    assert!(key.verify(&stamp, Claim::WorkspaceOperation(operation), 1_000));
    for other in [
        WorkspaceOperationClaim {
            kind: OperationKind::Spawn,
            ..operation
        },
        WorkspaceOperationClaim {
            kind: OperationKind::Act,
            ..operation
        },
        WorkspaceOperationClaim {
            routing_gateway: "gateway-c",
            ..operation
        },
        WorkspaceOperationClaim {
            target_workspace: "other",
            ..operation
        },
        WorkspaceOperationClaim {
            caller_gateway: "gateway-c",
            ..operation
        },
        WorkspaceOperationClaim {
            caller_workspace: "other",
            ..operation
        },
        WorkspaceOperationClaim {
            caller_thread_id: "thread-2",
            ..operation
        },
        WorkspaceOperationClaim {
            arguments_digest: "digest-2",
            ..operation
        },
        WorkspaceOperationClaim {
            verdict: "allowed",
            ..operation
        },
    ] {
        assert!(!key.verify(&stamp, Claim::WorkspaceOperation(other), 1_000));
    }
    let device = Claim::Device {
        workspace_id: "notes@cloud",
        device_id: "source",
    };
    let spawn = Claim::WorkspaceCall {
        target_workspace: "notes@cloud",
        caller_workspace: "source",
        caller_thread_id: "thread-1",
        verdict: "allowed",
    };
    for other in [device, spawn] {
        assert!(!key.verify(&stamp, other, 1_000));
        assert!(!key.verify(
            &key.sign(other, 1_000),
            Claim::WorkspaceOperation(operation),
            1_000
        ));
    }
    assert!(!key.verify(&stamp, Claim::WorkspaceOperation(operation), 1_061));
    assert!(!StampKey::generate().unwrap().verify(
        &stamp,
        Claim::WorkspaceOperation(operation),
        1_000
    ));
}

fn act_envelope(
    request: crate::workspace_operation::ActRequest,
) -> crate::workspace_operation::OperationEnvelope {
    use crate::workspace_operation::{OperationEnvelope, RoutingRequest};
    OperationEnvelope {
        request: RoutingRequest {
            via: Some("gateway-a".into()),
            to: Some("made-workspace".into()),
            operation: WorkspaceOperation::Act { request },
        },
        caller_gateway: "gateway-a".into(),
        caller_workspace: "creator".into(),
        caller_thread_id: "caller-thread".into(),
        verdict: String::new(),
        nonce: "act-1".into(),
    }
}

#[test]
fn an_act_digest_binds_its_action_and_every_argument() {
    use crate::workspace_operation::{ActRequest, OperationEnvelope};
    let envelope = act_envelope(ActRequest::ChangeDiscard {
        change_id: "change-1".into(),
    });
    let key = StampKey::generate().unwrap();
    let digest = envelope.digest().unwrap();
    let stamp = key.sign(Claim::WorkspaceOperation(envelope.claim(&digest)), 100);
    let original = serde_json::to_value(&envelope).unwrap();
    for (pointer, replacement) in [
        ("/request/operation/request/change_id", "change-2"),
        ("/request/operation/request/action", "change-apply"),
        ("/request/to", "other-workspace"),
        ("/caller_workspace", "forged"),
        ("/caller_thread_id", "forged"),
    ] {
        let mut changed = original.clone();
        *changed.pointer_mut(pointer).unwrap() = replacement.into();
        let changed: OperationEnvelope = serde_json::from_value(changed).unwrap();
        let digest = changed.digest().unwrap();
        assert!(
            !key.verify(
                &stamp,
                Claim::WorkspaceOperation(changed.claim(&digest)),
                100
            ),
            "{pointer}"
        );
    }
}

#[test]
fn act_routes_are_closed_and_cannot_escape_their_handler() {
    use crate::workspace_operation::{ActMethod, ActRequest};
    let route = ActRequest::ChangeSetAside {
        change_id: "change-1".into(),
    }
    .resolve()
    .unwrap();
    assert_eq!(route.method, ActMethod::Post);
    assert_eq!(route.path, "/api/v1/changes/change-1/set-aside");
    let cancel = ActRequest::ThreadCancel {
        thread_id: "thread-1".into(),
    }
    .resolve()
    .unwrap();
    assert_eq!(cancel.path, "/api/v1/chat/cancel");
    assert_eq!(
        cancel.query,
        vec![("thread_id".to_owned(), "thread-1".to_owned())]
    );
    assert_eq!(
        ActRequest::SnapshotList.resolve().unwrap().method,
        ActMethod::Get
    );
    for id in ["../secrets", "a%2fb", "a?b", "", "a/b", "a#b"] {
        let request = ActRequest::ThreadArchive {
            thread_id: id.into(),
        };
        assert!(request.resolve().is_err(), "{id}");
        assert!(act_envelope(request).digest().is_err(), "{id}");
    }
    for wire in [
        serde_json::json!({"action": "change-apply", "change_id": "c", "path": "/api/v1/secrets"}),
        serde_json::json!({"action": "secret-read", "name": "token"}),
        serde_json::json!({"action": "change-apply"}),
        serde_json::json!({"method": "DELETE", "path": "/api/v1/devices"}),
    ] {
        assert!(
            serde_json::from_value::<ActRequest>(wire.clone()).is_err(),
            "{wire}"
        );
    }
    assert_eq!(
        ActRequest::ChangeBringBack {
            change_id: "c".into()
        }
        .name(),
        "change-bring-back"
    );
}

#[test]
fn an_act_digest_binds_every_new_argument() {
    use crate::workspace_operation::{ActRequest, OperationEnvelope};
    let cases: Vec<(ActRequest, Vec<(&str, serde_json::Value)>)> = vec![
        (
            ActRequest::ThreadFollowUp {
                thread_id: "t".into(),
                message: "stop".into(),
                urgent: false,
            },
            vec![
                ("message", serde_json::json!("go on")),
                ("urgent", serde_json::json!(true)),
            ],
        ),
        (
            ActRequest::CardAnswer {
                thread_id: "t".into(),
                tool_use_id: "tool-1".into(),
                option_id: Some("yes".into()),
                text: None,
            },
            vec![
                ("tool_use_id", serde_json::json!("tool-2")),
                ("option_id", serde_json::json!("no")),
            ],
        ),
        (
            ActRequest::DataWrite {
                path: "artifacts/a.txt".into(),
                content_base64: "aGk=".into(),
            },
            vec![
                ("path", serde_json::json!("artifacts/b.txt")),
                ("content_base64", serde_json::json!("aG8=")),
            ],
        ),
        (
            ActRequest::PreferenceSet {
                key: "sample_key".into(),
                value: "UTC".into(),
            },
            vec![
                ("key", serde_json::json!("other_key")),
                ("value", serde_json::json!("Europe/Oslo")),
            ],
        ),
        (
            ActRequest::StandingGrantsSet {
                contents: "Bash(ls:*)".into(),
            },
            vec![("contents", serde_json::json!("Bash(rm:*)"))],
        ),
        (
            ActRequest::SnapshotRestore {
                handle: "snap_1".into(),
                expected_workspace_id: "made-workspace".into(),
                reason: None,
            },
            vec![
                ("handle", serde_json::json!("snap_2")),
                ("expected_workspace_id", serde_json::json!("other")),
                ("reason", serde_json::json!("roll back")),
            ],
        ),
    ];
    let key = StampKey::generate().unwrap();
    for (request, changes) in cases {
        let envelope = act_envelope(request);
        let digest = envelope.digest().unwrap();
        let stamp = key.sign(Claim::WorkspaceOperation(envelope.claim(&digest)), 100);
        for (field, replacement) in changes {
            let mut changed = serde_json::to_value(&envelope).unwrap();
            changed["request"]["operation"]["request"][field] = replacement;
            let changed: OperationEnvelope = serde_json::from_value(changed).unwrap();
            let digest = changed.digest().unwrap();
            assert!(
                !key.verify(
                    &stamp,
                    Claim::WorkspaceOperation(changed.claim(&digest)),
                    100
                ),
                "{field}"
            );
        }
    }
}

#[test]
fn a_data_act_stays_on_one_data_route() {
    use crate::workspace_operation::{ActBody, ActMethod, ActRequest};
    let write = ActRequest::DataWrite {
        path: "artifacts/reports/q3 notes.md".into(),
        content_base64: "aGVsbG8=".into(),
    }
    .resolve()
    .unwrap();
    assert_eq!(write.method, ActMethod::Put);
    assert_eq!(write.path, "/api/v1/data/artifacts/reports/q3 notes.md");
    assert_eq!(write.body, ActBody::Bytes(b"hello".to_vec()));
    for path in [
        "",
        "/etc/passwd",
        "../secrets",
        "artifacts/../../x",
        "artifacts/./x",
        "artifacts//x",
        "artifacts\\x",
        "artifacts/%2e%2e/x",
        "artifacts/x?y",
        "artifacts/x#y",
        "artifacts/",
    ] {
        for request in [
            ActRequest::DataRead { path: path.into() },
            ActRequest::DataDelete { path: path.into() },
            ActRequest::DataWrite {
                path: path.into(),
                content_base64: String::new(),
            },
        ] {
            assert!(request.resolve().is_err(), "{path}");
            assert!(act_envelope(request).digest().is_err(), "{path}");
        }
    }
    for content in ["a", "aGk", "aG=k", "a?==", "a===", "aGk=aGk="] {
        let request = ActRequest::DataWrite {
            path: "artifacts/a".into(),
            content_base64: content.into(),
        };
        assert!(request.resolve().is_err(), "{content}");
    }
    let too_big = ActRequest::DataWrite {
        path: "artifacts/a".into(),
        content_base64: "A".repeat((crate::workspace_operation::MAX_ACT_WRITE_BYTES / 3 + 2) * 4),
    };
    assert!(too_big.resolve().is_err());
}

#[test]
fn new_act_routes_are_closed_and_only_reads_go_unrecorded() {
    use crate::workspace_operation::{ActBody, ActMethod, ActRequest};
    let answer = ActRequest::CardAnswer {
        thread_id: "thread-1".into(),
        tool_use_id: "tool-1".into(),
        option_id: None,
        text: Some("ship it".into()),
    }
    .resolve()
    .unwrap();
    assert_eq!(answer.path, "/api/v1/threads/thread-1/answer-question");
    assert_eq!(
        answer.body,
        ActBody::Json(serde_json::json!({
            "tool_use_id": "tool-1",
            "answer": {"kind": "FreeText", "text": "ship it"},
        }))
    );
    for (option_id, text) in [(None, None), (Some("a"), Some("b"))] {
        let request = ActRequest::CardAnswer {
            thread_id: "thread-1".into(),
            tool_use_id: "tool-1".into(),
            option_id: option_id.map(Into::into),
            text: text.map(Into::into),
        };
        assert!(request.resolve().is_err());
    }
    let set = ActRequest::PreferenceSet {
        key: "sample_key".into(),
        value: "UTC".into(),
    }
    .resolve()
    .unwrap();
    assert_eq!(
        (set.method, set.path.as_str()),
        (ActMethod::Put, "/api/v1/preferences")
    );
    assert_eq!(set.query, vec![("key".to_owned(), "sample_key".to_owned())]);
    assert!(ActRequest::PreferenceSet {
        key: "a&key=b".into(),
        value: String::new(),
    }
    .resolve()
    .is_err());
    let restore = ActRequest::SnapshotRestore {
        handle: "snap_1".into(),
        expected_workspace_id: "made".into(),
        reason: None,
    }
    .resolve()
    .unwrap();
    assert_eq!(restore.path, "/api/v1/snapshots/snap_1/restore");
    assert!(ActRequest::ThreadFollowUp {
        thread_id: "thread-1".into(),
        message: "  ".into(),
        urgent: false,
    }
    .resolve()
    .is_err());
    for read in [
        ActRequest::ChangeList,
        ActRequest::DataList { pattern: None },
        ActRequest::DataRead {
            path: "artifacts/a".into(),
        },
        ActRequest::PreferencesGet,
        ActRequest::PermissionsList { all: true },
        ActRequest::StandingGrantsGet,
        ActRequest::SnapshotList,
    ] {
        assert!(!read.resolve().unwrap().mutates(), "{}", read.name());
    }
    for write in [
        ActRequest::ChangeDiscardAll,
        ActRequest::DataDelete {
            path: "artifacts/a".into(),
        },
        ActRequest::PreferenceReset {
            key: "sample_key".into(),
        },
        ActRequest::PermissionRevoke {
            permission_id: "p".into(),
        },
        ActRequest::SnapshotCreate {
            label: None,
            keep: false,
        },
    ] {
        assert!(write.resolve().unwrap().mutates(), "{}", write.name());
    }
}

#[test]
fn a_sql_act_reaches_only_the_owning_agent_sql_route_and_only_exec_is_recorded() {
    use crate::workspace_operation::{ActBody, ActMethod, ActRequest, OWNING_AGENT_SQL_PATH};
    let sql = "SELECT id FROM threads WHERE title = 'a&sql=b'";
    let query = ActRequest::DbQuery { sql: sql.into() };
    let route = query.resolve().unwrap();
    assert_eq!(
        (route.method, route.path.as_str()),
        (ActMethod::Get, OWNING_AGENT_SQL_PATH)
    );
    assert_eq!(route.query, vec![("sql".to_owned(), sql.to_owned())]);
    assert!(!query.resolve().unwrap().mutates());
    let exec = ActRequest::DbExec { sql: sql.into() };
    let route = exec.resolve().unwrap();
    assert_eq!(
        (route.method, route.path.as_str()),
        (ActMethod::Post, OWNING_AGENT_SQL_PATH)
    );
    assert_eq!(route.body, ActBody::Json(serde_json::json!({ "sql": sql })));
    assert!(exec.resolve().unwrap().mutates());
    for sql in ["", "  ", &"x".repeat(64 * 1024 + 1)] {
        assert!(ActRequest::DbQuery { sql: sql.into() }.resolve().is_err());
        assert!(ActRequest::DbExec { sql: sql.into() }.resolve().is_err());
    }
}

#[test]
fn a_ladder_edit_resolves_only_to_its_own_ladder_post() {
    use crate::workspace_operation::{
        ActBody, ActMethod, ActRequest, IntelligenceRungPair, LadderEdit, MAX_INTELLIGENCE_RUNGS,
    };
    let edit = |edit: LadderEdit| ActRequest::IntelligenceLadderEdit {
        surface: "pi".into(),
        reason: "why".into(),
        edit,
    };
    let rung = |model: &str| IntelligenceRungPair {
        model: model.into(),
        effort: "low".into(),
    };
    for (request, verb, fields) in [
        (
            edit(LadderEdit::SetIntelligenceRungs {
                intelligence_rungs: vec![rung("a"), rung("b")],
            }),
            "rungs",
            serde_json::json!({"rungs": [
                {"model": "a", "effort": "low"}, {"model": "b", "effort": "low"}]}),
        ),
        (
            edit(LadderEdit::RemoveModel { model: "m".into() }),
            "remove-model",
            serde_json::json!({"model": "m"}),
        ),
        (edit(LadderEdit::Reset), "reset", serde_json::json!({})),
        (
            edit(LadderEdit::CopyFromChat),
            "copy-from-chat",
            serde_json::json!({}),
        ),
        (
            edit(LadderEdit::TurnOn {
                model: "m".into(),
                effort: "high".into(),
            }),
            "turn-on",
            serde_json::json!({"model": "m", "effort": "high"}),
        ),
        (
            edit(LadderEdit::TurnOff {
                model: "m".into(),
                effort: "high".into(),
            }),
            "turn-off",
            serde_json::json!({"model": "m", "effort": "high"}),
        ),
        (edit(LadderEdit::Sort), "sort", serde_json::json!({})),
        (
            edit(LadderEdit::SetDefault {
                model: "m".into(),
                effort: "high".into(),
            }),
            "default",
            serde_json::json!({"model": "m", "effort": "high"}),
        ),
    ] {
        let route = request.resolve().unwrap();
        assert_eq!(route.method, ActMethod::Post);
        assert_eq!(route.path, format!("/api/v1/intelligence-ladder/{verb}"));
        assert!(route.query.is_empty());
        let mut body = fields;
        body["surface"] = "pi".into();
        body["reason"] = "why".into();
        assert_eq!(route.body, ActBody::Json(body));
        assert_eq!(request.name(), "intelligence-ladder-edit");
    }
    for surface in ["", "..", "pi/../x", "pi?x=1"] {
        let request = ActRequest::IntelligenceLadderEdit {
            surface: surface.into(),
            reason: String::new(),
            edit: LadderEdit::Sort,
        };
        assert!(request.resolve().is_err(), "{surface:?}");
    }
    for bad in [
        edit(LadderEdit::TurnOn {
            model: " ".into(),
            effort: "high".into(),
        }),
        edit(LadderEdit::TurnOff {
            model: "m".into(),
            effort: "x".repeat(64 * 1024 + 1),
        }),
        edit(LadderEdit::RemoveModel { model: " ".into() }),
        edit(LadderEdit::SetDefault {
            model: "m".into(),
            effort: "x".repeat(64 * 1024 + 1),
        }),
        edit(LadderEdit::SetIntelligenceRungs {
            intelligence_rungs: vec![rung("a"); MAX_INTELLIGENCE_RUNGS + 1],
        }),
        ActRequest::IntelligenceLadderEdit {
            surface: "pi".into(),
            reason: "x".repeat(64 * 1024 + 1),
            edit: LadderEdit::Sort,
        },
    ] {
        assert!(bad.resolve().is_err(), "{bad:?}");
    }
    let wire = serde_json::json!({
        "action": "intelligence-ladder-edit", "surface": "pi",
        "edit": {"kind": "set-default", "model": "m", "effort": "low", "path": "/api/v1/db"},
    });
    assert!(serde_json::from_value::<ActRequest>(wire).is_err());
}
