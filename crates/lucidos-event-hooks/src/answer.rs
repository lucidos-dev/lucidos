use lucidos_core::core::event_hooks::{
    HookAction, HookChoice, HookTrace, Refusal, RefusalCause, ReturnedEvent,
    HOOK_TRACE_EVIDENCE_LIMIT,
};
use lucidos_core::core::event_subscription::validate_emittable_event_type;
use lucidos_core::core::{redact_subprocess_output_in_json, sanitize_for_jsonb};
use serde::Deserialize;
use serde_json::Value;

use crate::json_strings::map_object_strings;

#[derive(Debug, Clone, PartialEq)]
pub enum HookAnswer {
    Allow {
        events: Vec<ReturnedEvent>,
        knowhow: Option<String>,
        trace: Option<HookTrace>,
    },
    NeedsInput {
        argument: String,
        choices: Option<Vec<HookChoice>>,
    },
    Refuse(Refusal),
}

pub(crate) fn map_event_strings(
    event: ReturnedEvent,
    f: &impl Fn(&str) -> String,
) -> Result<ReturnedEvent, String> {
    Ok(ReturnedEvent {
        event_type: f(&event.event_type),
        payload: map_object_strings(event.payload, f)?,
    })
}

pub(crate) fn masked_event(event: ReturnedEvent, secrets: &[String]) -> ReturnedEvent {
    let mut payload = Value::Object(event.payload);
    redact_subprocess_output_in_json(&mut payload, secrets);
    let Value::Object(payload) = payload else {
        unreachable!("masking keeps an object an object");
    };
    ReturnedEvent { payload, ..event }
}

#[derive(Deserialize)]
#[serde(tag = "answer", rename_all = "kebab-case", deny_unknown_fields)]
enum WireAnswer {
    Allow {
        #[serde(default)]
        events: Vec<ReturnedEvent>,
        knowhow: Option<String>,
        trace: Option<HookTrace>,
    },
    NeedsInput {
        argument: String,
        choices: Option<Vec<HookChoice>>,
    },
    Refuse {
        reason: String,
        reenter_prompt: Option<String>,
        action: Option<HookAction>,
        trace: Option<HookTrace>,
    },
}

pub(crate) fn parse(stdout: &str) -> Result<HookAnswer, String> {
    let wire: WireAnswer = serde_json::from_str(stdout.trim())
        .map_err(|e| sanitize_for_jsonb(&format!("the stdout is not an answer: {e}")))?;
    match wire {
        WireAnswer::Allow {
            events,
            knowhow,
            trace,
        } => {
            if let Some(id) = &knowhow {
                if id.len() > 160
                    || !id.split('/').all(|part| {
                        !part.is_empty()
                            && part
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    })
                {
                    return Err(
                        "knowhow must be a slash-separated knowhow ID of up to 160 bytes.".into(),
                    );
                }
            }
            let events = events
                .into_iter()
                .map(|event| map_event_strings(event, &sanitize_for_jsonb))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|key| {
                    format!("two keys of an event payload read as '{key}' without NUL bytes")
                })?;
            for event in &events {
                validate_emittable_event_type(&event.event_type)
                    .map_err(|e| format!("a hook returns domain events only: {e}"))?;
            }
            Ok(HookAnswer::Allow {
                events,
                knowhow,
                trace: bounded_trace(trace)?,
            })
        }
        WireAnswer::NeedsInput { argument, choices } => Ok(HookAnswer::NeedsInput {
            argument: non_blank("argument", &argument)?,
            choices,
        }),
        WireAnswer::Refuse {
            reason,
            reenter_prompt,
            action,
            trace,
        } => {
            let mut refusal =
                Refusal::new(RefusalCause::Refused, non_blank("reason", &reason)?, None);
            refusal.reenter_prompt = reenter_prompt
                .as_deref()
                .map(|text| non_blank("reenter_prompt", text))
                .transpose()?;
            if let Some(action) = action {
                refusal.action = Some(Box::new(HookAction {
                    label: non_blank("action.label", &action.label)?,
                    prompt: non_blank("action.prompt", &action.prompt)?,
                }));
            }
            refusal.trace = bounded_trace(trace)?;
            Ok(HookAnswer::Refuse(refusal))
        }
    }
}

