use crate::core::store::with_event_address;
use crate::engine::port_adapters::LoopPortExt;
use crate::engine::ports::tools::ToolExecutionOutcome;
use crate::engine::thread_events::{
    annotate_tool_result, sanitize_tool_summary, ToolFailureKind, ToolResultOutcome,
    TOOL_EVIDENCE_GAP_INSTRUCTION,
};
use crate::engine::types::ChatImageExt as _;
use crate::engine::InjectedPrompt;
use crate::llm::tool_names as tn;
use crate::llm::{ContentBlock, Message, MessageContent};
use crate::tokio_util::sync::CancellationToken;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, Notify};
use uuid::Uuid;

use super::super::LucidosEngine;
use crate::engine::context_curation::working_understanding as wu;

pub(crate) use crate::engine::ports::agent_loop::{
    cancel_cause_for_turn, emit_prompt_injected_event, filter_removed_queued_prompts,
    framed_injected_prompt, meta_with_cancel_actor, terminal_result, until_canceled,
    ContextCaptureSeed, InjectionDelivery, TurnTools,
};
#[cfg(test)]
pub(crate) use crate::engine::ports::agent_loop::{
    coalesced_images_for_reprocess, coalesced_user_text_for_reprocess,
};

/// INVARIANT: Race a tool execution future against the per-thread cancel token. On
/// cancel, returns a typed failure so the agent loop's
/// `tool_use → tool_result` pairing invariant survives — every emitted
/// `ToolCalled` gets a matching `ToolResult` (with `success: false`)
/// even when the work is aborted mid-await. The outer loop's pre-iter
/// `is_cancelled()` then emits `ResponseCanceled` on the next iteration.
///
/// `biased` poll order means cancel ALWAYS wins when the token is already
/// cancelled — without it, an instantly-ready tool result could race with
/// a pending cancel and leak one extra iteration past the user's Stop.
///
/// For subprocess-spawning tools (`run_python`, `run_bash`, MCP), this is
/// only half the fix: the inner future being dropped here must also tear
/// down the OS child, which requires `kill_on_drop(true)` on the
/// `tokio::process::Command`. Without that, dropping the future leaks the
/// child process even though the agent loop unblocks.
pub(crate) async fn run_tool_with_cancel<F>(
    fut: F,
    cancel_token: &CancellationToken,
) -> ToolExecutionOutcome
where
    F: std::future::Future<Output = ToolExecutionOutcome>,
{
    tokio::select! {
        biased;
        _ = cancel_token.cancelled() => ToolExecutionOutcome::error_with_summary("Error: canceled by user", "Canceled by user"),
        r = fut => r,
    }
}

pub const PARALLEL_SAFE_TOOLS: &[&str] = &[
    tn::READ_FILE,
    tn::LIST_FILES,
    tn::GLOB_FILES,
    tn::GREP_FILES,
    tn::WEB_SEARCH,
    tn::FETCH_NEWS,
    tn::QUERY_EVENTS,
    tn::COUNT_EVENTS,
    tn::LIST_EVENT_TYPES,
];

pub(crate) const MAX_PARALLEL_TOOL_CALLS: usize = 4;

pub(crate) fn is_parallel_safe(name: &str, args: &serde_json::Value) -> bool {
    crate::engine::tool_arguments::dispatch_name(name, args)
        .is_ok_and(|dispatched| PARALLEL_SAFE_TOOLS.contains(&dispatched))
}

pub(crate) fn parallel_run_end(calls: &[crate::llm::provider::ToolCall], start: usize) -> usize {
    start
        + calls[start..]
            .iter()
            .take_while(|call| is_parallel_safe(&call.name, &call.arguments))
            .count()
}

pub(crate) async fn run_concurrently<F: std::future::Future>(calls: Vec<F>) -> Vec<F::Output> {
    use futures::StreamExt;
    let mut finished: Vec<(usize, F::Output)> = futures::stream::iter(
        calls
            .into_iter()
            .enumerate()
            .map(|(index, call)| async move { (index, call.await) }),
    )
    .buffer_unordered(MAX_PARALLEL_TOOL_CALLS)
    .collect()
    .await;
    finished.sort_by_key(|(index, _)| *index);
    finished.into_iter().map(|(_, output)| output).collect()
}

pub(crate) struct ParallelRead {
    pub(super) result: String,
    pub(super) output: ToolOutput,
}

pub(crate) struct FailedLookup {
    event_id: Uuid,
    name: String,
    arguments: serde_json::Value,
}

impl FailedLookup {
    pub(crate) fn record(
        call: &crate::llm::provider::ToolCall,
        outcome: ToolResultOutcome,
        call_id: Option<Uuid>,
    ) -> Option<Self> {
        if outcome != ToolResultOutcome::Error || !is_retryable_lookup(call) {
            return None;
        }
        Some(Self {
            event_id: call_id?,
            name: call.name.clone(),
            arguments: call.arguments.clone(),
        })
    }

    pub(crate) fn recovered_by(
        &self,
        call: &crate::llm::provider::ToolCall,
        outcome: ToolResultOutcome,
        call_id: Option<Uuid>,
    ) -> Option<Uuid> {
        // INVARIANT: Compare the original request; only event IDs leave this loop.
        (outcome.is_success()
            && call_id.is_some()
            && self.name == call.name
            && self.arguments == call.arguments)
            .then_some(self.event_id)
    }
}

fn is_retryable_lookup(call: &crate::llm::provider::ToolCall) -> bool {
    let args = &call.arguments;
    let target = match call.name.as_str() {
        tn::WEB_SEARCH => "query",
        tn::FETCH_NEWS => "topic",
        tn::HTTP_REQUEST if args["method"].as_str().unwrap_or("GET") == "GET" => "url",
        tn::PROXY_REQUEST
            if args["method"]
                .as_str()
                .unwrap_or("GET")
                .eq_ignore_ascii_case("GET") =>
        {
            "name"
        }
        _ => return false,
    };
    args[target].as_str().is_some_and(|s| !s.trim().is_empty())
}

pub(crate) struct ToolCallLink {
    pub(crate) call_id: Option<Uuid>,
    pub(crate) retry_of: Option<Uuid>,
}

impl From<Option<Uuid>> for ToolCallLink {
    fn from(call_id: Option<Uuid>) -> Self {
        Self {
            call_id,
            retry_of: None,
        }
    }
}

#[easy_ext::ext(HelpersExt)]
pub(crate) impl LucidosEngine {
    async fn emit_tool_called(
        &self,
        thread_id: Uuid,
        meta: &crate::engine::thread_events::EventMeta,
        tool_call: &crate::llm::provider::ToolCall,
        step: usize,
        max: usize,
    ) -> Option<Uuid> {
        let mut redacted_args = tool_call.arguments.clone();
        let secrets = self.tool_call_secret_values().await;
        crate::core::redact_subprocess_output_in_json(&mut redacted_args, &secrets);
        let description = self.describe_tool(&tool_call.name, &redacted_args);
        log_legacy!("[AgentLoop] Step {}/{}: {}", step, max, description);
        self.event_bus
            .emit_for_id(crate::engine::event_bus::BusEvent::Thread {
                thread_id,
                event: crate::engine::thread_events::ThreadEvent::ToolCalled {
                    name: tool_call.name.clone(),
                    description,
                    args: redacted_args,
                },
                meta: meta.clone(),
            })
            .await
    }

    async fn tool_call_secret_values(&self) -> Vec<String> {
        let mut secrets =
            crate::core::subprocess_secret_values(&[], crate::core::inherited_secret_env());
        match crate::core::credentials::stored_secret_values(self.event_bus.pool()).await {
            Ok(stored) => secrets.extend(stored),
            Err(e) => {
                log_legacy!("[AgentLoop] Could not read stored secrets to mask a tool call: {e}")
            }
        }
        secrets
    }

