//! The voice-session seam: what a talker must do, and nothing about who it is.
//!
//! A `VoiceProvider` opens a [`VoiceSession`]. The session hears audio, speaks
//! audio, and yields a stream of [`VoiceEvent`]. Everything above this file
//! talks to those two traits. So swapping `Realtime` for `Cascaded` changes no
//! socket payload and no event shape (ADR 0149).
//!
//! **There is still no tool field here, on purpose.** The talker's three tools
//! are named by `voice/mod.rs` rather than passed in. A list nobody can append
//! to beats a list every caller must remember not to grow. ADR 0149 made the
//! talker tool-less, and ADR 0170 keeps its guarantee while widening the set:
//! none of the three mutates anything.

use async_trait::async_trait;

use super::language::SpokenLanguage;
use crate::engine::thread_events::billing_provider::BillingProvider;
use crate::engine::ApiUsage;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub use crate::engine::ports::voice::AudioFormat;

/// Everything a session is opened with.
///
/// `instructions` is the stable half: the persona and the honesty constraint
/// from ADR 0149. It is the cached prefix, so nothing per-session belongs in it.
///
/// `resident_block` is the dynamic half: what this session can answer with no
/// wait. It enters as the FIRST history item rather than as instructions. That
/// way a refresh appends beside it instead of rewriting it (parent plan,
/// decision 16).
///
/// `language` is what the caller is expected to speak, and `instructions`
/// already carries its name. The field is here for the half a sentence cannot
/// express: a transcriber is configured with a code, not asked in prose.
#[derive(Debug, Clone)]
pub struct SessionOpening {
    pub instructions: String,
    pub resident_block: String,
    /// The provider's name for a voice. Opaque to everything above the seam.
    pub voice: String,
    /// The provider's name for the model turning caller audio into text. Opaque
    /// in the same way, and for the same reason: a cascaded talker would name
    /// its transcriber differently, or hold none at all.
    pub transcriber: String,
    pub audio: AudioFormat,
    pub transcription_prompt: Option<String>,
    pub language: Option<SpokenLanguage>,
}

