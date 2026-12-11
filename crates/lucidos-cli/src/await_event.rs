use serde_json::{json, Value};

use crate::http::{client as http_client, send_and_print_with_timeout_note};
use crate::workspace::{BoxError, Workspace};

const AWAIT_EVENT_TIMEOUT_NOTE: &str =
    "The wait may not be armed yet, though the engine may still finish registering it. \
     Run `lucidos event-waits list` to check, and retry if it is not listed.";

pub(crate) struct AwaitEventArgs<'a> {
    pub on: &'a [String],
    pub condition: Option<&'a str>,
    pub timeout_secs: i64,
    pub reason: &'a str,
}

pub(crate) fn cmd_await_event(ws: &Workspace, args: AwaitEventArgs<'_>) -> Result<(), BoxError> {
    let thread_id = std::env::var("LUCIDOS_THREAD_ID").map_err(|_| {
        "LUCIDOS_THREAD_ID is not set, so there is no thread to subscribe. This \
         subcommand only works from inside a Lucidos coding-agent session."
    })?;

    let condition: Option<Value> = match args.condition {
        Some(raw) => {
            let parsed: Value = serde_json::from_str(raw)
                .map_err(|e| format!("Invalid --condition JSON: {}", e))?;
            if !parsed.is_object() {
                return Err("--condition must be a JSON object of field filters".into());
            }
            Some(parsed)
        }
        None => None,
    };

    let on: Vec<Value> = args
        .on
        .iter()
        .map(|event_type| match &condition {
            Some(c) => json!({ "event_type": event_type, "condition": c }),
            None => json!({ "event_type": event_type }),
        })
        .collect();

    let url = format!("{}/api/v1/threads/{}/event-waits", ws.base_url(), thread_id);
    let body = json!({
        "on": on,
        "timeout_secs": args.timeout_secs,
        "reason": args.reason,
    });
    send_await_event(&url, &body, &http_client()?)
}

fn send_await_event(
    url: &str,
    body: &Value,
    client: &crate::http::EngineClient,
) -> Result<(), BoxError> {
    send_and_print_with_timeout_note(
        "POST",
        url,
        client.post(url).json(body),
        AWAIT_EVENT_TIMEOUT_NOTE,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    fn spawn_silent_server() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            if let Ok((_stream, _)) = listener.accept() {
                thread::sleep(Duration::from_secs(5));
            }
        });
        port
    }

    #[test]
    fn timeout_tells_caller_the_wait_may_not_be_armed_and_names_event_waits_list() {
        let port = spawn_silent_server();
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_millis(150))
            .build()
            .expect("build");
        let client = crate::http::EngineClient::without_generation(client);
        let url = format!("http://127.0.0.1:{port}/api/v1/threads/t/event-waits");
        let body = json!({
            "on": [{"event_type": "ChangeProposed"}],
            "timeout_secs": 60,
            "reason": "the build to finish",
        });

        let err = send_await_event(&url, &body, &client).expect_err("must time out");
        let msg = err.to_string();
        assert!(msg.contains("timed out"), "expected timeout wording: {msg}");
        assert!(
            msg.contains("may not be armed"),
            "expected wait status warning: {msg}"
        );
        assert!(
            msg.contains("lucidos event-waits list"),
            "expected recovery command: {msg}"
        );
        assert!(
            !msg.contains("outcome is unknown"),
            "expected actionable wait guidance instead of generic message: {msg}"
        );
    }

    #[test]
    fn non_timeout_errors_do_not_show_the_timeout_recovery_note() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let _ = listener.accept();
        });
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .expect("build");
        let client = crate::http::EngineClient::without_generation(client);
        let url = format!("http://127.0.0.1:{port}/api/v1/threads/t/event-waits");
        let body = json!({
            "on": [{"event_type": "ChangeProposed"}],
            "timeout_secs": 60,
            "reason": "the build to finish",
        });

        let err = send_await_event(&url, &body, &client).expect_err("must fail on closed socket");
        let msg = err.to_string();
        assert!(
            !msg.contains("lucidos event-waits list"),
            "non-timeout errors should not show the timeout recovery note: {msg}"
        );
    }
}