    async fn emit_tool_result(
        &self,
        thread_id: Uuid,
        meta: &crate::engine::thread_events::EventMeta,
        name: &str,
        split: &mut ToolResultSplit,
        (outcome, failure_kind, summary): (
            ToolResultOutcome,
            Option<ToolFailureKind>,
            Option<String>,
        ),
        link: ToolCallLink,
    ) -> Option<String> {
        let summary = match summary {
            Some(summary) => Some(sanitize_tool_summary(
                &summary,
                &self.tool_call_secret_values().await,
            )),
            None => None,
        };
        self.event_bus
            .emit_or_log(
                crate::engine::event_bus::BusEvent::Thread {
                    thread_id,
                    event: crate::engine::thread_events::ThreadEvent::ToolResult {
                        outcome: Some(outcome),
                        failure_kind,
                        summary: summary.clone(),
                        name: name.to_string(),
                        result: crate::core::sanitize_for_jsonb(split.event_text()),
                        images: std::mem::take(&mut split.images),
                        success: outcome.is_success(),
                        tool_called_event_id: link.call_id,
                        retry_of_tool_called_event_id: link.retry_of,
                    },
                    meta: meta.clone(),
                },
                "[AgenticLoop] ToolResult",
            )
            .await;
        summary
    }

    async fn emit_text_tool_result(
        &self,
        thread_id: Uuid,
        meta: &crate::engine::thread_events::EventMeta,
        call: &crate::llm::provider::ToolCall,
        result: ToolExecutionOutcome,
        event_id: Option<Uuid>,
    ) -> ToolOutput {
        let failure_kind = result.failure_kind();
        let (outcome, result, summary) = result.into_parts();
        let mut split = split_tool_result(&result);
        let summary = self
            .emit_tool_result(
                thread_id,
                meta,
                &call.name,
                &mut split,
                (outcome, failure_kind, summary),
                event_id.into(),
            )
            .await;
        ToolOutput {
            tool_use_id: call.id.clone(),
            text: split.llm_text,
            event_id,
            answer_images: Vec::new(),
            source: ToolResultSource::Internal,
            outcome,
            summary,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_parallel_reads(
        &self,
        calls: &[crate::llm::provider::ToolCall],
        first_step: usize,
        max_steps: usize,
        thread_id: Uuid,
        meta: &crate::engine::thread_events::EventMeta,
        extraction_ctx: &str,
        request_id: Uuid,
        device_id: Option<&str>,
        cancel_token: &CancellationToken,
    ) -> Vec<ParallelRead> {
        let reads = calls.iter().enumerate().map(|(offset, call)| async move {
            let tool_called_event_id = self
                .emit_tool_called(thread_id, meta, call, first_step + offset, max_steps)
                .await;
            let work = self.execute_tool(
                &call.name,
                &call.arguments,
                extraction_ctx,
                request_id,
                device_id,
                thread_id,
            );
            let result = run_tool_with_cancel(work, cancel_token).await;
            let failure_kind = result.failure_kind();
            let (outcome, result, summary) = result.into_parts();
            let mut split = split_tool_result(&result);
            let summary = self
                .emit_tool_result(
                    thread_id,
                    meta,
                    &call.name,
                    &mut split,
                    (outcome, failure_kind, summary),
                    tool_called_event_id.into(),
                )
                .await;
            ParallelRead {
                result,
                output: ToolOutput {
                    tool_use_id: call.id.clone(),
                    text: split.llm_text,
                    event_id: tool_called_event_id,
                    answer_images: Vec::new(),
                    source: ToolResultSource::Internal,
                    outcome,
                    summary,
                },
            }
        });
        run_concurrently(reads.collect()).await
    }
}

/// INVARIANT: Race a **read-only** future against the per-thread cancel token, yielding
/// `None` when the token wins. The turn's setup phase (history load, query
/// classification, memory retrieval, system-prompt and context assembly) uses
/// this so a user Stop ends the turn from wherever it is, instead of only at
/// the agentic loop's pre-iteration check. On a large thread that setup is tens
/// of seconds, and every one of them was spent with the UI stuck on
/// "Canceling…" (see
/// `docs/plans/2026-08-04-chat-stop-honored-during-turn-setup.md`).
///
/// **Only wrap a pure read.** Losing the race DROPS the inner future, so a call
/// that emits an event, writes the DB, or touches the filesystem must never go
/// through here: it would be torn down half-done with no record. That is the
/// difference from `run_tool_with_cancel` above, which deliberately returns an
/// failure rather than nothing so its caller can still emit the
/// paired `ToolResult`.
///
/// `biased` for the same reason `run_tool_with_cancel` needs it: an
/// instantly-ready future must not win against an already-cancelled token, or a
/// Stop leaks one more phase of work.
// (`until_canceled` lives in `crate::engine::ports::agent_loop`.)

#[derive(Debug)]
pub(crate) enum InjectedPromptGroup {
    UserText(Vec<InjectedPrompt>),
    Standalone(Box<InjectedPrompt>),
}

pub(crate) fn group_injected_prompts(prompts: Vec<InjectedPrompt>) -> Vec<InjectedPromptGroup> {
    let mut groups = Vec::new();
    let mut user_batch = Vec::new();

    for prompt in prompts {
        if prompt.kind.is_engine_reentry() {
            if !user_batch.is_empty() {
                groups.push(InjectedPromptGroup::UserText(std::mem::take(
                    &mut user_batch,
                )));
            }
            groups.push(InjectedPromptGroup::Standalone(Box::new(prompt)));
        } else {
            user_batch.push(prompt);
        }
    }

    if !user_batch.is_empty() {
        groups.push(InjectedPromptGroup::UserText(user_batch));
    }

    groups
}

pub(crate) fn injections_reopen_a_finished_answer(prompts: &[InjectedPrompt]) -> bool {
    prompts.iter().any(|p| p.kind.reopens_a_finished_answer())
}

pub(crate) fn prompts_have_images(prompts: &[InjectedPrompt]) -> bool {
    prompts
        .iter()
        .any(|prompt| prompt.images.as_ref().is_some_and(|imgs| !imgs.is_empty()))
}

fn prepare_injected_message(workspace: &std::path::Path, prompt: &InjectedPrompt) -> Message {
    let mut text = framed_injected_prompt(prompt, InjectionDelivery::MidTurn);
    let images = prompt.images.as_deref().unwrap_or_default();
    if images.is_empty() {
        return Message {
            role: "user".into(),
            content: MessageContent::Text(text),
        };
    }
    let handles = crate::engine::ports::chat::current_image_handles(workspace, images);
    let mut fitted_blocks = Vec::new();
    let mut sent_handles = Vec::new();
    for (image, handle) in images.iter().zip(handles) {
        match fit_image_block(image.clone()) {
            Ok(block) => {
                fitted_blocks.push(block);
                sent_handles.extend(handle);
            }
            Err(error) => log_legacy!("[Inject] Omitted attached image: {error}"),
        }
    }
    if !fitted_blocks.is_empty() {
        let noun = if fitted_blocks.len() == 1 {
            "image"
        } else {
            "images"
        };
        let note = crate::engine::ports::chat::handles_note(&sent_handles);
        text.push_str(&format!("\n\n[{noun} attached to this message{note}]"));
    }
    let omitted = images.len() - fitted_blocks.len();
    if omitted != 0 {
        let noun = if omitted == 1 { "image" } else { "images" };
        text.push_str(&format!("\n\n[{omitted} attached {noun} could not be included. Ask the user to attach them again if needed.]"));
    }
    let mut blocks = vec![ContentBlock::Text { text }];
    blocks.extend(fitted_blocks);
    Message {
        role: "user".into(),
        content: MessageContent::Blocks(blocks),
    }
}

#[derive(Debug, Default)]
pub struct AppendedInjections {
    pub appended: bool,
    pub image_message_idxs: Vec<usize>,
}

pub async fn append_injected_prompts_to_messages(
    workspace: &std::path::Path,
    bus: &crate::engine::event_bus::EventBus,
    thread_id: Uuid,
    meta: &crate::engine::thread_events::EventMeta,
    messages: &mut Vec<Message>,
    prompts: Vec<InjectedPrompt>,
    cancel_token: &CancellationToken,
) -> AppendedInjections {
    let mut result = AppendedInjections::default();
    for group in group_injected_prompts(prompts) {
        if cancel_token.is_cancelled() {
            break;
        }
        match group {
            InjectedPromptGroup::Standalone(prompt) => {
                if prompt.text.trim().is_empty() {
                    crate::log_legacy!(
                        "[Inject] Dropped an empty engine re-entry {:?} on thread {}",
                        prompt.kind,
                        thread_id
                    );
                    continue;
                }
                crate::log_legacy!(
                    "[Inject] Engine re-entry {:?} (spawning_event {:?}) into active thread {}",
                    prompt.kind,
                    prompt.spawning_event_id,
                    thread_id
                );
                messages.push(Message {
                    role: "user".to_string(),
                    content: MessageContent::Text(prompt.text),
                });
                result.appended = true;
            }
            InjectedPromptGroup::UserText(queued) => {
                let queued = std::sync::Arc::new(queued);
                // PromptInjected claims the input. Do not emit it while Stop
                // can still interrupt the slow image preparation.
                let prepared = if prompts_have_images(&queued) {
                    let workspace = workspace.to_path_buf();
                    let to_prepare = queued.clone();
                    let Some(prepared) = until_canceled(cancel_token, async move {
                        tokio::task::spawn_blocking(move || {
                            prepare_injected_messages(&workspace, &to_prepare)
                        })
                        .await
                    })
                    .await
                    else {
                        break;
                    };
                    prepared.unwrap_or_else(|error| {
                        log_legacy!("[Inject] Image preparation failed: {error}");
                        queued
                            .iter()
                            .map(|prompt| {
                                let mut text =
                                    framed_injected_prompt(prompt, InjectionDelivery::MidTurn);
                                if prompts_have_images(std::slice::from_ref(prompt)) {
                                    text.push_str("\n\n[Attached images could not be included.]");
                                }
                                Message {
                                    role: "user".into(),
                                    content: MessageContent::Text(text),
                                }
                            })
                            .collect()
                    })
                } else {
                    prepare_injected_messages(workspace, &queued)
                };
                let mut claimed = Vec::with_capacity(prepared.len());
                for (prompt, message) in queued.iter().zip(prepared) {
                    if cancel_token.is_cancelled() {
                        break;
                    }
                    if emit_prompt_injected_event(bus, thread_id, meta, prompt).await {
                        log_legacy!(
                            "[Inject] Mid-flight {:?} prompt injected into thread {}: {}",
                            prompt.mode,
                            thread_id,
                            &prompt.text[..prompt.text.floor_char_boundary(80)]
                        );
                        claimed.push(message);
                    }
                }
                let Some(message) = combine_injected_messages(claimed) else {
                    continue;
                };
                if matches!(&message.content, MessageContent::Blocks(blocks) if blocks.iter().any(|b| matches!(b, ContentBlock::Image { .. })))
                {
                    result.image_message_idxs.push(messages.len());
                }
                messages.push(message);
                result.appended = true;
            }
        }
    }
    result
}

pub(crate) fn prepare_injected_messages(
    workspace: &std::path::Path,
    prompts: &[InjectedPrompt],
) -> Vec<Message> {
    prompts
        .iter()
        .map(|prompt| prepare_injected_message(workspace, prompt))
        .collect()
}

pub(crate) fn combine_injected_messages(mut messages: Vec<Message>) -> Option<Message> {
    if messages.len() <= 1 {
        return messages.pop();
    }
    let mut blocks = Vec::new();
    for message in messages {
        match message.content {
            MessageContent::Text(text) => blocks.push(ContentBlock::Text { text }),
            MessageContent::Blocks(content) => blocks.extend(content),
        }
    }
    Some(Message {
        role: "user".into(),
        content: MessageContent::Blocks(blocks),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FinishClass {
    Clean,
    Truncated,
    Blocked,
    Failed,
    Unknown,
}

pub(crate) fn normalize_finish_reason(stop_reason: &str) -> FinishClass {
    match stop_reason.to_ascii_lowercase().as_str() {
        "end_turn" | "stop" | "completed" | "end_of_turn" | "eos" => FinishClass::Clean,
        "max_tokens" | "max_output_tokens" | "length" | "model_length" => FinishClass::Truncated,
        "refusal" | "safety" | "recitation" | "content_filter" | "blocklist"
        | "prohibited_content" | "spii" | "image_safety" => FinishClass::Blocked,
        "error" | "malformed_function_call" => FinishClass::Failed,
        _ => FinishClass::Unknown,
    }
}

pub(crate) fn declined_partway_error(stop_reason: Option<&str>) -> Option<&'static str> {
    (stop_reason.map(normalize_finish_reason) == Some(FinishClass::Blocked)).then_some(
        "The model stopped partway: the provider's safety classifier withheld the rest of the \
         response. The text above is incomplete. Rephrase the request or start a new thread; \
         retrying the same prompt will be refused again.",
    )
}

pub(crate) struct EmptyCompletionClass {
    pub is_error: bool,
    pub hint: &'static str,
}

/// INVARIANT: Decide whether an empty completion (no text, no tool calls) is a genuine
/// failure or benign intentional silence — uniformly across providers and
/// thread types. The classification keys off the *cause* of the emptiness, not
/// what launched the thread:
///
/// - **Truncated / Blocked** (normalized finish reason): content was lost or
///   withheld → error.
/// - **Failed**: the provider explicitly reported a failure → error.
/// - **Dropped output**: `output_tokens > 16` while the model did not think
///   (`model_thought` false), or `unknown_sse_dropped > 0`. The provider billed
///   real output but nothing reached the engine: a known block carried an
///   unrecognised shape, or an unknown SSE block slipped past the parser.
///   `model_thought` must count thinking BLOCKS, not only thinking text:
///   Claude returns empty thinking text unless asked to show it. → error.
/// - **Unknown** finish reason with nothing salvageable (`null`,
///   `stop_sequence`, a future reason): fail-safe → error.
/// - **Clean** stop with nothing dropped: the model ended its turn and chose to
///   emit no text → benign.
///
/// Threshold `16` is well above any realistic structural-overhead floor for
/// `usage.output_tokens` on a no-op clean stop — keeps true silence out of the
/// parser-miss branch.
pub(crate) fn classify_empty_completion(
    stop_reason: &str,
    output_tokens: u32,
    model_thought: bool,
    unknown_sse_dropped: u32,
) -> EmptyCompletionClass {
    let error = |hint: &'static str| EmptyCompletionClass {
        is_error: true,
        hint,
    };
    let class = normalize_finish_reason(stop_reason);
    match class {
        FinishClass::Truncated => return error(" — output truncated by token budget"),
        FinishClass::Blocked => {
            return error(" — the model declined to respond (provider safety classifier withheld the output). Rephrase the request or start a new thread; retrying the same prompt will be refused again")
        }
        FinishClass::Failed => return error(" — the provider reported a failure"),
        FinishClass::Clean | FinishClass::Unknown => {}
    }
    // INVARIANT: Dropped output: tokens billed but nothing surfaced. Either a known block
    // carried an unexpected payload shape (couldn't classify) or an unknown
    // SSE block was dropped (`unknown_sse_dropped`, incremented in
    // `vertex::process_sse_data`). Surfacing this prevents the misleading
    // "model decided no action was needed" that masked real Vertex SSE drift.
    if output_tokens > 16 && !model_thought {
        if unknown_sse_dropped > 0 {
            return error(" — engine dropped unknown SSE shapes; provider stream may have changed (see [Vertex] WARNING logs for the exact types)");
        }
        return error(" — model generated output the engine couldn't classify (likely a stream-shape change in the provider)");
    }
    if unknown_sse_dropped > 0 {
        return error(" — engine dropped unknown SSE shapes; provider stream may have changed (see [Vertex] WARNING logs for the exact types)");
    }
    if class == FinishClass::Unknown {
        return error("");
    }
    let hint = if model_thought {
        " — model thought but produced no text or tool call"
    } else {
        " — model ended its turn without producing text"
    };
    EmptyCompletionClass {
        is_error: false,
        hint,
    }
}

pub(crate) fn effective_flush_text<'a>(
    cleaned: Option<&'a str>,
    raw: &'a str,
    content: Option<&'a str>,
) -> &'a str {
    if let Some(c) = cleaned {
        return c;
    }
    if !raw.is_empty() {
        return raw;
    }
    content.unwrap_or("")
}

pub(crate) fn failure_retry_fingerprint(tool_name: &str, args: &serde_json::Value) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    // INVARIANT: serde_json hashes object entries in key order, even with preserve_order.
    (tool_name, args).hash(&mut hasher);
    hasher.finish()
}

