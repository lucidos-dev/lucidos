use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::broadcast::error::RecvError;
use tokio::sync::broadcast::Receiver;
use uuid::Uuid;

use super::answer_check::{AnswerCheck, AnswerVerdict};
use super::decision::{DecisionKind, DecisionResolver, OpenDecision, Resolution};
use super::doer::TurnStarter;
use super::provider::{
    pcm_is_silent, wait_until, HeardThrough, HeldFragment, SessionOpening, VoiceEvent,
    VoiceProvider, VoiceSession,
};
use super::wire::{ClientControl, ServerFrame};
use super::{build, resident, EARLIER_TAG, WORKING_NOTE_TAG};
use crate::core::store::messages::spoken_merge::join_spoken;
use crate::engine::event_bus::{
    BusEvent, EmitResult, EmittedEvent, EventBus, LagReplay, ReplayScope,
};
use crate::engine::model_call::CallDetail;
use crate::engine::permission::legacy::LegacyCard;
use crate::engine::spoken_tags::{has_spoken_words, TagReader};
use crate::engine::thread_events::{
    AgentParticipant, EventMeta, MessageOrigin, ThreadEvent, VoiceSessionEndReason,
    UNSAVED_GRANT_NOTE,
};
use crate::engine::{ApiUsage, AuxCapture, ContextPurpose, LucidosEngine};
use crate::llm::tool_names;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const TALKER_LABEL: &str = "Lucidos (aloud)";

const UNFINISHED: &str =
    "[ANSWER] That did not finish. Tell the caller so, and offer to try again.";

const NOT_TAKEN: &str = "[ANSWER] That could not be started on this conversation. \
                         Tell the caller so, and say they can type it instead.";

const NOT_TRANSCRIBED: &str = "Tell the caller you could not make out what they just said, \
                               and ask them to say it again. Speak only and do not call tools.";

const DECISION_SETTLED: &str = "\
[SETTLED] That is settled now, so do not put it to them again.";

const DELEGATION_TAKEN: &str = "Taken. The answer will arrive separately.";

const DELEGATION_PARKED: &str = "\
Not started. Lucidos is waiting on the caller's answer to what is already open, \
so nothing new can run until they settle it. Put that back to them, and answer \
it with what they say.";

const DELEGATION_PARKED_ON_SCREEN: &str = "\
Not started. Lucidos needs the caller's say-so on what is already open, and \
they can use the card on their screen. Tell them what is \
waiting and that the card is there, then wait for them.";

const ANSWER_TAKEN: &str = "Answered. That is settled now.";

const HANGUP_TAKEN: &str = "Ending the call now.";

const NEVER_HEARD: &str = "\
That one was dropped: the caller's own words never came through for it. Ask \
them again if it still matters.";

const CUT_BEFORE_IT_WENT_THROUGH: &str = "\
Your reply was cut short. If recovery finishes without new caller words, \
the engine handles the saved request automatically. Do not repeat it. \
If the caller speaks, follow their correction or replacement. To retry the \
same request after new words, set retry_cut_request to true.";

const CUT_WITHOUT_RETRY_ARGUMENT: &str = "\
Your reply was cut short before the request went through. You heard the caller. \
Tell them the request did not start. Only the caller's fresh words can carry \
a request now. Hand over a complete new request or replacement. If you only \
heard a fragment, say what you heard and ask for the full request.";

const CUT_WITH_SAVED_REQUEST: &str = "\
Your reply was cut short. If recovery finishes without new caller words, \
the engine handles the saved request automatically. Do not repeat it or \
report failure. If the caller speaks, hand over only a complete new request \
or replacement. Ask for the full request if you only heard a fragment.";

const ASK_LOST_ITS_WORDS: &str = "\
[NOT STARTED] The caller's words settled what was waiting, so the request you \
made never started. Nothing is running for it. Offer it to them again if they \
still want it.";

/// INVARIANT: What the talker is told when an ask waited for words that never came.
///
/// The other end of [`ASK_LOST_ITS_WORDS`]: there the words were spent, here
/// they never arrived at all. A delegation frame carries no text, so an ask
/// with no transcript behind it has nothing to run on.
///
/// Spoken rather than appended, unlike its sibling. Nothing else reaches the
/// caller here: they were told it was on it, and they are sitting in silence
/// waiting for work that never started.
const ASK_NEVER_GOT_ITS_WORDS: &str = "\
[ANSWER] None of what they just said came through, so nothing was started for \
it. Tell them you did not catch it, and ask them to say it again.";

/// INVARIANT: How long a caller may wait with nobody answering them.
///
/// **This is not the forbidden silence timer, and the subject is the
/// difference.** That rule is about deciding when a PERSON stopped talking, and
/// nothing here decides that: the words this hands over are the words the
/// provider already transcribed. What it measures is OUR failure to respond.
///
/// A caller asking a question and hearing nothing until they hang up is the one
/// outcome a call may not have. The talker is the fast path to an answer, and
/// past this bound it has demonstrably not taken it, so the doer does.
///
/// Re-armed on every word the caller says, so a long sentence is never cut in
/// half by it. It runs from the last thing they said.
const CALLER_WAITED_LONG_ENOUGH: Duration = Duration::from_secs(6);

/// What the talker is asked to say when a cut left its reply unfinished and wordless.
const FINISH_THE_CUT_POINT: &str = "The audio stopped. Briefly finish the interrupted point. Speak only. Do not act, choose, or call tools.";

/// INVARIANT: The longest a caller waits on the answer check, counted from its launch.
///
/// The loop owns this wait, so model resolution counts too. With no verdict
/// by then, the words go over as if they need an answer.
const ANSWER_CHECK_WAIT: Duration = Duration::from_secs(3);

/// INVARIANT: The answer the caller is owed, as one state.
///
/// `Checking` reads as owed everywhere, exactly like a running deadline. Only
/// the bound's expiry enters it, and only its verdict or a site that ends or
/// re-arms the obligation leaves it.
///
/// `LoneTagEndsBy` owes nothing and reads as not owed. It only puts a lone
/// tag's end on the same bound, so no copy of it outlives the bound.
enum Obligation {
    NotOwed,
    LoneTagEndsBy(tokio::time::Instant),
    OwedBy(tokio::time::Instant),
    Checking(AnswerCheckRun),
}

impl Obligation {
    fn is_owed(&self) -> bool {
        matches!(self, Self::OwedBy(_) | Self::Checking(_))
    }

    fn deadline(&self) -> Option<tokio::time::Instant> {
        match self {
            Self::OwedBy(at) | Self::LoneTagEndsBy(at) => Some(*at),
            Self::NotOwed | Self::Checking(_) => None,
        }
    }
}

/// The copy of the words a check judges, and where its verdict arrives.
struct AnswerCheckRun {
    words: String,
    verdict: tokio::sync::oneshot::Receiver<AnswerVerdict>,
    gives_up_at: tokio::time::Instant,
}

/// The running check's verdict, or `None` once its wait ran out or its task died.
///
/// Never completes while nothing is being checked. The receiver lives in the
/// state, so a verdict can only act while that same check still runs.
async fn the_answer_check_returns(obligation: &mut Obligation) -> Option<AnswerVerdict> {
    let Obligation::Checking(run) = obligation else {
        return std::future::pending().await;
    };
    match tokio::time::timeout_at(run.gives_up_at, &mut run.verdict).await {
        Ok(Ok(verdict)) => Some(verdict),
        Ok(Err(_)) | Err(_) => None,
    }
}

const TURNS_ONE_OPENER_BUYS: u8 = 8;

/// INVARIANT: An utterance that ended closes its tags for the words after it.
///
/// Dismissed words stay held and later words join them. A ` [sigh` left open
/// there must not swallow the caller's next sentence as a tag.
#[derive(Default)]
struct Heard {
    text: String,
    ended_at: usize,
}

impl Heard {
    fn as_str(&self) -> &str {
        &self.text
    }

    fn push_str(&mut self, text: &str) {
        self.text.push_str(text);
    }

    fn replace(&mut self, text: String) {
        *self = Self { text, ended_at: 0 };
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    fn take(&mut self) -> String {
        std::mem::take(self).text
    }

    fn utterance_ended(&mut self) {
        self.ended_at = self.text.len();
    }

    /// A reader placed after the text, so the next delta is read in its place.
    fn reader(&self) -> TagReader {
        TagReader::after(self.current())
    }

    /// Spoken characters outside tags, in this utterance only. An open tail is
    /// not words yet, and an ended utterance's words belong to it.
    fn words(&self) -> usize {
        TagReader::default().read(self.current()).words
    }

    fn current(&self) -> &str {
        &self.text[self.ended_at..]
    }
}

const NOBODY_ANSWERED: &str =
    "the talker said nothing, so the caller's question came straight here";

/// INVARIANT: Where held caller words went when the call tried to hand them over.
///
/// Taken promises acceptance, not a started turn: a wake can queue behind a
/// running one. Anything unverified is not taken, so the caller never hears
/// that words went somewhere they did not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Handover {
    Taken,
    Parked,
    NotTaken,
}

impl Handover {
    fn notice(self) -> &'static str {
        match self {
            Handover::Taken => VOICE_IS_NOT_ANSWERING_BUT_TAKEN,
            Handover::Parked => VOICE_IS_NOT_ANSWERING_AND_PARKED,
            Handover::NotTaken => VOICE_IS_NOT_ANSWERING_AND_NOT_TAKEN,
        }
    }
}

const VOICE_IS_NOT_ANSWERING_BUT_TAKEN: &str =
    "The voice is not answering. Your question went to Lucidos anyway.";

const VOICE_IS_NOT_ANSWERING_AND_PARKED: &str = "The voice is not answering. \
     Lucidos is waiting for your answer to a question in this conversation.";

const VOICE_IS_NOT_ANSWERING_AND_NOT_TAKEN: &str =
    "The voice is not answering, and your words did not reach Lucidos. \
     Say them again, or type them in this conversation.";

const OFFER_THE_DETAIL_ABOVE_CHARS: usize = 400;

/// INVARIANT: Hand the doer's answer to the talker, as something to say.
///
/// Never as something to read. The caller is on a phone, and the answer is a
/// document. Both framings carry the text in FULL, for two reasons. The talker
/// holds no tools, so a fact trimmed here is one it can only invent later (ADR
/// 0149). And "yes, go on" is answerable only from what it was given.
fn answer_to_say(text: &str) -> String {
    let opening = if text.chars().count() > OFFER_THE_DETAIL_ABOVE_CHARS {
        "[ANSWER] This came back for the caller. It is long, so say the short \
         version out loud, then ask whether they want the detail. Do not read \
         it out."
    } else {
        "[ANSWER] This came back for the caller. Say what it means out loud, in \
         your own words. Do not read it out."
    };
    format!("{}\n\n{}", opening, text)
}

fn answer_to_keep(text: &str) -> String {
    format!(
        "{} This came back for something asked before this call. It is on \
         screen. Do not bring it up. Pass it on only if they ask what came back.\n\n{}",
        EARLIER_TAG, text
    )
}

const UNFINISHED_EARLIER: &str = "[EARLIER] Something asked before this call did \
not finish. Do not bring it up. Say so only if they ask about it.";

fn decision_to_ask(decision: &OpenDecision, holds_the_answer_tool: bool) -> String {
    let opening = match decision.kind {
        DecisionKind::Question => "[QUESTION] The work is waiting on the caller's answer.",
        DecisionKind::CommandPermission
        | DecisionKind::McpPermission
        | DecisionKind::CodingAgentPermission => {
            "[PERMISSION] Lucidos needs the caller's say-so before it can carry on."
        }
        DecisionKind::PermissionRequest { .. } => {
            "[PERMISSION] Lucidos asks the caller for a permission."
        }
    };
    const HAND_ITS_ID_BACK: &str = "They answer by saying which one they want, \
                                    and you hand its id back. Never say an id out \
                                    loud.";
    let how = match (holds_the_answer_tool, decision.kind) {
        (true, DecisionKind::Question) => HAND_ITS_ID_BACK.to_string(),
        (
            _,
            DecisionKind::CommandPermission
            | DecisionKind::McpPermission
            | DecisionKind::CodingAgentPermission,
        ) => format!(
            "{} {} They can also settle on their screen. Never say an id out loud.",
            super::PERMISSION_NEEDS_THEIR_WORDS,
            super::PERMISSION_REQUEST_READ_BACK
        ),
        // INVARIANT: Either talker: the caller's own transcript or a tap settles it, never
        // a pick.
        (_, DecisionKind::PermissionRequest { words_answer, .. }) => format!(
            "{} Never say an id out loud.",
            super::permission_request_read_back(words_answer)
        ),
        (false, DecisionKind::Question) => {
            "They answer by saying which one they want, in their own words. Hand \
             what they said over, which is what settles this. Never say an id out \
             loud."
                .to_string()
        }
    };
    // INVARIANT: The prompt itself is NEVER cut, unlike everything else the talker reads.
    // A truncated question is a different question, and the talker is about to
    // state it as the one being asked.
    format!(
        "{} Put this to them out loud, in your own words, and read them the \
         choices. {}\n\n{}\n{}",
        opening,
        how,
        super::fenced_card_text(&decision.prompt),
        super::choices_for(&decision.choices),
    )
}

pub use crate::engine::ports::voice::{CallTransport, CallerFrame};

#[derive(Debug, Clone)]
pub struct CallSubject {
    pub thread_id: Uuid,
    pub session_id: Uuid,
    pub actor: Option<MessageOrigin>,
}

fn session_started(session_id: Uuid, provider: &dyn VoiceProvider) -> ThreadEvent {
    ThreadEvent::VoiceSessionStarted {
        session_id,
        model: Some(provider.model().into()),
        transport: Some(provider.name().into()),
    }
}