/// What a talker produced.
///
/// Named for what happened, not for the frame that carried it, so an
/// implementation can coalesce or split provider frames freely.
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceEvent {
    Usage {
        model: Option<String>,
        usage: ApiUsage,
    },
    InputCommitted,
    InputFailed,
    Preview {
        text: String,
    },
    /// Talker audio to play. Forwarded to the socket and never written down
    /// (parent plan, decision 12).
    Audio(Vec<u8>),
    /// A piece of what the caller is saying, while they are still saying it.
    ///
    /// A PARTIAL, and the only event here that is not a fact yet: the ones
    /// after it revise it and [`Self::UserTurnEnded`] replaces it. Nothing in
    /// the engine writes one down. It exists so the transcript can draw the
    /// caller's words as they speak rather than after they stop.
    ///
    /// A transcriber that streams none is ordinary, not a failure. The bubble
    /// then pulses until the turn ends, exactly as it did before.
    UserTranscript {
        text: String,
    },
    /// The provider heard the caller open their mouth. No words yet.
    ///
    /// Start a hold until words arrive. An onset alone earns no reply.
    CallerStartedSpeaking,
    /// The provider decided the caller stopped talking. Semantic or
    /// audio-native, never a silence timer we wrote (parent plan, decision 11).
    UserTurnEnded {
        transcript: String,
    },
    /// Words recovered from a closing stream without a caller turn boundary.
    UserTurnUnfinished {
        transcript: String,
    },
    /// Live finalized these words at delegation without timing them wholly
    /// inside the current reply. A local cut makes their placement ambiguous.
    LiveDelegationInput {
        transcript: String,
        has_later_words: bool,
    },
    /// The rest of a sentence the talker already asked the doer about.
    ///
    /// The ask went out on what was heard by then, so these words reach the
    /// seam after the turn they belong to was started. They are still the
    /// caller's own, never something the talker said.
    ///
    /// A provider whose turn ends are stated before any ask never emits one.
    UserTurnContinued {
        transcript: String,
    },
    /// INVARIANT: What the provider still holds after a final, in arrival order.
    ///
    /// A timed final takes only the words said before its boundary. The rest
    /// stay held for the next one, and the call keeps the same copy. Every
    /// fragment here had its [`Self::UserTranscript`] queued ahead of this.
    CallerWordsStillHeld {
        fragments: Vec<HeldFragment>,
    },
    /// A piece of what the talker is saying, as it says it.
    TalkerTranscript {
        text: String,
        /// Milliseconds from the start of the reply's audible audio.
        at_ms: Option<u64>,
    },
    /// The talker called `delegate`: this needs the doer.
    ///
    /// It arrives DURING the talker's turn, before [`Self::TalkerTurnEnded`].
    /// That is what makes delegation free: waiting for the turn to end would
    /// cost a full spoken reply of latency on every real question.
    ///
    /// The talker is never told whether a turn is already running, so this
    /// means "the caller needs the doer" and never "wake it". Deciding between
    /// starting a turn and joining one is the engine's business.
    DelegationRequested {
        /// The provider's handle for this tool call, opaque above the seam. It
        /// goes back on [`VoiceSession::resolve_tool_call`] and nowhere else.
        tool_call_id: String,
        /// The talker's own few words on what the caller wants.
        reason: String,
        /// None when the transport cannot distinguish a retry from a replacement.
        retry_cut_request: Option<bool>,
        /// Live finalized a new caller turn using this delegation's offset.
        finalized_timed_caller_turn: bool,
    },
    /// The talker called `answer`: the caller picked one of the choices.
    ///
    /// Arrives during the turn, like a delegation, and for the same reason.
    AnswerRequested {
        tool_call_id: String,
        /// A choice id the ENGINE issued, handed back exactly as it was given.
        /// Nothing here checks it: the engine looks it up against what is
        /// still open, and refuses one it did not issue.
        choice_id: String,
    },
    /// The talker called `hang_up`: the caller said the conversation is over.
    ///
    /// It ends the CALL and never the work. A doer turn in flight keeps
    /// running and the thread carries on, exactly as when the caller rings off
    /// on the button.
    HangupRequested {
        tool_call_id: String,
    },
    /// The talker finished a reply, and reported what it spent.
    TalkerTurnEnded {
        transcript: String,
        usage: ApiUsage,
    },
    /// The talker stopped mid-utterance because the caller spoke over it.
    Interrupted,
    /// The session cannot continue. The runtime ends the call and says why.
    Failed {
        message: String,
    },
}

/// One held piece of caller text, numbered by its [`VoiceEvent::UserTranscript`].
///
/// The provider numbers its caller transcript events from zero, in the order
/// it emits them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldFragment {
    pub number: u64,
    pub text: String,
}

/// How many [`VoiceEvent::UserTranscript`] events the call has read.
///
/// A take drops only the fragments numbered below it. A fragment whose event
/// still waits in the queue stays held.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct HeardThrough(pub u64);

pub(super) fn pcm_is_silent(pcm: &[u8]) -> bool {
    let count = pcm.len() / 2;
    if count == 0 {
        return true;
    }
    let power: f64 = pcm
        .chunks_exact(2)
        .map(|pair| {
            let sample = i16::from_le_bytes([pair[0], pair[1]]);
            let scale = if sample < 0 { 32_768.0 } else { 32_767.0 };
            f64::from(f32::from(sample) / scale).powi(2)
        })
        .sum();
    (power / count as f64).sqrt() <= crate::engine::ports::voice::AUDIBLE_FRAME_ENERGY
}

pub(super) fn provider_ms(seconds: &serde_json::Value) -> Option<u64> {
    let duration = std::time::Duration::try_from_secs_f64(seconds.as_f64()?).ok()?;
    duration.as_millis().try_into().ok()
}

/// Opens sessions. One implementation per way of holding a conversation.
#[async_trait]
pub trait VoiceProvider: Send + Sync {
    /// Which implementation this is, for the log line and nothing else. Never
    /// reaches a client (parent plan, decision 3).
    fn name(&self) -> &'static str;

    /// The model id this provider talks to, for the usage row. Same rule: it is
    /// recorded, never served to a socket.
    fn model(&self) -> &str;

