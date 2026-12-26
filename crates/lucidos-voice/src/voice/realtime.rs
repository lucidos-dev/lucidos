use async_trait::async_trait;
use base64::Engine as _;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

use super::provider::{
    pcm_is_silent, wait_until, AudioFormat, SessionOpening, VoiceEvent, VoiceProvider,
    VoiceSession, CLOSING_DRAIN,
};
use super::{
    ANSWER_CHOICE_ARG, ANSWER_TOOL, ANSWER_TOOL_DESCRIPTION, DELEGATE_REASON_ARG, DELEGATE_TOOL,
    DELEGATE_TOOL_DESCRIPTION, HANGUP_TOOL, HANGUP_TOOL_DESCRIPTION,
};
use crate::engine::thread_events::billing_provider::BillingProvider;
use crate::engine::{ApiUsage, ModalityUsage};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const REALTIME_URL: &str = "wss://api.openai.com/v1/realtime";

/// INVARIANT: The transcribers that spell their language pin as an array.
///
/// A list, because `transcription()` branches on these ids and the picker in
/// `VoiceSection.tsx` offers them. That function says what the branch does.
const LANGUAGES_ARRAY_TRANSCRIBERS: &[&str] = &["gpt-live-transcribe", "gpt-transcribe"];

// https://developers.openai.com/api/reference/resources/realtime/client-events
const PROMPT_TRANSCRIBERS: &[&str] = &["gpt-live-transcribe", "gpt-transcribe"];

const EVENT_QUEUE: usize = 64;
const AUDIO_QUEUE: usize = 256;

const CANCEL_FOUND_NO_REPLY: &str = "response_cancel_not_active";

pub struct RealtimeProvider {
    api_key: String,
    model: String,
}

impl RealtimeProvider {
    pub fn new(api_key: String, model: String) -> Self {
        Self { api_key, model }
    }
}

#[async_trait]
impl VoiceProvider for RealtimeProvider {
    fn name(&self) -> &'static str {
        "realtime"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn billing_provider(&self) -> Option<BillingProvider> {
        Some(BillingProvider::Openai)
    }

