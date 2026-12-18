//! `Live`: the talker as OpenAI's GPT-Live model, on its own socket.
//!
//! The second implementation behind the seam, and the first that proves the
//! seam was worth having. Nothing above `provider.rs` changes for it. The two
//! decisions below are ADR 0181, and the plan is
//! `docs/plans/2026-09-10-a-live-talker-has-no-turns-and-no-tools.md`.
//!
//! **It is not a Realtime model.** Its own model page supports one endpoint,
//! `v1/live/sessions`, and marks `v1/realtime` unsupported. Every frame
//! differs: the opening one, both audio ones, both transcript ones, and the
//! way it asks for help.
//!
//! **It holds no tools.** Under client delegation the API declares none, so
//! `delegate` arrives as `session.delegation.created` and the other two have no
//! expression at all. ADR 0170's three tools scope to a Realtime talker.
//!
//! **A question card is still settled out loud** (ADR 0205). The delegation
//! frame pairs with a separate caller transcript. Eligible permissions use
//! owner words independently (ADR 0894). Ringing off stays on screen.
//!
//! **It has no turns either.** There is no user-turn-end frame and no
//! output-done frame, which the provider's own guide says outright. The seam
//! needs both, so this module synthesizes them and nothing above it can tell.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::provider::{
    drain_held, wait_until, HeardThrough, HeldFragment, SessionOpening, VoiceEvent, VoiceProvider,
    VoiceSession,
};
use super::{DELEGATION_POLICY, EARLIER_TAG, WORKING_NOTE_TAG};
use crate::engine::thread_events::billing_provider::BillingProvider;
use crate::engine::ApiUsage;

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Reader = SplitStream<Socket>;
type Writer = SplitSink<Socket, Message>;

/// Where a Live talker lives. No query string: the model rides the opening
/// frame instead, which is the first thing this protocol does differently.
const LIVE_URL: &str = "wss://api.openai.com/v1/live/sessions";

/// How many talker events may queue before the reader waits. Same bound and
/// same reason as the Realtime provider's.
const EVENT_QUEUE: usize = 64;

/// How long the opening handshake may take before the call gives up.
///
/// The provider requires `session.started` before anything else is sent. So a
/// socket that connects and then says nothing would hang the caller forever.
const OPENING_TIMEOUT: Duration = Duration::from_secs(10);

/// Spoken silence between phrases, also the fallback when timestamps are absent.
const TALKER_IDLE: Duration = Duration::from_millis(700);
/// Timed words can arrive 1.6 seconds apart even when spoken back to back.
const DELIVERY_GRACE: Duration = Duration::from_secs(2);
const MAX_WORD_WAIT: Duration = Duration::from_secs(5);

/// The most characters one append may carry.
///
/// The provider caps `content` at 500 tokens per append. Characters are what we
/// can count, so this is deliberately conservative at roughly three per token.
/// Going over is refused, and a refused answer is one the caller never hears.
const APPEND_CHARS: usize = 1_200;

/// Result to speak. The talker paraphrases it rather than reading it out, which
/// is exactly what the seam's `speak` promises.
const COMMENTARY: &str = "session.commentary.append";

/// Quiet state. It reaches the talker and is not spoken on arrival, which is
/// what the seam's `append_context` promises.
///
/// **Also what the resident block rides** (ADR 0211). The provider's third
/// kind, `session.instructions.append`, is session-level steering, and this
/// module sends none: the two things it has to say are what the talker knows
/// and what it should say, which are these two.
const THINKING: &str = "session.thinking.append";

/// The provider's terminal frame. It carries the session's final usage, so it
/// arrives while the socket is still open and the reader has to act on it.
const SESSION_CLOSED: &str = "session.closed";

/// A talker reached over OpenAI's Live API.
pub struct LiveProvider {
    api_key: String,
    model: String,
}

impl LiveProvider {
    pub fn new(api_key: String, model: String) -> Self {
        Self { api_key, model }
    }
}

#[async_trait]
impl VoiceProvider for LiveProvider {
    fn name(&self) -> &'static str {
        "live"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn billing_provider(&self) -> Option<BillingProvider> {
        Some(BillingProvider::Openai)
    }

    /// No. Client delegation declares no functions, so there is nowhere for a
    /// choice id to travel (ADR 0181).
    ///
    /// A question card is still settled out loud, by the delegation frame plus
    /// the caller's own words. `Call::delegated` owns that route.
    fn holds_the_answer_tool(&self) -> bool {
        false
    }

    fn inferred_turn_idle_ms(&self) -> Option<u64> {
        Some(TALKER_IDLE.as_millis() as u64)
    }

