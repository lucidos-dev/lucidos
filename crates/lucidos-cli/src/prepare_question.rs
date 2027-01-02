use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use std::time::Duration;

use crate::ask_user_question_hook::read_question_response;
use crate::http::{client_with_timeout, EngineClient};
use crate::mcp_permission_server::parse_options;
use crate::workspace::{resolve_from_env, BoxError};

#[derive(Deserialize)]
struct PreparedCard {
    card_id: String,
}

fn native_header(header: &Value) -> &str {
    header
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Question")
}

fn native_description<'a>(option: &'a Value, label: &'a str) -> &'a str {
    option["description"].as_str().unwrap_or(label)
}

fn question_body(input: &Value) -> Result<Value, String> {
    let mut options = parse_options(input.get("options"))?;
    for option in &mut options {
        let label = option["label"].as_str().unwrap_or_default();
        option["description"] = Value::from(native_description(option, label));
    }
    Ok(json!({"questions": [{
        "question": input["question"],
        "header": native_header(&input["header"]),
        "options": options,
        "multiSelect": input["multi_select"].as_bool().unwrap_or(false),
    }]}))
}

fn prepare(client: &EngineClient, origin: &str, input: &Value) -> Result<String, BoxError> {
    let body = question_body(input)?;
    let response = client
        .post(format!("{origin}/api/v1/question-cards"))
        .json(&body)
        .send()
        .map_err(|e| format!("Could not prepare the question card: {e}"))?;
    let result: PreparedCard = read_question_response(response)?;
    Ok(result.card_id)
}

pub(crate) fn run() -> Result<(), BoxError> {
    let workspace = resolve_from_env()?;
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let input = serde_json::from_str(&input)?;
    let client = client_with_timeout(Duration::from_secs(10))?;
    let id = prepare(&client, &workspace.base_url(), &input)?;
    // INVARIANT: Only the id goes to stdout, for the native question tool.
    writeln!(io::stdout().lock(), "{id}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_posts_once_and_returns_an_id_without_an_answer() {
        use std::io::BufRead;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = io::BufReader::new(&mut stream);
            let mut lines = reader.by_ref().lines();
            assert_eq!(
                lines.next().unwrap().unwrap(),
                "POST /api/v1/question-cards HTTP/1.1"
            );
            let mut content_length = None;
            for line in lines {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                if let Some(len) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    content_length = Some(len.parse::<usize>().unwrap());
                }
            }
            let content_length = content_length.unwrap();
            let mut sent = vec![0; content_length];
            reader.read_exact(&mut sent).unwrap();
            let sent: Value = serde_json::from_slice(&sent).unwrap();
            assert_eq!(sent["questions"][0]["options"][1]["label"], "Two");
            let body = r#"{"card_id":"qcard-test"}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let input = json!({"question": "Choose?", "options": ["One", "Two"]});
        let client = EngineClient::without_generation(
            reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap(),
        );
        assert_eq!(prepare(&client, &origin, &input).unwrap(), "qcard-test");
        server.join().unwrap();
    }

    #[test]
    fn prepares_flat_plan_card_output_without_losing_fields() {
        let event =
            json!({"event_type": "ExampleDecisionRecorded", "payload": {"revision": "abc"}});
        let body = question_body(&json!({
            "question": "Approve the plan?",
            "options": [{"label": "Approve", "emits": event},
                        {"label": "Later", "quiet": true, "quiet_reply": "Saved."}, "Request changes"],
            "multi_select": true
        })).unwrap();
        let question = &body["questions"][0];
        assert_eq!(question["header"], "Question");
        assert_eq!(question["multiSelect"], true);
        assert_eq!(question["options"][0]["description"], "Approve");
        assert_eq!(question["options"][0]["emits"], event);
        assert_eq!(question["options"][1]["quiet_reply"], "Saved.");
        assert_eq!(question["options"][2]["description"], "Request changes");
    }
}