fn bounded_trace(trace: Option<HookTrace>) -> Result<Option<HookTrace>, String> {
    match trace {
        Some(trace) if trace.evidence.len() > HOOK_TRACE_EVIDENCE_LIMIT => Err(format!(
            "a trace names at most {HOOK_TRACE_EVIDENCE_LIMIT} evidence events."
        )),
        Some(trace) if trace == HookTrace::default() => Ok(None),
        trace => Ok(trace),
    }
}

fn non_blank(field: &str, value: &str) -> Result<String, String> {
    let value = sanitize_for_jsonb(value.trim());
    if value.is_empty() {
        return Err(format!("{field} must not be blank."));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn refusal_reason(answer: HookAnswer) -> String {
        match answer {
            HookAnswer::Refuse(Refusal {
                cause: RefusalCause::Refused,
                reason,
                detail: None,
                ..
            }) => reason,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn allow_needs_no_events() {
        assert_eq!(
            parse("  {\"answer\": \"allow\"}\n"),
            Ok(HookAnswer::Allow {
                events: Vec::new(),
                knowhow: None,
                trace: None
            })
        );
    }

    #[test]
    fn allow_accepts_a_knowhow_id_and_rejects_paths_and_inline_text() {
        assert_eq!(
            parse(r#"{"answer":"allow","knowhow":"work/items"}"#),
            Ok(HookAnswer::Allow {
                events: vec![],
                knowhow: Some("work/items".into()),
                trace: None
            }),
        );
        for id in [
            "",
            "work/../items",
            "/work/items",
            "work//items",
            "write a file",
            "work/file.md",
        ] {
            let stdout = json!({"answer":"allow","knowhow":id});
            assert!(parse(&stdout.to_string()).is_err(), "{id:?}");
        }
    }

    #[test]
    fn allow_returns_domain_events() {
        let answer = parse(
            r#"{"answer": "allow", "events": [
                {"event_type": "TicketLinked", "payload": {"summary": "Linked"}},
                {"event_type": "ReviewNoted"}
            ]}"#,
        )
        .unwrap();
        let HookAnswer::Allow { events, .. } = answer else {
            panic!("expected allow, got {answer:?}");
        };
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event_type, "TicketLinked");
        assert_eq!(
            Value::Object(events[0].payload.clone()),
            json!({"summary": "Linked"})
        );
        assert!(events[1].payload.is_empty());
    }

    #[test]
    fn an_engine_event_is_no_answer() {
        for name in [
            "ChangeApplied",
            "Change\u{0}Applied",
            "MessageReceived",
            "HookStartParked",
            "",
        ] {
            let stdout = json!({"answer": "allow", "events": [{"event_type": name}]});
            let err = parse(&stdout.to_string()).unwrap_err();
            assert!(err.contains("domain events only"), "{name}: {err}");
        }
    }

    #[test]
    fn an_answer_holds_no_nul() {
        let answer = parse(
            r#"{"answer": "allow", "events": [
                {"event_type": "Ticket\u0000Linked", "payload": {"k\u0000": ["a\u0000b"]}}
            ]}"#,
        )
        .unwrap();
        let HookAnswer::Allow { events, .. } = answer else {
            panic!("expected allow, got {answer:?}");
        };
        assert_eq!(events[0].event_type, "TicketLinked");
        assert_eq!(
            Value::Object(events[0].payload.clone()),
            json!({"k": ["ab"]})
        );

        let err = parse(r#"{"answer": "x\u0000"}"#).unwrap_err();
        assert!(!err.contains('\0'), "{err:?}");
    }

    #[test]
    fn keys_that_collide_without_nul_refuse() {
        let err = parse(
            r#"{"answer": "allow", "events": [
                {"event_type": "TicketLinked", "payload": {"n": {"k": 1, "k\u0000": 2}}}
            ]}"#,
        )
        .unwrap_err();
        assert!(err.contains("'k'"), "{err:?}");
        assert!(!err.contains('\0'), "{err:?}");
    }

    #[test]
    fn needs_input_names_an_argument() {
        assert_eq!(
            parse(r#"{"answer": "needs-input", "argument": "ticket"}"#),
            Ok(HookAnswer::NeedsInput {
                argument: "ticket".to_string(),
                choices: None,
            })
        );
        assert!(parse(r#"{"answer": "needs-input", "argument": " "}"#).is_err());
        assert!(parse(r#"{"answer": "needs-input"}"#).is_err());
    }

    #[test]
    fn refuse_carries_its_reason() {
        let answer = parse(r#"{"answer": "refuse", "reason": " No plan approved. "}"#).unwrap();
        assert_eq!(refusal_reason(answer), "No plan approved.");
        assert!(parse(r#"{"answer": "refuse", "reason": ""}"#).is_err());
        assert!(parse(r#"{"answer": "refuse"}"#).is_err());
    }

    const PROPOSAL: &str = "00000000-0000-4000-8000-000000000001";

    #[test]
    fn allow_and_refuse_carry_a_typed_trace() {
        use lucidos_core::core::event_hooks::{EvidenceRole, HookEvidence, HookFailure};

        let proposal: uuid::Uuid = PROPOSAL.parse().unwrap();
        let stdout = json!({
            "answer": "allow",
            "trace": {"evidence": [{"role": "proposal", "event_id": PROPOSAL}]},
        });
        assert_eq!(
            parse(&stdout.to_string()),
            Ok(HookAnswer::Allow {
                events: vec![],
                knowhow: None,
                trace: Some(HookTrace {
                    evidence: vec![HookEvidence {
                        role: EvidenceRole::Proposal,
                        event_id: proposal,
                    }],
                    failure: None,
                }),
            })
        );
        let stdout = json!({
            "answer": "refuse",
            "reason": "Could not read the evidence.",
            "trace": {"failure": "database"},
        });
        let HookAnswer::Refuse(refusal) = parse(&stdout.to_string()).unwrap() else {
            panic!("expected a refusal");
        };
        assert_eq!(
            refusal.trace,
            Some(HookTrace {
                evidence: vec![],
                failure: Some(HookFailure::Database),
            })
        );
        let HookAnswer::Refuse(refusal) =
            parse(r#"{"answer": "refuse", "reason": "No plan."}"#).unwrap()
        else {
            panic!("expected a refusal");
        };
        assert_eq!(
            refusal.trace, None,
            "an answer without a trace still parses"
        );
    }

    #[test]
    fn a_trace_is_bounded_and_typed() {
        let evidence = |role: &str, id: &str| json!({"role": role, "event_id": id});
        let nine: Vec<_> = (0..9).map(|_| evidence("approval", PROPOSAL)).collect();
        for trace in [
            json!({"evidence": [evidence("marker", PROPOSAL)]}),
            json!({"evidence": [evidence("proposal", "evt-1")]}),
            json!({"evidence": [evidence("proposal", "0A7D5C3B-1E2F-4A6B-8C9D-3E4F5A6B7C8D")]}),
            json!({"evidence": [evidence("proposal", "0a7d5c3b1e2f4a6b8c9d3e4f5a6b7c8d")]}),
            json!({"evidence": [evidence("proposal", "{0a7d5c3b-1e2f-4a6b-8c9d-3e4f5a6b7c8d}")]}),
            json!({"evidence": [evidence("proposal", "urn:uuid:0a7d5c3b-1e2f-4a6b-8c9d-3e4f5a6b7c8d")]}),
            json!({"evidence": [{"role": "proposal", "event_id": PROPOSAL, "note": "x"}]}),
            json!({"failure": "postgresql://agent:secret@db/ws"}),
            json!({"failure": "timeout"}),
            json!({"failure": "database", "detail": "connection refused"}),
            json!({"evidence": nine}),
            json!("database"),
        ] {
            for answer in [
                json!({"answer": "allow", "trace": trace}),
                json!({"answer": "refuse", "reason": "x", "trace": trace}),
            ] {
                assert!(parse(&answer.to_string()).is_err(), "{answer} parsed");
            }
        }
        let needs_input = json!({"answer": "needs-input", "argument": "x", "trace": {}});
        assert!(parse(&needs_input.to_string()).is_err());
    }

    #[test]
    fn anything_else_is_no_answer() {
        for stdout in [
            "",
            "allow",
            "{}",
            r#"{"answer": "deny", "reason": "x"}"#,
            r#"{"answer": "needs_input", "argument": "x"}"#,
            r#"{"answer": "refuse", "reson": "x"}"#,
            r#"{"answer": "allow", "event": []}"#,
            r#"{"answer": "allow", "events": [{"event_type": "A", "data": {}}]}"#,
            r#"{"answer": "allow", "events": [{"event_type": "A", "payload": []}]}"#,
            r#"{"answer": "allow"} {"answer": "refuse", "reason": "x"}"#,
        ] {
            assert!(parse(stdout).is_err(), "{stdout:?} parsed");
        }
    }
}