    async fn open(&self, opening: SessionOpening) -> Result<Box<dyn VoiceSession>, BoxError> {
        let mut request = LIVE_URL.into_client_request()?;
        request
            .headers_mut()
            .insert("Authorization", format!("Bearer {}", self.api_key).parse()?);

        let (stream, _) = tokio_tungstenite::connect_async(request).await?;
        let (mut writer, mut reader) = stream.split();

        writer
            .send(Message::Text(
                session_start(&self.model, &opening).to_string(),
            ))
            .await?;
        await_session_started(&mut reader).await?;

        for frame in opening_appends(&opening.resident_block) {
            writer.send(Message::Text(frame.to_string())).await?;
        }

        let (tx, rx) = mpsc::channel(EVENT_QUEUE);
        let caller_words = Arc::new(Mutex::new(Vec::new()));
        let held = Arc::clone(&caller_words);
        let bill = Arc::new(Mutex::new(ApiUsage {
            voice_incomplete: Some(true),
            ..Default::default()
        }));
        let meter = bill.clone();
        tokio::spawn(async move {
            let mut turn = TurnState {
                caller_words: held,
                meter,
                ..TurnState::default()
            };
            loop {
                let quiet_at = turn.quiet_at();
                let (events, over) = tokio::select! {
                    _ = tx.closed() => return,
                    message = reader.next() => read_frame(message, &mut turn),
                    _ = wait_until(quiet_at) => (talker_went_quiet(&mut turn), false),
                };
                for event in events {
                    if tx.send(event).await.is_err() {
                        return;
                    }
                }
                if over {
                    break;
                }
            }
        });

        Ok(Box::new(LiveSession {
            writer,
            rx,
            sent: 0,
            boundary: CutBoundary::default(),
            bill,
            caller_words,
        }))
    }
}

#[derive(Default)]
struct CutBoundary {
    deadline: Option<Instant>,
    has_words: bool,
}

impl CutBoundary {
    fn cut(&mut self) {
        if !self.has_words {
            self.deadline = Some(Instant::now() + MAX_WORD_WAIT);
        }
    }

    async fn next(&mut self, rx: &mut mpsc::Receiver<VoiceEvent>) -> Option<VoiceEvent> {
        tokio::select! {
            event = rx.recv() => {
                match &event {
                    Some(VoiceEvent::TalkerTurnEnded {..}) => *self=Self::default(),
                    Some(VoiceEvent::TalkerTranscript {text, ..}) if !text.trim().is_empty() => {
                        self.deadline=None;
                        self.has_words=true;
                    }
                    _ => {}
                }
                event
            },
            _ = wait_until(self.deadline) => {
                self.deadline = None;
                Some(VoiceEvent::TalkerTurnEnded{transcript:String::new(),usage:ApiUsage::default()})
            }
        }
    }
}

struct LiveSession {
    bill: Arc<Mutex<ApiUsage>>,
    writer: Writer,
    boundary: CutBoundary,
    rx: mpsc::Receiver<VoiceEvent>,
    /// The reader's own copy of what the caller has said, so the engine can say
    /// it took those words. See [`TurnState::caller_words`].
    caller_words: Arc<Mutex<Vec<Fragment>>>,
    /// How many frames this session has sent, which is what numbers the next
    /// one. See [`LiveSession::next_event_id`].
    sent: u64,
}

impl LiveSession {
    /// A name for the next frame, so a refusal can say which one it refused.
    ///
    /// The provider echoes it back as `client_event_id`, and [`error_events`]
    /// reads that to tell a refused command from a dead session. Without one,
    /// every refusal looks like the session ending.
    fn next_event_id(&mut self) -> String {
        self.sent += 1;
        format!("lucidos-{}", self.sent)
    }

    /// Send one frame as JSON text.
    async fn send(&mut self, frame: Value) -> Result<(), BoxError> {
        self.writer.send(Message::Text(frame.to_string())).await?;
        Ok(())
    }

    /// Send `content` as one or more appends of the same kind.
    ///
    /// Chunked rather than cut. Repeated appends extend the same delegation, so
    /// a long answer arrives whole. Cutting it would drop the half the caller
    /// asked for, silently.
    async fn append(
        &mut self,
        kind: &str,
        delegation_id: Option<&str>,
        content: &str,
    ) -> Result<(), BoxError> {
        for chunk in appendable(content) {
            let id = self.next_event_id();
            self.send(append_frame(kind, &id, delegation_id, &chunk))
                .await?;
        }
        Ok(())
    }
}

/// One frame off the socket, as events and whether the session is over.
///
/// Three ways it is over, and each owes whatever the turn still holds. The
/// provider says so with its terminal frame, the socket says so by failing,
/// and it says so again by going. A session ending with words held would lose
/// them from the thread for good.
fn read_frame(
    message: Option<Result<Message, WsError>>,
    turn: &mut TurnState,
) -> (Vec<VoiceEvent>, bool) {
    match message {
        Some(Ok(Message::Text(text))) => {
            let Ok(value) = serde_json::from_str::<Value>(&text) else {
                log_legacy!("[Voice] The talker sent something that is not JSON");
                return (vec![], false);
            };
            let terminal = value["type"] == SESSION_CLOSED;
            if terminal || value["type"] == "session.usage.updated" {
                if let Some(ms) = super::provider::provider_ms(&value["usage"]["seconds"]) {
                    let mut bill = turn.meter.lock().expect("voice meter");
                    bill.voice_ms = Some(ms);
                    bill.voice_incomplete = (!terminal).then_some(true);
                }
            }
            if terminal {
                return (closing_events(turn), true);
            }
            (map_event(&value, turn, Instant::now()), false)
        }
        Some(Ok(_)) => (vec![], false),
        Some(Err(e)) => {
            log_legacy!("[Voice] The Live socket failed: {}", e);
            (closing_events(turn), true)
        }
        None => (closing_events(turn), true),
    }
}