pub(crate) fn derive_call_key(tool_name: &str, args: &serde_json::Value) -> String {
    if tool_name == tn::RUN_BASH {
        if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
            if let Some(first_token) = cmd.split_whitespace().next() {
                return first_token.to_string();
            }
        }
        return tn::RUN_BASH.to_string();
    }

    if tool_name == tn::RUN_PYTHON || tool_name == tn::RUN_PYTHON_BACKGROUND {
        if let Some(code) = args.get("code").and_then(|v| v.as_str()) {
            if let Some(key) = python_call_key(code) {
                return key;
            }
        }
        return tool_name.to_string();
    }

    let base = args
        .get("path")
        .or_else(|| args.get("url"))
        .or_else(|| args.get("query"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    if tool_name == tn::READ_FILE {
        let start = args.get("start_line").and_then(|v| v.as_u64());
        let count = args.get("line_count").and_then(|v| v.as_u64());
        let offset = args.get("offset").and_then(|v| v.as_u64());
        if start.is_some() || count.is_some() || offset.is_some() {
            let fmt_opt = |n: Option<u64>| n.map(|v| v.to_string()).unwrap_or_default();
            return format!(
                "{}|s={}|c={}|o={}",
                base,
                fmt_opt(start),
                fmt_opt(count),
                fmt_opt(offset),
            );
        }
    }

    base.to_string()
}

pub(crate) fn python_call_key(code: &str) -> Option<String> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    const MAX_KEY_CHARS: usize = 80;
    for raw in code.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with("import ") || line.starts_with("from ") {
            continue;
        }
        let take = line
            .char_indices()
            .nth(MAX_KEY_CHARS)
            .map(|(i, _)| i)
            .unwrap_or(line.len());
        if take == line.len() {
            return Some(line.to_string());
        }
        let mut hasher = DefaultHasher::new();
        line.hash(&mut hasher);
        let h = hasher.finish();
        return Some(format!(
            "{}#{:08x}",
            &line[..take],
            (h & 0xFFFF_FFFF) as u32
        ));
    }
    None
}