/// INVARIANT: Hold one call open until it ends, and record what it did.
///
/// Returns the reason it ended, or `None` when the talker never answered at
/// all. That case writes NO events: a start with no call behind it would make
/// the pair count sessions that never happened.
///
/// Five of the arguments are the SEAMS this file is built on, and each is a
/// separate thing a call can be given: the talker, the caller, the doer, what
/// is waiting, and the answer check. Bundling them would hide which ones a
/// test is standing in for, which is the whole point of having them. No two
/// arguments share a type, so a swapped pair cannot compile.
#[allow(clippy::too_many_arguments)]
pub async fn run_call(
    bus: &EventBus,
    provider: &dyn VoiceProvider,
    transport: &mut dyn CallTransport,
    doer: &dyn TurnStarter,
    decisions: &dyn DecisionResolver,
    answer_check: Arc<dyn AnswerCheck>,
    opening: SessionOpening,
    subject: CallSubject,
) -> Option<VoiceSessionEndReason> {
    let audio = opening.audio;

    // INVARIANT: Subscribed before the talker can produce a word. Nothing the doer
    // emits can then land in the gap between opening a session and watching
    // for one.
    let (thread, replay) = LagReplay::subscribe(bus, ReplayScope::Thread(subject.thread_id), None);

    let mut session = match crate::engine::ports::voice::setup_stage(
        transport,
        "the voice service to confirm the call",
        provider.open(opening),
    )
    .await?
    {
        Ok(session) => session,
        Err(e) => {
            log_legacy!(
                "[Voice] {} could not open a session: {}",
                provider.name(),
                e
            );
            let _ = transport
                .send_frame(ServerFrame::Error {
                    message: "The voice service could not be reached. Try again in a moment."
                        .to_string(),
                })
                .await;
            return None;
        }
    };

    let Some(session_started) = emit(
        bus,
        subject.thread_id,
        session_started(subject.session_id, provider),
        EventMeta::with_actor(subject.actor.clone()),
    )
    .await
    else {
        let _ = transport
            .send_frame(ServerFrame::Error {
                message: STORE_FAILED.into(),
            })
            .await;
        session.close().await;
        return None;
    };
    let started = Instant::now();
    let disconnected = transport
        .send_frame(ServerFrame::SessionStarted {
            audio: audio.into(),
        })
        .await
        .is_err();
    if disconnected {
        log_legacy!("[Voice] The caller was gone before the call opened");
    }

    let mut call = Call {
        started,
        recovery: None,
        recovering: false,
        reply_number: 1,
        handed_over_in: None,
        protected_reply: None,
        bus: bus.clone(),
        provider,
        doer,
        decisions,
        answer_check,
        capture: AuxCapture::new(bus, subject.thread_id, ContextPurpose::Voice),
        subject: subject.clone(),
        thread,
        replay,
        talker_has_the_floor: false,
        interrupted: None,
        relaying: false,
        waiting_to_be_said: VecDeque::new(),
        spoken_result_ids: Vec::new(),
        result_being_spoken: None,
        spoken_so_far: SpokenTurn::default(),
        last_turn_transcript: String::new(),
        talker_answered_them: false,
        undelivered_words: None,
        refused_request: None,
        continuing: None,
        acknowledge_by: None,
        noted_this_turn: false,
        seen_on_this_call: HashSet::new(),
        seen_through: session_started.seq,
        capture_through: None,
        pending_delegation: None,
        ask_owed_by: None,
        pending_answer: None,
        evidence: None,
        onset: None,
        next_onset: None,
        spoken_deltas: 0,
        spoken_over_reply: None,
        hanging_up: false,
        delegated_this_turn: false,
        heard_so_far: Heard::default(),
        heard_through: HeardThrough::default(),
        taken_through: HeardThrough::default(),
        obligation: Obligation::NotOwed,
        told_the_caller: false,
        floor: Floor::Shut,
        audience: Audience::Undecided,
        mute_held_for: 0,
        committed: VecDeque::new(),
        held: VecDeque::new(),
    };
    let mut relay = Relay {
        talker: &mut *session,
        caller: transport,
        pending: VecDeque::new(),
        failure: None,
        closing: false,
        forwarded_audio: false,
        words_to_caller: 0,
        onset_awaits_audio: false,
    };
    let reason = if disconnected {
        VoiceSessionEndReason::Disconnected
    } else {
        Box::pin(call.drive(&mut relay)).await
    };
    relay.closing = true;
    log_legacy!(
        "[Voice] session={} elapsed_ms={} ended={:?}",
        subject.session_id,
        started.elapsed().as_millis(),
        reason
    );
    call.forget_the_hold(&mut relay).await;
    // INVARIANT: Closed FIRST, and that ordering is the whole of it. A provider with no
    // turn-end frame holds the caller's last sentence until the socket goes.
    // The flush below used to run while those words were still upstream.
    // `VoiceSession::close` hands them back.
    let mut held: Vec<_> = relay
        .pending
        .drain(..)
        .filter_map(|step| match step {
            Step::Talker(event) => Some(event),
            _ => None,
        })
        .collect();
    held.extend(relay.talker.close().await);
    call.take_what_was_still_held(&mut relay, held).await;
    // INVARIANT: Both flushes run for EVERY end reason. A hangup, a dropped socket and a
    // provider failure all leave the same two things unwritten: the caller's
    // unclosed partial, and a talker turn the provider never ended.
    //
    // **The reply first, and only here is the order a choice.** Everywhere
    // else a row goes down at its own turn end, so the clock decides. These
    // two go down at one moment, and a talker still holding the floor began
    // its reply before the partial that landed over it.
    //
    // A reply whose turn already ended was written then, and this writes
    // nothing.
    call.write_down_whatever_was_said(&mut relay).await;
    call.close_the_unfinished_partial(&mut relay).await;
    call.count_the_result_if_heard(&relay);
    if let Some(message) = relay.failure {
        let _ = transport
            .send_frame(ServerFrame::Error {
                message: message.into(),
            })
            .await;
    }

    if emit(
        bus,
        subject.thread_id,
        ThreadEvent::VoiceSessionEnded {
            session_id: subject.session_id,
            reason,
            duration_secs: started.elapsed().as_secs(),
            spoken_result_ids: Some(call.spoken_result_ids),
        },
        EventMeta::with_actor(subject.actor),
    )
    .await
    .is_none()
    {
        let _ = transport
            .send_frame(ServerFrame::Error {
                message: STORE_FAILED.into(),
            })
            .await;
    }
    let _ = transport
        .send_frame(ServerFrame::SessionEnded { reason })
        .await;
    Some(reason)
}

const STORE_FAILED: &str = "Could not save this conversation. Check Home before trying again.";

struct Relay<'a> {
    caller: &'a mut dyn CallTransport,
    talker: &'a mut dyn VoiceSession,
    pending: VecDeque<Step>,
    failure: Option<&'static str>,
    closing: bool,
    forwarded_audio: bool,
    words_to_caller: u64,
    onset_awaits_audio: bool,
}

impl Relay<'_> {
    async fn persist<T>(
        &mut self,
        audible: bool,
        write: impl Future<Output = Option<T>>,
    ) -> Option<T> {
        let result = self.during(audible, write).await;
        if result.is_none() {
            self.failure = Some(STORE_FAILED);
        }
        result
    }

    // INVARIANT: One ordered operation stays pinned until it finishes. Only PCM
    // can pass it, and never across a change of speaker or reply boundary.
    async fn during<T>(&mut self, audible: bool, work: impl Future<Output = T>) -> T {
        tokio::pin!(work);
        while !self.closing && self.failure.is_none() {
            if self.pending.len() >= 128 {
                self.failure = Some("The voice call fell behind. Try calling again.");
                break;
            }
            if self
                .pending
                .iter()
                .any(|s| matches!(s, Step::Ended(_) | Step::TalkerGone))
            {
                break;
            }
            let step = tokio::select! {
                biased;
                result = &mut work => return result,
                frame = self.caller.recv() => self.heard(frame),
                event = self.talker.next() => event.map_or(Step::TalkerGone, Step::Talker),
            };
            match step {
                Step::CallerAudio(pcm)
                    if !self.pending.iter().any(|s| {
                        matches!(
                            s,
                            Step::CutQuiet(_)
                                | Step::BargeIn(..)
                                | Step::PlaybackStopped(_, _)
                                | Step::CallerAudio(_)
                        )
                    }) =>
                {
                    if self.talker.push_audio(&pcm).await.is_err() {
                        self.failure = Some("The voice service stopped receiving audio.");
                    }
                }
                Step::Talker(VoiceEvent::Audio(pcm))
                    if audible
                        && self.pending.iter().all(|s| {
                            matches!(
                                s,
                                Step::Talker(
                                    VoiceEvent::TalkerTranscript { .. }
                                        | VoiceEvent::Preview { .. }
                                )
                            )
                        }) =>
                {
                    self.forwarded_audio = true;
                    if self.caller.send_audio(pcm).await.is_err() {
                        self.pending
                            .push_back(Step::Ended(VoiceSessionEndReason::Disconnected));
                    }
                }
                other => self.pending.push_back(other),
            }
        }
        work.await
    }
}

enum Step {
    CallerAudio(Vec<u8>),
    /// The flag says the device reported an onset directly before this cut,
    /// with no caller audio between them.
    BargeIn(Option<u64>, bool),
    PlaybackStopped(u64, u64),
    CutQuiet(u64),
    CaptureWindow(bool),
    RecoverCut,
    CallerStartedSpeaking(Option<u64>),
    Undecodable,
    Talker(VoiceEvent),
    TalkerGone,
    Thread(Box<Result<EmittedEvent, RecvError>>),
    AcknowledgeWork,
    NobodyAnsweredTheCaller,
    AnswerChecked(Option<AnswerVerdict>),
    AskNeverGotItsWords,
    Ended(VoiceSessionEndReason),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Interruption {
    Provider,
    DiscardFinal,
}

struct CutRecovery {
    reply: u64,
    after: Option<tokio::time::Instant>,
}

#[derive(Default)]
struct SpokenTurn {
    words: String,
    began: Option<Instant>,
    reply_event_id: Option<Uuid>,
}

impl SpokenTurn {
    fn push(&mut self, delta: &str) {
        if !delta.trim().is_empty() {
            self.began.get_or_insert_with(Instant::now);
            self.reply_event_id.get_or_insert_with(Uuid::new_v4);
        }
        self.words.push_str(delta);
    }
}

struct Call<'a> {
    started: Instant,
    recovery: Option<CutRecovery>,
    recovering: bool,
    reply_number: u64,
    handed_over_in: Option<u64>,
    /// INVARIANT: Neither this reply nor an engine relay answers the follow-up held behind it.
    protected_reply: Option<u64>,
    bus: EventBus,
    provider: &'a dyn VoiceProvider,
    doer: &'a dyn TurnStarter,
    decisions: &'a dyn DecisionResolver,
    answer_check: Arc<dyn AnswerCheck>,
    capture: AuxCapture,
    subject: CallSubject,
    thread: Receiver<EmittedEvent>,
    replay: LagReplay,
    /// INVARIANT: True while the talker owes the caller the rest of a sentence.
    ///
    /// Claimed by its WORDS, and by [`Call::say`] asking it for some. Never by
    /// its audio: a provider that streams audio between turns would take the
    /// floor once and hold it until the line closed. Released by the turn end
    /// alone, so a reply the caller is still hearing is never spoken over.
    talker_has_the_floor: bool,
    interrupted: Option<Interruption>,
    relaying: bool,
    waiting_to_be_said: VecDeque<(String, Option<Uuid>)>,
    spoken_result_ids: Vec<Uuid>,
    /// INVARIANT: A result asked aloud, with the count of worded talker frames
    /// the caller had received at the ask.
    ///
    /// It joins [`Self::spoken_result_ids`] only once the talker's words reached
    /// the caller after the ask. Audio proves nothing: a Live talker streams
    /// silence, and a frame can fail to send. The close-time notice covers a
    /// result never heard.
    result_being_spoken: Option<(Uuid, u64)>,
    spoken_so_far: SpokenTurn,
    /// INVARIANT: What the provider called the talker's last turn, for the one reply that
    /// streamed no deltas at all.
    ///
    /// The deltas are what the caller HEARD, so they are the row. This is the
    /// fallback for a provider that reports a finished turn without having
    /// streamed it, which would otherwise lose the reply outright.
    last_turn_transcript: String,
    talker_answered_them: bool,
    undelivered_words: Option<String>,
    /// Only a retry or wordless recovery can take this request. It cannot arm the watchdog or answer a card.
    refused_request: Option<RefusedRequest>,
    /// INVARIANT: The last ask the doer took.
    ///
    /// The rest of that ask's sentence is offered to its turn, and never put
    /// on [`Call::undelivered_words`], where a later ask would run it again.
    /// `None` when the last ask started nothing, and once its turn ended.
    continuing: Option<AskedTurn>,
    acknowledge_by: Option<tokio::time::Instant>,
    noted_this_turn: bool,
    seen_on_this_call: HashSet<Uuid>,
    /// INVARIANT: The newest thread event sequence this call has processed.
    ///
    /// A card above it opened after the caller began speaking, so their words
    /// can never answer it (ADR 0894). It starts at this call's own start event.
    seen_through: i64,
    capture_through: Option<i64>,
    /// INVARIANT: The talker's reason from a `delegate` call with no utterance to pair
    /// with yet.
    ///
    /// **Empty on a protocol whose ask composes no words.** The `Some` is what
    /// says an ask is held, so the string may be blank and the option may not.
    ///
    /// **Sticky on purpose, and it outlives the turn that made it.** The
    /// transcript and the tool call come from two models on one socket, so a
    /// short fast reply produces the call first. Cleared at the turn's end,
    /// this would drop the caller's real question into a row that starts
    /// nothing. That is the failure the whole tool exists to end.
    ///
    /// Sticky, and still not forever: see [`Call::ask_owed_by`]. Write it
    /// through [`Call::hold_the_ask`] and read it back through
    /// [`Call::take_the_ask`], so the two can never disagree.
    pending_delegation: Option<PendingDelegation>,
    /// INVARIANT: When a held ask gives up on the words it was made for.
    ///
    /// A tool call and a transcript come from two models on one socket, so an
    /// ask waiting for the transcript is ordinary. Waiting for one that is not
    /// coming is not: the caller was told it was on it, and nothing is running.
    /// A Live delegation frame carries no text at all, so this is the only
    /// thing standing between that caller and silence.
    ///
    /// [`CALLER_WAITED_LONG_ENOUGH`] again, because it answers the same
    /// question about the same person.
    ask_owed_by: Option<tokio::time::Instant>,
    pending_answer: Option<PendingAnswer>,
    evidence: Option<(String, Option<i64>)>,
    onset: Option<OnsetEvidence>,
    next_onset: Option<NextOnset>,
    /// How many caller deltas carried spoken words.
    spoken_deltas: u64,
    /// The reply the device last said the caller spoke over.
    spoken_over_reply: Option<u64>,
    /// INVARIANT: The talker called `hang_up`, and the goodbye is still being spoken.
    ///
    /// The call ends at that turn's end rather than on the tool call. So the
    /// caller hears the whole of it and the thread keeps the row. Cleared by a
    /// barge-in: a caller talking over the goodbye was not done.
    hanging_up: bool,
    delegated_this_turn: bool,
    /// INVARIANT: What the provider has heard of the caller SO FAR, before it says the
    /// turn finished.
    ///
    /// The caller's half of [`Self::spoken_so_far`], held for the same reason.
    /// A protocol with no turn-end frame reports the caller through these
    /// partials alone. A call that stops first has nothing else to write a row
    /// from. Superseded by the finished transcript, which covers the same
    /// stretch.
    heard_so_far: Heard,
    /// How many caller transcript events this loop has read.
    heard_through: HeardThrough,
    /// The count the last take named. Words the provider reports below it are gone.
    taken_through: HeardThrough,
    obligation: Obligation,
    told_the_caller: bool,
    floor: Floor,
    audience: Audience,
    mute_held_for: u8,
    committed: VecDeque<OnsetEvidence>,
    held: VecDeque<VoiceEvent>,
}