#[async_trait]
impl VoiceSession for LiveSession {
    async fn push_audio(&mut self, pcm: &[u8]) -> Result<(), BoxError> {
        let audio = base64::engine::general_purpose::STANDARD.encode(pcm);
        self.send(json!({ "type": "session.input_audio.append", "audio": audio }))
            .await
    }

    async fn append_context(&mut self, note: &str) -> Result<(), BoxError> {
        self.append(THINKING, None, note).await
    }

    async fn speak(&mut self, note: &str) -> Result<(), BoxError> {
        // No second frame, unlike the Realtime provider. Commentary IS the ask
        // to say something, and the talker picks the moment.
        self.append(COMMENTARY, None, note).await
    }

    async fn resolve_tool_call(&mut self, tool_call_id: &str, note: &str) -> Result<(), BoxError> {
        // The one append that names its delegation, and the only place the id
        // matters: this is the answer to that particular ask.
        self.append(THINKING, Some(tool_call_id), note).await
    }

    async fn next(&mut self) -> Option<VoiceEvent> {
        self.boundary.next(&mut self.rx).await
    }

    /// Nothing to send, and that is the correct behaviour rather than a gap.
    ///
    /// A Live talker listens while it speaks, so it hears the caller cut in and
    /// stops on its own. The API documents no cancel, and inventing one would
    /// mean muting the caller or closing the line.
    async fn cancel(&mut self, _reply: u64) -> Result<(), BoxError> {
        self.boundary.cut();
        Ok(())
    }

    /// Drop the reader's copy of what the engine read, because it took those words.
    async fn caller_words_were_taken(&mut self, heard: HeardThrough) {
        forget_what_was_read(&self.caller_words, heard);
    }

    /// Close the line, then drain what the reader was still holding.
    ///
    /// The drain is the whole reason this returns anything. `caller_words`
    /// lives in the reader task and is handed over by `closing_events`, which
    /// runs only once the socket goes. Nothing was reading the channel by then,
    /// so the caller's last sentence died with the session.
    ///
    /// It terminates on the reader task's own exit: that task breaks on a
    /// closed socket, which drops the sender. The bound is a backstop for a
    /// server that accepts the close and then says nothing.
    async fn close(&mut self) -> Vec<VoiceEvent> {
        let _ = tokio::time::timeout(super::provider::CLOSING_DRAIN, async {
            self.send(json!({ "type": "session.close" })).await?;
            Ok::<_, BoxError>(())
        })
        .await;
        let mut events = drain_held(&mut self.rx).await;
        events.push(VoiceEvent::Usage {
            model: None,
            usage: *self.bill.lock().expect("voice meter"),
        });
        events
    }
}

/// The opening payload: which model, who it is, what audio it speaks.
///
/// `delegation.type` is `client`, never `responses`. The managed mode would
/// rent a second brain that holds tools and acts, and ADR 0149 puts every
/// action behind our own doer.
///
/// **No transcription key, because the protocol has none.** Its startup fields
/// are the five here plus `input` and `store`, so `opening.transcriber` and
/// `opening.language` have nowhere to go. The Realtime provider configures both
/// under `audio.input.transcription`; this one takes the provider's default and
/// cannot be told otherwise.
pub fn session_start(model: &str, opening: &SessionOpening) -> Value {
    json!({
        "type": "session.start",
        "event_id": "session_start",
        "session": {
            "model": model,
            "instructions": instructions_for_a_tool_less_talker(&opening.instructions),
            "audio": {
                "format": {
                    "type": "audio/pcm",
                    "rate": opening.audio.sample_rate_hz,
                },
                "output": { "voice": opening.voice },
            },
            "delegation": { "type": "client" },
        }
    })
}