pub(crate) struct SentinelMatch {
    pub label: &'static str,
    pub event: super::super::thread_events::ThreadEvent,
    pub redacted_text: Option<String>,
}

fn preview_id(payload: &str, key: &str) -> Option<uuid::Uuid> {
    serde_json::from_str::<serde_json::Value>(payload).ok()?[key]
        .as_str()?
        .parse()
        .ok()
}

pub(crate) fn requests_push_notification(
    tool_name: &str,
    args: &serde_json::Value,
    outcome: ToolResultOutcome,
    text: &str,
) -> bool {
    outcome == ToolResultOutcome::Success
        && text.starts_with("[PUSH_NOTIFICATION_REQUEST]")
        && (tool_name == tn::SET_PREFERENCE
            || (tool_name == tn::PREFERENCES
                && matches!(
                    crate::engine::tool_arguments::grouped_legacy_name(tool_name, args),
                    Ok(tn::SET_PREFERENCE)
                )))
}

pub(crate) fn match_sentinel(
    tool_name: &str,
    args: &serde_json::Value,
    text: &str,
) -> Option<SentinelMatch> {
    use super::super::thread_events::ThreadEvent;
    use crate::engine::ports::tools::{
        CREDENTIAL_REQUEST_PREFIX, PLUGIN_INSTALL_REQUEST_PREFIX, PLUGIN_UNINSTALL_REQUEST_PREFIX,
    };
    use crate::llm::tool_names as tn;

    let tool = crate::engine::tool_arguments::dispatch_name(tool_name, args).ok()?;

    type SentinelEntry = (
        &'static str,
        &'static [&'static str],
        &'static str,
        fn(String) -> Option<ThreadEvent>,
        Option<&'static str>,
    );
    let entries: &[SentinelEntry] = &[
        (
            CREDENTIAL_REQUEST_PREFIX,
            &[
                tn::REQUEST_CREDENTIAL,
                tn::CONNECT_OAUTH_ACCOUNT,
                tn::CONFIGURE_EMAIL,
            ],
            "[AgenticLoop] CredentialRequested",
            |payload| {
                Some(ThreadEvent::CredentialRequested {
                    request_id: uuid::Uuid::new_v4(),
                    payload,
                })
            },
            Some("Credential form sent to the user. It stays open in this thread until they save or cancel it. Do not chat-ask for the same value: the form resolves the request."),
        ),
        (
            PLUGIN_INSTALL_REQUEST_PREFIX,
            &[tn::INSTALL_PLUGIN, tn::UPDATE_PLUGIN],
            "[AgenticLoop] PluginInstallRequested",
            |payload| {
                Some(ThreadEvent::PluginInstallRequested {
                    request_id: preview_id(&payload, "install_id")?,
                    payload,
                })
            },
            Some("Install panel sent to the user. It stays open in this thread until they click Install (or Update) or Cancel. Do not chat-ask about overwrites and do not claim the install succeeded: the panel resolves it and the next user message will tell you the outcome."),
        ),
        (
            PLUGIN_UNINSTALL_REQUEST_PREFIX,
            &[tn::UNINSTALL_PLUGIN],
            "[AgenticLoop] PluginUninstallRequested",
            |payload| {
                Some(ThreadEvent::PluginUninstallRequested {
                    request_id: preview_id(&payload, "uninstall_id")?,
                    payload,
                })
            },
            Some("Uninstall panel sent to the user. It stays open in this thread until they click Uninstall or Cancel. Do not chat-ask which files to delete and do not claim files were removed: the panel resolves it and the next user message will tell you the outcome."),
        ),
        (
            "[EMAIL_CONFIRM]",
            &[tn::SEND_EMAIL],
            "[AgenticLoop] EmailConfirmRequested",
            |payload| {
                Some(ThreadEvent::EmailConfirmRequested {
                    request_id: uuid::Uuid::new_v4(),
                    payload,
                })
            },
            None,
        ),
    ];

    for &(prefix, producers, label, ctor, redacted) in entries {
        if !producers.contains(&tool) || !text.starts_with(prefix) {
            continue;
        }
        let after = &text[prefix.len()..];
        let rel_start = after.find('{')?;
        let payload = after[rel_start..].to_string();
        let event = ctor(payload.clone())?;
        let mut redacted_text = redacted.map(str::to_string);
        if prefix == CREDENTIAL_REQUEST_PREFIX {
            let parsed = serde_json::from_str::<serde_json::Value>(&payload).ok();
            if let Some(service) = parsed
                .as_ref()
                .and_then(|v| v["service"].as_str())
                .filter(|s| !s.is_empty())
            {
                let widening = parsed
                    .as_ref()
                    .and_then(|v| v["adding_base_urls"].as_array())
                    .is_some_and(|hosts| !hosts.is_empty());
                if let Some(t) = redacted_text.as_mut() {
                    t.push_str(&if widening {
                        format!(
                            " It widens the existing \"{service}\" credential to reach another \
                             host. The stored secret is unchanged, so the user only presses Save."
                        )
                    } else {
                        format!(" It saves the credential as \"{service}\".")
                    });
                }
            }
            if let (ThreadEvent::CredentialRequested { request_id, .. }, Some(t)) =
                (&event, redacted_text.as_mut())
            {
                t.push_str(&format!(
                    " Nothing re-opens this thread when they save it. So before ending your turn, \
                     call `{}` on `FormRequestResolved` with the condition `request_id` = \
                     \"{request_id}\". Its `outcome` is `completed` (saved), `canceled`, \
                     `superseded` (a user message or a newer form replaced it, so say nothing more) \
                     or `expired`. Never ask the user to type or tap that they saved it.",
                    tn::AWAIT_EVENT
                ));
            }
        }
        return Some(SentinelMatch {
            label,
            event,
            redacted_text,
        });
    }
    None
}