    async fn open(&self, opening: SessionOpening) -> Result<Box<dyn VoiceSession>, BoxError> {
        let url = format!("{}?model={}", REALTIME_URL, self.model);
        let mut request = url.into_client_request()?;
        request
            .headers_mut()
            .insert("Authorization", format!("Bearer {}", self.api_key).parse()?);

        let (stream, _) = tokio_tungstenite::connect_async(request).await?;
        let (mut writer, reader) = stream.split();

        writer
            .send(Message::Text(session_update(&opening).to_string()))
            .await?;
        let mut session = RealtimeSession::start(writer, reader, transcriber(&opening).into());
        session.append_context(&opening.resident_block).await?;
        session.confirm_update().await?;
        Ok(Box::new(session))
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

const REPLY_TIMEOUT: Duration = Duration::from_secs(30);
const ACTIVE_CONFLICT: &str = "conversation_already_has_active_response";

#[derive(PartialEq)]
enum Attempt {
    First,
    WaitingForCompletion,
    Retry,
}

struct Request {
    id: String,
    attempt: Attempt,
    cancel: bool,
    input: Vec<Value>,
}

enum Reply {
    Caller {
        id: String,
        result: Result<String, ()>,
    },
    Note(String),
}

struct AudioPart {
    reply: u64,
    item: String,
    index: u64,
    samples: u64,
}

#[derive(Default)]
struct CaptionClock {
    audible_samples: Option<u64>,
    started: bool,
}

impl CaptionClock {
    fn audio(&mut self, pcm: &[u8], samples: u64) {
        match &mut self.audible_samples {
            Some(total) => *total += samples,
            None if !pcm_is_silent(pcm) => self.audible_samples = Some(samples),
            None => {}
        }
    }

    fn offset(&mut self, text: &str) -> Option<u64> {
        if text.trim().is_empty() {
            return None;
        }
        if !std::mem::replace(&mut self.started, true) {
            return Some(0);
        }
        self.audible_samples
            .map(|samples| samples * 1000 / u64::from(AudioFormat::default().sample_rate_hz))
    }
}

struct Input {
    id: String,
    deadline: Instant,
    preview: super::provider::CallerText,
    partial: String,
    result: Option<Result<String, ()>>,
}

struct RealtimeSession {
    transcriber: String,
    outstanding: std::collections::BTreeSet<String>,
    reply: u64,
    audio_items: VecDeque<AudioPart>,
    captions: CaptionClock,
    stopped_at_ms: Option<u64>,
    truncations: VecDeque<String>,
    history: Vec<String>,
    inputs: VecDeque<Input>,
    /// INVARIANT: The provider heard speech start and has not committed it.
    /// Closing commits it first, so a caller's last words reach the transcript.
    speech_uncommitted: bool,
    writer: mpsc::Sender<Message>,
    audio: mpsc::Sender<Message>,
    reader: futures::stream::SplitStream<Socket>,
    events: VecDeque<VoiceEvent>,
    waiting: VecDeque<Reply>,
    caller_reply: Option<String>,
    pending: Option<Request>,
    active: Option<String>,
    writer_task: tokio::task::JoinHandle<()>,
    deadline: Option<Instant>,
    failed: bool,
}

impl Drop for RealtimeSession {
    fn drop(&mut self) {
        self.writer_task.abort();
    }
}

impl RealtimeSession {
    fn start(
        mut writer: futures::stream::SplitSink<Socket, Message>,
        reader: futures::stream::SplitStream<Socket>,
        transcriber: String,
    ) -> Self {
        let (tx, mut rx) = mpsc::channel(EVENT_QUEUE);
        let (audio_tx, mut audio_rx) = mpsc::channel(AUDIO_QUEUE);
        let writer_task = tokio::spawn(async move {
            loop {
                let frame = tokio::select! {
                    biased;
                    frame = rx.recv() => match frame {
                        Some(frame) => frame,
                        None => break,
                    },
                    frame = audio_rx.recv() => match frame {
                        Some(frame) => frame,
                        None => break,
                    },
                };
                if matches!(frame, Message::Close(_)) {
                    while let Ok(audio_frame) = audio_rx.try_recv() {
                        if writer.send(audio_frame).await.is_err() {
                            return;
                        }
                    }
                }
                if writer.send(frame).await.is_err() {
                    break;
                }
            }
        });
        Self {
            transcriber,
            outstanding: Default::default(),
            writer: tx,
            audio: audio_tx,
            reply: 1,
            audio_items: VecDeque::new(),
            captions: CaptionClock::default(),
            stopped_at_ms: None,
            truncations: VecDeque::new(),
            history: Vec::new(),
            inputs: VecDeque::new(),
            speech_uncommitted: false,
            reader,
            events: VecDeque::new(),
            waiting: VecDeque::new(),
            caller_reply: None,
            pending: None,
            active: None,
            writer_task,
            deadline: None,
            failed: false,
        }
    }

    // next() races the caller in select!. A write must survive dropping that future.
    fn send(&mut self, value: Value) -> Result<(), BoxError> {
        if self
            .writer
            .try_send(Message::Text(value.to_string()))
            .is_err()
        {
            self.failed = true;
            return Err("The voice connection stopped accepting frames.".into());
        }
        Ok(())
    }

    fn advance(&mut self) -> Result<(), BoxError> {
        if self.reply_in_flight() {
            return Ok(());
        }
        while let Some(reply) = self.waiting.pop_front() {
            match reply {
                Reply::Note(note) => self.send_item(history_item(&note))?,
                Reply::Caller {
                    result: Err(()), ..
                } => {
                    self.events.push_back(VoiceEvent::InputFailed);
                    continue;
                }
                Reply::Caller {
                    id,
                    result: Ok(transcript),
                } => {
                    let blank = transcript.is_empty();
                    self.events
                        .push_back(VoiceEvent::UserTurnEnded { transcript });
                    if blank {
                        continue;
                    }
                    self.caller_reply = Some(id);
                    return Ok(());
                }
            }
            return self.create_reply();
        }
        Ok(())
    }

    fn create_reply(&mut self) -> Result<(), BoxError> {
        // INVARIANT: Later committed audio already exists in the provider's
        // conversation. Only accepted items may reach this reply.
        let input = self
            .history
            .iter()
            .map(|id| json!({"type":"item_reference","id":id}))
            .collect();
        self.create(Attempt::First, false, input)
    }

    fn create(
        &mut self,
        attempt: Attempt,
        cancel: bool,
        input: Vec<Value>,
    ) -> Result<(), BoxError> {
        let id = uuid::Uuid::new_v4().to_string();
        let frame = json!({"type":"response.create","event_id":id,"response":{"metadata":{"request_id":id},"input":input}});
        self.pending = Some(Request {
            id,
            attempt,
            cancel,
            input,
        });
        self.deadline = Some(Instant::now() + REPLY_TIMEOUT);
        self.send(frame)
    }

    fn send_item(&mut self, mut frame: Value) -> Result<(), BoxError> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        frame["item"]["id"] = json!(id);
        self.send(frame)?;
        self.history.push(id);
        Ok(())
    }

    fn remember_output(&mut self, item: &Value) {
        if let Some(id) = item["id"].as_str() {
            if !self.history.iter().any(|known| known == id) {
                self.history.push(id.into());
            }
        }
    }

    fn commit_input(&mut self, id: &str) -> Result<bool, BoxError> {
        if self.inputs.len() >= EVENT_QUEUE || self.outstanding.len() >= EVENT_QUEUE {
            return Err("Too many pending transcripts".into());
        }
        if !self.outstanding.insert(id.into()) {
            return Ok(false);
        }
        self.inputs.push_back(Input {
            id: id.into(),
            deadline: Instant::now() + Duration::from_secs(8),
            result: None,
            preview: Default::default(),
            partial: String::new(),
        });
        Ok(true)
    }

    fn finish_inputs(&mut self) -> Result<(), BoxError> {
        while self
            .inputs
            .front()
            .is_some_and(|input| input.result.is_some() || input.deadline <= Instant::now())
        {
            if self.waiting.len() >= EVENT_QUEUE {
                return Err("Too many pending replies".into());
            }
            let input = self.inputs.pop_front().unwrap();
            let result = input.result.unwrap_or(Err(())).map(|t| t.trim().to_owned());
            self.waiting.push_back(Reply::Caller {
                id: input.id,
                result,
            });
        }
        self.advance()
    }

    fn transcription_bill(&mut self, frame: &Value) -> Option<VoiceEvent> {
        if !matches!(
            frame["type"].as_str(),
            Some(
                "conversation.item.input_audio_transcription.completed"
                    | "conversation.item.input_audio_transcription.failed"
            )
        ) || !self.outstanding.remove(frame["item_id"].as_str()?)
        {
            return None;
        }
        let raw = &frame["usage"];
        let usage = if let Some(ms) = super::provider::provider_ms(&raw["seconds"]) {
            ApiUsage {
                voice_ms: Some(ms),
                ..Default::default()
            }
        } else {
            token_usage(raw)
        };
        Some(VoiceEvent::Usage {
            model: Some(self.transcriber.clone()),
            usage,
        })
    }

    fn track_speech(&mut self, frame: &Value) {
        match frame["type"].as_str() {
            Some("input_audio_buffer.speech_started") => self.speech_uncommitted = true,
            Some("input_audio_buffer.committed") => self.speech_uncommitted = false,
            _ => {}
        }
    }

    fn receive(&mut self, frame: &Value) -> Result<(), BoxError> {
        self.track_speech(frame);
        if let Some(bill) = self.transcription_bill(frame) {
            self.events.push_back(bill);
        }
        let response = frame.pointer("/response/id").and_then(Value::as_str);
        match frame["type"].as_str() {
            Some("input_audio_buffer.committed") => {
                let id = frame["item_id"].as_str().ok_or("Missing speech item")?;
                if self.commit_input(id)? {
                    self.events.push_back(VoiceEvent::InputCommitted);
                }
                return Ok(());
            }
            Some(kind) if kind.starts_with("conversation.item.input_audio_transcription.") => {
                let Some(index) = self
                    .inputs
                    .iter()
                    .position(|item| frame["item_id"] == item.id && item.result.is_none())
                else {
                    return Ok(());
                };
                let input = &mut self.inputs[index];
                match kind {
                    "conversation.item.input_audio_transcription.completed" => {
                        input.result = Some(
                            frame["transcript"]
                                .as_str()
                                .map(|text| super::provider::CallerText::default().push(text))
                                .ok_or(()),
                        );
                    }
                    "conversation.item.input_audio_transcription.failed" => {
                        input.result = Some(Err(()))
                    }
                    "conversation.item.input_audio_transcription.delta" => {
                        let text = input
                            .preview
                            .push(frame["delta"].as_str().unwrap_or_default());
                        if !text.is_empty() {
                            input.partial.push_str(&text);
                            if index == 0 {
                                self.events.push_back(VoiceEvent::Preview { text });
                            }
                        }
                    }
                    _ => {}
                }
                return self.finish_inputs();
            }
            Some("response.created") => {
                let id = response.ok_or("Missing response id")?;
                if self.active.is_some() {
                    return Err("Overlapping voice replies".into());
                }
                self.active = Some(id.to_owned());
                self.captions = CaptionClock::default();
                self.deadline = Some(Instant::now() + REPLY_TIMEOUT);
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|p| frame["response"]["metadata"]["request_id"] == p.id)
                {
                    let request = self.pending.take().unwrap();
                    if request.cancel {
                        self.cancel_active()?;
                    }
                }
            }
            Some("error") if frame["error"]["code"] == ACTIVE_CONFLICT => {
                if let Some(request) = self.pending.as_mut().filter(|p| {
                    self.active.is_some()
                        && p.attempt == Attempt::First
                        && frame["error"]["event_id"] == p.id
                }) {
                    request.attempt = Attempt::WaitingForCompletion;
                    return Ok(());
                }
            }
            Some("response.done") => {
                if response.is_none() || response != self.active.as_deref() {
                    return Ok(());
                }
                if let Some(played_ms) = self.stopped_at_ms.take() {
                    self.truncate_unheard(self.reply, played_ms)?;
                }
                if let Some(items) = frame["response"]["output"].as_array() {
                    for item in items {
                        self.remember_output(item);
                    }
                }
                self.events.extend(response_events(frame));
                self.reply += 1;
                self.active = None;
                if self.pending.is_none() {
                    self.deadline = None;
                }
                if frame["response"]["status"] != "failed" {
                    if let Some(request) = self
                        .pending
                        .as_ref()
                        .filter(|p| p.attempt == Attempt::WaitingForCompletion)
                    {
                        self.create(Attempt::Retry, request.cancel, request.input.clone())?;
                    } else {
                        self.advance()?;
                    }
                }
                return Ok(());
            }
            _ => {
                if let Some(id) = frame["response_id"].as_str() {
                    if self.active.as_deref() != Some(id) {
                        return Ok(());
                    }
                    self.deadline = Some(Instant::now() + REPLY_TIMEOUT);
                }
            }
        }
        if frame["type"] == "response.output_item.added" {
            self.remember_output(&frame["item"]);
        }
        if let Some(audio) = (frame["type"] == "response.output_audio.delta")
            .then(|| decoded_audio(frame))
            .flatten()
        {
            let samples = (audio.len() / 2) as u64;
            self.captions.audio(&audio, samples);
            if let Some(item) = frame["item_id"].as_str() {
                let index = frame["content_index"].as_u64().unwrap_or_default();
                if let Some(part) = self.audio_items.iter_mut().find(|part| {
                    part.reply == self.reply && part.item == item && part.index == index
                }) {
                    part.samples += samples;
                } else {
                    if self.audio_items.len() == EVENT_QUEUE {
                        self.audio_items.pop_front();
                    }
                    self.audio_items.push_back(AudioPart {
                        reply: self.reply,
                        item: item.into(),
                        index,
                        samples,
                    });
                }
            }
            self.events.push_back(VoiceEvent::Audio(audio));
            return Ok(());
        }
        if let Some(index) = frame["error"]["event_id"]
            .as_str()
            .filter(|_| frame["type"] == "error")
            .and_then(|id| self.truncations.iter().position(|event| event == id))
        {
            self.truncations.remove(index);
            log_legacy!(
                "[Voice] Playback reconciliation refused: {}",
                super::provider::diagnostic_code(frame["error"]["code"].as_str())
            );
            return Ok(());
        }
        for mut event in map_event(frame) {
            if let VoiceEvent::TalkerTranscript { text, at_ms } = &mut event {
                *at_ms = self.captions.offset(text);
            }
            self.events.push_back(event);
        }
        Ok(())
    }