/// The workspace's persona, plus what a Live talker can only be told in words.
///
/// The seam hands every provider the same instructions, and each one says the
/// rest in its own way. Realtime says how to ask for help in the `delegate`
/// tool's description. Live has no tool to hang it on, so it says it here (see
/// [`DELEGATION_POLICY`]).
///
/// It also says that a `[WORKING]` note is no cue to speak. On two recorded
/// calls, eight talker lines followed a [`THINKING`] note with no caller words
/// between, and one claimed a watch that did not exist.
///
/// And it keeps the talker out of the caller's pauses, under the provider's
/// own label. A Live session takes no turn-taking settings, and on one call
/// the talker said "Good, I'm" and "Yeah!" into a sentence still going.
///
/// It opens by saying the caller has not spoken yet. On two recorded calls the
/// talker opened with a recap, or answered the last call's final line (ADR
/// 0666). The floor rule stops that by mechanism, and this is the tendency.
fn instructions_for_a_tool_less_talker(instructions: &str) -> String {
    format!(
        "{}\n\nThis call has just opened, and the caller has not spoken yet. Say \
         nothing until they do. Give a recap of earlier talk only when they ask \
         for one.\n\n{}\n\nA note that starts with {} says what you started on. \
         It is for you alone. It is never a cue to speak, so say nothing when \
         one arrives. A note that starts with {} is for you alone too: keep it, \
         and pass it on only if they ask.\n\nBackchannel policy: None. Do not \
         produce any backchannel interjections while the user is speaking. Keep \
         listening while they pause to think. An unfinished sentence gets \
         silence, never a filler and never an answer.",
        instructions, DELEGATION_POLICY, WORKING_NOTE_TAG, EARLIER_TAG
    )
}

/// The frames a session opens its resident block with, in order.
///
/// The block is the dynamic half, and it lands beside the persona rather than
/// inside it (the parent plan's decision 16).
///
/// **Quiet, never steering, and the two are not interchangeable here** (ADR
/// 0211). The block is what this session KNOWS, which is the one thing
/// [`THINKING`] means. On the steering kind it read as new orders arriving
/// after the session started, ending in a line of somebody else's
/// conversation. The talker answered that line aloud, to a caller who had not
/// spoken yet.
///
/// A workspace can turn every section off, and then there is nothing to send.
/// An empty append would be a frame the provider has to refuse.
///
/// Pure, so the kind is a test rather than something only a live socket shows.
pub fn opening_appends(resident_block: &str) -> Vec<Value> {
    appendable(resident_block)
        .iter()
        .enumerate()
        .map(|(index, chunk)| append_frame(THINKING, &format!("resident-{}", index), None, chunk))
        .collect()
}

/// One append, of whichever kind the caller named.
///
/// `delegation_id` is written even when it is absent, because the provider
/// requires the key on all three. `null` is what says this append belongs to
/// the session rather than to one ask.
///
/// `event_id` is what a refusal names, and every append carries one. See
/// [`error_events`] for what reading it back prevents.
pub fn append_frame(
    kind: &str,
    event_id: &str,
    delegation_id: Option<&str>,
    content: &str,
) -> Value {
    json!({
        "type": kind,
        "event_id": event_id,
        "delegation_id": delegation_id,
        "content": content,
    })
}

/// The appends `content` is worth sending as, which is none when it is blank.
///
/// The one place a note is allowed to reach nowhere, and only because there was
/// nothing in it. Every caller above holds real text, so this is the guard for
/// a resident block whose sections are all switched off.
pub fn appendable(content: &str) -> Vec<String> {
    if content.trim().is_empty() {
        return vec![];
    }
    chunks(content)
}

/// Split `content` into pieces the provider will accept.
///
/// Always at least one piece, so a caller never loses a note to an empty
/// return. Breaks on the last space in range where there is one, and on a char
/// boundary otherwise, so nothing is split mid-character.
///
/// A piece that trims to nothing is dropped rather than sent. A long run of
/// whitespace produces one, and an empty `content` is a frame the provider has
/// to refuse.
pub fn chunks(content: &str) -> Vec<String> {
    if content.chars().count() <= APPEND_CHARS {
        return vec![content.to_string()];
    }
    let mut out = Vec::new();
    let mut rest = content;
    while !rest.is_empty() {
        if rest.chars().count() <= APPEND_CHARS {
            out.push(rest.to_string());
            break;
        }
        let ceiling = byte_len_of_chars(rest, APPEND_CHARS);
        let cut = match rest[..ceiling].rfind(char::is_whitespace) {
            Some(space) if space > 0 => space,
            _ => ceiling,
        };
        let piece = rest[..cut].trim_end();
        if !piece.is_empty() {
            out.push(piece.to_string());
        }
        rest = rest[cut..].trim_start();
    }
    out
}

/// How many bytes the first `count` chars of `text` occupy.
fn byte_len_of_chars(text: &str, count: usize) -> usize {
    text.char_indices()
        .nth(count)
        .map(|(at, _)| at)
        .unwrap_or(text.len())
}

/// One piece of what the caller said, and where it sits on the clock.
///
/// A fragment rather than a string, because arrival order is not timeline
/// order. The transcriber runs behind the audio, so a piece of one sentence can
/// land after the talker has already answered it. Kept apart, each piece is
/// still assignable to the turn it was SAID in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragment {
    /// Milliseconds on the session timeline, as the provider reported them.
    ///
    /// `None` when a frame carried none. Such a piece belongs to whatever turn
    /// is being cut now: one that will not say when it was said cannot be held
    /// back for a later one, and dropping it would lose the words outright.
    start_ms: Option<i64>,
    /// The emit order of its [`VoiceEvent::UserTranscript`]. See [`HeardThrough`].
    number: u64,
    text: String,
}

