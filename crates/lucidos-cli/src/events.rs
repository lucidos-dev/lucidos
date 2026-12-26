use std::time::Duration;

use reqwest::{blocking::RequestBuilder, Method};
use serde_json::{Map, Value};

use crate::http::{
    client as http_client, client_with_timeout as http_client_with_timeout, send_and_print,
    send_expect_json,
};
use crate::workspace::{BoxError, Workspace};

// Event history reads can exceed the blocking client's 30 seconds under load.
const EVENT_HISTORY_TIMEOUT: Duration = Duration::from_secs(120);

fn history_request(method: Method, url: &str) -> Result<RequestBuilder, BoxError> {
    Ok(http_client()?
        .request(method, url)
        .timeout(EVENT_HISTORY_TIMEOUT))
}

pub(crate) fn cmd_projection_checkpoint(ws: &Workspace) -> Result<(), BoxError> {
    let body: Value = serde_json::from_reader(std::io::stdin().lock())?;
    let url = format!("{}/api/v1/events/projection-checkpoint", ws.base_url());
    send_and_print(
        "POST",
        &url,
        history_request(Method::POST, &url)?.json(&body),
    )
}

pub(crate) fn cmd_emit(
    ws: &Workspace,
    event_type: &str,
    payload_raw: &str,
    summary_override: Option<&str>,
) -> Result<(), BoxError> {
    let mut payload: Value =
        serde_json::from_str(payload_raw).map_err(|e| format!("Invalid --payload JSON: {}", e))?;

    let obj = payload
        .as_object_mut()
        .ok_or("payload must be a JSON object")?;

    enforce_summary(obj, summary_override)?;

    let url = format!("{}/api/v1/events/emit", ws.base_url());
    let body = serde_json::json!({
        "event_type": event_type,
        "payload": payload,
    });
    send_and_print("POST", &url, http_client()?.post(&url).json(&body))
}

fn enforce_summary(
    payload: &mut Map<String, Value>,
    summary_override: Option<&str>,
) -> Result<(), BoxError> {
    if let Some(s) = summary_override {
        payload.insert("summary".into(), Value::String(s.to_string()));
        return Ok(());
    }
    match payload.get("summary") {
        Some(Value::String(s)) if !s.is_empty() => Ok(()),
        Some(Value::String(_)) => {
            Err("payload.summary is empty; pass --summary or set it in --payload".into())
        }
        Some(_) => Err("payload.summary must be a string".into()),
        None => Err(
            "payload missing required `summary` field; pass --summary or include it in --payload"
                .into(),
        ),
    }
}

#[derive(Default)]
pub(crate) struct QueryFilters<'a> {
    pub event_types: Option<&'a str>,
    pub thread_ids: Option<&'a str>,
    pub event_type: Option<&'a str>,
    pub since: Option<&'a str>,
    pub until: Option<&'a str>,
    pub before_event_id: Option<&'a str>,
    pub after_event_id: Option<&'a str>,
    pub after_sequence: Option<i64>,
    pub through_sequence: Option<i64>,
    pub event_id: Option<&'a str>,
    pub thread_id: Option<&'a str>,
    pub after_restore: bool,
    pub limit: Option<u32>,
}

impl QueryFilters<'_> {
    fn is_sequence_query(&self) -> bool {
        self.after_sequence.is_some() || self.through_sequence.is_some()
    }

    pub(crate) fn needs_envelope(&self) -> bool {
        self.after_restore || self.is_sequence_query()
    }
}

pub(crate) fn cmd_query(ws: &Workspace, filters: QueryFilters<'_>) -> Result<(), BoxError> {
    print_liveness_header(ws, filters.thread_id);
    let url = format!("{}/api/v1/events/query", ws.base_url());
    let params = build_query_params(&filters);
    let mut req = history_request(Method::GET, &url)?;
    if !params.is_empty() {
        req = req.query(&params);
    }
    if filters.needs_envelope() {
        return print_event_query_envelope(send_expect_json("GET", &url, req)?, &filters);
    }
    send_and_print("GET", &url, req)
}