    fn billing_provider(&self) -> Option<BillingProvider>;

    /// Whether this talker can hand a choice id back, settling what is waiting.
    ///
    /// A capability, never a name. `call.rs` asks what the talker can do rather
    /// than who it is, so ADR 0149's seam holds.
    ///
    /// **A talker that answers NO still settles a question card**, through the
    /// one signal it does have. See [`VoiceEvent::DelegationRequested`], and
    /// `Call::delegated` for what it does with one.
    ///
    /// The default is yes, which is what every provider was before one answered
    /// no. `voice/build.rs` routes an unknown model id the same way.
    fn holds_the_answer_tool(&self) -> bool {
        true
    }

    /// Idle silence threshold in milliseconds when a provider infers talker
    /// turn ends rather than receiving an authoritative boundary frame.
    fn inferred_turn_idle_ms(&self) -> Option<u64> {
        None
    }

    async fn open(&self, opening: SessionOpening) -> Result<Box<dyn VoiceSession>, BoxError>;
}

/// How long a closing session may take to hand back what it holds.
///
/// A backstop, not the usual path: a reader exits on its own when the socket
/// goes, dropping the sender and ending the drain. This bounds a server that
/// takes the close frame and then stays quiet.
pub(super) const CLOSING_DRAIN: std::time::Duration = std::time::Duration::from_secs(2);

/// Take everything a closing session's reader has left, bounded.
///
/// See [`VoiceSession::close`].
pub async fn drain_held(rx: &mut tokio::sync::mpsc::Receiver<VoiceEvent>) -> Vec<VoiceEvent> {
    let mut held = Vec::new();
    let deadline = tokio::time::Instant::now() + CLOSING_DRAIN;
    while let Ok(Some(event)) = tokio::time::timeout_at(deadline, rx.recv()).await {
        held.push(event);
    }
    held
}

/// Wait until `deadline`, or forever when there is none.
///
/// Nothing is owed whenever there is no deadline, and a branch that resolved at
/// once would spin whichever loop selected on it.
pub async fn wait_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// One live conversation.
#[async_trait]
pub trait VoiceSession: Send {
    /// Send a chunk of caller audio upstream.
    async fn push_audio(&mut self, pcm: &[u8]) -> Result<(), BoxError>;

    /// Append one item to the session's history.
    ///
    /// **Append-only.** There is no edit and no delete, because deleting one
    /// item invalidates the cached prefix behind it. The measurement is in
    /// `docs/notes/2026-06-01-voice-control.md`: one deletion tripled
    /// full-price input for that turn.
    async fn append_context(&mut self, note: &str) -> Result<(), BoxError>;

    /// Append one item AND ask the talker to answer it out loud.
    ///
    /// The other half of [`Self::append_context`], and the difference is the
    /// whole point: appending is silent, so an answer appended alone reaches
    /// the caller's ear never. This is what the doer's answer travels on.
    ///
    /// Append-only too. It adds an item exactly as the silent one does, and
    /// asks for a reply on top.
    ///
    /// **The caller decides when.** A talker mid-sentence must not be asked for
    /// a second reply. The adapter serializes any outstanding wire requests.
    async fn speak(&mut self, note: &str) -> Result<(), BoxError>;

    /// Tell the talker one of its tool calls landed.
    ///
    /// One member for every tool, rather than a near-identical one each. An
    /// unresolved call leaves a dangling item in the session's history, and
    /// the talker reads that as work it never heard back about. So this is
    /// owed even when the call went nowhere, and `note` is what says so.
    ///
    /// It asks for no reply. The talker already spoke in the turn that made
    /// the call, and anything that comes back arrives later on [`Self::speak`].
    async fn resolve_tool_call(&mut self, tool_call_id: &str, note: &str) -> Result<(), BoxError>;

    /// The next thing the talker produced, or `None` once the session is over.
    async fn next(&mut self) -> Option<VoiceEvent>;

    /// Allow a provider with manual replies to answer the caller's final
    /// transcript, or discard that reply if the engine needs a fresh answer.
    fn finish_caller_reply(&mut self, _accepted: bool) -> Result<(), BoxError> {
        Ok(())
    }