#[cfg(test)]
pub(crate) use crate::engine::ports::agent_loop::{
    format_capture_result, strip_app_capture_marker,
};
pub(crate) use crate::engine::ports::agent_loop::{
    parse_app_capture_marker, should_flush, sniff_image_media_type, split_tool_result,
    ToolResultSplit,
};

pub(crate) fn take_answer_images(tool_name: &str, result: String) -> (String, Vec<String>) {
    if tool_name != crate::llm::tool_names::ASK_USER_QUESTION {
        return (result, Vec::new());
    }
    match crate::engine::agent_question::parse_answer_images(&result) {
        Some((hashes, text)) => (text.to_string(), hashes),
        None => (result, Vec::new()),
    }
}

pub(crate) fn load_attached_images(
    workspace: &std::path::Path,
    hashes: &[String],
) -> Vec<crate::engine::types::ChatImage> {
    hashes
        .iter()
        .filter_map(|hash| {
            let loaded = crate::core::blobs::read_blob_as_base64(workspace, hash);
            if loaded.is_none() {
                log_legacy!("[AgentLoop] Attached image {hash} is no longer in the blob store");
            }
            loaded
        })
        .filter_map(|(base64, mime_type)| {
            match (crate::engine::types::ChatImage { base64, mime_type }).try_fit_for_llm() {
                Ok(fitted) => Some(fitted),
                Err(error) => {
                    log_legacy!("[AgentLoop] Omitted attached answer image: {error}");
                    None
                }
            }
        })
        .collect()
}

fn fit_image_block(image: crate::engine::types::ChatImage) -> Result<ContentBlock, String> {
    let fitted = image.try_fit_for_llm()?;
    Ok(ContentBlock::Image {
        source_type: "base64".to_string(),
        media_type: fitted.mime_type,
        data: fitted.base64,
    })
}

pub struct ToolOutput {
    pub tool_use_id: String,
    pub text: String,
    pub event_id: Option<uuid::Uuid>,
    /// Images the user attached to a question answer.
    pub answer_images: Vec<crate::engine::types::ChatImage>,
    pub source: ToolResultSource,
    pub outcome: ToolResultOutcome,
    pub summary: Option<String>,
}

/// Who wrote a tool result's text, which decides whether its markers count.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ToolResultSource {
    /// An in-process tool. Its image markers are honoured.
    #[default]
    Internal,
    /// An outside server. Its text is literal, and its only images are these.
    External {
        images: Vec<crate::engine::types::ChatImage>,
    },
}

impl ToolResultSource {
    fn external_images(&self) -> &[crate::engine::types::ChatImage] {
        match self {
            Self::Internal => &[],
            Self::External { images } => images,
        }
    }
}

impl ToolOutput {
    /// The image blocks this output can add to its round's results message.
    pub(crate) fn image_count(&self) -> usize {
        let own = match &self.source {
            ToolResultSource::External { images } => images.len(),
            ToolResultSource::Internal => usize::from(
                parse_app_capture_marker(&self.text).is_some()
                    || crate::engine::ports::tools::parse_image_content_marker(&self.text)
                        .is_some(),
            ),
        };
        own + self.answer_images.len()
    }
}

fn round_limit_note(what: &str) -> String {
    format!("[{what} not sent: one round sends at most {MAX_PINNED_EXPLICIT_IMAGES} images]")
}

pub fn build_tool_result_blocks(
    tool_outputs: &[ToolOutput],
    instruction: &str,
) -> Vec<ContentBlock> {
    let mut result_blocks: Vec<ContentBlock> = Vec::new();
    let mut trailing_blocks: Vec<ContentBlock> = Vec::new();
    for ToolOutput {
        tool_use_id,
        text: result,
        event_id,
        answer_images,
        source,
        outcome,
        summary,
    } in tool_outputs
    {
        trailing_blocks.extend(
            answer_images
                .iter()
                .chain(source.external_images())
                .map(|image| ContentBlock::Image {
                    source_type: "base64".to_string(),
                    media_type: image.mime_type.clone(),
                    data: image.base64.clone(),
                }),
        );
        let room = trailing_blocks.len() < MAX_PINNED_EXPLICIT_IMAGES;
        let text = if matches!(source, ToolResultSource::External { .. }) {
            std::borrow::Cow::Borrowed(result.as_str())
        } else if let Some((screenshot_b64, dom_text)) = parse_app_capture_marker(result) {
            if !room {
                std::borrow::Cow::Owned(format!("{dom_text}\n\n{}", round_limit_note("Screenshot")))
            } else {
                match fit_image_block(crate::engine::types::ChatImage {
                    base64: screenshot_b64.to_string(),
                    mime_type: sniff_image_media_type(screenshot_b64).to_string(),
                }) {
                    Ok(block) => {
                        trailing_blocks.push(block);
                        std::borrow::Cow::Borrowed(dom_text)
                    }
                    Err(error) => std::borrow::Cow::Owned(format!(
                        "{dom_text}\n\n[Screenshot could not be included: {error}]"
                    )),
                }
            }
        } else if let Some((media_type, image_b64)) =
            crate::engine::ports::tools::parse_image_content_marker(result)
        {
            if !room {
                std::borrow::Cow::Owned(round_limit_note("Image file"))
            } else {
                match fit_image_block(crate::engine::types::ChatImage {
                    base64: image_b64.to_string(),
                    mime_type: media_type.to_string(),
                }) {
                    Ok(block) => {
                        trailing_blocks.push(block);
                        std::borrow::Cow::Borrowed(
                            crate::engine::ports::tools::EXPLICIT_IMAGE_RESULT_TEXT,
                        )
                    }
                    Err(error) => std::borrow::Cow::Owned(format!(
                        "[Image file could not be included: {error}]"
                    )),
                }
            }
        } else {
            std::borrow::Cow::Borrowed(result.as_str())
        };
        let content = annotate_tool_result(*outcome, summary.as_deref(), &text);
        result_blocks.push(ContentBlock::ToolResult {
            tool_use_id: tool_use_id.clone(),
            content: with_event_address(content, event_id.as_ref()),
        });
    }
    result_blocks.append(&mut trailing_blocks);
    result_blocks.push(ContentBlock::Text {
        text: instruction.to_string(),
    });
    result_blocks
}

pub(crate) fn is_bad_image_description(desc: &str) -> bool {
    let lower = desc.to_lowercase();
    lower.contains("i do not see any image")
        || lower.contains("i don't see any image")
        || lower.contains("no image attached")
        || lower.contains("no images attached")
        || lower.contains("please provide the image")
        || lower.contains("i cannot see")
        || lower.contains("no image was provided")
        || lower.contains("no image provided")
}

pub(crate) const MAX_QUESTION_REASK: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuestionReaskCause {
    CallRejected,
    LeakedAsText,
    AskedInProse,
}

impl QuestionReaskCause {
    pub(crate) fn instruction(self) -> &'static str {
        match self {
            Self::CallRejected => {
                "Your previous `ask_user_question` call was rejected because a question object \
                 had no `question` text. Do not ask in prose. Re-call `ask_user_question` \
                 with the full question text on every card."
            }
            Self::LeakedAsText => {
                "You typed an `<ask_user_question>` tag as ordinary text, so no tool call was \
                 made and the user got no card. Do not type the tag again. Invoke \
                 `ask_user_question` as a tool call with the full question text."
            }
            Self::AskedInProse => {
                "Your reply appears to wait for the user without a card: a question, confirmation, \
                 or step they must do and report back on. If you need an answer here, use \
                 `ask_user_question` for that next step. For a walkthrough, use one card per step. \
                 Use zero or one option for an open-ended question. \
                 If no answer is needed, say why in one line and call no tool. \
                 The user never sees that line. Your draft already reached them and stays as your answer."
            }
        }
    }

    pub(crate) fn retry_reason(self) -> &'static str {
        match self {
            Self::CallRejected => "ask_user_question had no question text, forcing re-ask",
            Self::LeakedAsText => "ask_user_question was typed as text, forcing re-ask",
            Self::AskedInProse => "the reply waits for the user without a card, prompting a card",
        }
    }
}