/// What the reader knows between frames.
///
#[derive(Default)]
pub struct TurnState {
    meter: Arc<Mutex<ApiUsage>>,
    caller_text: super::provider::CallerText,
    /// What the caller has said since their words were last handed over.
    ///
    /// Shared with the session, which is the only way the ENGINE can say it
    /// took these words. It does that when nothing answered the caller and the
    /// doer was woken with them. Left here, the next boundary would hand the
    /// same sentence over again.
    caller_words: Arc<Mutex<Vec<Fragment>>>,
    /// How many caller transcript events this reader has emitted.
    caller_events: u64,
    /// What the talker has said in the turn it is speaking now.
    talker_words: String,
    /// When the talker last said a WORD. `None` between turns.
    ///
    /// Armed by [`map_event`]'s transcript arm alone, and only for a delta that
    /// carries words. Audio arms nothing: this provider streams it whether or
    /// not anybody is speaking, so a clock reading it never runs out. Nor does
    /// a blank transcript delta, for the same reason.
    ///
    /// So it is `Some` exactly while the talker owes the end of something it
    /// said, which is what makes [`talker_went_quiet`] one-shot and never
    /// empty.
    last_words: Option<Instant>,
    /// Where the talker's current reply began on the session clock. Read only
    /// while [`Self::last_words`] says a reply is running.
    reply_began_ms: Option<i64>,
    /// Where the sentence the talker last asked about ends.
    asked: AskedSentence,
    spoken_end: Option<SpokenEnd>,
}

struct SpokenEnd {
    ms: i64,
    playback: Instant,
}

impl TurnState {
    /// Hold one piece of caller text, numbered as the next caller event.
    fn hold_caller_words(&mut self, start_ms: Option<i64>, text: String) {
        let number = self.caller_events;
        self.caller_events += 1;
        self.caller_words
            .lock()
            .expect("caller words")
            .push(Fragment {
                start_ms,
                number,
                text,
            });
    }

    fn quiet_at(&self) -> Option<Instant> {
        let last = self.last_words?;
        Some(match &self.spoken_end {
            None => last + TALKER_IDLE,
            Some(end) => (end.playback + TALKER_IDLE)
                .max(last + DELIVERY_GRACE)
                .min(last + MAX_WORD_WAIT),
        })
    }

    fn word(&mut self, value: &Value, now: Instant) -> Vec<VoiceEvent> {
        let start = started_at(value).filter(|ms| *ms >= 0);
        let gap = self
            .spoken_end
            .as_ref()
            .zip(start)
            .is_some_and(|(previous, start)| {
                start.saturating_sub(previous.ms) >= TALKER_IDLE.as_millis() as i64
            });
        let mut events = if gap { talker_went_quiet(self) } else { vec![] };
        if self.last_words.replace(now).is_none() {
            self.reply_began_ms = start;
        }
        self.spoken_end = start
            .zip(value["end_ms"].as_i64())
            .and_then(|(start, end)| {
                if end < start {
                    return None;
                }
                let (origin, playback) = self
                    .spoken_end
                    .as_ref()
                    .map_or((start, now), |previous| (previous.ms, previous.playback));
                let duration = Duration::from_millis(end.saturating_sub(origin).max(0) as u64);
                let remaining = Duration::from_millis((end - start) as u64);
                Some(SpokenEnd {
                    ms: end,
                    playback: (playback + duration.min(MAX_WORD_WAIT))
                        .max(now + remaining.min(MAX_WORD_WAIT))
                        .min(now + MAX_WORD_WAIT),
                })
            });
        events.extend(caller_finished(self, start));
        if let AskedSentence::Open { by } = self.asked {
            self.asked = start.map_or(AskedSentence::Unplaced, |start| {
                AskedSentence::EndsAt(start.min(by))
            });
        }
        events
    }
}

/// Maximum continuation window after an ask, on the provider's session clock.
const ASKED_SENTENCE_GRACE_MS: i64 = 2_000;

/// Where the sentence the talker last asked the doer about ends.
///
/// An ask hands over only what was transcribed before it, so the rest of that
/// sentence reaches us later. This is what tells the rest from a new turn.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum AskedSentence {
    /// No ask, or one whose end cannot be placed. Nothing continues it.
    #[default]
    Unplaced,
    /// Asked, with no spoken reply yet. The session clock still bounds it.
    Open { by: i64 },
    /// It ends at the earlier of the reply's start and the clock bound.
    EndsAt(i64),
}