fn is_post_restore_envelope(body: &Value) -> bool {
    body["events"].is_array()
        && body
            .get("restore_boundary_sequence")
            .is_some_and(|sequence| sequence.is_null() || sequence.as_u64().is_some())
}

fn validate_event_query_envelope(body: &Value, filters: &QueryFilters<'_>) -> Result<(), BoxError> {
    if filters.is_sequence_query() {
        let horizon = body["through_sequence"].as_i64();
        if !horizon.is_some_and(|horizon| {
            horizon >= filters.after_sequence.unwrap_or(0)
                && filters
                    .through_sequence
                    .is_none_or(|through| through == horizon)
        }) || body["generation"].as_i64().is_none()
            || !body
                .get("restore_id")
                .is_some_and(|id| id.is_null() || id.is_string())
        {
            return Err("The engine did not return the requested bounded sequence page.".into());
        }
    }
    if !is_post_restore_envelope(body) {
        return Err("The engine did not return a restore-aware event query response.".into());
    }
    Ok(())
}

pub(crate) fn print_event_query_envelope(
    body: Value,
    filters: &QueryFilters<'_>,
) -> Result<(), BoxError> {
    validate_event_query_envelope(&body, filters)?;
    println!("{}", serde_json::to_string(&body)?);
    Ok(())
}

pub(crate) struct CountFilters<'a> {
    pub event_type: Option<&'a str>,
    pub since: Option<&'a str>,
    pub until: Option<&'a str>,
    pub thread_id: Option<&'a str>,
}

pub(crate) fn cmd_count(ws: &Workspace, filters: CountFilters<'_>) -> Result<(), BoxError> {
    print_liveness_header(ws, filters.thread_id);
    let url = format!("{}/api/v1/events/count", ws.base_url());
    let params = build_count_params(&filters);
    let mut req = history_request(Method::GET, &url)?;
    if !params.is_empty() {
        req = req.query(&params);
    }
    send_and_print("GET", &url, req)
}

fn print_liveness_header(ws: &Workspace, thread_id: Option<&str>) {
    let Some(thread_id) = thread_id else {
        return;
    };
    let url = format!("{}/api/v1/threads/{}/liveness", ws.base_url(), thread_id);
    let liveness = http_client_with_timeout(Duration::from_secs(5))
        .ok()
        .and_then(|client| client.get(&url).send().ok())
        .filter(|response| response.status().is_success())
        .and_then(|response| response.json::<Value>().ok());
    if let Some(output) = liveness.as_ref().and_then(liveness_stderr) {
        eprintln!("{output}");
    }
}

pub(crate) fn liveness_stderr(liveness: &Value) -> Option<String> {
    let line = liveness_header_line(liveness)?;
    Some(format!(
        "{line}\n# hint: For thread verdicts, report the liveness state read this turn; event rows are history."
    ))
}