const HELD_AUDIO_BYTES: usize = 1024 * 1024;

fn held_audio_bytes(event: &VoiceEvent) -> usize {
    match event {
        VoiceEvent::Audio(pcm) => pcm.len(),
        _ => 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opener {
    CallerWords,
    Engine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Floor {
    Shut,
    Held,
    Open { turns_left: u8 },
}

impl Floor {
    fn is_open(self) -> bool {
        matches!(self, Floor::Open { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Audience {
    Undecided,
    Nobody,
    TheCaller,
}

fn the_sentence_is_unfinished(transcript: &str) -> bool {
    let words = transcript.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '}' | '»' | '”' | '’')
    });
    match words.chars().next_back() {
        None => false,
        Some(last) => !matches!(last, '.' | '!' | '?' | '…'),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AskedTurn {
    delegation: Uuid,
    turn: Uuid,
}

impl AskedTurn {
    fn new(delegation: Uuid) -> Self {
        AskedTurn {
            delegation,
            turn: delegation,
        }
    }

    fn follow(&mut self, event: &ThreadEvent, request_event_id: Option<Uuid>) {
        if let (
            ThreadEvent::PromptInjected {
                injected_message_id: Some(injected),
                ..
            },
            Some(turn),
        ) = (event, request_event_id)
        {
            if *injected == self.delegation {
                self.turn = turn;
            }
        }
    }

    fn ended_by(&self, request_event_id: Option<Uuid>) -> bool {
        request_event_id == Some(self.turn)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallerWords {
    OwnSentence,
    RestOfAsked(Option<Uuid>),
}

#[derive(Default)]
struct OnsetEvidence {
    cards: Vec<OpenDecision>,
    /// The spoken-word delta count when a device onset filled the empty slot.
    /// While it still matches, no words came after the onset.
    mark: Option<u64>,
    began_at_device: bool,
    device_onset_during_reply: Option<u64>,
    reopened_without_words: bool,
    predates_handoff: bool,
}

enum NextOnset {
    OverOlderWords(OnsetEvidence),
    AfterOlderWords(OnsetEvidence),
}

struct RefusedRequest {
    words: String,
    reason: String,
    state: RefusedState,
}

#[derive(PartialEq, Eq)]
enum RefusedState {
    Cut(u64),
    Recovering,
    Recovered,
    RetryOnly,
}

struct PendingDelegation {
    reason: String,
    earlier_words: Option<String>,
}

struct PendingAnswer {
    tool_call_id: String,
    choice_id: String,
}

impl Call<'_> {
    // INVARIANT: Voice reply diagnostics in docs/temporary-measures.md carry no caller or provider text.
    fn trace(&self, action: &'static str) {
        log_legacy!(
            "[Voice] session={} elapsed_ms={} reply={} action={} relay={} floor={:?}",
            self.subject.session_id,
            self.started.elapsed().as_millis(),
            self.reply_number,
            action,
            self.relaying,
            self.floor
        );
    }

    async fn drive(&mut self, session: &mut Relay<'_>) -> VoiceSessionEndReason {
        loop {
            let recover = self
                .recovery
                .as_ref()
                .filter(|cut| cut.reply + 1 == self.reply_number)
                .and_then(|cut| cut.after);
            let owed = self.obligation.deadline();
            let asked = self.ask_owed_by;
            if let Some(message) = session.failure.take() {
                let _ = session
                    .caller
                    .send_frame(ServerFrame::Error {
                        message: message.into(),
                    })
                    .await;
                return VoiceSessionEndReason::ProviderFailed;
            }
            let step = if let Some(step) = session.pending.pop_front() {
                // A card read now could include a replacement that arrived
                // after this buffered utterance. Do not grant it authority.
                if self.onset.is_none()
                    && (self.committed.is_empty()
                        || !matches!(step, Step::Talker(VoiceEvent::UserTurnEnded { .. })))
                    && matches!(
                        step,
                        Step::CallerStartedSpeaking(_)
                            | Step::Talker(
                                VoiceEvent::CallerStartedSpeaking
                                    | VoiceEvent::InputCommitted
                                    | VoiceEvent::UserTranscript { .. }
                                    | VoiceEvent::UserTurnEnded { .. }
                                    | VoiceEvent::LiveDelegationInput { .. }
                            )
                    )
                {
                    self.onset = Some(OnsetEvidence::default());
                    self.evidence = None;
                }
                step
            } else {
                let acknowledge = self.acknowledge_by.filter(|_| {
                    !session.talker.reply_in_flight() && !self.the_talker_is_mid_turn()
                });
                tokio::select! {
                    from_caller = session.caller.recv() => session.heard(from_caller),
                    from_talker = session.talker.next() => match from_talker {
                        Some(event) => Step::Talker(event),
                        None => Step::TalkerGone,
                    },
                    from_thread = self.thread.recv() => Step::Thread(Box::new(from_thread)),
                    _ = wait_until(recover) => Step::RecoverCut,
                    _ = wait_until(acknowledge) => Step::AcknowledgeWork,
                    _ = wait_until(owed) => Step::NobodyAnsweredTheCaller,
                    checked = the_answer_check_returns(&mut self.obligation) => {
                        Step::AnswerChecked(checked)
                    }
                    _ = wait_until(asked) => Step::AskNeverGotItsWords,
                }
            };

            let step = match step {
                Step::AcknowledgeWork => match self.thread.try_recv() {
                    Err(tokio::sync::broadcast::error::TryRecvError::Empty) => step,
                    Err(tokio::sync::broadcast::error::TryRecvError::Lagged(n)) => Step::Thread(
                        Box::new(Err(tokio::sync::broadcast::error::RecvError::Lagged(n))),
                    ),
                    Err(tokio::sync::broadcast::error::TryRecvError::Closed) => Step::Thread(
                        Box::new(Err(tokio::sync::broadcast::error::RecvError::Closed)),
                    ),
                    Ok(event) => Step::Thread(Box::new(Ok(event))),
                },
                _ => step,
            };
            match step {
                Step::CallerAudio(pcm) => {
                    if let Err(e) = session.talker.push_audio(&pcm).await {
                        log_legacy!("[Voice] The talker stopped taking audio: {}", e);
                        return provider_failed(session.caller).await;
                    }
                }
                Step::BargeIn(reply, follows_an_onset) => {
                    self.the_caller_cut_in(session, reply, follows_an_onset)
                        .await
                }
                Step::PlaybackStopped(reply, ms) => {
                    if session.talker.playback_stopped(reply, ms).await.is_err() {
                        return provider_failed(session.caller).await;
                    }
                }
                Step::CaptureWindow(active) => {
                    self.capture_through = active.then_some(self.seen_through);
                }
                Step::CutQuiet(reply) => {
                    if let Some(cut) = &mut self.recovery {
                        if cut.reply == reply && cut.after.is_none() {
                            cut.after =
                                Some(tokio::time::Instant::now() + CALLER_WAITED_LONG_ENOUGH);
                        }
                    }
                }
                Step::RecoverCut => {
                    let cut = self.recovery.take();
                    if !self.the_talker_is_mid_turn() && self.waiting_to_be_said.is_empty() {
                        self.trace("wordless_cut");
                        self.say(session, FINISH_THE_CUT_POINT.into()).await;
                        self.recovering = self.relaying;
                        if let (Some(cut), Some(request)) = (cut, &mut self.refused_request) {
                            if self.recovering && request.state == RefusedState::Cut(cut.reply) {
                                request.state = RefusedState::Recovering;
                                if let Some(onset) = &mut self.onset {
                                    onset.predates_handoff = true;
                                }
                            }
                        }
                    }
                }
                Step::CallerStartedSpeaking(over_reply) => {
                    self.acknowledge_by = None;
                    self.recovery = None;
                    if over_reply.is_some() {
                        self.spoken_over_reply = over_reply;
                    }
                    self.the_device_heard_them();
                    self.the_device_onset_takes_its_snapshot(session).await;
                }
                Step::Undecodable => {
                    let _ = session
                        .caller
                        .send_frame(ServerFrame::Error {
                            message: "That control was not one this call understands.".to_string(),
                        })
                        .await;
                }
                Step::Talker(event) => {
                    let a_turn_ended = matches!(event, VoiceEvent::TalkerTurnEnded { .. });
                    let mut next = self.hold(event);
                    while let Some(event) = next.take().or_else(|| self.released()) {
                        match Box::pin(self.forward(event, session)).await {
                            None => {}
                            Some(VoiceSessionEndReason::ProviderFailed) => {
                                return provider_failed(session.caller).await
                            }
                            Some(reason) => return reason,
                        }
                    }
                    // INVARIANT: A turn end the hold kept gave the floor back without a
                    // forwarded turn end, so what queued behind it goes now.
                    if a_turn_ended && self.floor == Floor::Held {
                        self.say_what_is_waiting(session).await;
                    }
                }
                Step::TalkerGone => {
                    log_legacy!(
                        "[Voice] {} ended the session on its side",
                        self.provider.name()
                    );
                    return provider_failed(session.caller).await;
                }
                Step::Thread(received) => {
                    let Some(frames) = session
                        .during(self.audible(), self.replay.read(*received, self.bus.pool()))
                        .await
                    else {
                        return VoiceSessionEndReason::EngineShutdown;
                    };
                    for emitted in frames {
                        self.on_thread_event(emitted, session).await;
                    }
                }
                Step::AcknowledgeWork => {
                    self.acknowledge_by = None;
                    if self.continuing.is_some()
                        && !self.the_talker_is_mid_turn()
                        && self.waiting_to_be_said.is_empty()
                        && self.committed.is_empty()
                    {
                        self.trace("silent_delegation");
                        self.say(session, "Briefly acknowledge that work has started. Speak only. Do not repeat the request or call tools.".into()).await;
                        self.recovering = self.relaying;
                    }
                }
                Step::NobodyAnsweredTheCaller => self.nobody_answered_the_caller(session).await,
                Step::AnswerChecked(verdict) => {
                    self.the_answer_check_returned(session, verdict).await
                }
                Step::AskNeverGotItsWords => self.the_ask_never_got_its_words(session).await,
                Step::Ended(reason) => {
                    self.trace("caller_closed");
                    return reason;
                }
            }
        }
    }

    /// INVARIANT: Send one talker event on to the caller, and write down what it means.
    ///
    /// `None` means carry on. `Some(reason)` ends the call, and WHICH reason
    /// matters: a send that fails means the caller is gone, not that the talker
    /// broke. Reporting a dropped phone as `provider_failed` puts the blame in
    /// the event log, where a trigger can match on it.
    async fn forward(
        &mut self,
        event: VoiceEvent,
        session: &mut Relay<'_>,
    ) -> Option<VoiceSessionEndReason> {
        let supersedes_acknowledgement = match &event {
            VoiceEvent::CallerStartedSpeaking | VoiceEvent::InputCommitted => true,
            VoiceEvent::TalkerTranscript { text, .. }
            | VoiceEvent::UserTranscript { text }
            | VoiceEvent::TalkerTurnEnded {
                transcript: text, ..
            } => !text.trim().is_empty(),
            _ => false,
        };
        if supersedes_acknowledgement {
            self.acknowledge_by = None;
        }
        let fresh_live_delegation = matches!(
            event,
            VoiceEvent::DelegationRequested {
                finalized_timed_caller_turn: true,
                ..
            }
        ) && self.interrupted == Some(Interruption::DiscardFinal)
            && self.onset.is_none()
            && self.evidence.is_some()
            && self.undelivered_words.is_some();
        let delegates_held_words = matches!(event, VoiceEvent::DelegationRequested { .. })
            && self.undelivered_words.is_some();
        let veto = self.recovering
            || (self.floor == Floor::Held && !delegates_held_words)
            || (!self.committed.is_empty() && self.evidence.is_none());
        let cut = self.interrupted.is_some() && !fresh_live_delegation;
        if veto || cut {
            match &event {
                VoiceEvent::DelegationRequested {
                    tool_call_id,
                    retry_cut_request,
                    reason,
                    ..
                } if cut && !veto => {
                    if self.evidence.is_none() {
                        if let Some(words) = self.undelivered_words.take() {
                            if *retry_cut_request != Some(true) {
                                self.refused_request = None;
                            }
                            let words = match self.refused_request.take() {
                                Some(earlier) => join_spoken(&earlier.words, &words),
                                None => words,
                            };
                            self.refused_request = Some(RefusedRequest {
                                words,
                                reason: reason.clone(),
                                state: RefusedState::Cut(self.reply_number),
                            });
                        }
                    }
                    let note = if retry_cut_request.is_some() {
                        CUT_BEFORE_IT_WENT_THROUGH
                    } else if self.refused_request.as_ref().is_some_and(|request| {
                        request.state == RefusedState::Cut(self.reply_number)
                    }) && self.recovery.is_some()
                    {
                        CUT_WITH_SAVED_REQUEST
                    } else {
                        CUT_WITHOUT_RETRY_ARGUMENT
                    };
                    self.acknowledge(session, tool_call_id, note).await;
                    return None;
                }
                VoiceEvent::DelegationRequested { tool_call_id, .. }
                | VoiceEvent::AnswerRequested { tool_call_id, .. }
                | VoiceEvent::HangupRequested { tool_call_id } => {
                    self.acknowledge(session, tool_call_id, NEVER_HEARD).await;
                    return None;
                }
                VoiceEvent::TalkerTurnEnded { .. } => {
                    self.recovering = false;
                    if let Some(request) = &mut self.refused_request {
                        if request.state == RefusedState::Recovering {
                            request.state = if self.interrupted.is_none() {
                                RefusedState::Recovered
                            } else {
                                RefusedState::RetryOnly
                            };
                        }
                    }
                }
                _ => {}
            }
        }
        let frame = match event {
            VoiceEvent::Usage { model, usage } => {
                self.record_usage(session, model.as_deref(), usage).await;
                return None;
            }
            // INVARIANT: Forwarded, and it claims NOTHING. A Live talker streams audio
            // whether or not it is speaking. A floor taken here is one held for
            // the whole call, with every doer answer queued behind it unheard.
            // The floor reads words, on the arm below.
            //
            // The narrow cost is on Realtime, which interleaves the two. A
            // response's first audio frame now leads its first worded delta,
            // by however long the provider takes to send one.
            //
            // Dropped outright once the caller has cut this reply off. See
            // [`Call::interrupted`].
            VoiceEvent::Audio(pcm) => {
                if self.interrupted.is_some() || !self.the_caller_hears_this() {
                    return None;
                }
                if !session.forwarded_audio {
                    self.trace("first_audio");
                    session.forwarded_audio = true;
                }
                return delivered(session.caller.send_audio(pcm).await);
            }
            // INVARIANT: Held as well as forwarded, exactly as the talker's deltas are.
            // A partial is not a sentence, so it gets no row of its own. It is
            // still the only account of the caller a turn-less protocol gives
            // before it closes. See [`Call::heard_so_far`].
            //
            // Concatenated raw, never space-joined: a delta carries its own
            // spacing, and one can split a word in two.
            VoiceEvent::UserTranscript { text } => {
                // INVARIANT: Read in its place, after the utterance so far, so a tag
                // split across deltas stays a tag and `] no` still adds words.
                // An open tail may yet close, so it only arms the bound. A closed
                // tag begins no utterance and takes no card snapshot.
                self.heard_through.0 += 1;
                let delta = self.heard_so_far.reader().read(&text);
                if delta.words > 0 {
                    self.require_explicit_retry();
                    self.spoken_deltas += 1;
                    self.open_the_floor(Opener::CallerWords);
                }
                if delta.words + delta.tail > 0 {
                    self.begin_partial(session, delta.words > 0).await;
                    self.caller_is_owed_an_answer();
                }
                self.heard_so_far.push_str(&text);
                if delta.words + delta.tail == 0 {
                    self.owed_words_may_be_gone();
                    self.a_lone_tag_ends_at_the_bound();
                }
                // INVARIANT: Words while the line is closing say they were not done, and
                // the client sends no barge-in for somebody who never stopped.
                // So this is the only signal that reaches a goodbye the talker
                // began over the top of them.
                if delta.words > 0 {
                    self.recovery = None;
                    self.the_caller_was_not_done();
                }
                ServerFrame::UserTranscript { text }
            }
            VoiceEvent::CallerStartedSpeaking => {
                self.the_device_heard_them();
                self.begin_utterance(session).await;
                return None;
            }
            VoiceEvent::CallerWordsStillHeld { fragments } => {
                self.the_provider_still_holds(session, fragments).await;
                return None;
            }
            VoiceEvent::Preview { text } => ServerFrame::UserTranscript { text },
            VoiceEvent::InputFailed => {
                self.require_explicit_retry();
                self.committed.pop_front();
                self.evidence = None;
                self.take_the_ask();
                self.settle_the_pending_answer(session).await;
                if self.floor == Floor::Held {
                    self.floor = Floor::Shut;
                }
                self.say(session, NOT_TRANSCRIBED.into()).await;
                return None;
            }
            VoiceEvent::InputCommitted => {
                self.begin_utterance(session).await;
                self.committed
                    .push_back(self.onset.take().unwrap_or_default());
                self.the_older_words_ended();
                return None;
            }
            VoiceEvent::UserTurnUnfinished { transcript } => {
                self.require_explicit_retry();
                self.evidence = None;
                self.take_the_ask();
                self.answer_is_no_longer_owed();
                self.acknowledge_by = None;
                self.recovery = None;
                self.heard_so_far.replace(transcript);
                return None;
            }
            VoiceEvent::LiveDelegationInput {
                transcript,
                has_later_words,
            } if self.interrupted.is_some() || self.recovering => {
                if has_later_words || has_spoken_words(&transcript) {
                    self.require_explicit_retry();
                }
                // Later buffered words or an onset during this reply may
                // belong to the interruption, even before transcription.
                if !has_later_words
                    && !self.onset.as_ref().is_some_and(|onset| {
                        onset.device_onset_during_reply == Some(self.reply_number)
                    })
                {
                    self.onset = None;
                }
                self.the_older_words_ended();
                self.evidence = None;
                self.heard_so_far.clear();
                if self.undelivered_words.is_none() {
                    self.answer_is_no_longer_owed();
                }
                if !has_spoken_words(&transcript) {
                    ServerFrame::UserTurnEnded { transcript }
                } else if !self
                    .write_a_spoken_row(session, transcript.clone(), None)
                    .await
                {
                    ServerFrame::Error {
                        message: STORE_FAILED.into(),
                    }
                } else {
                    if session.caller.send_frame(ServerFrame::Error {
                        message: "I couldn't tell where that request started. Please say the whole sentence again.".into(),
                    }).await.is_err() {
                        return Some(VoiceSessionEndReason::Disconnected);
                    }
                    ServerFrame::UserTurnEnded { transcript }
                }
            }
            VoiceEvent::UserTurnEnded { transcript }
            | VoiceEvent::LiveDelegationInput { transcript, .. } => {
                self.trace("caller_final");
                // Box the nested persistence and decision waits off the drive
                // future's stack. This path runs once per finalized turn.
                Box::pin(self.caller_finished(session, transcript, CallerWords::OwnSentence)).await
            }
            VoiceEvent::UserTurnContinued { transcript } => {
                let words = CallerWords::RestOfAsked(self.turn_to_continue());
                Box::pin(self.caller_finished(session, transcript, words)).await
            }
            VoiceEvent::TalkerTranscript { text, at_ms } => {
                // INVARIANT: **Both of these run for a turn nobody hears**, which is what
                // keeps the floor honest. The provider really is mid-turn, so
                // an answer handed over now has to queue behind it. Skipped,
                // `Call::say` would spend its relay flag on the turn it is
                // speaking over, and mute the answer that follows.
                //
                // Both read off its WORDS, and a BLANK delta carries none.
                // Audio the caller cannot hear is silence, and so is a stream
                // of empty deltas: both providers forward one exactly as it
                // arrives. Acting on those is how a mute talker would hold the
                // bound and the floor for a whole call.
                if !text.trim().is_empty() {
                    self.the_talker_said_a_word();
                    self.talker_has_the_floor = true;
                }
                if self.interrupted.is_some() || !self.the_caller_hears_this() {
                    return None;
                }
                if !text.trim().is_empty() {
                    self.recovery = None;
                    self.the_talker_answered(self.reply_number, self.relaying);
                }
                // INVARIANT: Held as well as forwarded. This is the only account of the
                // reply the call holds before the turn ends, and a call can end
                // first. See [`Call::spoken_so_far`].
                self.talker_said(&text, self.reply_number, self.relaying);
                ServerFrame::TalkerTranscript {
                    text,
                    at_ms,
                    reply_event_id: self.spoken_so_far.reply_event_id,
                }
            }
            VoiceEvent::DelegationRequested {
                tool_call_id,
                reason,
                retry_cut_request,
                ..
            } => {
                if retry_cut_request != Some(true) {
                    self.refused_request = None;
                }
                self.delegated(session, &tool_call_id, reason, fresh_live_delegation)
                    .await;
                return None;
            }
            VoiceEvent::AnswerRequested {
                tool_call_id,
                choice_id,
            } => {
                self.answer(session, tool_call_id, choice_id, false).await;
                return None;
            }
            VoiceEvent::HangupRequested { tool_call_id } => {
                self.acknowledge(session, &tool_call_id, HANGUP_TAKEN).await;
                self.answer_is_no_longer_owed();
                // INVARIANT: Held, NOT acted on. A tool call lands while the talker is
                // still speaking, which is what makes delegation free and what
                // would cut the goodbye off mid-word here. The turn's end is
                // where the line closes.
                self.hanging_up = true;
                return None;
            }
            // INVARIANT: **The talker's turn ended.** On a provider that states its own
            // turn ends this really is one, and on a Live call it is a hole in
            // the words. Either way the words so far are final, so they are
            // written down here and the row is dated by this moment.
            VoiceEvent::TalkerTurnEnded { transcript, usage } => {
                let heard = self.the_caller_hears_this();
                let holding = !heard
                    && self.floor.is_open()
                    && self.mute_held_for < TURNS_ONE_OPENER_BUYS
                    && the_sentence_is_unfinished(&transcript);
                self.mute_held_for = if holding { self.mute_held_for + 1 } else { 0 };
                self.trace(if heard {
                    "reply_end"
                } else if holding {
                    "held"
                } else {
                    "muted"
                });
                if self
                    .recovery
                    .as_ref()
                    .is_some_and(|cut| cut.reply != self.reply_number)
                {
                    self.recovery = None;
                }
                let ended_reply = self.reply_number;
                self.reply_number += 1;
                self.expire_onset_after_older_words();
                self.count_the_result_if_heard(session);
                session.forwarded_audio = false;
                let relaying = std::mem::take(&mut self.relaying);
                // After a local cut the provider may still report the unheard tail.
                if heard
                    && self.interrupted != Some(Interruption::DiscardFinal)
                    && !transcript.trim().is_empty()
                {
                    self.last_turn_transcript = transcript.clone();
                    self.record_that_the_talker_answered(ended_reply, relaying);
                }
                let overheard = heard
                    && !relaying
                    && self.interrupted.is_none()
                    && !transcript.trim().is_empty();
                let row = self.take_reply();
                if heard && !transcript.trim().is_empty() {
                    self.the_talker_spent_a_turn();
                }
                self.audience = if holding {
                    Audience::Nobody
                } else {
                    Audience::Undecided
                };
                // INVARIANT: The reply is over, so its cut is spent with it. Cleared here
                // rather than with the row, because a cut that wrote no row
                // would otherwise mark the next reply.
                self.interrupted = None;
                // INVARIANT: **The caller's held words are NOT spent here.** A pause is
                // not a move of the conversation, on either side. The talker
                // routinely asks for the doer a beat after one: it says "Okay.",
                // draws breath, and asks. Taking the words here left that ask
                // with nothing to pair with, so the doer never ran and the
                // caller was told it had. See
                // `docs/plans/2026-09-16-a-pause-spends-nothing.md`.
                //
                // `pending_delegation` is left alone for the same reason: a
                // transcript still in flight belongs to it.
                if transcript.trim().is_empty() {
                    log_legacy!("[Voice] A talker turn ended with nothing said");
                } else if heard {
                    // INVARIANT: The caller was answered, so nothing is owed. Said again
                    // here as well as on the first delta, because a transcript
                    // that lands late re-arms the bound after the reply.
                    //
                    // Not for a turn nobody heard. They are still owed, and
                    // the bound is what sends them to the doer instead.
                    self.the_talker_answered(ended_reply, relaying);
                }
                self.delegated_this_turn = false;
                self.talker_has_the_floor = false;
                let disconnected = delivered(
                    session
                        .caller
                        .send_frame(ServerFrame::TalkerTurnEnded {
                            split_after_ms: self.provider.inferred_turn_idle_ms(),
                        })
                        .await,
                );
                // INVARIANT: Recorded HERE, where the number arrives, and never with the
                // row. A cut reply's row went down at the caller's own turn
                // end, before this report existed. Read at the row alone, what
                // the turn cost went nowhere. Audio has no chars, so the
                // estimate is zero and the turn's own report is the only real
                // number.
                //
                // Recorded for a turn nobody heard as well. We were billed for
                // it whoever it reached.
                self.record_usage(session, None, usage).await;
                if overheard {
                    session
                        .during(
                            self.audible(),
                            self.doer.overheard(self.subject.thread_id, &transcript),
                        )
                        .await;
                }
                self.save_reply(session, row).await;
                if self.hanging_up {
                    return Some(VoiceSessionEndReason::AgentHangup);
                }
                if disconnected.is_none() {
                    self.handover_after_recovery(session).await;
                    self.say_what_is_waiting(session).await;
                }
                return disconnected;
            }
            VoiceEvent::Interrupted => {
                self.trace("provider_cut");
                self.interrupted.get_or_insert(Interruption::Provider);
                self.the_caller_was_not_done();
                ServerFrame::Interrupted
            }
            VoiceEvent::Failed { .. } => {
                self.trace("provider_failure");
                return Some(VoiceSessionEndReason::ProviderFailed);
            }
        };
        let words =
            matches!(&frame, ServerFrame::TalkerTranscript { text, .. } if !text.trim().is_empty());
        let ended = delivered(session.caller.send_frame(frame).await);
        if words && ended.is_none() {
            session.words_to_caller += 1;
        }
        ended
    }

    async fn the_caller_cut_in(
        &mut self,
        session: &mut Relay<'_>,
        reply: Option<u64>,
        follows_an_onset: bool,
    ) {
        self.trace("device_cut_requested");
        if reply.is_some_and(|number| number != self.reply_number)
            || !(self.talker_has_the_floor || session.forwarded_audio)
            || self.interrupted.is_some()
        {
            return;
        }
        self.interrupted = Some(Interruption::DiscardFinal);
        self.evidence = None;
        if let Some(onset) = self.onset.as_mut().filter(|_| follows_an_onset) {
            onset.device_onset_during_reply = Some(self.reply_number);
        }
        self.the_caller_was_not_done();
        // INVARIANT: An open tail is not words yet, so ` [sigh` still earns the
        // wordless-cut recovery (ADR 0893).
        if !self.recovering && self.heard_so_far.words() == 0 {
            self.recovery = Some(CutRecovery {
                reply: self.reply_number,
                after: None,
            });
        }
        self.trace("cancel");
        if let Err(e) = session.talker.cancel(self.reply_number).await {
            log_legacy!("[Voice] Could not interrupt the talker: {}", e);
        }
    }

    fn the_caller_was_not_done(&mut self) {
        if self.hanging_up {
            log_legacy!("[Voice] The caller cut in over the goodbye, so the call stays up");
            self.hanging_up = false;
        }
    }

    async fn on_thread_event(&mut self, emitted: EmittedEvent, session: &mut Relay<'_>) {
        let BusEvent::Thread {
            thread_id,
            event,
            meta,
        } = &emitted.typed
        else {
            return;
        };
        if *thread_id != self.subject.thread_id {
            return;
        }
        self.seen_on_this_call.insert(emitted.event_id);
        if let Some(seq) = emitted.seq {
            self.seen_through = self.seen_through.max(seq);
        }
        if let (
            ThreadEvent::PromptInjected {
                injected_message_id: Some(injected),
                ..
            },
            Some(turn),
        ) = (event, meta.request_event_id)
        {
            if self.seen_on_this_call.contains(injected) {
                self.seen_on_this_call.insert(turn);
            }
        }
        let begun_on_this_call = meta
            .request_event_id
            .is_some_and(|turn| self.seen_on_this_call.contains(&turn));
        if let Some(asked) = self.continuing.as_mut() {
            asked.follow(event, meta.request_event_id);
        }
        if begun_on_this_call
            && matches!(
                event,
                ThreadEvent::ResponseGenerated { .. }
                    | ThreadEvent::ResponseFailed { .. }
                    | ThreadEvent::ResponseAborted { .. }
                    | ThreadEvent::ResponseCanceled { .. }
            )
        {
            self.noted_this_turn = false;
            self.acknowledge_by = None;
            if self
                .continuing
                .is_some_and(|asked| asked.ended_by(meta.request_event_id))
            {
                self.continuing = None;
            }
        }
        match event {
            ThreadEvent::UserQuestionAsked { .. }
            | ThreadEvent::CommandPermissionRequested { .. }
            | ThreadEvent::McpPermissionRequested { .. }
            | ThreadEvent::CodingAgentPermissionRequest { .. }
            | ThreadEvent::ToolCalled { .. }
                if !begun_on_this_call => {}
            ThreadEvent::ToolCalled { name, .. } if name == tool_names::ASK_USER_QUESTION => {}
            ThreadEvent::ToolCalled { .. } if self.noted_this_turn => {}
            ThreadEvent::ToolCalled { name, .. } => {
                self.noted_this_turn = true;
                let note = format!("{} Using {}.", WORKING_NOTE_TAG, name);
                self.append(session, &note).await;
            }
            ThreadEvent::UserQuestionAsked {
                tool_use_id,
                question,
                options,
                multi_select,
                permission_request,
                ..
            } => {
                let open = match permission_request {
                    Some(request) => OpenDecision::permission_request(
                        tool_use_id,
                        question,
                        options,
                        request.into(),
                    ),
                    None => OpenDecision::question(tool_use_id, question, options, *multi_select),
                };
                self.ask(session, open).await;
            }
            ThreadEvent::CommandPermissionRequested { .. }
            | ThreadEvent::McpPermissionRequested { .. }
            | ThreadEvent::CodingAgentPermissionRequest { .. } => {
                let sequence = emitted.seq.unwrap_or_default();
                if let Some(card) = LegacyCard::from_event(*thread_id, sequence, event) {
                    self.ask(session, OpenDecision::tool_permission(&card))
                        .await;
                }
            }
            ThreadEvent::CommandPermissionResolved { unsaved_scope, .. }
            | ThreadEvent::McpPermissionResolved { unsaved_scope, .. }
            | ThreadEvent::CodingAgentPermissionResolved { unsaved_scope, .. }
                if unsaved_scope.is_some() =>
            {
                let settled = format!("{DECISION_SETTLED} {UNSAVED_GRANT_NOTE}");
                self.append(session, &settled).await;
            }
            ThreadEvent::UserQuestionAnswered { .. }
            | ThreadEvent::CommandPermissionResolved { .. }
            | ThreadEvent::McpPermissionResolved { .. }
            | ThreadEvent::CodingAgentPermissionResolved { .. } => {
                self.append(session, DECISION_SETTLED).await;
            }
            ThreadEvent::ResponseGenerated { text, .. }
                if !text.trim().is_empty() && !begun_on_this_call =>
            {
                self.append(session, &answer_to_keep(text.trim())).await;
            }
            ThreadEvent::ResponseGenerated { text, .. } if !text.trim().is_empty() => {
                let answer = answer_to_say(text.trim());
                self.say_with_result(session, answer, Some(emitted.event_id))
                    .await;
            }
            ThreadEvent::ResponseFailed { .. } | ThreadEvent::ResponseAborted { .. }
                if !begun_on_this_call =>
            {
                self.append(session, UNFINISHED_EARLIER).await;
            }
            ThreadEvent::ResponseFailed { .. } | ThreadEvent::ResponseAborted { .. } => {
                self.say(session, UNFINISHED.to_string()).await;
            }
            ThreadEvent::ResponseCanceled { cause, .. }
                if !cause.is_redirect() && !begun_on_this_call =>
            {
                self.append(session, UNFINISHED_EARLIER).await;
            }
            ThreadEvent::ResponseCanceled { cause, .. } if !cause.is_redirect() => {
                self.say(session, UNFINISHED.to_string()).await;
            }
            _ => {}
        }
    }

    /// INVARIANT: The talker asked for the doer.
    ///
    /// **Never a new turn while this thread's doer is parked.** The doer is
    /// blocked inside the very card that is waiting, so there is no turn to
    /// start. What happens instead depends on the talker and on the card, and
    /// [`Call::settle_or_refuse`] decides.
    ///
    /// Read-then-act, like `doer_for` on the typed path: a card landing between
    /// the read and the pairing is not caught. Closing that would mean holding
    /// a lock across the wake, and the loser is one superseded card rather than
    /// a wrong action.
    ///
    /// **One ask per talker turn, and the rest are acknowledged only.** A model
    /// that calls a tool twice in one response is asking about one utterance,
    /// and both extra shapes are bugs.
    /// Live can prove a new utterance before the cut reply ends.
    ///
    /// A duplicate arriving BEFORE the transcript would overwrite the reason.
    /// One arriving after the first has already paired would outlive the turn
    /// as a stale ask. It would then wake the doer on the NEXT utterance,
    /// which the talker may be handling alone.
    async fn delegated(
        &mut self,
        session: &mut Relay<'_>,
        tool_call_id: &str,
        reason: String,
        fresh_after_cut: bool,
    ) {
        let Ok(open) = session
            .during(self.audible(), self.decisions.open(self.subject.thread_id))
            .await
        else {
            self.undelivered_words = None;
            self.owed_words_may_be_gone();
            self.acknowledge(session, tool_call_id, super::decision::UNKNOWN)
                .await;
            self.say(session, super::decision::UNKNOWN.into()).await;
            return;
        };
        if let Some(parked) = open.into_iter().find(|card| card.kind.parks_the_doer()) {
            if self.floor == Floor::Held {
                self.acknowledge(session, tool_call_id, NEVER_HEARD).await;
                return;
            }
            self.settle_or_refuse(session, tool_call_id, parked).await;
            return;
        }
        self.acknowledge(session, tool_call_id, DELEGATION_TAKEN)
            .await;
        if self.delegated_this_turn && !fresh_after_cut {
            self.trace("duplicate_ask");
            return;
        }
        if self.continuing.is_some() && self.no_new_input() && self.refused_request.is_none() {
            self.trace("duplicate_ask_while_running");
            return;
        }
        // INVARIANT: Disarmed only where the ask was TAKEN, matching [`Call::answer`]. An
        // ignored duplicate starts nothing, so nobody is answering the caller
        // and the bound is still theirs. Disarming above this line left their
        // second question with no ask and no net under it.
        self.answer_is_no_longer_owed();
        self.trace("delegate");
        self.delegated_this_turn = true;
        let earlier_words = self.refused_request.take().map(|request| request.words);
        self.hold_the_ask(PendingDelegation {
            reason,
            earlier_words,
        });
        self.settle_the_delegation(session).await;
    }

    async fn settle_or_refuse(
        &mut self,
        session: &mut Relay<'_>,
        tool_call_id: &str,
        parked: OpenDecision,
    ) {
        let holds_the_answer_tool = self.provider.holds_the_answer_tool();
        let their_words = (!holds_the_answer_tool)
            .then(|| parked.their_words_choice())
            .flatten();
        let Some(choice) = their_words else {
            let note = if holds_the_answer_tool {
                DELEGATION_PARKED
            } else {
                DELEGATION_PARKED_ON_SCREEN
            };
            self.trace("parked");
            self.acknowledge(session, tool_call_id, note).await;
            return;
        };
        self.trace("answer_attempt");
        // INVARIANT: Everything an answer needs comes with this call. A transcript still
        // in flight is held and settled on the utterance it was made for. The
        // words are spent, so no later ask runs on them.
        //
        // A held one acknowledges NOTHING yet, deliberately: see the
        // `NeedsTheirWords` arm. The tool call is answered when it settles, or
        // dropped with a note on the retry that still had no words.
        self.answer(session, tool_call_id.to_string(), choice.to_string(), false)
            .await;
    }

    fn no_new_input(&self) -> bool {
        self.undelivered_words.is_none()
            && self.heard_so_far.words() == 0
            && self.committed.is_empty()
            && self
                .onset
                .as_ref()
                .is_none_or(|onset| onset.predates_handoff)
            && self.next_onset.is_none()
    }

    fn require_explicit_retry(&mut self) {
        if let Some(request) = &mut self.refused_request {
            request.state = RefusedState::RetryOnly;
        }
    }

    async fn handover_after_recovery(&mut self, session: &mut Relay<'_>) {
        if self.hanging_up || !self.no_new_input() {
            return;
        }
        if let Some(request) = self
            .refused_request
            .take_if(|r| r.state == RefusedState::Recovered)
        {
            self.undelivered_words = Some(request.words);
            self.hold_the_ask(PendingDelegation {
                reason: request.reason,
                earlier_words: None,
            });
            self.settle_the_delegation(session).await;
        }
    }

    fn hold_the_ask(&mut self, ask: PendingDelegation) {
        self.pending_delegation = Some(ask);
        self.ask_owed_by = Some(tokio::time::Instant::now() + CALLER_WAITED_LONG_ENOUGH);
    }

    fn take_the_ask(&mut self) -> Option<PendingDelegation> {
        self.ask_owed_by = None;
        self.pending_delegation.take()
    }

    /// INVARIANT: Give up on an ask whose words never came, and say so out loud.
    ///
    /// Left held, it waits for a transcript that is not coming, and the caller
    /// waits with it. Worse, it survives to claim a LATER sentence, which then
    /// runs under a reason taken from the one that never arrived.
    ///
    /// Said rather than appended, because nothing else reaches this caller.
    /// They were told it was on it, and a caller left in silence is the one
    /// outcome a call may not have.
    async fn the_ask_never_got_its_words(&mut self, session: &mut Relay<'_>) {
        let Some(_) = self.take_the_ask() else {
            return;
        };
        self.trace("ask_timeout");
        self.say(session, ASK_NEVER_GOT_ITS_WORDS.to_string()).await;
    }

    async fn answer(
        &mut self,
        session: &mut Relay<'_>,
        tool_call_id: String,
        choice_id: String,
        retry: bool,
    ) {
        let (spoken, sequence) = self.evidence.take().unwrap_or_else(|| {
            let in_flight = match self.onset.as_ref().map(|onset| onset.cards.as_slice()) {
                Some([card]) => Some(card.sequence),
                _ => None,
            };
            (String::new(), in_flight)
        });
        let outcome = session
            .during(
                self.audible(),
                self.decisions.resolve(
                    self.subject.thread_id,
                    &choice_id,
                    &spoken,
                    sequence,
                    self.subject.actor.clone(),
                ),
            )
            .await;
        if matches!(
            outcome,
            Resolution::Settled | Resolution::SettledWithTheirWords
        ) {
            self.answer_is_no_longer_owed();
        }
        match outcome {
            Resolution::Settled | Resolution::SettledWithTheirWords => {
                self.undelivered_words = None;
                self.refused_request = None;
                // INVARIANT: An ask still waiting for those same words is now waiting for
                // nothing. Left sticky it pairs with a LATER utterance. That
                // wakes the doer on words asking for something else, under a
                // reason taken from the sentence just spent.
                //
                // Its "Taken." went out when it was made, and a tool call is
                // answered once. So the correction is appended instead, which
                // is what lets the talker tell the caller.
                if let Some(stale) = self.take_the_ask() {
                    log_legacy!("[Voice] The answer spent the words an ask was waiting for");
                    let note = match stale.reason.trim() {
                        "" => ASK_LOST_ITS_WORDS.to_string(),
                        why => format!("{}\n\n{}", ASK_LOST_ITS_WORDS, why),
                    };
                    self.append(session, &note).await;
                }
                self.acknowledge(session, &tool_call_id, ANSWER_TAKEN).await;
            }
            Resolution::NeedsTheirWords if !retry => {
                let held = PendingAnswer {
                    tool_call_id,
                    choice_id,
                };
                if let Some(displaced) = self.pending_answer.replace(held) {
                    self.acknowledge(session, &displaced.tool_call_id, NEVER_HEARD)
                        .await;
                }
            }
            // INVARIANT: A retry that STILL has no words. Held again it would sit until
            // some later, unrelated sentence settled the card with it, and a
            // card cannot be unsettled. Dropped and said so instead.
            Resolution::NeedsTheirWords => {
                self.acknowledge(session, &tool_call_id, NEVER_HEARD).await;
            }
            Resolution::Refused(why) => self.acknowledge(session, &tool_call_id, &why).await,
        }
    }

    /// INVARIANT: Settle a held answer against the next thing the caller said.
    ///
    /// **Once, whatever that turn carried.** The held call is bounded to the
    /// utterance following it, which is the one the talker was answering for.
    /// Anything later is a different sentence, and settling a card with it is
    /// not something the caller can undo.
    async fn settle_the_pending_answer(&mut self, session: &mut Relay<'_>) {
        let Some(held) = self.pending_answer.take() else {
            return;
        };
        self.answer(session, held.tool_call_id, held.choice_id, true)
            .await;
    }

    /// INVARIANT: Tell the talker one of its tool calls landed.
    ///
    /// Owed for every tool and every outcome. An unresolved call leaves a
    /// dangling item in the talker's history, and it reads that as work it
    /// never heard back about.
    async fn acknowledge(&self, session: &mut Relay<'_>, tool_call_id: &str, note: &str) {
        if let Err(e) = session.talker.resolve_tool_call(tool_call_id, note).await {
            log_legacy!(
                "[Voice] The talker would not take the acknowledgement: {}",
                e
            );
        }
    }

    async fn ask(&mut self, session: &mut Relay<'_>, decision: OpenDecision) {
        let framing = decision_to_ask(&decision, self.provider.holds_the_answer_tool());
        self.say(session, framing).await;
    }

    /// Returns `None` when there was nothing to hand over.
    async fn settle_the_delegation(&mut self, session: &mut Relay<'_>) -> Option<Handover> {
        if self.undelivered_words.is_none() || self.pending_delegation.is_none() {
            return None;
        }
        let blocked = match session
            .during(self.audible(), self.decisions.open(self.subject.thread_id))
            .await
        {
            Err(_) => {
                // INVARIANT: The retry prompt replaces the held words, even after the notice is spent.
                self.undelivered_words = None;
                Some((super::decision::UNKNOWN, Handover::NotTaken))
            }
            Ok(open) if open.iter().any(|card| card.kind.parks_the_doer()) => {
                Some((DELEGATION_PARKED, Handover::Parked))
            }
            Ok(_) => None,
        };
        if let Some((note, outcome)) = blocked {
            self.take_the_ask();
            self.say(session, note.into()).await;
            return Some(outcome);
        }
        self.evidence = None;
        let transcript = self.undelivered_words.take().unwrap_or_default();
        let PendingDelegation {
            reason,
            earlier_words,
        } = self.take_the_ask()?;
        let transcript = match earlier_words {
            Some(earlier) => join_spoken(&earlier, &transcript),
            None => transcript,
        };
        self.heard_so_far.clear();
        self.answer_is_no_longer_owed();

        // INVARIANT: The wake first, so the doer's history already carries the reason by
        // the time the turn reading that history starts.
        let delegation = session
            .during(
                self.audible(),
                emit(
                    &self.bus,
                    self.subject.thread_id,
                    ThreadEvent::WorkDelegated {
                        session_id: self.subject.session_id,
                        reason,
                    },
                    EventMeta::NONE.authored_by(AgentParticipant::Guest {
                        label: TALKER_LABEL.to_string(),
                    }),
                ),
            )
            .await
            .map(|r| r.event_id);
        let Some(delegation) = delegation else {
            log_legacy!("[Voice] The delegation was not recorded, so no turn was started");
            self.continuing = None;
            self.undelivered_words = Some(transcript);
            self.say(session, NOT_TAKEN.to_string()).await;
            return Some(Handover::NotTaken);
        };
        // INVARIANT: Seen here as well as on the subscription, so the pickup naming it
        // promotes its turn whichever reaches the call first.
        self.seen_on_this_call.insert(delegation);
        let taken = session
            .during(
                self.audible(),
                self.doer.wake(
                    self.subject.thread_id,
                    delegation,
                    &transcript,
                    self.subject.actor.clone(),
                ),
            )
            .await;
        self.continuing = taken.then(|| AskedTurn::new(delegation));
        self.acknowledge_by = (taken && !self.talker_answered_them)
            .then(|| tokio::time::Instant::now() + Duration::from_millis(600));
        if !taken {
            self.undelivered_words = Some(transcript);
            self.say(session, NOT_TAKEN.to_string()).await;
            return Some(Handover::NotTaken);
        }
        if self.floor == Floor::Held {
            if let Some(onset) = &mut self.onset {
                onset.predates_handoff = true;
            }
        }
        self.handed_over_in = Some(self.reply_number);
        Some(Handover::Taken)
    }

    fn turn_to_continue(&self) -> Option<Uuid> {
        self.continuing
            .filter(|_| self.pending_delegation.is_none())
            .map(|asked| asked.turn)
    }

    async fn begin_partial(&mut self, session: &mut Relay<'_>, spoken: bool) {
        if self.onset.is_none() {
            // INVARIANT: A tag cannot claim the snapshot left by a final.
            if !spoken && matches!(self.next_onset, Some(NextOnset::AfterOlderWords(_))) {
                return;
            }
            self.onset = self.next_onset.take().map(|next| match next {
                NextOnset::OverOlderWords(onset) | NextOnset::AfterOlderWords(onset) => onset,
            });
        }
        self.begin_utterance(session).await;
        if spoken {
            self.next_onset = None;
        }
    }

    fn the_older_words_ended(&mut self) {
        self.next_onset = self.next_onset.take().map(|next| match next {
            NextOnset::OverOlderWords(onset) | NextOnset::AfterOlderWords(onset) => {
                NextOnset::AfterOlderWords(onset)
            }
        });
    }

    fn expire_onset_after_older_words(&mut self) {
        if matches!(self.next_onset, Some(NextOnset::AfterOlderWords(_))) {
            self.next_onset = None;
        }
    }

    async fn begin_utterance(&mut self, session: &mut Relay<'_>) {
        if self.onset.is_none() {
            self.evidence = None;
            self.onset = Some(self.onset_snapshot(session).await);
        }
    }

    /// The cards open now, as a fresh onset's evidence.
    async fn onset_snapshot(&self, session: &mut Relay<'_>) -> OnsetEvidence {
        let seen_at_onset = self.capture_through.unwrap_or(self.seen_through);
        let mut cards = session
            .during(self.audible(), self.decisions.open(self.subject.thread_id))
            .await
            .unwrap_or_else(|e| {
                log_legacy!("[Voice] Could not verify cards at speech onset: {e}");
                Vec::new()
            });
        cards.retain(|card| card.sequence <= seen_at_onset);
        OnsetEvidence {
            cards,
            ..OnsetEvidence::default()
        }
    }

    /// INVARIANT: A device onset fills an empty slot, or snapshots the next utterance.
    ///
    /// A slot still marked with the current count holds this same utterance.
    /// A repeat onset marks whichever slot it joined.
    async fn the_device_onset_takes_its_snapshot(&mut self, session: &mut Relay<'_>) {
        self.expire_onset_after_older_words();
        let during_reply =
            (self.talker_has_the_floor || self.interrupted.is_some()).then_some(self.reply_number);
        let words_came_since = self
            .onset
            .as_ref()
            .map(|onset| onset.mark != Some(self.spoken_deltas));
        let fresh = match words_came_since {
            None => {
                self.next_onset = None;
                self.begin_utterance(session).await;
                true
            }
            Some(true) if self.next_onset.is_none() => {
                self.next_onset = Some(NextOnset::OverOlderWords(
                    self.onset_snapshot(session).await,
                ));
                true
            }
            Some(_) => false,
        };
        // INVARIANT: Words after `next_onset` would have cleared it, so its
        // repeat is always wordless. The older slot asks the utterance so far.
        let (slot, quiet_since) = if words_came_since == Some(true) {
            let pending = match self.next_onset.as_mut() {
                Some(NextOnset::OverOlderWords(onset)) => Some(onset),
                _ => None,
            };
            (pending, true)
        } else {
            let quiet = !has_spoken_words(self.heard_so_far.current());
            (self.onset.as_mut(), quiet)
        };
        let Some(joined) = slot else {
            return;
        };
        if fresh {
            joined.mark = Some(self.spoken_deltas);
        } else {
            joined.reopened_without_words |= joined.began_at_device && quiet_since;
        }
        joined.began_at_device = true;
        if during_reply.is_some() {
            joined.device_onset_during_reply = during_reply;
        }
    }

    /// INVARIANT: A dismissal promotes a pending onset only while its older words are still open.
    fn the_utterance_was_dismissed(&mut self) {
        let newer = self
            .onset
            .take()
            .filter(|onset| onset.mark == Some(self.spoken_deltas));
        self.onset = match self.next_onset.take() {
            Some(NextOnset::OverOlderWords(onset)) => Some(onset),
            _ => newer,
        };
    }

    async fn caller_finished(
        &mut self,
        session: &mut Relay<'_>,
        transcript: String,
        words: CallerWords,
    ) -> ServerFrame {
        let spoken = has_spoken_words(&transcript);
        if spoken {
            self.require_explicit_retry();
            if self.talker_answered_them && self.undelivered_words.is_some() {
                self.refused_request = None;
            }
            self.open_the_floor(Opener::CallerWords);
        }
        let onset = if let Some(onset) = self.committed.pop_front() {
            // A committed item owns one reply. Its tool calls cannot spend an earlier item.
            if spoken {
                self.undelivered_words = None;
                self.take_the_ask();
            }
            onset
        } else {
            self.begin_utterance(session).await;
            self.onset.take().unwrap_or_default()
        };
        self.the_older_words_ended();
        if !spoken {
            if self.floor == Floor::Held {
                self.floor = Floor::Shut;
            }
            self.evidence = None;
            self.take_the_ask();
            // INVARIANT: A provider with manual replies reserved one for a
            // non-empty turn. Reject it, or every later reply queues behind
            // it. A blank turn reserved nothing, and the slot may be the next.
            if words == CallerWords::OwnSentence && !transcript.is_empty() {
                if let Err(e) = session.talker.finish_caller_reply(false) {
                    log_legacy!("[Voice] Could not drop the reply to a wordless turn: {e}");
                    session.failure = Some("The voice service stopped accepting replies.");
                }
            }
        }
        if spoken {
            self.acknowledge_by = None;
            self.recovery = None;

            // INVARIANT: The talker answered whatever came before, so those words are its
            // business rather than the doer's. Left on the pile, a later ask
            // would run on a question already answered plus the new one.
            //
            // The rest of an asked sentence is not the caller's next one, so
            // it spends nothing. That holds with no turn to offer it to: an ask
            // the doer refused put the sentence's start back on the pile.
            if words == CallerWords::OwnSentence && std::mem::take(&mut self.talker_answered_them) {
                self.undelivered_words = None;
            }
            if self.interrupted.is_some() {
                self.write_down_the_reply(session).await;
                self.interrupted = Some(Interruption::DiscardFinal);
            }
            let card = match onset.cards.as_slice() {
                [card] if words == CallerWords::OwnSentence => Some(card),
                _ => None,
            };
            let needs_repeat = onset.reopened_without_words
                && words == CallerWords::OwnSentence
                && session
                    .during(self.audible(), self.decisions.open(self.subject.thread_id))
                    .await
                    .is_ok_and(|open| {
                        matches!(open.as_slice(), [current]
                            if Some(current.sequence) != card.map(|prior| prior.sequence)
                            && current.names_option(&transcript))
                    });
            let permission = card
                .filter(|_| !needs_repeat)
                .filter(|c| {
                    !matches!(
                        c.kind,
                        DecisionKind::Question
                            | DecisionKind::PermissionRequest {
                                words_answer: false,
                                ..
                            }
                    )
                })
                .map(|c| c.sequence);
            if !self
                .write_a_spoken_row(session, transcript.clone(), permission)
                .await
            {
                self.evidence = None;
                self.take_the_ask();
                self.heard_so_far.clear();
                return ServerFrame::Error {
                    message: STORE_FAILED.into(),
                };
            }
            if words == CallerWords::OwnSentence {
                if let Err(e) = session.talker.finish_caller_reply(!needs_repeat) {
                    log_legacy!("[Voice] Could not request the caller's reply: {e}");
                    session.failure = Some("The voice service stopped accepting replies.");
                }
            }
            if needs_repeat {
                self.evidence = None;
                self.undelivered_words = None;
                self.take_the_ask();
                self.answer_is_no_longer_owed();
                self.heard_so_far.clear();
                if let Some(held) = self.pending_answer.take() {
                    self.acknowledge(session, &held.tool_call_id, NEVER_HEARD)
                        .await;
                }
                self.say(session, "Tell the caller nothing was selected. Ask them to say the option again or choose it on screen. Speak only and do not call tools.".into()).await;
                return ServerFrame::UserTurnEnded { transcript };
            }
            if words == CallerWords::OwnSentence {
                self.evidence = Some((transcript.clone(), card.map(|c| c.sequence)));
            }
            match words {
                // INVARIANT: Offered after the row, so a turn not running yet reads them
                // from history. Not piled and not owed: that turn answers them.
                CallerWords::RestOfAsked(Some(asked_turn)) => {
                    self.answer_is_no_longer_owed();
                    session
                        .during(
                            self.audible(),
                            self.doer
                                .continued(self.subject.thread_id, asked_turn, &transcript),
                        )
                        .await;
                }
                CallerWords::RestOfAsked(None) | CallerWords::OwnSentence => {
                    self.caller_said_more(&transcript);
                    self.caller_is_owed_an_answer();
                }
            }
        }
        self.heard_so_far.clear();
        self.owed_words_may_be_gone();
        // INVARIANT: The answer first: it is the one thing that can SPEND the transcript.
        // A delegation pairing with words already sent as an answer would run
        // that answer as a turn of its own.
        //
        // Outside the guard above, so a wordless turn settles a held answer
        // too. It settles it by giving up, which is the point: an answer held
        // past the utterance it was made for would eventually settle a card
        // with a sentence about something else.
        self.settle_the_pending_answer(session).await;
        self.settle_the_delegation(session).await;
        if !spoken {
            self.handover_after_recovery(session).await;
        }
        ServerFrame::UserTurnEnded { transcript }
    }

    async fn close_the_unfinished_partial(&mut self, session: &mut Relay<'_>) {
        let partial = self.heard_so_far.take();
        if !has_spoken_words(&partial) {
            return;
        }
        self.onset = None;
        self.the_older_words_ended();
        self.evidence = None;
        if std::mem::take(&mut self.talker_answered_them) {
            self.undelivered_words = None;
        }
        self.write_a_spoken_row(session, partial.clone(), None)
            .await;
        self.caller_said_more(&partial);
    }

    async fn write_a_spoken_row(
        &mut self,
        session: &mut Relay<'_>,
        transcript: String,
        permission_sequence: Option<i64>,
    ) -> bool {
        if transcript.trim().is_empty() {
            return false;
        }
        session
            .persist(
                self.audible(),
                emit(
                    &self.bus,
                    self.subject.thread_id,
                    ThreadEvent::SpokenMessageReceived {
                        permission_sequence,
                        session_id: self.subject.session_id,
                        text: transcript,
                    },
                    EventMeta::with_actor(self.subject.actor.clone()),
                ),
            )
            .await
            .is_some()
    }

    /// INVARIANT: The one definition of the words a handover would take.
    ///
    /// Reads without taking. Words the talker already answered give way to
    /// the caller's next spoken words, and a lone tag leaves them in place.
    fn what_the_caller_would_hand_over(&self) -> String {
        let pile = self.undelivered_words.as_deref().unwrap_or_default();
        if !has_spoken_words(self.heard_so_far.as_str()) {
            return pile.to_string();
        }
        let pile = if self.talker_answered_them { "" } else { pile };
        join_spoken(pile, self.heard_so_far.as_str())
    }

    /// INVARIANT: The words the watchdog owes an answer to, never answered ones.
    ///
    /// Whenever these hold spoken characters, they equal the handover above.
    /// So a closer that turns ` [sigh` into a tag after an answer owes nothing,
    /// and the answered question is not checked again.
    fn what_nobody_answered(&self) -> String {
        if self.talker_answered_them && !has_spoken_words(self.heard_so_far.as_str()) {
            return String::new();
        }
        self.what_the_caller_would_hand_over()
    }

    async fn everything_the_caller_said(&mut self, session: &mut Relay<'_>) -> String {
        let said = self.what_the_caller_would_hand_over();
        self.close_the_unfinished_partial(session).await;
        self.undelivered_words = None;
        said
    }

    fn caller_said_more(&mut self, text: &str) {
        let said = self.undelivered_words.take().unwrap_or_default();
        let joined = join_spoken(&said, text);
        if !joined.is_empty() {
            self.undelivered_words = Some(joined);
        }
    }

    fn reply_can_answer(&self, reply: u64, relaying: bool) -> bool {
        match self.protected_reply {
            Some(protected) => !relaying && reply != protected,
            None => true,
        }
    }

    fn talker_said(&mut self, delta: &str, reply: u64, relaying: bool) {
        self.spoken_so_far.push(delta);
        if !delta.trim().is_empty() {
            self.record_that_the_talker_answered(reply, relaying);
        }
    }

    fn record_that_the_talker_answered(&mut self, reply: u64, relaying: bool) {
        if self.reply_can_answer(reply, relaying) {
            self.talker_answered_them = true;
        }
    }

    fn open_the_floor(&mut self, opener: Opener) {
        if !self.floor.is_open() || opener != Opener::CallerWords {
            self.trace(match opener {
                Opener::CallerWords => "caller_words",
                Opener::Engine => "engine_open",
            });
        }
        self.floor = Floor::Open {
            turns_left: TURNS_ONE_OPENER_BUYS,
        };
    }

    /// INVARIANT: An onset over the reply the device plays holds no output.
    ///
    /// The device is the authority on what it plays. While that reply runs,
    /// the talker is audibly mid-turn, whatever its words say so far.
    fn the_device_heard_them(&mut self) {
        if let Some(onset) = &mut self.onset {
            onset.predates_handoff = false;
        }
        let over_this_reply = self.spoken_over_reply == Some(self.reply_number);
        if !over_this_reply && !self.the_talker_is_mid_turn() && !self.obligation.is_owed() {
            self.trace("device_hold");
            self.floor = Floor::Held;
        }
    }

    fn held_has_reply(&self) -> bool {
        self.held
            .iter()
            .rev()
            .take_while(|event| !matches!(event, VoiceEvent::TalkerTurnEnded { .. }))
            .any(|event| match event {
                VoiceEvent::Audio(_) => true,
                VoiceEvent::TalkerTranscript { text, .. } => !text.trim().is_empty(),
                _ => false,
            })
    }

    fn hold(&mut self, event: VoiceEvent) -> Option<VoiceEvent> {
        if self.floor != Floor::Held {
            return Some(event);
        }
        let ends_the_hold = match &event {
            VoiceEvent::Audio(pcm) => {
                if !self.held_has_reply() && pcm_is_silent(pcm) {
                    return None;
                }
                let bytes: usize = self.held.iter().map(held_audio_bytes).sum();
                bytes + pcm.len() > HELD_AUDIO_BYTES
            }
            VoiceEvent::TalkerTranscript { text, .. } => {
                if !text.trim().is_empty() {
                    self.talker_has_the_floor = true;
                }
                false
            }
            VoiceEvent::TalkerTurnEnded { transcript, .. } => {
                self.talker_has_the_floor = false;
                let turns_held = self
                    .held
                    .iter()
                    .filter(|held| matches!(held, VoiceEvent::TalkerTurnEnded { .. }))
                    .count();
                !the_sentence_is_unfinished(transcript)
                    || turns_held + 1 >= usize::from(TURNS_ONE_OPENER_BUYS)
            }
            _ => return Some(event),
        };
        self.held.push_back(event);
        if ends_the_hold {
            self.trace("hold_expired");
            self.floor = Floor::Shut;
        }
        None
    }

    fn released(&mut self) -> Option<VoiceEvent> {
        if self.floor == Floor::Held {
            return None;
        }
        self.held.pop_front()
    }

    async fn record_usage(
        &self,
        session: &mut Relay<'_>,
        model: Option<&str>,
        mut usage: ApiUsage,
    ) {
        if usage == ApiUsage::default() {
            return;
        }
        usage.voice_session_id = Some(self.subject.session_id);
        let write = self.capture.record_usage_detailed(
            model.unwrap_or_else(|| self.provider.model()),
            0,
            Some(usage),
            CallDetail {
                provider: self.provider.billing_provider().map(Into::into),
                ..Default::default()
            },
        );
        if !session.during(self.audible(), write).await {
            session.failure =
                Some("The call could not save its usage. The cost may be incomplete.");
        }
    }

    async fn forget_the_hold(&mut self, session: &mut Relay<'_>) {
        if self.held.is_empty() {
            return;
        }
        self.talker_has_the_floor = false;
        for event in std::mem::take(&mut self.held) {
            if let VoiceEvent::TalkerTurnEnded { usage, .. } = event {
                if !session.closing {
                    self.reply_number += 1;
                    let _ = session
                        .caller
                        .send_frame(ServerFrame::TalkerTurnEnded {
                            split_after_ms: None,
                        })
                        .await;
                }
                self.record_usage(session, None, usage).await;
            }
        }
        log_legacy!("[Voice] Nobody spoke over it, so the talker's held output went unheard");
    }

    fn the_talker_spent_a_turn(&mut self) {
        let Floor::Open { turns_left } = self.floor else {
            return;
        };
        self.floor = match turns_left.saturating_sub(1) {
            0 => {
                log_legacy!(
                    "[Voice] The talker has had {} turns on one opener, so it is \
                     not heard again until the caller speaks",
                    TURNS_ONE_OPENER_BUYS
                );
                Floor::Shut
            }
            left => Floor::Open { turns_left: left },
        };
    }

    fn audible(&self) -> bool {
        self.interrupted.is_none() && self.the_caller_hears_this() && self.held.is_empty()
    }

    fn the_caller_hears_this(&self) -> bool {
        match self.audience {
            Audience::Nobody => false,
            Audience::TheCaller => true,
            Audience::Undecided => self.floor.is_open(),
        }
    }

    /// INVARIANT: Settle who this turn is for, on the first word of it.
    ///
    /// One-shot per turn: the turn end is what makes it undecided again. So a
    /// caller speaking mid-turn opens the floor for the NEXT turn, never for
    /// the rest of the one they spoke over.
    fn the_talker_said_a_word(&mut self) {
        if self.audience == Audience::Undecided {
            self.audience = if self.floor.is_open() {
                Audience::TheCaller
            } else {
                Audience::Nobody
            };
        }
    }

    fn caller_is_owed_an_answer(&mut self) {
        self.obligation =
            Obligation::OwedBy(tokio::time::Instant::now() + CALLER_WAITED_LONG_ENOUGH);
    }

    fn answer_is_no_longer_owed(&mut self) {
        self.obligation = Obligation::NotOwed;
        self.protected_reply = None;
    }

    /// INVARIANT: An answer ends what the caller was owed, never a lone tag's bound.
    ///
    /// Live can keep a tag that came mid-reply after the reply ends. Only the
    /// bound clears that copy. So an answer keeps a running bound, and a tag
    /// left alone once the answer lands gets one.
    fn the_talker_answered(&mut self, reply: u64, relaying: bool) {
        if self.reply_can_answer(reply, relaying)
            && !matches!(self.obligation, Obligation::LoneTagEndsBy(_))
        {
            self.answer_is_no_longer_owed();
            self.a_lone_tag_ends_at_the_bound();
        }
    }

    /// INVARIANT: Words that owe nothing after a closer or a wordless final end the obligation.
    ///
    /// A lone tag left held keeps the same deadline as its own bound.
    fn owed_words_may_be_gone(&mut self) {
        let Obligation::OwedBy(at) = self.obligation else {
            return;
        };
        if has_spoken_words(&self.what_nobody_answered()) {
            return;
        }
        self.protected_reply = None;
        self.obligation = if self.heard_so_far.as_str().trim().is_empty() {
            Obligation::NotOwed
        } else {
            Obligation::LoneTagEndsBy(at)
        };
    }

    /// INVARIANT: A lone tag ends at the bound, like a split one.
    ///
    /// Nothing else ends it while the talker stays silent, and the provider's
    /// copy would glue it to the caller's next words. Spoken words held or
    /// piled keep their own fate, so a dismissed `hmm` is never judged again.
    fn a_lone_tag_ends_at_the_bound(&mut self) {
        if matches!(self.obligation, Obligation::NotOwed)
            && !self.heard_so_far.as_str().trim().is_empty()
            && !has_spoken_words(&self.what_nobody_answered())
        {
            self.obligation =
                Obligation::LoneTagEndsBy(tokio::time::Instant::now() + CALLER_WAITED_LONG_ENOUGH);
        }
    }

    /// INVARIANT: Words with no spoken characters owe nothing, and their partial ends.
    ///
    /// The held request stays, so a delegation the talker announced still gets
    /// it. The wordless partial goes from both copies, the call's and the
    /// provider's. Either copy left behind glues the caller's next words to a tag.
    /// Its card snapshot goes too, so a card opened since is answerable.
    async fn wordless_words_owe_nothing(&mut self, session: &mut Relay<'_>) {
        self.answer_is_no_longer_owed();
        self.the_utterance_was_dismissed();
        self.heard_so_far.clear();
        self.the_provider_drops_what_was_read(session).await;
    }

    /// INVARIANT: A take names what the loop has read, and nothing queued behind it.
    async fn the_provider_drops_what_was_read(&mut self, session: &mut Relay<'_>) {
        self.taken_through = self.heard_through;
        session
            .talker
            .caller_words_were_taken(self.heard_through)
            .await;
    }

    /// INVARIANT: After a final, the loop holds exactly what the provider holds.
    ///
    /// Fragments a take already covered stay gone. The rest are read as one
    /// utterance: words arm the answer bound, and a lone tag arms its own.
    async fn the_provider_still_holds(
        &mut self,
        session: &mut Relay<'_>,
        fragments: Vec<HeldFragment>,
    ) {
        let text: String = fragments
            .into_iter()
            .filter(|piece| piece.number >= self.taken_through.0)
            .map(|piece| piece.text)
            .collect();
        let delta = TagReader::default().read(&text);
        if delta.words > 0 && self.handed_over_in == Some(self.reply_number) {
            self.protected_reply = Some(self.reply_number);
            self.talker_answered_them = false;
        }
        self.heard_so_far.replace(text);
        if delta.words + delta.tail > 0 {
            self.begin_partial(session, delta.words > 0).await;
            self.caller_is_owed_an_answer();
        } else {
            self.a_lone_tag_ends_at_the_bound();
        }
    }

    /// INVARIANT: The bound ran out. Ask whether the words need an answer, and wait.
    ///
    /// Starting a check writes no row, takes no words and tells the provider
    /// nothing. A lone tag's bound judges nothing, whatever else is held.
    async fn nobody_answered_the_caller(&mut self, session: &mut Relay<'_>) {
        let words = self.what_nobody_answered();
        if matches!(self.obligation, Obligation::LoneTagEndsBy(_)) || !has_spoken_words(&words) {
            self.wordless_words_owe_nothing(session).await;
            return;
        }
        let gives_up_at = tokio::time::Instant::now() + ANSWER_CHECK_WAIT;
        self.check_whether_they_need_an_answer(words, gives_up_at);
    }

    fn check_whether_they_need_an_answer(
        &mut self,
        words: String,
        gives_up_at: tokio::time::Instant,
    ) {
        self.trace("answer_check");
        let (verdict_tx, verdict) = tokio::sync::oneshot::channel();
        let check = self.answer_check.clone();
        let thread_id = self.subject.thread_id;
        let judged = words.clone();
        // INVARIANT: Never aborted, so a verdict the loop stopped waiting for
        // still records its cost. A dropped receiver only means it moved on.
        tokio::spawn(async move {
            let _ = verdict_tx.send(check.judge(thread_id, &judged).await);
        });
        self.obligation = Obligation::Checking(AnswerCheckRun {
            words,
            verdict,
            gives_up_at,
        });
    }

    /// INVARIANT: Act on a verdict only for the words it judged.
    ///
    /// The words are read again first. Words that lost their spoken characters
    /// owe nothing. A verdict on words that changed gets a fresh check on the
    /// first deadline, and a timeout hands over at once. The wait never restarts.
    async fn the_answer_check_returned(
        &mut self,
        session: &mut Relay<'_>,
        verdict: Option<AnswerVerdict>,
    ) {
        let Obligation::Checking(run) = &self.obligation else {
            return;
        };
        let words = self.what_nobody_answered();
        if !has_spoken_words(&words) {
            self.wordless_words_owe_nothing(session).await;
            return;
        }
        if verdict.is_some() && words != run.words {
            let gives_up_at = run.gives_up_at;
            self.check_whether_they_need_an_answer(words, gives_up_at);
            return;
        }
        match verdict {
            Some(AnswerVerdict::NothingToAnswer) => {
                self.answer_is_no_longer_owed();
                self.trace("watchdog_no_answer");
                // INVARIANT: The words stay held, but this utterance is over. The
                // next words take a fresh card snapshot, as after a closed partial,
                // and no tag it left open swallows them.
                self.the_utterance_was_dismissed();
                self.evidence = None;
                self.heard_so_far.utterance_ended();
            }
            Some(AnswerVerdict::NeedsAnAnswer) => {
                self.hand_over_what_nobody_answered(session).await
            }
            None => {
                self.trace("answer_check_timeout");
                self.hand_over_what_nobody_answered(session).await
            }
        }
    }

    async fn hand_over_what_nobody_answered(&mut self, session: &mut Relay<'_>) {
        self.answer_is_no_longer_owed();
        let said = self.everything_the_caller_said(session).await;
        if !has_spoken_words(&said) {
            return;
        }
        // INVARIANT: Taken above the seam, so the provider must stop holding its own copy.
        // A turn-less one accumulates until something asks, and would hand the
        // same sentence over again at its next boundary or at close. That is
        // one breath and two rows, which is the whole defect.
        self.the_provider_drops_what_was_read(session).await;
        // INVARIANT: Refused for the same reason `delegated` refuses: the doer is blocked
        // inside the very card that is waiting, so there is no turn to start.
        // The caller is still told, because they are still owed an answer.
        //
        // Never settles the card, whatever the talker holds. Nobody answered,
        // so nothing judged those words a move, and a card is not settled by a
        // sentence the talker did not hand over.
        let held_back = match session
            .during(self.audible(), self.decisions.open(self.subject.thread_id))
            .await
        {
            Ok(open) if open.iter().any(|card| card.kind.parks_the_doer()) => {
                Some(("watchdog_parked", Handover::Parked))
            }
            Err(_) => Some(("watchdog_unreadable", Handover::NotTaken)),
            Ok(_) => None,
        };
        self.undelivered_words = Some(said);
        let outcome = match held_back {
            Some((trace, outcome)) => {
                self.trace(trace);
                outcome
            }
            None => {
                self.trace("watchdog_delegate");
                // INVARIANT: Never over a sticky ask. The talker's own reason outlives the turn
                // that made it, exactly so a transcript still in flight can pair with
                // it. Clobbering it here would spend the caller's words under the wrong
                // reason and leave that ask to claim a later, unrelated sentence.
                if self.pending_delegation.is_none() {
                    self.refused_request = None;
                    self.hold_the_ask(PendingDelegation {
                        reason: NOBODY_ANSWERED.to_string(),
                        earlier_words: None,
                    });
                }
                self.settle_the_delegation(session)
                    .await
                    .unwrap_or(Handover::NotTaken)
            }
        };
        // INVARIANT: A NotTaken notice asks for the words again, so none stay to send twice.
        // They already have a row. With the call's one notice spent, they stay held.
        if outcome == Handover::NotTaken && !self.told_the_caller {
            self.undelivered_words = None;
        }
        self.tell_the_caller(session.caller, outcome).await;
    }

    /// INVARIANT: At most one not-answering notice per call, whatever its outcome.
    async fn tell_the_caller(&mut self, transport: &mut dyn CallTransport, outcome: Handover) {
        if self.told_the_caller {
            return;
        }
        self.told_the_caller = true;
        let _ = transport
            .send_frame(ServerFrame::Error {
                message: outcome.notice().to_string(),
            })
            .await;
    }

    async fn take_what_was_still_held(&mut self, session: &mut Relay<'_>, held: Vec<VoiceEvent>) {
        for event in held {
            match event {
                // INVARIANT: Teardown applies the live path's spoken test. A tag
                // alone writes no row and starts no work.
                VoiceEvent::UserTurnEnded { transcript }
                | VoiceEvent::UserTurnUnfinished { transcript }
                | VoiceEvent::LiveDelegationInput { transcript, .. }
                | VoiceEvent::UserTurnContinued { transcript }
                    if !has_spoken_words(&transcript) =>
                {
                    self.heard_so_far.clear();
                }
                VoiceEvent::UserTurnEnded { transcript }
                | VoiceEvent::UserTurnUnfinished { transcript } => {
                    self.write_a_spoken_row(session, transcript.clone(), None)
                        .await;
                    self.caller_said_more(&transcript);
                    self.heard_so_far.clear();
                }
                VoiceEvent::LiveDelegationInput { transcript, .. } => {
                    self.write_a_spoken_row(session, transcript, None).await;
                    self.heard_so_far.clear();
                }
                VoiceEvent::UserTurnContinued { transcript } => {
                    self.write_a_spoken_row(session, transcript.clone(), None)
                        .await;
                    match self.turn_to_continue() {
                        Some(asked_turn) => {
                            session
                                .during(
                                    self.audible(),
                                    self.doer.continued(
                                        self.subject.thread_id,
                                        asked_turn,
                                        &transcript,
                                    ),
                                )
                                .await
                        }
                        None => self.caller_said_more(&transcript),
                    }
                    self.heard_so_far.clear();
                }
                VoiceEvent::Usage { model, usage } => {
                    self.record_usage(session, model.as_deref(), usage).await
                }
                VoiceEvent::UserTranscript { text } => self.heard_so_far.push_str(&text),
                VoiceEvent::TalkerTranscript { text, .. } if self.interrupted.is_none() => {
                    self.talker_said(&text, self.reply_number, self.relaying)
                }
                // INVARIANT: Kept as the FALLBACK, never folded into the deltas. Those
                // already carry this turn, so replacing them here would drop
                // what the caller actually heard. A reply already written is
                // read for nothing: the drained end covers the whole of it,
                // tail included, and the caller stopped listening part-way.
                VoiceEvent::TalkerTurnEnded { transcript, usage } => {
                    // INVARIANT: The spend is recorded wherever the turn end arrives, and
                    // this is the other place it can: a socket that closed over
                    // a running response hands it back here.
                    self.record_usage(session, None, usage).await;
                    if !transcript.trim().is_empty()
                        && self.interrupted != Some(Interruption::DiscardFinal)
                    {
                        self.last_turn_transcript = transcript;
                    }
                }
                _ => {}
            }
        }
    }

    async fn write_down_whatever_was_said(&mut self, session: &mut Relay<'_>) {
        if self.talker_has_the_floor {
            self.interrupted.get_or_insert(Interruption::Provider);
        }
        self.write_down_the_reply(session).await;
    }

    async fn say(&mut self, session: &mut Relay<'_>, note: String) {
        self.say_with_result(session, note, None).await;
    }

    async fn say_with_result(
        &mut self,
        session: &mut Relay<'_>,
        note: String,
        result: Option<Uuid>,
    ) {
        if self.the_talker_is_mid_turn() || session.talker.reply_in_flight() {
            self.trace("engine_queued");
            self.waiting_to_be_said.push_back((note, result));
            return;
        }
        self.acknowledge_by = None;
        self.recovery = None;
        self.forget_the_hold(session).await;
        if session.talker.reply_in_flight() {
            self.waiting_to_be_said.push_front((note, result));
            return;
        }
        // INVARIANT: Nothing to write down here. Both sides record at their own turn
        // ends, and the floor check above means no talker turn is in flight.
        //
        // Claimed BEFORE the request, not when the first audio arrives. A
        // second answer landing in that window would otherwise be spoken over
        // the one already on its way.
        self.talker_has_the_floor = true;
        self.relaying = true;
        self.trace("engine_requested");
        if let Err(e) = session.talker.speak(&note).await {
            log_legacy!("[Voice] The talker would not take the answer: {}", e);
            self.talker_has_the_floor = false;
            self.relaying = false;
            return;
        }
        self.count_the_result_if_heard(session);
        self.result_being_spoken = result.map(|id| (id, session.words_to_caller));
        self.open_the_floor(Opener::Engine);
        // INVARIANT: A run the engine handed over is a new one, whatever the talker was
        // half way through saying to nobody. Left held, the mute would eat the
        // one answer we asked for.
        self.audience = Audience::Undecided;
        self.mute_held_for = 0;
    }

    fn count_the_result_if_heard(&mut self, session: &Relay<'_>) {
        if let Some((id, words_at_ask)) = self.result_being_spoken.take() {
            if session.words_to_caller > words_at_ask {
                self.spoken_result_ids.push(id);
            }
        }
    }

    async fn say_what_is_waiting(&mut self, session: &mut Relay<'_>) {
        if self.the_talker_is_mid_turn() || session.talker.reply_in_flight() {
            return;
        }
        if let Some((note, result)) = self.waiting_to_be_said.pop_front() {
            self.say_with_result(session, note, result).await;
        }
    }

    /// INVARIANT: Whether the talker is mid-turn, so an answer must wait.
    ///
    /// Output still draining from a decided hold counts: the provider's turn
    /// behind it is in flight, and forgetting it would drop what the caller
    /// is about to hear.
    fn the_talker_is_mid_turn(&self) -> bool {
        self.talker_has_the_floor || (self.floor != Floor::Held && !self.held.is_empty())
    }

    async fn append(&mut self, session: &mut Relay<'_>, note: &str) {
        if let Err(e) = session.talker.append_context(note).await {
            log_legacy!("[Voice] The talker would not take a note: {}", e);
        }
    }

    async fn write_down_the_reply(&mut self, session: &mut Relay<'_>) {
        let row = self.take_reply();
        self.save_reply(session, row).await;
    }

    fn take_reply(&mut self) -> Option<(ThreadEvent, Option<Uuid>)> {
        // INVARIANT: The turn is accounted for now, however it ended. Forgotten here,
        // so nothing downstream writes the same words a second time.
        let SpokenTurn {
            words: streamed,
            began,
            reply_event_id,
        } = std::mem::take(&mut self.spoken_so_far);
        let reported = std::mem::take(&mut self.last_turn_transcript);
        if !self.the_caller_hears_this() {
            return None;
        }
        let (transcript, spoken_secs_before) = if streamed.trim().is_empty() {
            (reported, None)
        } else {
            (
                streamed.trim().to_string(),
                began.map(|at| at.elapsed().as_secs_f64()),
            )
        };
        if transcript.trim().is_empty() {
            return None;
        }
        Some((
            ThreadEvent::SpokenReplyGenerated {
                session_id: self.subject.session_id,
                text: transcript,
                interrupted: self.interrupted.is_some(),
                spoken_secs_before,
            },
            reply_event_id,
        ))
    }

    async fn save_reply(&self, session: &mut Relay<'_>, row: Option<(ThreadEvent, Option<Uuid>)>) {
        let Some((row, event_id)) = row else { return };
        session
            .persist(
                self.audible(),
                emit(
                    &self.bus,
                    self.subject.thread_id,
                    row,
                    EventMeta {
                        event_id,
                        ..EventMeta::NONE
                    }
                    .authored_by(AgentParticipant::Guest {
                        label: TALKER_LABEL.to_string(),
                    }),
                ),
            )
            .await;
    }
}

impl Relay<'_> {
    /// Every caller frame enters here, in the order the device sent it.
    fn heard(&mut self, frame: CallerFrame) -> Step {
        match frame {
            CallerFrame::Audio(pcm) => {
                self.onset_awaits_audio = false;
                Step::CallerAudio(pcm)
            }
            CallerFrame::Control(ClientControl::PlaybackStopped { reply, played_ms }) => {
                Step::PlaybackStopped(reply, played_ms)
            }
            CallerFrame::Control(ClientControl::CaptureWindow { active }) => {
                Step::CaptureWindow(active)
            }
            CallerFrame::Control(ClientControl::CutQuiet { reply }) => Step::CutQuiet(reply),
            CallerFrame::Control(ClientControl::BargeIn { reply }) => {
                Step::BargeIn(reply, self.onset_awaits_audio)
            }
            CallerFrame::Control(ClientControl::CallerStartedSpeaking { over_reply }) => {
                self.onset_awaits_audio = true;
                Step::CallerStartedSpeaking(over_reply)
            }
            CallerFrame::Control(ClientControl::HangUp) => {
                Step::Ended(VoiceSessionEndReason::Hangup)
            }
            CallerFrame::Undecodable => Step::Undecodable,
            CallerFrame::Closed => Step::Ended(VoiceSessionEndReason::Disconnected),
        }
    }
}

fn delivered(sent: Result<(), BoxError>) -> Option<VoiceSessionEndReason> {
    match sent {
        Ok(()) => None,
        Err(e) => {
            log_legacy!("[Voice] The caller stopped receiving: {}", e);
            Some(VoiceSessionEndReason::Disconnected)
        }
    }
}

async fn provider_failed(transport: &mut dyn CallTransport) -> VoiceSessionEndReason {
    let _ = transport
        .send_frame(ServerFrame::Error {
            message: "The voice service stopped responding.".to_string(),
        })
        .await;
    VoiceSessionEndReason::ProviderFailed
}

async fn emit(
    bus: &EventBus,
    thread_id: Uuid,
    event: ThreadEvent,
    meta: EventMeta,
) -> Option<EmitResult> {
    let ctx = format!("[Voice] {}", event.event_type());
    match bus
        .emit(BusEvent::Thread {
            thread_id,
            event,
            meta,
        })
        .await
    {
        Ok(result) => result,
        Err(e) => {
            log_legacy!("[EventBus] {} emit failed: {}", ctx, e);
            None
        }
    }
}

pub(super) async fn talker_instructions(
    pool: &sqlx::PgPool,
    language: Option<&super::SpokenLanguage>,
) -> String {
    let literacy = crate::core::technical_literacy::read(pool).await;
    let default_language = crate::core::prefs::LANGUAGE.stored(pool).await;
    super::instructions_for(language, default_language.as_deref(), literacy)
}

pub async fn opening_for(
    engine: &LucidosEngine,
    thread_id: Uuid,
    language: Option<super::SpokenLanguage>,
) -> SessionOpening {
    let pool = engine.pool();
    let resident = resident::build_block(engine, thread_id).await;
    SessionOpening {
        instructions: talker_instructions(pool, language.as_ref()).await,
        resident_block: resident.body,
        transcription_prompt: if language.as_ref().and_then(|l| l.code.as_ref()).is_none() {
            resident.transcription_prompt
        } else {
            None
        },
        voice: build::talker_voice(pool).await,
        transcriber: build::transcriber_model(pool).await,
        audio: Default::default(),
        language,
    }
}

#[cfg(test)]
#[path = "call_tests.rs"]
mod tests;