impl AskedSentence {
    /// Whether a piece of the caller's words is the rest of the asked sentence.
    ///
    /// An untimed piece cannot be placed against the bound, so it is a new turn.
    fn continues(self, piece: &Fragment) -> bool {
        match self {
            Self::Unplaced => false,
            Self::Open { by: end } | Self::EndsAt(end) => {
                piece.start_ms.is_some_and(|started| started < end)
            }
        }
    }
}

/// Map one Live frame onto zero or more [`VoiceEvent`].
///
/// Zero for most of them. This protocol narrates a session, and the seam models
/// a conversation.
pub fn map_event(value: &Value, turn: &mut TurnState, now: Instant) -> Vec<VoiceEvent> {
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return vec![];
    };
    match kind {
        // Forwarded and nothing else. Audio says nothing about whether the
        // talker is speaking, because this provider streams it either way. See
        // [`TurnState::last_words`].
        "session.output_audio.delta" => match decoded_audio(value) {
            Some(pcm) => vec![VoiceEvent::Audio(pcm)],
            None => vec![],
        },
        "session.output_transcript.delta" => {
            let Some(text) = value.get("delta").and_then(Value::as_str) else {
                return vec![];
            };
            // The talker composing words IS its judgment that the caller
            // finished, which is ADR 0181's rule. A blank delta composes none,
            // so it neither ends the caller's turn nor arms the talker's own.
            let (mut events, at_ms) = if text.trim().is_empty() {
                (vec![], None)
            } else {
                let events = turn.word(value, now);
                let at_ms = started_at(value)
                    .filter(|ms| *ms >= 0)
                    .zip(turn.reply_began_ms)
                    .map(|(start, began)| start.saturating_sub(began).max(0) as u64);
                (events, at_ms)
            };
            turn.talker_words.push_str(text);
            events.push(VoiceEvent::TalkerTranscript {
                text: text.to_string(),
                at_ms,
            });
            events
        }
        // Forwarded AND held. The partial is what draws the caller's bubble as
        // they speak, and the accumulator is what a delegation hands over.
        "session.input_transcript.delta" => match value.get("delta").and_then(Value::as_str) {
            Some(text) if !text.is_empty() => {
                let text = turn.caller_text.push(text);
                if text.is_empty() {
                    return vec![];
                }
                turn.hold_caller_words(started_at(value), text.to_string());
                vec![VoiceEvent::UserTranscript {
                    text: text.to_string(),
                }]
            }
            _ => vec![],
        },
        "session.delegation.created" => delegation(value, turn),
        "error" => error_events(value),
        _ => vec![],
    }
}

/// An `error` frame ends the call only when it is about the SESSION.
///
/// One frame carries two things here, and `client_event_id` tells them apart:
/// it names the client frame that was refused. Every APPEND carries an
/// `event_id`, so a refused note can always say which.
///
/// A refused append costs one note. Ending a working call over it is the worse
/// failure, and a session that really did die closes the socket, which the
/// reader already reports.
///
/// **Audio and the closing frame carry no id, so a refusal of either is read
/// as the session dying.** That is the right reading. A rejected audio frame
/// means the format is wrong, which no later frame recovers from, and a
/// refused close is the line going anyway.
fn error_events(value: &Value) -> Vec<VoiceEvent> {
    log_legacy!(
        "[Voice] live error code={}",
        super::provider::diagnostic_code(value.pointer("/error/code").and_then(Value::as_str))
    );
    let message = error_message(value);
    let refused = value
        .pointer("/error/client_event_id")
        .or_else(|| value.pointer("/client_event_id"))
        .and_then(Value::as_str);
    match refused {
        Some(_) => {
            log_legacy!("[Voice] The talker refused a client event");
            vec![]
        }
        None => vec![VoiceEvent::Failed { message }],
    }
}

/// The talker asked for help, which is this protocol's whole tool surface.
///
/// **The ask carries NO reason, because the frame carries no words.** A Realtime
/// `delegate` call composes one and this one cannot, so there is nothing
/// truthful to put there.
///
/// **Never the caller's own transcript.** `WorkDelegated` renders a reason as
/// `[Asked for you] ...` under the TALKER's label, so one filled from their
/// words says the talker spoke their sentence. ADR 0200 has the trace.
fn delegation(value: &Value, turn: &mut TurnState) -> Vec<VoiceEvent> {
    let Some(id) = value.pointer("/delegation/id").and_then(Value::as_str) else {
        log_legacy!("[Voice] A delegation arrived with no id, so it cannot be answered");
        return vec![];
    };
    // A second ask before any word places nothing about the first one. What
    // is held is this ask's sentence.
    if matches!(turn.asked, AskedSentence::Open { .. }) {
        turn.asked = AskedSentence::Unplaced;
    }
    // Asking for help is the talker's own judgment that the caller finished,
    // and this frame says where on the clock that was.
    let offset = offset_of(value);
    let (mut events, finalized_timed_caller_turn, still_held) = finish_caller(turn, offset, true);
    // The first reply word can shorten the window, but never extend it.
    turn.asked = match (offset, turn.last_words, turn.reply_began_ms) {
        (Some(offset), None, _) => AskedSentence::Open {
            by: offset.saturating_add(ASKED_SENTENCE_GRACE_MS),
        },
        (Some(offset), Some(_), Some(began)) => {
            AskedSentence::EndsAt(began.min(offset.saturating_add(ASKED_SENTENCE_GRACE_MS)))
        }
        _ => AskedSentence::Unplaced,
    };
    events.push(VoiceEvent::DelegationRequested {
        tool_call_id: id.to_string(),
        reason: String::new(),
        finalized_timed_caller_turn,
    });
    events.extend(still_held);
    events
}

