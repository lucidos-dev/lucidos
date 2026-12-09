//! A side question on a Pi thread: one pi process on a copy of the session,
//! with every tool off.

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Child;

use super::agent_runtime::{SessionCopyCost, SessionCopyReply, SpawnArgs};
use super::pi::{launch, Launch, Launched};
use super::pi_gate::PROOF_KEY;
use super::pi_parse::{content_text, side_question_message_error, str_of, NO_GATE_ERROR};
use super::pi_profile::{session_file, PiProfile, SessionArgs};
use super::pi_session_keys::{resolve_pi_wire_family, PiSessionKeys, PiWireFamily};
use super::spawn_env::StderrTail;
use super::spawn_env::{tear_down_cold_child, ColdProcessGroup};
use crate::engine::side_question_policy::{
    kept_reaching_for_tools, side_question_timeout_message, SIDE_QUESTION_INSTRUCTIONS,
    SIDE_QUESTION_MAX_TURNS,
};
use crate::engine::types::{ChatImage, ChatImageExt as _};
use crate::llm::model_registry::ModelRegistry;
use crate::llm::ProviderKind;
use crate::managed;

type Error = Box<dyn std::error::Error + Send + Sync>;

/// A gate command that names no program, so the gate refuses every call.
///
/// INVARIANT: `--no-tools` already leaves the model no tool. This holds if pi ever
/// lets one through.
const NO_GATE_COMMAND: &str = "[]";

const EXITED_ERROR: &str = "Pi exited before it answered";

const STATE_ID: &str = "state";
const ASK_ID: &str = "ask";

/// The copy's folders, deleted when the question is over or abandoned.
struct CopyFolders(PiProfile);

impl Drop for CopyFolders {
    fn drop(&mut self) {
        self.0.remove();
    }
}

/// INVARIANT: The copy runs the installed pi as it is. Only a turn moves pi to the pin.
pub async fn ask_side_question(
    args: SpawnArgs<'_>,
    keys: &PiSessionKeys,
    model_registry: &ModelRegistry,
    configured_providers: &[ProviderKind],
    question: &str,
    images: &[ChatImage],
    deadline: tokio::time::Instant,
) -> Result<SessionCopyReply, Error> {
    let session = args
        .resume_session_id
        .ok_or("This thread has no Pi session to ask yet")?;
    let wire_family = args
        .model
        .map(|model| resolve_pi_wire_family(model_registry, configured_providers, model))
        .unwrap_or(PiWireFamily::Vertex);
    let spec = managed::spec();
    let root = spec.root().map_err(|error| spec.error_message(&error))?;
    let binary = spec
        .resolve_installed(&root, args.binary_override)
        .map_err(|error| spec.error_message(&error))?
        .ok_or("Pi is not installed. Install it in Settings, then ask again.")?;
    let source = session_file(args.workspace_path, args.thread_id, session)?
        .ok_or("Pi no longer has this thread's session file")?;
    let (key, captures) = keys.mint_side_question(args.thread_id);
    let Launched {
        child,
        secrets,
        profile,
        nonce,
    } = launch(
        &key,
        Launch {
            args: &args,
            sandbox: &args.sandbox,
            review_temp_dir: None,
            managed_root: &root,
            binary: &binary.path,
            copy: Some(uuid::Uuid::new_v4()),
            wire_family,
            model_registry,
            configured_providers,
            session: SessionArgs::Copy { source: &source },
            gate_command: NO_GATE_COMMAND,
        },
    )?;
    let _folders = CopyFolders(profile);
    let answer = ask_child(child, &nonce, question, images, secrets, deadline).await;
    drop(key);
    captures.settled().await;
    Ok(SessionCopyReply {
        answer: answer?,
        model: None,
        cost: SessionCopyCost::CapturedByRoute,
    })
}

fn is_proof(record: &Value, nonce: &str) -> bool {
    str_of(record, "type") == "extension_ui_request"
        && str_of(record, "method") == "setStatus"
        && str_of(record, "statusKey") == PROOF_KEY
        && str_of(record, "statusText") == nonce
}