    fn cancel_active(&mut self) -> Result<(), BoxError> {
        if let Some(id) = &self.active {
            self.send(json!({"type":"response.cancel","response_id":id}))?;
        }
        Ok(())
    }

    fn truncate_unheard(&mut self, reply: u64, played_ms: u64) -> Result<(), BoxError> {
        let rate = u64::from(AudioFormat::default().sample_rate_hz);
        let mut played = played_ms.saturating_mul(rate) / 1000;
        while let Some(index) = self.audio_items.iter().position(|part| part.reply == reply) {
            let part = self.audio_items.remove(index).unwrap();
            if played < part.samples {
                let id = uuid::Uuid::new_v4().to_string();
                self.send(json!({"type":"conversation.item.truncate","event_id":id,"item_id":part.item,"content_index":part.index,"audio_end_ms":played * 1000 / rate}))?;
                if self.truncations.len() == EVENT_QUEUE {
                    self.truncations.pop_front();
                }
                self.truncations.push_back(id);
            }
            played = played.saturating_sub(part.samples);
        }
        Ok(())
    }

    async fn confirm_update(&mut self) -> Result<(), BoxError> {
        while let Some(frame) = self.read().await {
            match frame["type"].as_str() {
                Some("session.updated") => return Ok(()),
                Some("error") => {
                    return Err(super::provider::diagnostic_code(
                        frame.pointer("/error/code").and_then(Value::as_str),
                    )
                    .to_owned()
                    .into())
                }
                _ => {}
            }
        }
        Err("voice configuration was not confirmed".into())
    }