/// Where a transcript delta sits on the session timeline, when it says.
///
/// Both transcript frames carry one, and they share a clock. That shared clock
/// is the whole of what lets a late caller fragment be placed against a
/// boundary the talker set.
fn started_at(value: &Value) -> Option<i64> {
    value.get("start_ms").and_then(Value::as_i64)
}

/// Where a delegation frame sits on the same clock.
///
/// Its own key, because this frame is not a transcript delta and names the
/// moment differently.
fn offset_of(value: &Value) -> Option<i64> {
    value.get("offset_ms").and_then(Value::as_i64)
}

/// The talker stopped saying words, so its turn is over.
///
/// **A turn the talker never spoke in has no end.** The clock is armed by words
/// alone, so this answers with nothing after audio that carried none. That is
/// the honest reading: with no words there is no reply to write down, and
/// `call.rs` hands no floor back for one either.
///
/// INVARIANT: Only close reports the session total. A spoken boundary carries no charge.
fn talker_went_quiet(turn: &mut TurnState) -> Vec<VoiceEvent> {
    if turn.last_words.take().is_none() {
        return vec![];
    }
    turn.spoken_end = None;
    vec![VoiceEvent::TalkerTurnEnded {
        transcript: std::mem::take(&mut turn.talker_words).trim().to_string(),
        usage: ApiUsage::default(),
    }]
}

/// Everything still held when the socket goes.
///
/// The caller's words are owed whatever ended the call. A turn the talker was
/// mid-way through is owed too, or its words reach no transcript.
fn closing_events(turn: &mut TurnState) -> Vec<VoiceEvent> {
    // Everything, boundary or not. Nothing is coming after the socket, so a
    // piece held back for a later turn would be held for good.
    let held = turn.caller_text.flush();
    if !held.is_empty() {
        turn.hold_caller_words(None, held);
    }
    let mut events = caller_finished(turn, None);
    for event in &mut events {
        if let VoiceEvent::UserTurnEnded { transcript } = event {
            *event = VoiceEvent::UserTurnUnfinished {
                transcript: std::mem::take(transcript),
            };
        }
    }
    events.extend(talker_went_quiet(turn));
    events
}

/// Hand over the caller's held words, if there are any.
///
/// **Asked on EVERY transcript delta, gated on nothing else.** The caller has
/// said nothing new between two deltas of one answer, so this answers with
/// nothing and the turn is not cut. That emptiness IS the gate.
///
/// Two richer gates were tried and both are wrong, because both couple the
/// caller's boundary to [`TALKER_IDLE`]. Reading the output stream RESUMING cut
/// one spoken sentence into seven rows. Reading `talker_words` being empty is
/// the same cut at a higher threshold: a hole over 700 ms in the middle of one
/// answer empties it, and the next delta re-opens a turn. The plan is
/// `docs/plans/2026-09-14-one-thing-the-caller-said-is-one-row.md`.
///
/// **A piece transcribed after its own boundary is not waited for.** Input
/// transcription is asynchronous, so the tail of a sentence can land after the
/// talker has answered it. Waiting here does not work: a late cut splits the
/// reply's own row (ADR 0188, ADR 0198).
///
/// **The rest of an asked sentence comes first, as a continuation.** The ask
/// went out on the words held at the time, so the turn it started is running
/// short of these. [`AskedSentence`] places them on the clock.
fn caller_finished(turn: &mut TurnState, before_ms: Option<i64>) -> Vec<VoiceEvent> {
    let (mut events, _, still_held) = finish_caller(turn, before_ms, false);
    events.extend(still_held);
    events
}