fn liveness_header_line(liveness: &Value) -> Option<String> {
    let mut parts = vec![
        liveness.get("state")?.as_str()?.to_string(),
        liveness.get("status")?.as_str()?.to_string(),
    ];
    if let Some(session) = liveness.get("session") {
        parts.push(format!(
            "session {} ({}, {})",
            session.get("ordinal")?.as_u64()?,
            session.get("continuity")?.as_str()?,
            age(session.get("age_secs")?.as_i64()?)
        ));
    }
    if liveness.get("handoff").and_then(Value::as_str) == Some("pending") {
        parts.push("handoff pending".to_string());
    }
    if let Some(secs) = liveness
        .get("last_activity_age_secs")
        .and_then(Value::as_i64)
    {
        parts.push(format!("active {} ago", age(secs)));
    }
    if let Some(waits) = liveness["live_event_waits"].as_array() {
        parts.extend(waits.iter().filter_map(|wait| {
            let reason = wait["reason"].as_str()?;
            let seconds = wait["expires_in_secs"].as_i64()?;
            Some(format!("waiting for {reason:?} ({seconds} s left)"))
        }));
    }
    if let Some(children) = liveness["awaited_children"].as_array() {
        parts.extend(children.iter().filter_map(|child| {
            let title = child["title"].as_str()?;
            Some(format!("awaiting child {title:?}"))
        }));
    }
    let hold = &liveness["hold"];
    match (hold["by"].as_str(), hold["reason"].as_str()) {
        (Some("stop"), _) => parts.push("held by Stop".to_string()),
        (Some("open_card"), _) => parts.push("held by a card waiting for the owner".to_string()),
        (Some("hold"), Some(reason)) => parts.push(format!("on hold ({reason:?})")),
        _ => (),
    }
    let wake = &liveness["expected_wake"];
    if let (Some(at), Some(source), Some(reason)) = (
        wake["at"].as_str(),
        wake["source"].as_str(),
        wake["reason"].as_str(),
    ) {
        parts.push(format!("expected wake {at} ({source}: {reason:?})"));
    }
    Some(format!("# thread: {}", parts.join(" · ")))
}

fn age(secs: i64) -> String {
    match secs {
        ..=59 => format!("{secs} s"),
        60..=3599 => format!("{} min", secs / 60),
        _ => format!("{} h", secs / 3600),
    }
}