    async fn read(&mut self) -> Option<Value> {
        loop {
            let message = match self.reader.next().await {
                Some(Ok(message)) => message,
                Some(Err(e)) => {
                    log_legacy!("[Voice] The Realtime socket failed: {}", e);
                    return None;
                }
                None => return None,
            };
            let Message::Text(text) = message else {
                continue;
            };
            match serde_json::from_str(&text) {
                Ok(value) => return Some(value),
                Err(_) => {
                    log_legacy!("[Voice] The talker sent something that is not JSON");
                }
            }
        }
    }
}

#[async_trait]
impl VoiceSession for RealtimeSession {
    async fn push_audio(&mut self, pcm: &[u8]) -> Result<(), BoxError> {
        if self.failed {
            return Err("The voice connection stopped accepting frames.".into());
        }
        let audio = base64::engine::general_purpose::STANDARD.encode(pcm);
        let frame = json!({ "type": "input_audio_buffer.append", "audio": audio });
        if self
            .audio
            .try_send(Message::Text(frame.to_string()))
            .is_err()
        {
            self.failed = true;
            return Err("The voice connection stopped accepting frames.".into());
        }
        Ok(())
    }

    async fn append_context(&mut self, note: &str) -> Result<(), BoxError> {
        self.send_item(history_item(note))
    }

    async fn speak(&mut self, note: &str) -> Result<(), BoxError> {
        if self.waiting.len() >= EVENT_QUEUE {
            self.failed = true;
            return Err("Too many pending replies".into());
        }
        let reply = Reply::Note(note.to_owned());
        if self.reply_in_flight() {
            self.waiting.push_back(reply);
        } else {
            // The call loop claims the floor for this note before speaking.
            // A rejected caller final can leave later finals queued here.
            self.waiting.push_front(reply);
        }
        self.advance()
    }

    async fn resolve_tool_call(&mut self, tool_call_id: &str, note: &str) -> Result<(), BoxError> {
        let frame = json!({
            "type": "conversation.item.create",
            "item": {
                "type": "function_call_output",
                "call_id": tool_call_id,
                "output": note,
            }
        });
        self.send_item(frame)?;
        // INVARIANT: No `response.create`. The talker already spoke in the turn that made
        // the call. Asking for another reply here is how the caller gets told
        // twice that work has started.
        Ok(())
    }