/// The final's events, whether it was timed, and the report of what stays held.
///
/// The report goes last, after any ask this final belongs to. The call
/// settles that ask on the final's words, and only then takes up the rest.
fn finish_caller(
    turn: &mut TurnState,
    before_ms: Option<i64>,
    at_delegation: bool,
) -> (Vec<VoiceEvent>, bool, Option<VoiceEvent>) {
    let (taken, still_held) = what_the_caller_said(turn, before_ms);
    let has_later_words = !still_held.is_empty();
    // A control sequence can span deltas, so only a boundary that closes all
    // held caller words may forget an unterminated one.
    if !taken.is_empty() && !has_later_words {
        turn.caller_text.forget_open_sequence();
    }
    let (rest_of_the_ask, new_turn): (Vec<_>, Vec<_>) = taken
        .into_iter()
        .partition(|piece| turn.asked.continues(piece));
    let mut events = Vec::new();
    let continued = joined(rest_of_the_ask);
    if !continued.is_empty() {
        events.push(VoiceEvent::UserTurnContinued {
            transcript: continued,
        });
    }
    let earliest = if turn.last_words.is_some() {
        turn.reply_began_ms
    } else {
        Some(0)
    };
    let timed = before_ms.zip(earliest).is_some_and(|(offset, earliest)| {
        offset > earliest
            && new_turn
                .iter()
                .all(|piece| piece.start_ms.is_some_and(|start| start >= earliest))
    });
    let spoken = joined(new_turn);
    let finalized_timed_caller_turn = timed && !spoken.is_empty();
    if !spoken.is_empty() {
        // Keep the whole sentence. A talker's preamble can precede delayed
        // transcription in an uncut turn, and can land mid-sentence in a cut.
        events.push(if at_delegation && turn.last_words.is_some() && !timed {
            VoiceEvent::LiveDelegationInput {
                transcript: spoken,
                has_later_words,
            }
        } else {
            VoiceEvent::UserTurnEnded { transcript: spoken }
        });
    }
    let still_held =
        (!events.is_empty() && has_later_words).then_some(VoiceEvent::CallerWordsStillHeld {
            fragments: still_held,
        });
    (events, finalized_timed_caller_turn, still_held)
}

/// Drop the fragments the call has read. Ones still queued stay held.
fn forget_what_was_read(caller_words: &Mutex<Vec<Fragment>>, heard: HeardThrough) {
    caller_words
        .lock()
        .expect("caller words")
        .retain(|piece| piece.number >= heard.0);
}

/// Take the caller's words up to `before_ms`, and report what stays held.
///
/// `None` takes the lot, which is what a frame with no timing and the closing
/// socket both want.
fn what_the_caller_said(
    turn: &mut TurnState,
    before_ms: Option<i64>,
) -> (Vec<Fragment>, Vec<HeldFragment>) {
    let mut held = turn.caller_words.lock().expect("caller words");
    let Some(at) = before_ms else {
        return (std::mem::take(&mut *held), Vec::new());
    };
    let (theirs, later): (Vec<_>, Vec<_>) = held
        .drain(..)
        .partition(|piece| piece.start_ms.is_none_or(|started| started < at));
    *held = later;
    let still_held = held
        .iter()
        .map(|piece| HeldFragment {
            number: piece.number,
            text: piece.text.clone(),
        })
        .collect();
    (theirs, still_held)
}

/// Join pieces of the caller's words into what they said.
///
/// Sorted by the clock before joining, because arrival order is not timeline
/// order. Concatenated raw after that: a delta carries its own spacing, and one
/// can split a word in two.
///
/// **Sorted only when EVERY piece is timed.** An untimed one sorts ahead of all
/// the rest, so one arriving mid-sentence would move to the front of it. With
/// nothing to place it by, arrival order is the better guess for the lot.
fn joined(mut pieces: Vec<Fragment>) -> String {
    if pieces.iter().all(|piece| piece.start_ms.is_some()) {
        pieces.sort_by_key(|piece| piece.start_ms);
    }
    pieces
        .iter()
        .map(|piece| piece.text.as_str())
        .collect::<String>()
        .trim()
        .to_string()
}

fn decoded_audio(value: &Value) -> Option<Vec<u8>> {
    let delta = value.get("delta").and_then(Value::as_str)?;
    base64::engine::general_purpose::STANDARD.decode(delta).ok()
}

/// What an `error` frame said, or a sentence saying it said nothing.
pub fn error_message(value: &Value) -> String {
    value
        .pointer("/error/message")
        .or_else(|| value.pointer("/message"))
        .and_then(Value::as_str)
        .unwrap_or("the talker reported an error with no message")
        .to_string()
}

/// Read frames until the provider confirms the session, and refuse otherwise.
///
/// Nothing may be sent before this lands, which the provider states. It is also
/// where a wrong model id surfaces, as an `error` frame. Without it such a call
/// opens and then never speaks.
async fn await_session_started(reader: &mut Reader) -> Result<(), BoxError> {
    let deadline = Instant::now() + OPENING_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(next) = tokio::time::timeout(left, reader.next()).await else {
            return Err("the talker never confirmed the session".into());
        };
        match next {
            Some(Ok(Message::Text(text))) => {
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                match value.get("type").and_then(Value::as_str) {
                    Some("session.started") => return Ok(()),
                    Some("error") => {
                        return Err(super::provider::diagnostic_code(
                            value.pointer("/error/code").and_then(Value::as_str),
                        )
                        .to_owned()
                        .into())
                    }
                    _ => {}
                }
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(Box::new(e)),
            None => return Err("the talker closed the socket before starting".into()),
        }
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
pub(crate) mod tests;