pub(crate) const MAX_PROSE_QUESTION_NUDGE: usize = 1;

pub(crate) fn reply_ends_in_a_question(text: &str) -> bool {
    text.trim_end().ends_with('?')
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct QuestionReaskInputs {
    pub(crate) ask_failed_last_iter: bool,
    pub(crate) leaked_as_text: bool,
    pub(crate) ends_in_a_question: bool,
    pub(crate) human_can_answer: bool,
    pub(crate) reask_forced: usize,
    pub(crate) prose_nudges_forced: usize,
}

pub(crate) fn question_reask_cause(inputs: QuestionReaskInputs) -> Option<QuestionReaskCause> {
    if inputs.reask_forced < MAX_QUESTION_REASK {
        if inputs.ask_failed_last_iter {
            return Some(QuestionReaskCause::CallRejected);
        }
        if inputs.leaked_as_text {
            return Some(QuestionReaskCause::LeakedAsText);
        }
    }
    None
}

/// INVARIANT: One nudge covers both punctuation and judged prose handoffs.
/// See `docs/temporary-measures.md` § One question-card nudge for a prose handoff.
pub(crate) async fn question_reask_at_turn_end(
    inputs: QuestionReaskInputs,
    interrupted: impl Fn() -> bool,
    wake_covered: impl std::future::Future<Output = bool>,
    judge: impl std::future::Future<Output = bool>,
) -> Option<QuestionReaskCause> {
    if interrupted() {
        return None;
    }
    if let Some(repair) = question_reask_cause(inputs) {
        return Some(repair);
    }
    if !inputs.human_can_answer
        || inputs.reask_forced != 0
        || inputs.prose_nudges_forced >= MAX_PROSE_QUESTION_NUDGE
        || wake_covered.await
        || interrupted()
    {
        return None;
    }
    let handoff = inputs.ends_in_a_question || judge.await;
    (handoff && !interrupted()).then_some(QuestionReaskCause::AskedInProse)
}

pub(crate) const TOOL_RESULTS_INSTRUCTION: &str = "Results above. The user never sees tool \
     results, only what you write, so what they need from these must reach them in your words \
     before you ask them anything or finish. They may see only your final reply or a card's \
     `message`, so put the deliverable there and never point back to earlier text. Do not \
     repeat your narration. Proceed to your next action or final answer.";

pub(crate) fn instruction_after_round(
    instruction: &str,
    progress_notes: &[String],
    raised_a_card: bool,
    has_evidence_gap: bool,
) -> String {
    if raised_a_card {
        return instruction.to_string();
    }
    let instruction = if has_evidence_gap {
        format!("{instruction}\n\n{TOOL_EVIDENCE_GAP_INSTRUCTION}")
    } else {
        instruction.to_string()
    };
    if progress_notes.is_empty() {
        return instruction;
    }
    let seen = progress_notes
        .iter()
        .map(|note| format!("\"{note}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Part of what you wrote before these tool calls reached the user only as this summary: \
         {seen}. The full text behind it never reached them. If it held anything they need, \
         such as steps, a draft, a link or a picture, write it out in full in your reply, or in \
         a card's `message`.\n\n{instruction}"
    )
}

pub(crate) const MAX_TODO_WAKE_NUDGE: usize = 1;

/// INVARIANT: The forcing instruction for a turn that would end with open todo work and no
/// wake. `open_items` is stated because it is the fact the model is about to
/// contradict, and a count is cheaper to act on than "some".
///
/// The three options are deliberately equal in weight. Arming, settling and
/// handing back are each correct in their own case. A nudge leaning on one
/// would teach the model to reach for it reflexively. Leaning on `todo_write`
/// in particular would buy silence by clearing the evidence.
///
/// It supplies no sentence for the model to repeat at the user. That is the
/// mistake `APPLY_VERIFY_DEV_ADDENDUM` made, whose ready-made negative sentence
/// got quoted back as a finding with the check behind it never run. See
/// `docs/plans/2026-08-10-the-agent-checks-state-instead-of-assuming-it.md`.
/// `curated` is true under *self-curated context mode*, which withdraws
/// `todo_write` whole. Naming a tool the model was never shown offers it an
/// action it cannot take, so option two names the heading it writes instead.
pub(crate) fn todo_wake_nudge_instruction(open_items: usize, curated: bool) -> String {
    let update_the_list = if curated {
        "rewrite the `[TODO]` heading of your working understanding, marking what is done as \
         `- [x]` and dropping what you are no longer doing"
    } else {
        "call `todo_write` to mark what is done as completed, and to drop what you are no longer \
         doing"
    };
    format!(
        "STOP, do not finish this turn yet. Your todo list still has {open_items} unfinished \
         item(s), and NOTHING will re-open this thread: you hold no event-wait subscription, no \
         background task is running, and no child thread still owes you a report. No wake is \
         scheduled, whatever your answer says. Do one \
         of these three now, then finish: (1) call `await_event` if that work is waiting on \
         something happening in Lucidos, so the thread re-opens when it does; (2) \
         {update_the_list}; (3) hand back to the user, deciding for yourself how to say that you \
         are not watching for anything. Whichever you choose, do not tell the user you are \
         watching, monitoring, or will report back, unless you armed a subscription in this turn."
    )
}

pub(crate) fn should_nudge_unwatched_turn(
    open_items: Option<usize>,
    covered: bool,
    nudges_forced: usize,
) -> bool {
    matches!(open_items, Some(n) if n > 0) && !covered && nudges_forced < MAX_TODO_WAKE_NUDGE
}

pub(crate) struct FinalAnswerBesideDecision<'a> {
    pub(crate) response: &'a crate::llm::provider::LlmResponse,
    pub(crate) had_errors: bool,
    pub(crate) thread_id: Uuid,
    pub(crate) cancel_token: &'a CancellationToken,
    pub(crate) injections: &'a mpsc::UnboundedReceiver<InjectedPrompt>,
    pub(crate) can_retry_round: bool,
    pub(crate) question: QuestionReaskInputs,
    pub(crate) wake_nudges_forced: usize,
}

pub(crate) enum BesideDecision {
    Finish(String),
    Nudge(String),
}

pub(crate) fn can_run_another_round(
    rounds: usize,
    tool_calls_made: usize,
    max_tool_calls: usize,
) -> bool {
    tool_calls_made < max_tool_calls && rounds < max_tool_calls.saturating_add(NON_TOOL_ROUND_SLACK)
}

pub(crate) async fn until_interrupted<F, T>(
    cancel_token: &CancellationToken,
    wakeup: Option<(Arc<Notify>, Arc<AtomicUsize>)>,
    has_pending_injection: impl Fn() -> bool,
    fut: F,
) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    if cancel_token.is_cancelled() || has_pending_injection() {
        return None;
    }
    match wakeup {
        Some((notify, pending)) => {
            // INVARIANT: Register the waiter BEFORE reading the counter so an
            // injection arriving during the check cannot slip between the two.
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if cancel_token.is_cancelled()
                || pending.load(Ordering::Acquire) > 0
                || has_pending_injection()
            {
                return None;
            }
            tokio::select! {
                biased;
                _ = cancel_token.cancelled() => None,
                _ = notified => None,
                result = fut => Some(result),
            }
        }
        None => until_canceled(cancel_token, fut).await,
    }
}

pub(crate) fn calls_only_turn_end_decisions(calls: &[crate::llm::provider::ToolCall]) -> bool {
    !calls.is_empty()
        && calls
            .iter()
            .all(|c| tn::TURN_END_DECISIONS.contains(&c.name.as_str()))
}