    /// Stop the talker mid-utterance, because the caller spoke over it.
    async fn cancel(&mut self, reply: u64) -> Result<(), BoxError>;

    fn reply_in_flight(&self) -> bool {
        false
    }

    async fn playback_stopped(&mut self, _reply: u64, _played_ms: u64) -> Result<(), BoxError> {
        Ok(())
    }

    /// The caller's words were taken above the seam, so stop holding them.
    ///
    /// A protocol with no turn-end frame accumulates the caller until something
    /// asks for them. When the ENGINE takes those words instead, because
    /// nothing answered the caller and the doer was woken, the provider is
    /// still holding its own copy. Its next boundary would hand the same
    /// sentence over again, and one breath would draw two rows.
    ///
    /// Only the words the call has read go. See [`HeardThrough`].
    ///
    /// Nothing to do for a protocol that states its own turn ends, which is
    /// why the default does nothing.
    async fn caller_words_were_taken(&mut self, _heard: HeardThrough) {}

    /// Close the session down, and hand back whatever it was still holding.
    ///
    /// **A provider can be holding the caller's last words when the line
    /// closes.** A protocol with no turn-end frame accumulates them and gives
    /// them up only as the socket goes. That is after the call loop has stopped
    /// reading [`Self::next`], so those words reached no row at all. Closing
    /// returns them rather than dropping them.
    ///
    /// Include final usage even if the caller disconnected.
    async fn close(&mut self) -> Vec<VoiceEvent>;
}

// INVARIANT: Voice reply diagnostics in docs/temporary-measures.md accept only bounded code tokens.
pub(super) fn diagnostic_code(code: Option<&str>) -> &str {
    code.filter(|s| {
        (1..=64).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
    .unwrap_or("unknown")
}

/// The longest control-sequence tail a [`CallerText::Cut`] holds back.
const CUT_TAIL_CHARS: usize = 24;

/// Keep a delimiter across chunks without retaining hidden text.
#[derive(Default)]
pub(super) enum CallerText {
    #[default]
    Plain,
    Less,
    Hidden,
    Pipe,
    /// INVARIANT: A boundary cut an open control sequence. The text held here
    /// is its tail when a `|>` ends it before any whitespace, and caller words
    /// otherwise.
    Cut(String),
}

impl CallerText {
    pub fn push(&mut self, text: &str) -> String {
        let mut output = String::new();
        for ch in text.chars() {
            self.step(ch, &mut output);
        }
        output
    }

    /// Forget an open control sequence at a turn boundary, without letting
    /// its tail through as caller words.
    pub fn forget_open_sequence(&mut self) {
        if matches!(self, Self::Less | Self::Hidden | Self::Pipe) {
            *self = Self::Cut(String::new());
        }
    }

    /// Hand back the caller words a [`Self::Cut`] still holds, as the line
    /// closes. A held piece with a pipe in it is a tail, and stays hidden.
    pub fn flush(&mut self) -> String {
        let mut output = String::new();
        if let Self::Cut(held) = std::mem::take(self) {
            if !held.contains('|') {
                for ch in held.chars() {
                    self.step(ch, &mut output);
                }
            }
        }
        output
    }

    fn step(&mut self, ch: char, output: &mut String) {
        use CallerText::*;
        if let Cut(held) = self {
            if ch == '>' && held.ends_with('|') {
                *self = Plain;
            } else if ch.is_whitespace() || held.chars().count() >= CUT_TAIL_CHARS {
                let held = std::mem::take(held);
                *self = Plain;
                for held_ch in held.chars() {
                    self.step(held_ch, output);
                }
                self.step(ch, output);
            } else {
                held.push(ch);
            }
            return;
        }
        *self = match (&*self, ch) {
            (Less, '|') => Hidden,
            (Hidden | Pipe, '|') => Pipe,
            (Pipe, '>') => Plain,
            (Hidden | Pipe, _) => Hidden,
            (state, ch) => {
                if matches!(state, Less) {
                    output.push('<');
                }
                if ch == '<' {
                    Less
                } else {
                    output.push(ch);
                    Plain
                }
            }
        };
    }
}