    async fn next(&mut self) -> Option<VoiceEvent> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return Some(event);
            }
            if self.failed {
                return None;
            }
            if let Err(e) = self.advance() {
                return Some(VoiceEvent::Failed {
                    message: e.to_string(),
                });
            }
            if !self.events.is_empty() {
                continue;
            }
            let writer = self.writer.clone();
            let deadline = self.deadline;
            let input_deadline = self.inputs.front().map(|item| item.deadline);
            let frame = tokio::select! {
                _ = wait_until(input_deadline) => {
                    if let Err(e) = self.finish_inputs() { return Some(VoiceEvent::Failed{message:e.to_string()}); }
                    continue;
                }
                _ = writer.closed() => return None,
                _ = wait_until(deadline) => return Some(VoiceEvent::Failed{message:"The voice reply timed out.".into()}),
                frame = self.read() => frame?,
            };
            if let Err(e) = self.receive(&frame) {
                return Some(VoiceEvent::Failed {
                    message: e.to_string(),
                });
            }
        }
    }

    fn finish_caller_reply(&mut self, accepted: bool) -> Result<(), BoxError> {
        if let Some(id) = self.caller_reply.take().filter(|_| accepted) {
            self.history.push(id);
            self.create_reply()?;
        }
        Ok(())
    }

    async fn playback_stopped(&mut self, reply: u64, played_ms: u64) -> Result<(), BoxError> {
        if reply == self.reply && self.active.is_some() {
            // The ending frame accounts for audio sent while cancellation was in flight.
            self.stopped_at_ms.get_or_insert(played_ms);
            return Ok(());
        }
        self.truncate_unheard(reply, played_ms)
    }

    async fn cancel(&mut self, reply: u64) -> Result<(), BoxError> {
        if self.reply != reply {
            return Ok(());
        }
        if self.active.is_none() {
            if let Some(request) = &mut self.pending {
                request.cancel = true;
            }
        }
        self.cancel_active()
    }

    fn reply_in_flight(&self) -> bool {
        self.caller_reply.is_some() || self.pending.is_some() || self.active.is_some()
    }

    async fn close(&mut self) -> Vec<VoiceEvent> {
        let deadline = Instant::now() + CLOSING_DRAIN;
        if let Err(e) = self.cancel_active() {
            log_legacy!("[Voice] Closing cancellation failed: {}", e);
        }
        let mut events: Vec<_> = self.events.drain(..).collect();
        for reply in self.waiting.drain(..) {
            if let Reply::Caller {
                result: Ok(transcript),
                ..
            } = reply
            {
                events.push(VoiceEvent::UserTurnEnded { transcript });
            }
        }
        if self.speech_uncommitted {
            // Queued behind the caller's audio, so it commits every frame sent.
            let commit = Message::Text(json!({ "type": "input_audio_buffer.commit" }).to_string());
            if !matches!(
                tokio::time::timeout_at(deadline, self.audio.send(commit)).await,
                Ok(Ok(()))
            ) {
                self.speech_uncommitted = false;
            }
        }
        let mut closing = false;
        loop {
            if !closing
                && !self.speech_uncommitted
                && self.active.is_none()
                && self.pending.is_none()
                && self.outstanding.is_empty()
            {
                closing = true;
                let _ =
                    tokio::time::timeout_at(deadline, self.writer.send(Message::Close(None))).await;
            }
            let Ok(Some(frame)) = tokio::time::timeout_at(deadline, self.read()).await else {
                break;
            };
            // An empty buffer refuses the closing commit with an error.
            if frame["type"] == "error" || frame["type"] == "input_audio_buffer.committed" {
                self.speech_uncommitted = false;
            }
            if frame["type"] == "input_audio_buffer.committed" {
                if let Some(id) = frame["item_id"].as_str() {
                    if let Err(e) = self.commit_input(id) {
                        log_legacy!("[Voice] Closing input could not be tracked: {}", e);
                    }
                }
            }
            if frame["type"] == "response.created" {
                self.active = frame["response"]["id"].as_str().map(String::from);
                self.pending = None;
                if let Err(e) = self.cancel_active() {
                    log_legacy!("[Voice] Late cancellation failed: {}", e);
                }
                continue;
            }
            if frame["type"] == "response.done" {
                if self.active.is_some()
                    && self.active.as_deref() == frame["response"]["id"].as_str()
                {
                    events.extend(response_events(&frame));
                    self.active = None;
                }
                continue;
            }
            if let Some(bill) = self.transcription_bill(&frame) {
                events.push(bill);
            }
            if frame["type"].as_str().is_some_and(|kind| {
                kind.starts_with("conversation.item.input_audio_transcription.")
            }) {
                if let Some(input) = self
                    .inputs
                    .iter_mut()
                    .find(|item| frame["item_id"] == item.id)
                {
                    match frame["type"].as_str() {
                        Some("conversation.item.input_audio_transcription.completed") => {
                            if let Some(text) = frame["transcript"].as_str() {
                                input.result =
                                    Some(Ok(super::provider::CallerText::default().push(text)));
                            }
                        }
                        Some("conversation.item.input_audio_transcription.delta") => {
                            let text = input
                                .preview
                                .push(frame["delta"].as_str().unwrap_or_default());
                            input.partial.push_str(&text);
                        }
                        Some("conversation.item.input_audio_transcription.failed") => {
                            input.result = Some(Err(()));
                        }
                        _ => {}
                    }
                }
            } else {
                events.extend(map_event(&frame));
            }
        }
        let missing = ApiUsage {
            voice_incomplete: Some(true),
            ..Default::default()
        };
        if self.active.is_some() || self.pending.is_some() {
            events.push(VoiceEvent::Usage {
                model: None,
                usage: missing,
            });
        }
        for _ in std::mem::take(&mut self.outstanding) {
            events.push(VoiceEvent::Usage {
                model: Some(self.transcriber.clone()),
                usage: missing,
            });
        }
        for input in self.inputs.drain(..) {
            match input.result {
                Some(Ok(transcript)) => {
                    let transcript = transcript.trim().to_owned();
                    if !transcript.is_empty() {
                        events.push(VoiceEvent::UserTurnEnded { transcript });
                    }
                }
                None => {
                    let transcript = input.partial.trim().to_owned();
                    if !transcript.is_empty() {
                        events.push(VoiceEvent::UserTurnUnfinished { transcript });
                    }
                }
                Some(Err(())) => {}
            }
        }
        events
    }
}