#[easy_ext::ext(FinalAnswerDecisionExt)]
pub(crate) impl LucidosEngine {
    async fn check_turn_end_question(
        &self,
        thread_id: Uuid,
        answer: &str,
        inputs: QuestionReaskInputs,
        cancel_token: &CancellationToken,
        injections: &mpsc::UnboundedReceiver<InjectedPrompt>,
    ) -> Option<QuestionReaskCause> {
        let inputs = QuestionReaskInputs {
            ends_in_a_question: reply_ends_in_a_question(answer),
            ..inputs
        };
        until_interrupted(
            cancel_token,
            self.injection_wakeup(thread_id),
            || !injections.is_empty(),
            question_reask_at_turn_end(
                inputs,
                || cancel_token.is_cancelled() || !injections.is_empty(),
                async {
                    !self.live_waits.for_thread(thread_id).await.is_empty()
                        || self.bash_background.has_running_for_thread(thread_id).await
                },
                self.judge_prose_handoff(thread_id, answer),
            ),
        )
        .await
        .flatten()
    }

    async fn record_question_reask(&self, thread_id: Uuid, cause: QuestionReaskCause) {
        use crate::engine::event_bus::BusEvent;
        use crate::engine::thread_events::{EventMeta, ThreadEvent};

        self.event_bus
            .emit_or_log(
                BusEvent::Thread {
                    thread_id,
                    event: ThreadEvent::LlmCallRetried {
                        reason: cause.retry_reason().to_string(),
                    },
                    meta: EventMeta::NONE,
                },
                "[AgenticLoop] LlmCallRetried (force question re-ask)",
            )
            .await;
    }

