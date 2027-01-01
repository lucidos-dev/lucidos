#![cfg(unix)]

use std::time::Duration;

use super::super::agent_sandbox::Sandbox;
use super::super::spawn_env::spawn_below_engine;
use super::*;

const NONCE: &str = "nonce-1";

/// Ask `question` of `script`, run under `sh` in place of pi.
async fn ask(
    script: &str,
    question: &str,
    within: Duration,
) -> Result<Result<String, String>, Error> {
    ask_with_images(script, question, &[], within).await
}

async fn ask_with_images(
    script: &str,
    question: &str,
    images: &[ChatImage],
    within: Duration,
) -> Result<Result<String, String>, Error> {
    let mut cmd = Sandbox::unsandboxed().command("sh").unwrap();
    cmd.arg("-c")
        .arg(script)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = spawn_below_engine(&mut cmd).unwrap();
    let deadline = tokio::time::Instant::now() + within;
    ask_child(child, NONCE, question, images, Vec::new(), deadline).await
}

fn proof() -> String {
    format!(
        r#"echo '{{"type":"extension_ui_request","method":"setStatus","statusKey":"{PROOF_KEY}","statusText":"{NONCE}"}}'"#
    )
}

const STATE: &str = r#"read a; echo '{"type":"response","id":"state","success":true,"data":{}}'"#;
const ASKED: &str = r#"read b; echo '{"type":"response","id":"ask","success":true,"data":{"disposition":"started"}}'"#;
const SETTLED: &str = r#"echo '{"type":"agent_settled","aborted":false}'"#;
const TOOL: &str =
    r#"echo '{"type":"tool_execution_start","toolCallId":"c","toolName":"bash","args":{}}'"#;

fn answer(text: &str) -> String {
    format!(
        r#"echo '{{"type":"message_end","message":{{"role":"assistant","content":[{{"type":"text","text":"{text}"}}],"stopReason":"stop"}}}}'"#
    )
}

fn script(steps: &[&str]) -> String {
    steps.join("; ")
}

#[tokio::test]
async fn the_copy_is_asked_after_its_gate_proved_itself_and_its_last_answer_is_the_reply() {
    let echo_question =
        r#"case "$b" in *'every tool call is refused'*'what did I say'*) ;; *) exit 9;; esac"#;
    let reply = ask(
        &script(&[
            &proof(),
            STATE,
            ASKED,
            echo_question,
            &answer("thinking aloud"),
            &answer("side answer"),
            SETTLED,
            "read c",
        ]),
        "what did I say",
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert_eq!(reply, Ok("side answer".to_string()));
}

#[tokio::test]
async fn a_side_question_keeps_the_decodable_attachment_and_notes_the_other() {
    let images = [
        ChatImage {
            base64:
                "Qk06AAAAAAAAADYAAAAoAAAAAQAAAAEAAAABABgAAAAAAAQAAAAAAAAAAAAAAAAAAAAAAAAA/wAAAA=="
                    .into(),
            mime_type: "image/bmp".into(),
        },
        ChatImage {
            base64: "AAAA".into(),
            mime_type: "image/heic".into(),
        },
    ];
    let check = r#"case "$b" in *'image/bmp'*|*'image/heic'*) exit 8;; *'image/jpeg'*'omitted'*|*'omitted'*'image/jpeg'*) ;; *) exit 9;; esac"#;
    let reply = ask_with_images(
        &script(&[
            &proof(),
            STATE,
            ASKED,
            check,
            &answer("side answer"),
            SETTLED,
            "read c",
        ]),
        "what is in the picture?",
        &images,
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert_eq!(reply, Ok("side answer".into()));
}

#[tokio::test]
async fn a_copy_that_never_proves_its_gate_gets_no_question() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("asked");
    let wait_for_question = format!("read b && echo asked > '{}'", marker.display());
    let reply = ask(
        &script(&[STATE, &wait_for_question, "sleep 30"]),
        "what did I say",
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert_eq!(reply, Err(NO_GATE_ERROR.to_string()));
    assert!(!marker.exists(), "the question went to an ungated pi");
}

#[tokio::test]
async fn a_copy_that_keeps_reaching_for_tools_is_stopped() {
    let tools = [TOOL; SIDE_QUESTION_MAX_TURNS + 1].join("; ");
    let reply = ask(
        &script(&[&proof(), STATE, ASKED, &tools, "sleep 30"]),
        "q",
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert_eq!(reply, Err(kept_reaching_for_tools("Pi")));
}

#[tokio::test]
async fn a_model_failure_is_the_reply() {
    let failed = r#"echo '{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"quota"}}'"#;
    let reply = ask(
        &script(&[&proof(), STATE, ASKED, failed, SETTLED, "read c"]),
        "q",
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert_eq!(reply, Err("quota".to_string()));
}

#[tokio::test]
async fn a_length_stop_keeps_partial_text_and_fails_only_when_empty() {
    let partial = r#"echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"partial answer"}],"stopReason":"length","usage":{"output":16384}}}'"#;
    let reply = ask(
        &script(&[&proof(), STATE, ASKED, partial, SETTLED, "read c"]),
        "q",
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert_eq!(reply, Ok("partial answer".to_string()));

    let empty = r#"echo '{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"length","usage":{"output":16384}}}'"#;
    let reply = ask(
        &script(&[&proof(), STATE, ASKED, empty, SETTLED, "read c"]),
        "q",
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    let err = reply.unwrap_err();
    assert!(err.contains("output token limit"), "{err}");
    assert!(err.contains("16384"), "{err}");
    assert!(!err.contains("Send a message"), "{err}");
}

#[tokio::test]
async fn a_copy_that_dies_or_stalls_fails_the_question() {
    let died = ask(&script(&[&proof(), STATE]), "q", Duration::from_secs(20)).await;
    assert_eq!(died.unwrap_err().to_string(), EXITED_ERROR);

    let stalled = ask(
        &script(&[&proof(), STATE, ASKED, "sleep 30"]),
        "q",
        Duration::from_millis(300),
    )
    .await;
    assert_eq!(
        stalled.unwrap_err().to_string(),
        side_question_timeout_message("Pi")
    );
}