pub fn session_update(opening: &SessionOpening) -> Value {
    json!({
        "type": "session.update",
        "session": {
            "type": "realtime",
            "instructions": opening.instructions,
            "output_modalities": ["audio"],
            "tools": tools(),
            "tool_choice": "auto",
            "audio": {
                "input": {
                    "format": {
                        "type": "audio/pcm",
                        "rate": opening.audio.sample_rate_hz,
                    },
                    // INVARIANT: Semantic, never a silence timer, and never a cut. See
                    // the module doc.
                    "turn_detection": {
                        "type": "semantic_vad",
                        "interrupt_response": false,
                        "create_response": false,
                    },
                    "transcription": transcription(opening),
                },
                "output": {
                    "format": {
                        "type": "audio/pcm",
                        "rate": opening.audio.sample_rate_hz,
                    },
                    "voice": opening.voice,
                },
            },
        }
    })
}

const RETRY_CUT_REQUEST: &str = "retry_cut_request";

fn tools() -> Vec<Value> {
    let mut delegate = function(
        DELEGATE_TOOL,
        DELEGATE_TOOL_DESCRIPTION,
        Some((
            DELEGATE_REASON_ARG,
            "A few words on what the user asked for.",
        )),
    );
    delegate["parameters"]["properties"][RETRY_CUT_REQUEST] = json!({
        "type": "boolean",
        "description": "Set true only to retry the same request after an interruption refused it. Omit for replacements and new requests."
    });
    vec![
        delegate,
        function(
            ANSWER_TOOL,
            ANSWER_TOOL_DESCRIPTION,
            Some((
                ANSWER_CHOICE_ARG,
                "The id of the choice the user picked, copied exactly.",
            )),
        ),
        function(HANGUP_TOOL, HANGUP_TOOL_DESCRIPTION, None),
    ]
}

fn function(name: &str, description: &str, argument: Option<(&str, &str)>) -> Value {
    let (properties, required) = match argument {
        Some((arg, detail)) => (
            json!({ arg: { "type": "string", "description": detail } }),
            json!([arg]),
        ),
        None => (json!({}), json!([])),
    };
    json!({
        "type": "function",
        "name": name,
        "description": description,
        "parameters": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        },
    })
}

fn transcriber(opening: &SessionOpening) -> &str {
    match opening.transcriber.trim() {
        "" => crate::core::prefs::MODEL_VOICE_TRANSCRIBER.default_text(),
        named => named,
    }
}

fn transcription(opening: &SessionOpening) -> Value {
    let model = transcriber(opening);
    let mut config = json!({ "model": model });
    if let Some(code) = opening.language.as_ref().and_then(|l| l.code.as_deref()) {
        if LANGUAGES_ARRAY_TRANSCRIBERS.contains(&model) {
            config["languages"] = json!([code]);
        } else {
            config["language"] = json!(code);
        }
    } else if PROMPT_TRANSCRIBERS.contains(&model) {
        if let Some(prompt) = &opening.transcription_prompt {
            config["prompt"] = json!(prompt);
        }
    }
    config
}

fn history_item(text: &str) -> Value {
    json!({
        "type": "conversation.item.create",
        "item": {
            "type": "message",
            "role": "system",
            "content": [{ "type": "input_text", "text": text }],
        }
    })
}

pub fn map_event(value: &Value) -> Vec<VoiceEvent> {
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return vec![];
    };
    match kind {
        "response.output_audio.delta" => decoded_audio(value)
            .map(|pcm| vec![VoiceEvent::Audio(pcm)])
            .unwrap_or_default(),
        "response.output_audio_transcript.delta" => {
            match value.get("delta").and_then(Value::as_str) {
                Some(text) => vec![VoiceEvent::TalkerTranscript {
                    text: text.to_string(),
                    at_ms: None,
                }],
                None => vec![],
            }
        }
        "conversation.item.input_audio_transcription.delta" => {
            match value.get("delta").and_then(Value::as_str) {
                Some(text) if !text.is_empty() => vec![VoiceEvent::UserTranscript {
                    text: text.to_string(),
                }],
                _ => vec![],
            }
        }
        "input_audio_buffer.speech_started" => vec![VoiceEvent::CallerStartedSpeaking],
        "conversation.item.input_audio_transcription.completed" => {
            match value.get("transcript").and_then(Value::as_str) {
                Some(transcript) => vec![VoiceEvent::UserTurnEnded {
                    transcript: transcript.to_string(),
                }],
                None => vec![],
            }
        }
        "response.function_call_arguments.done" => tool_call(value),
        "response.done" => done_events(value),
        "error" => error_events(value),
        _ => vec![],
    }
}