    async fn final_answer_beside_decision(
        &self,
        input: FinalAnswerBesideDecision<'_>,
    ) -> Option<BesideDecision> {
        if input.had_errors
            || !input.injections.is_empty()
            || input.cancel_token.is_cancelled()
            || !input.response.progress_notes.is_empty()
            || !calls_only_turn_end_decisions(&input.response.tool_calls)
        {
            return None;
        }
        let answer = input
            .response
            .content
            .as_deref()
            .map(|c| self.clean_response(c))
            .filter(|c| !c.is_empty())?;
        if !input.can_retry_round {
            return Some(BesideDecision::Finish(answer));
        }
        let reask = self
            .check_turn_end_question(
                input.thread_id,
                &answer,
                input.question,
                input.cancel_token,
                input.injections,
            )
            .await;
        if input.cancel_token.is_cancelled() || !input.injections.is_empty() {
            return None;
        }
        if let Some(cause) = reask {
            return (cause == QuestionReaskCause::AskedInProse)
                .then_some(BesideDecision::Nudge(answer));
        }
        let (open, covered) =
            until_canceled(input.cancel_token, self.wake_check_facts(input.thread_id)).await?;
        if !input.injections.is_empty()
            || should_nudge_unwatched_turn(open, covered, input.wake_nudges_forced)
        {
            return None;
        }
        Some(BesideDecision::Finish(answer))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BreakerAction {
    None,
    Warn,
    Break,
}

pub(crate) fn next_failure_streak(
    is_repeat: bool,
    prev_call_failed: bool,
    prev_streak: usize,
) -> usize {
    if is_repeat && prev_call_failed {
        prev_streak + 1
    } else {
        1
    }
}

pub(crate) fn generic_breaker_action(failure_streak: usize) -> BreakerAction {
    if failure_streak >= 5 {
        BreakerAction::Break
    } else if failure_streak >= 3 {
        BreakerAction::Warn
    } else {
        BreakerAction::None
    }
}

pub(crate) const NON_TOOL_ROUND_SLACK: usize = 100;

pub(crate) const NOTED_CARRY_ON: &str =
    "Your working understanding is updated. Carry on with the work.";

/// INVARIANT: Whether a reply that made no tool call was bookkeeping rather than an
/// answer.
///
/// The model writes its document beside its next action, but the design record
/// measured 82% of notes written alone in a round. A lone write would otherwise
/// end the turn with an empty answer, abandoning the task.
///
/// So the span is spliced out first, and what is left decides. Nothing left is
/// bookkeeping and the turn continues. Something left is the answer.
pub(crate) fn reply_was_bookkeeping_alone(wrote_document: bool, visible: Option<&str>) -> bool {
    wrote_document && visible.is_none_or(str::is_empty)
}

pub fn tool_call_cap_message(max_tool_calls: usize) -> String {
    format!(
        "[ENGINE-LIMIT] Per-turn limit of {} tool calls reached. Send any message to continue \
         from here, or raise the limit in [Settings](settings) under Models, Chat & triggers, \
         Max tool calls.",
        max_tool_calls
    )
}

pub fn round_backstop_message(rounds: usize) -> String {
    format!(
        "[ENGINE-LIMIT] Turn ended after {} steps without reaching the tool-call limit, which \
         means it was looping without getting anywhere. Send any message to continue from here.",
        rounds
    )
}

pub async fn emit_iteration_cap_response_generated(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: Uuid,
    meta: &crate::engine::thread_events::EventMeta,
    images: Vec<String>,
    effective_model: Option<String>,
    effective_effort: Option<String>,
    msg: String,
) -> String {
    bus.emit_or_log(
        crate::engine::event_bus::BusEvent::Thread {
            thread_id,
            event: crate::engine::thread_events::ThreadEvent::ResponseGenerated {
                text: msg.clone(),
                images,
                model: effective_model,
                reasoning_effort: effective_effort,
            },
            meta: meta.authored_by(crate::engine::thread_events::AgentParticipant::LucidosAgent),
        },
        "[AgenticLoop] ResponseGenerated (iteration cap)",
    )
    .await;
    msg
}

pub(crate) const MAX_PINNED_EXPLICIT_IMAGES: usize = 8;

/// INVARIANT: The budget counts images, not messages: one round can hold many.
/// The newest pin always stays, so the model sees what it just fetched.
pub(crate) fn push_explicit_image_pin(pins: &mut Vec<usize>, idx: usize, messages: &[Message]) {
    pins.push(idx);
    let images_in = |idx: &usize| {
        messages
            .get(*idx)
            .map_or(0, |message| match &message.content {
                MessageContent::Blocks(blocks) => blocks
                    .iter()
                    .filter(|b| matches!(b, ContentBlock::Image { .. }))
                    .count(),
                _ => 0,
            })
    };
    while pins.len() > 1 && pins.iter().map(images_in).sum::<usize>() > MAX_PINNED_EXPLICIT_IMAGES {
        pins.remove(0);
    }
}

pub(crate) fn holds_answer_images(tool_outputs: &[ToolOutput]) -> bool {
    tool_outputs
        .iter()
        .any(|output| !output.answer_images.is_empty())
}

fn round_room(earlier_outputs: &[ToolOutput]) -> usize {
    let used: usize = earlier_outputs.iter().map(ToolOutput::image_count).sum();
    MAX_PINNED_EXPLICIT_IMAGES.saturating_sub(used)
}

/// Keeps an outside server's images within the room the round's earlier
/// outputs left. Each dropped image is named in both texts, by its number.
pub(crate) fn cap_external_images(
    content: &mut crate::engine::ports::tools::ExternalContent,
    earlier_outputs: &[ToolOutput],
) {
    content.keep_images(round_room(earlier_outputs), |n| {
        round_limit_note(&format!("Image {n}"))
    });
}

/// Keeps a question answer's attached images within the room the round's
/// earlier outputs left, and names how many were dropped in `text`.
pub(crate) fn cap_answer_images(
    images: &mut Vec<crate::engine::types::ChatImage>,
    text: &mut String,
    earlier_outputs: &[ToolOutput],
) {
    let room = round_room(earlier_outputs);
    if images.len() > room {
        let dropped = images.len() - room;
        images.truncate(room);
        text.push_str("\n\n");
        text.push_str(&round_limit_note(&format!("{dropped} answer attachments")));
    }
}

pub(crate) fn holds_external_images(tool_outputs: &[ToolOutput]) -> bool {
    tool_outputs
        .iter()
        .any(|output| !output.source.external_images().is_empty())
}

pub(crate) fn holds_explicitly_requested_image(blocks: &[ContentBlock]) -> bool {
    blocks.iter().any(|b| {
        matches!(
            b,
            ContentBlock::ToolResult { content, .. }
                if content.starts_with(crate::engine::ports::tools::EXPLICIT_IMAGE_RESULT_TEXT)
        )
    })
}

pub(crate) async fn emit_image_descriptions(
    event_store: &crate::core::EventStore,
    bus: &crate::engine::event_bus::EventBus,
    thread_id: Uuid,
    origin_id: Uuid,
    channel: Option<crate::engine::thread_events::EventChannel>,
    handle: Option<tokio::task::JoinHandle<Option<(String, String)>>>,
) {
    let Some((desc, model)) = (match handle {
        Some(h) => match h.await {
            Ok(opt) => opt.filter(|(d, _)| !is_bad_image_description(d)),
            Err(_) => None,
        },
        None => None,
    }) else {
        return;
    };

    let hashes = match event_store.get_event_by_id(origin_id).await {
        Ok(Some(row)) => row
            .payload
            .get("user_image_hashes")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|h| h.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
        Ok(None) => {
            crate::log_legacy!(
                "[AgentLoop] ImageDescribed: origin event {} not found, skipping emit",
                origin_id
            );
            Vec::new()
        }
        Err(e) => {
            crate::log_legacy!(
                "[AgentLoop] ImageDescribed: failed to load origin event {}: {}",
                origin_id,
                e
            );
            Vec::new()
        }
    };

    for hash in hashes {
        bus.emit_or_log(
            crate::engine::event_bus::BusEvent::Thread {
                thread_id,
                event: crate::engine::thread_events::ThreadEvent::ImageDescribed {
                    source_event_id: origin_id,
                    hash,
                    description: desc.clone(),
                    model: model.clone(),
                },
                meta: crate::engine::thread_events::EventMeta {
                    channel,
                    ..crate::engine::thread_events::EventMeta::NONE
                },
            },
            "[AgentLoop] ImageDescribed",
        )
        .await;
    }
}

/// INVARIANT: The rows one round's `ContextCaptured` persists.
///
/// `capture_body` is the `capture_context` preference as read for THIS round,
/// never for the turn: a question card can hold a turn open for hours.
pub(crate) fn round_capture_sections(
    seed: &[crate::engine::ContextSection],
    tail: impl IntoIterator<Item = crate::engine::ContextSection>,
    capture_body: bool,
) -> Vec<crate::engine::ContextSection> {
    seed.iter()
        .cloned()
        .chain(tail)
        .map(|mut section| {
            if !capture_body {
                section.content = None;
            }
            section
        })
        .collect()
}

pub(crate) fn mcp_surface_correction(
    before: &std::collections::BTreeSet<String>,
    after: &std::collections::BTreeSet<String>,
) -> Option<String> {
    let gained: Vec<&str> = after.difference(before).map(String::as_str).collect();
    let lost: Vec<&str> = before.difference(after).map(String::as_str).collect();

    let mut parts: Vec<String> = Vec::new();
    if !gained.is_empty() {
        parts.push(format!(
            "enabled in this thread and callable now: {}",
            gained.join(", ")
        ));
    }
    if !lost.is_empty() {
        parts.push(format!(
            "no longer offered in this thread: {}",
            lost.join(", ")
        ));
    }
    (!parts.is_empty()).then(|| {
        format!(
            "[MCP UPDATE] {}. This corrects the MCP server list above.",
            parts.join("; ")
        )
    })
}

pub(crate) fn mcp_dropped_correction(before: Option<&str>, after: Option<&str>) -> Option<String> {
    match (before, after) {
        (before, Some(after)) if before != Some(after) => Some(after.to_string()),
        (Some(_), None) => Some(
            "[MCP UPDATE] Every MCP tool is sent now. This corrects the tools-not-sent line above."
                .to_string(),
        ),
        _ => None,
    }
}

const CONVERSATION_PERSIST_MAX: usize = 8_000;

pub(crate) fn conversation_section(
    messages: &[Message],
    bundled_total: usize,
    context_chars: usize,
) -> crate::engine::ContextSection {
    let serialized = serialize_messages_for_capture(messages);
    let content_chars = serialized.chars().count();
    let cap = crate::engine::eval_capture::body_cap(CONVERSATION_PERSIST_MAX);
    let content = Some(match cap {
        Some(cap) if serialized.len() > cap => {
            crate::engine::context::truncate_head_tail(&serialized, cap)
        }
        _ => serialized,
    });
    crate::engine::ContextSection {
        name: "Conversation".to_string(),
        content,
        budget_delta_chars: context_chars.saturating_sub(bundled_total),
        content_chars: Some(content_chars),
        role: crate::engine::ContextRole::User,
        group: None,
    }
}

pub(crate) fn serialize_messages_for_capture(messages: &[Message]) -> String {
    let mut out = String::new();
    for msg in messages {
        out.push_str(&format!("[{}]\n", msg.role));
        match &msg.content {
            MessageContent::Text(s) => out.push_str(s),
            MessageContent::Blocks(blocks) => {
                for block in blocks {
                    match block {
                        ContentBlock::Text { text }
                        | ContentBlock::EngineTail { text }
                        | ContentBlock::MemoryView { text }
                        | ContentBlock::StableContext { text } => out.push_str(text),
                        ContentBlock::ToolUse {
                            name, input, id, ..
                        } => {
                            out.push_str(&format!(
                                "\n[tool_use {} id={} input={}]",
                                name, id, input
                            ));
                        }
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } => {
                            out.push_str(&format!(
                                "\n[tool_result id={} content={}]",
                                tool_use_id, content
                            ));
                        }
                        ContentBlock::Image { .. } => out.push_str("\n[image]"),
                    }
                }
            }
        }
        out.push_str("\n\n");
    }
    out
}

pub(super) fn note_failure(
    failed: &mut std::collections::HashSet<String>,
    tool_called_event_id: Option<uuid::Uuid>,
    mode: crate::engine::context_curation::context_mode::ContextMode,
) {
    if let Some(handle) = tool_called_event_id.filter(|_| mode.is_on()) {
        failed.insert(crate::engine::context_curation::context_mode::event_address(handle));
    }
}

pub async fn read_working_understanding(
    bus: &crate::engine::event_bus::EventBus,
    thread_id: uuid::Uuid,
    raw_text: &str,
    end: wu::ReplyEnd,
    live_document: &mut wu::WorkingUnderstanding,
    live_todo: &mut Vec<crate::engine::thread_events::TodoItem>,
    live_todo_notes: &Option<String>,
) -> (wu::ParsedReply, wu::Applied) {
    let mut parsed = wu::parse_message(wu::ASSISTANT_ROLE, raw_text);
    if end == wu::ReplyEnd::Truncated {
        parsed.drop_unclosed();
    }
    let (next_document, applied) = wu::apply_spans(live_document, &parsed);
    if parsed.wrote_something() {
        *live_document = next_document;
        bus.emit_or_log(
            crate::engine::event_bus::BusEvent::Thread {
                thread_id,
                event: crate::engine::thread_events::ThreadEvent::WorkingUnderstandingWritten {
                    document: live_document.to_document(),
                },
                meta: crate::engine::thread_events::EventMeta::NONE,
            },
            "[AgenticLoop] WorkingUnderstandingWritten",
        )
        .await;
    }
    if let Some(items) = applied.todo.clone().filter(|items| items != live_todo) {
        live_todo.clone_from(&items);
        bus.emit_or_log(
            crate::engine::event_bus::BusEvent::Thread {
                thread_id,
                event: crate::engine::thread_events::ThreadEvent::TodoListWritten {
                    items,
                    notes: live_todo_notes.clone(),
                },
                meta: crate::engine::thread_events::EventMeta::NONE,
            },
            "[AgenticLoop] TodoListWritten (working understanding)",
        )
        .await;
    }
    (parsed, applied)
}

#[cfg(test)]
mod tool_called_masking_tests {
    use serde_json::json;

    #[test]
    fn tool_called_args_mask_stored_secrets_and_token_shapes() {
        let mut args = json!({
            "command": "curl -H 'Authorization: Bearer my-stored-secret-token-value' https://api.example"
        });
        let secrets = vec!["my-stored-secret-token-value".to_string()];
        crate::core::redact_subprocess_output_in_json(&mut args, &secrets);
        let serialized = args.to_string();
        assert!(!serialized.contains("my-stored-secret-token-value"));
        assert!(serialized.contains("[REDACTED]"), "{serialized}");
    }
}