pub(crate) fn build_count_params(filters: &CountFilters<'_>) -> Vec<(&'static str, String)> {
    let mut params: Vec<(&'static str, String)> = Vec::new();
    if let Some(t) = filters.event_type {
        params.push(("type", t.to_string()));
    }
    if let Some(s) = filters.since {
        params.push(("since", s.to_string()));
    }
    if let Some(u) = filters.until {
        params.push(("until", u.to_string()));
    }
    if let Some(id) = filters.thread_id {
        params.push(("thread_id", id.to_string()));
    }
    params
}

pub(crate) fn build_query_params(filters: &QueryFilters<'_>) -> Vec<(&'static str, String)> {
    let mut params: Vec<(&'static str, String)> = Vec::new();
    if let Some(t) = filters.event_type {
        params.push(("type", t.to_string()));
    }
    if let Some(s) = filters.since {
        params.push(("since", s.to_string()));
    }
    if let Some(u) = filters.until {
        params.push(("until", u.to_string()));
    }
    if let Some(id) = filters.before_event_id {
        params.push(("before_event_id", id.to_string()));
    }
    if let Some(id) = filters.after_event_id {
        params.push(("after_event_id", id.to_string()));
    }
    if let Some(id) = filters.thread_id {
        params.push(("thread_id", id.to_string()));
    }
    if let Some(types) = filters.event_types {
        params.push(("event_types", types.to_string()));
    }
    if let Some(ids) = filters.thread_ids {
        params.push(("thread_ids", ids.to_string()));
    }
    if let Some(id) = filters.event_id {
        params.push(("event_id", id.to_string()));
    }
    if let Some(sequence) = filters.after_sequence {
        params.push(("after_sequence", sequence.to_string()));
    }
    if let Some(sequence) = filters.through_sequence {
        params.push(("through_sequence", sequence.to_string()));
    }
    if filters.after_restore {
        params.push(("after_restore", "true".into()));
    }
    if let Some(l) = filters.limit {
        params.push(("limit", l.to_string()));
    }
    params
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_requests_allow_more_than_the_blocking_client_default() {
        let request = history_request(Method::GET, "http://localhost/api/v1/events/query")
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(request.timeout(), Some(&EVENT_HISTORY_TIMEOUT));
        assert!(EVENT_HISTORY_TIMEOUT > Duration::from_secs(30));
    }

    #[test]
    fn the_header_line_reads_like_the_wire_object() {
        let liveness = serde_json::json!({
            "state": "working",
            "status": "running",
            "last_activity_age_secs": 4,
            "session": {"ordinal": 2, "continuity": "handoff", "age_secs": 553},
            "as_of": "2026-11-13T16:43:15Z",
        });
        assert_eq!(
            liveness_header_line(&liveness).as_deref(),
            Some("# thread: working · running · session 2 (handoff, 9 min) · active 4 s ago")
        );
        let stalled = serde_json::json!({
            "state": "stalled", "status": "idle", "handoff": "pending",
            "last_activity_age_secs": 7200, "as_of": "2026-11-13T16:43:15Z",
        });
        assert_eq!(
            liveness_header_line(&stalled).as_deref(),
            Some("# thread: stalled · idle · handoff pending · active 2 h ago")
        );
        assert_eq!(
            liveness_header_line(&serde_json::json!({"error": "x"})),
            None
        );
    }

    #[test]
    fn a_liveness_header_adds_a_verdict_hint_after_the_state_line() {
        let liveness = serde_json::json!({"state": "held", "status": "idle"});
        let output = liveness_stderr(&liveness).unwrap();
        let lines: Vec<_> = output.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "# thread: held · idle");
        assert!(lines[1].starts_with("# hint:"));
        assert!(lines[1].contains("this turn"));
        assert!(lines[1].contains("history"));
        assert_eq!(
            liveness_stderr(&serde_json::json!({"error": "unknown thread"})),
            None
        );
    }

    #[test]
    fn the_header_line_names_wait_evidence_and_escapes_control_characters() {
        let liveness = serde_json::json!({
            "state": "held",
            "status": "idle",
            "live_event_waits": [
                {"reason": "test\r\nresults\u{1b}", "expires_in_secs": 120},
                {"reason": "missing expiry"}
            ],
            "awaited_children": [{"title": "Compile\ncrate"}, {}],
            "hold": {"by": "hold", "reason": "review first", "root_thread_id": "00000000-0000-4000-8000-000000000000"},
            "expected_wake": {
                "at": "2026-11-20T16:00:00Z",
                "source": "agent",
                "reason": "suite usually finishes then"
            },
        });
        let line = liveness_header_line(&liveness).unwrap();
        assert_eq!(
            line,
            concat!(
                "# thread: held · idle",
                r#" · waiting for "test\r\nresults\u{1b}" (120 s left)"#,
                r#" · awaiting child "Compile\ncrate""#,
                r#" · on hold ("review first")"#,
                r#" · expected wake 2026-11-20T16:00:00Z (agent: "suite usually finishes then")"#,
            ),
        );
        assert!(!line.chars().any(char::is_control));
        assert_eq!(
            liveness_header_line(&serde_json::json!({
                "state": "held", "status": "idle", "hold": {"by": "stop"},
                "live_event_waits": true, "expected_wake": {},
            }))
            .as_deref(),
            Some("# thread: held · idle · held by Stop"),
        );
    }

    #[test]
    fn enforce_summary_accepts_existing_string() {
        let mut obj = Map::new();
        obj.insert("summary".into(), Value::String("ok".into()));
        enforce_summary(&mut obj, None).unwrap();
    }

    #[test]
    fn enforce_summary_rejects_missing() {
        let mut obj = Map::new();
        let err = enforce_summary(&mut obj, None).unwrap_err();
        assert!(err.to_string().contains("summary"));
    }

    #[test]
    fn enforce_summary_rejects_empty_string() {
        let mut obj = Map::new();
        obj.insert("summary".into(), Value::String("".into()));
        assert!(enforce_summary(&mut obj, None).is_err());
    }

    #[test]
    fn enforce_summary_rejects_non_string() {
        let mut obj = Map::new();
        obj.insert("summary".into(), Value::Bool(true));
        assert!(enforce_summary(&mut obj, None).is_err());
    }

    #[test]
    fn override_injects_summary_when_missing() {
        let mut obj = Map::new();
        enforce_summary(&mut obj, Some("from-cli")).unwrap();
        assert_eq!(obj["summary"], Value::String("from-cli".into()));
    }

    #[test]
    fn override_replaces_existing_summary() {
        let mut obj = Map::new();
        obj.insert("summary".into(), Value::String("old".into()));
        enforce_summary(&mut obj, Some("new")).unwrap();
        assert_eq!(obj["summary"], Value::String("new".into()));
    }

    #[test]
    fn build_query_params_serializes_cursor_flags_as_snake_case() {
        let params = build_query_params(&QueryFilters {
            event_type: Some("BrowserLearningObserved"),
            since: None,
            until: None,
            before_event_id: Some("11111111-1111-1111-1111-111111111111"),
            after_event_id: None,
            thread_id: None,
            limit: Some(50),
            ..Default::default()
        });
        assert!(
            params.iter().any(
                |(k, v)| *k == "before_event_id" && v == "11111111-1111-1111-1111-111111111111"
            ),
            "before_event_id missing or wrong: {:?}",
            params
        );
        assert!(
            !params.iter().any(|(k, _)| *k == "after_event_id"),
            "after_event_id should not be present when None"
        );
    }

    #[test]
    fn build_query_params_omits_unset_filters() {
        let params = build_query_params(&QueryFilters {
            event_type: None,
            since: None,
            until: None,
            before_event_id: None,
            after_event_id: None,
            thread_id: None,
            limit: None,
            ..Default::default()
        });
        assert!(params.is_empty(), "expected no params, got {:?}", params);
    }

    #[test]
    fn build_query_params_requests_post_restore_events() {
        let params = build_query_params(&QueryFilters {
            after_restore: true,
            ..Default::default()
        });
        assert_eq!(params, vec![("after_restore", "true".into())]);
    }

    #[test]
    fn post_restore_events_refuse_the_legacy_array() {
        assert!(!is_post_restore_envelope(&serde_json::json!([])));
        assert!(!is_post_restore_envelope(
            &serde_json::json!({"events": []})
        ));
        assert!(is_post_restore_envelope(&serde_json::json!({
            "events": [], "restore_boundary_sequence": null,
        })));
    }

    #[test]
    fn sequence_queries_require_the_requested_sequence_envelope() {
        let filters = QueryFilters {
            through_sequence: Some(12),
            ..Default::default()
        };
        let mut body = serde_json::json!({"events": [], "restore_boundary_sequence": null});
        assert!(filters.needs_envelope());
        assert!(validate_event_query_envelope(&body, &QueryFilters::default()).is_ok());
        assert!(validate_event_query_envelope(&body, &filters).is_err());
        body["through_sequence"] = 12.into();
        body["generation"] = 1.into();
        body["restore_id"] = Value::Null;
        assert!(validate_event_query_envelope(&body, &filters).is_ok());
        body["through_sequence"] = 13.into();
        assert!(validate_event_query_envelope(&body, &filters).is_err());
    }

    #[test]
    fn build_query_params_includes_after_event_id_when_set() {
        let params = build_query_params(&QueryFilters {
            event_type: None,
            since: None,
            until: None,
            before_event_id: None,
            after_event_id: Some("22222222-2222-2222-2222-222222222222"),
            thread_id: None,
            limit: None,
            ..Default::default()
        });
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].0, "after_event_id");
        assert_eq!(params[0].1, "22222222-2222-2222-2222-222222222222");
    }

    #[test]
    fn build_count_params_sends_the_thread_filter_when_set() {
        let params = build_count_params(&CountFilters {
            event_type: None,
            since: None,
            until: None,
            thread_id: Some("33333333-3333-3333-3333-333333333333"),
        });
        assert_eq!(
            params,
            vec![(
                "thread_id",
                "33333333-3333-3333-3333-333333333333".to_string()
            )]
        );
    }
}