/// INVARIANT: What one provider error means to the call.
///
/// A failure, with one exception: a cancel that found no reply to cut. A
/// barge-in races the reply's own end, so the provider can finish first and
/// then refuse the cancel. The session is untouched, and ending the call there
/// hangs up on a caller who only interrupted.
///
/// **The exception is one code, never a class.** Its type also covers a
/// rejected session payload, and swallowing that leaves the caller in silence.
fn error_events(value: &Value) -> Vec<VoiceEvent> {
    log_legacy!(
        "[Voice] realtime error code={}",
        super::provider::diagnostic_code(value.pointer("/error/code").and_then(Value::as_str))
    );
    let message = value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("the talker reported an error with no message");
    if value.pointer("/error/code").and_then(Value::as_str) == Some(CANCEL_FOUND_NO_REPLY) {
        return vec![];
    }
    vec![VoiceEvent::Failed {
        message: message.to_string(),
    }]
}

/// INVARIANT: One finished tool call, as the seam's own event.
///
/// Read from `response.function_call_arguments.done` rather than from
/// `response.done`, because that frame lands while the talker is still
/// speaking. Waiting for the response to finish would cost a full spoken reply
/// of latency on every real question.
///
/// **An unnamed call is routed by its ARGUMENT, not dropped.** With one tool a
/// missing `name` could simply be assumed, and the code this replaced said so:
/// dropping the frame would lose the caller's question outright. Three tools
/// end the assumption, but not the risk it guarded. So the two tools with a
/// distinguishing required argument are recovered from it instead.
///
/// A name naming none of the three is dropped for the older reason: that is a
/// fourth tool appearing, and the design says there is none.
fn tool_call(value: &Value) -> Vec<VoiceEvent> {
    let Some(tool_call_id) = value.get("call_id").and_then(Value::as_str) else {
        log_legacy!("[Voice] A tool call arrived with no id, so it cannot be resolved");
        return vec![];
    };
    let tool_call_id = tool_call_id.to_string();
    let args = value
        .get("arguments")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .unwrap_or(Value::Null);
    let Some(name) = value.get("name").and_then(Value::as_str) else {
        return unnamed_tool_call(args, tool_call_id);
    };
    match name {
        DELEGATE_TOOL => vec![VoiceEvent::DelegationRequested {
            tool_call_id,
            reason: argument(&args, DELEGATE_REASON_ARG)
                .unwrap_or_else(|| "the talker gave no reason".to_string()),
            retry_cut_request: Some(args[RETRY_CUT_REQUEST] == true),
            finalized_timed_caller_turn: false,
        }],
        ANSWER_TOOL => match argument(&args, ANSWER_CHOICE_ARG) {
            Some(choice_id) => vec![VoiceEvent::AnswerRequested {
                tool_call_id,
                choice_id,
            }],
            None => {
                log_legacy!("[Voice] An answer arrived naming no choice, so it settles nothing");
                vec![]
            }
        },
        HANGUP_TOOL => vec![VoiceEvent::HangupRequested { tool_call_id }],
        _ => {
            log_legacy!(
                "[Voice] The talker called {:?}, which it does not hold",
                name
            );
            vec![]
        }
    }
}

/// INVARIANT: Which tool a call with no `name` was, read off its arguments.
///
/// Only the two carrying a distinguishing required argument are recoverable,
/// and each is recovered by the presence of its own. Hanging up is NOT: it
/// takes no argument, so an empty or unreadable payload looks exactly like one.
/// Guessing there would end a call the caller never asked to end.
fn unnamed_tool_call(args: Value, tool_call_id: String) -> Vec<VoiceEvent> {
    if let Some(reason) = argument(&args, DELEGATE_REASON_ARG) {
        return vec![VoiceEvent::DelegationRequested {
            tool_call_id,
            reason,
            retry_cut_request: Some(args[RETRY_CUT_REQUEST] == true),
            finalized_timed_caller_turn: false,
        }];
    }
    if let Some(choice_id) = argument(&args, ANSWER_CHOICE_ARG) {
        return vec![VoiceEvent::AnswerRequested {
            tool_call_id,
            choice_id,
        }];
    }
    log_legacy!("[Voice] A tool call arrived unnamed and unreadable, so it cannot be routed");
    vec![]
}