/// Ask the copy `question` and wait for its answer, then tear its process
/// group down whatever happened. `child` must lead its own group.
async fn ask_child(
    mut child: Child,
    nonce: &str,
    question: &str,
    images: &[ChatImage],
    secrets: Vec<String>,
    deadline: tokio::time::Instant,
) -> Result<Result<String, String>, Error> {
    let group = ColdProcessGroup(child.id());
    let mut stdin = child.stdin.take().ok_or("Failed to capture stdin")?;
    let stdout = child.stdout.take().ok_or("Failed to capture stdout")?;
    // INVARIANT: Read while pi runs. An undrained stderr pipe blocks pi mid-write.
    let stderr = child
        .stderr
        .take()
        .map(|stderr| StderrTail::spawn(stderr, secrets));
    let exchange = async {
        // INVARIANT: Only a pi that has exited closes its stdin.
        let mut send = async |command: Value| -> Result<(), Error> {
            let line = format!("{command}\n");
            let written = stdin.write_all(line.as_bytes()).await;
            written.map_err(|_| EXITED_ERROR.into())
        };
        send(json!({ "id": STATE_ID, "type": "get_state" })).await?;
        let mut lines = BufReader::new(stdout).lines();
        let mut proof_seen = false;
        let mut tool_calls = 0;
        let mut text = String::new();
        let mut error = None;
        while let Some(line) = lines.next_line().await? {
            let Ok(record) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match str_of(&record, "type") {
                "extension_ui_request" => proof_seen |= is_proof(&record, nonce),
                "response" if record.get("success").and_then(Value::as_bool) != Some(true) => {
                    return Ok(Err(format!(
                        "Pi refused the side question: {}",
                        str_of(&record, "error")
                    )));
                }
                // INVARIANT: No question goes out before the gate proved itself.
                "response" if str_of(&record, "id") == STATE_ID => {
                    if !proof_seen {
                        return Ok(Err(NO_GATE_ERROR.to_string()));
                    }
                    let mut prompt = json!({
                        "id": ASK_ID,
                        "type": "prompt",
                        "message": format!("{SIDE_QUESTION_INSTRUCTIONS}\n\n{question}"),
                    });
                    if !images.is_empty() {
                        prompt["images"] = images
                            .iter()
                            .map(|image| {
                                let fitted = image.clone().fit_for_llm();
                                json!({ "type": "image", "data": fitted.base64, "mimeType": fitted.mime_type })
                            })
                            .collect();
                    }
                    send(prompt).await?;
                }
                "tool_execution_start" => {
                    tool_calls += 1;
                    if tool_calls > SIDE_QUESTION_MAX_TURNS {
                        return Ok(Err(kept_reaching_for_tools("Pi")));
                    }
                }
                "message_end" => {
                    let message = record.get("message").unwrap_or(&Value::Null);
                    if str_of(message, "role") == "assistant" {
                        text = content_text(message.get("content"));
                        error = side_question_message_error(message, &text);
                    }
                }
                "agent_settled" => {
                    return Ok(match error {
                        Some(error) => Err(error),
                        None if text.trim().is_empty() => Err(kept_reaching_for_tools("Pi")),
                        None => Ok(text),
                    });
                }
                _ => {}
            }
        }
        Err::<Result<String, String>, Error>(EXITED_ERROR.into())
    };
    let outcome = tokio::time::timeout_at(deadline, exchange).await;
    tear_down_cold_child(group, &mut child, "Pi side question").await;

    let reply = outcome.map_err(|_| side_question_timeout_message("Pi"))?;
    let failure = match &reply {
        Err(e) => Some(e.to_string()),
        Ok(Err(e)) => Some(e.clone()),
        Ok(Ok(_)) => None,
    };
    if let (Some(e), Some(stderr)) = (failure, stderr) {
        let tail = stderr.finish().await;
        crate::log_legacy!("[Pi] side question failed: {} (stderr: {})", e, tail);
    }
    reply
}

#[cfg(test)]
#[path = "pi_tests/side_question.rs"]
mod tests;