fn argument(args: &Value, key: &str) -> Option<String> {
    let text = args.get(key)?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// INVARIANT: What one finished response means.
///
/// The status decides. A CANCELLED response is the talker cut off mid-word, so
/// it reports the interruption as well as the turn: the tokens were spent
/// either way. A FAILED one is not a quiet turn end, and treating it as one
/// leaves the caller listening to silence with nothing said.
///
/// **The interruption is read here, never from the caller starting to speak.**
/// `input_audio_buffer.speech_started` fires on every utterance, including the
/// first word of a call with nothing playing, so mapping it would report an
/// interruption on every turn. The client detects its own barge-in anyway (the
/// plan's decision 3) and tells us with a `barge_in` control.
fn done_events(value: &Value) -> Vec<VoiceEvent> {
    let status = value
        .pointer("/response/status")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    if status == "failed" {
        log_legacy!(
            "[Voice] Realtime reply failed code={}",
            super::provider::diagnostic_code(
                value
                    .pointer("/response/status_details/error/code")
                    .and_then(Value::as_str)
            )
        );
        let message = value
            .pointer("/response/status_details/error/message")
            .and_then(Value::as_str)
            .unwrap_or("the talker could not finish a reply");
        return vec![VoiceEvent::Failed {
            message: message.to_string(),
        }];
    }

    let ended = VoiceEvent::TalkerTurnEnded {
        transcript: done_transcript(value),
        usage: done_usage(value),
    };
    match status {
        "cancelled" => vec![VoiceEvent::Interrupted, ended],
        _ => vec![ended],
    }
}

fn decoded_audio(value: &Value) -> Option<Vec<u8>> {
    let delta = value.get("delta").and_then(Value::as_str)?;
    base64::engine::general_purpose::STANDARD.decode(delta).ok()
}

fn done_transcript(value: &Value) -> String {
    let Some(output) = value.pointer("/response/output").and_then(Value::as_array) else {
        return String::new();
    };
    output
        .iter()
        .filter_map(|item| item.get("content").and_then(Value::as_array))
        .flatten()
        .filter_map(|part| part.get("transcript").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(" ")
}

fn response_events(value: &Value) -> Vec<VoiceEvent> {
    let mut events = map_event(value);
    if value["response"]["status"] == "failed" {
        events.insert(
            0,
            VoiceEvent::Usage {
                model: None,
                usage: done_usage(value),
            },
        );
    }
    events
}

fn done_usage(value: &Value) -> ApiUsage {
    token_usage(&value["response"]["usage"])
}

fn token_usage(raw: &Value) -> ApiUsage {
    let modality = done_modality(raw);
    let read =
        |path: &str| -> u32 { raw.pointer(path).and_then(Value::as_u64).unwrap_or(0) as u32 };
    let reported = ApiUsage {
        input_tokens: read("/input_tokens"),
        output_tokens: read("/output_tokens"),
        cache_read_tokens: read("/input_token_details/cached_tokens"),
        cache_creation_tokens: 0,
        modality,
        voice_incomplete: (raw["input_tokens"].as_u64().is_none()
            || raw["output_tokens"].as_u64().is_none()
            || modality.is_none())
        .then_some(true),
        ..Default::default()
    };
    warn_on_modality_drift(&reported);
    reported
}

/// INVARIANT: The per-modality breakdown, or `None` when the provider sent no detail.
///
/// All-or-nothing, on purpose. Both detail blocks must be present, and a frame
/// carrying one of them reports `None` rather than half a breakdown. Zeros
/// cannot be told from a real turn: an all-zero output split reads as a reply
/// that spoke nothing, and the consumer would price it as free.
///
/// Inside a present block, an absent count IS zero. The provider omits
/// `image_tokens` on a voice turn, and omits `cached_tokens_details` when
/// nothing was cached.
fn done_modality(usage: &Value) -> Option<ModalityUsage> {
    let input = usage.pointer("/input_token_details")?;
    let output = usage.pointer("/output_token_details")?;
    let count = |block: &Value, path: &str| -> u32 {
        block.pointer(path).and_then(Value::as_u64).unwrap_or(0) as u32
    };
    Some(ModalityUsage {
        input_text_tokens: count(input, "/text_tokens"),
        input_audio_tokens: count(input, "/audio_tokens"),
        input_image_tokens: count(input, "/image_tokens"),
        cache_read_text_tokens: count(input, "/cached_tokens_details/text_tokens"),
        cache_read_audio_tokens: count(input, "/cached_tokens_details/audio_tokens"),
        cache_read_image_tokens: count(input, "/cached_tokens_details/image_tokens"),
        output_text_tokens: count(output, "/text_tokens"),
        output_audio_tokens: count(output, "/audio_tokens"),
    })
}

fn warn_on_modality_drift(usage: &ApiUsage) {
    let Some(m) = usage.modality else { return };
    let input = m
        .input_text_tokens
        .saturating_add(m.input_audio_tokens)
        .saturating_add(m.input_image_tokens);
    let cached = m
        .cache_read_text_tokens
        .saturating_add(m.cache_read_audio_tokens)
        .saturating_add(m.cache_read_image_tokens);
    let output = m.output_text_tokens.saturating_add(m.output_audio_tokens);
    if input != usage.input_tokens
        || cached != usage.cache_read_tokens
        || output != usage.output_tokens
    {
        log_legacy!(
            "[Voice] usage modality split disagrees with the totals: input {} vs {}, cached {} vs {}, output {} vs {}. Storing both as reported.",
            input,
            usage.input_tokens,
            cached,
            usage.cache_read_tokens,
            output,
            usage.output_tokens
        );
    }
}

#[cfg(test)]
#[path = "realtime_tests.rs"]
pub(crate) mod tests;
