use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use tokio::sync::Notify;

use super::{
    answer_to_say, decision_to_ask, ASK_NEVER_GOT_ITS_WORDS, DELEGATION_PARKED,
    DELEGATION_PARKED_ON_SCREEN, EARLIER_TAG, OFFER_THE_DETAIL_ABOVE_CHARS, UNFINISHED_EARLIER,
    WORKING_NOTE_TAG,
};
use crate::engine::event_bus::EventBus;
use crate::engine::thread_events::billing_provider::BillingProvider;
use crate::engine::thread_events::{
    ActorMode, AnswerKind, CancelCause, MessageOrigin, QuestionOption, ThreadEvent,
    VoiceSessionEndReason,
};
use crate::engine::ApiUsage;
use crate::test_support::{seed_thread_event, setup_test_db, teardown_test_db};
use crate::voice::answer_check::{AnswerCheck, AnswerVerdict};
use crate::voice::call::{run_call, CallSubject, CallTransport, CallerFrame};
use crate::voice::decision::{DecisionResolver, OpenDecision, Resolution};
use crate::voice::doer::TurnStarter;
use crate::voice::mock::MockVoiceProvider;
use crate::voice::provider::{AudioFormat, HeardThrough, HeldFragment, SessionOpening, VoiceEvent};
use crate::voice::wire::{ClientControl, ServerFrame};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// A card open before the call starts sits at or below the call's start event.
const PARKED_CARD_SEQUENCE: i64 = 1;

#[derive(Default)]
struct NoDecisions {
    block: Option<(Notify, Notify)>,
    block_answer: Option<(Notify, Notify)>,
    unreadable: bool,
    /// Whether each scripted card read fails, in read order.
    failing_reads: Mutex<std::collections::VecDeque<bool>>,
    /// Refuse an answer the parked card's option check would refuse.
    judging: bool,
    parked: Option<OpenDecision>,
    card_snapshots: Mutex<std::collections::VecDeque<Option<OpenDecision>>>,
    answers: Mutex<std::collections::VecDeque<Resolution>>,
    asked: Arc<Mutex<Vec<(String, String)>>>,
}

const PARKED_QUESTION: &str = "toolu_parked";

impl NoDecisions {
    fn parked() -> Self {
        Self {
            parked: Some(OpenDecision::question(
                PARKED_QUESTION,
                "Run the tail now?",
                &[QuestionOption {
                    id: "opt-0".to_string(),
                    label: "Run it".to_string(),
                    description: None,
                    preview: None,
                    widget: None,
                    quiet: false,
                    quiet_reply: None,
                    emits: None,
                }],
                false,
            )),
            ..Self::default()
        }
    }

    fn parked_on_a_permission() -> Self {
        Self {
            parked: Some(OpenDecision::tool_permission(
                &crate::engine::permission::legacy::LegacyCard::command(
                    "req-cmd",
                    "run_bash",
                    "rm -rf build",
                    "Deletes files.",
                ),
            )),
            ..Self::default()
        }
    }

    fn answering(script: Vec<Resolution>) -> Self {
        Self {
            answers: Mutex::new(script.into_iter().collect()),
            ..Self::default()
        }
    }

    fn answering_with(mut self, script: Vec<Resolution>) -> Self {
        self.answers = Mutex::new(script.into_iter().collect());
        self
    }

    fn asked(&self) -> Arc<Mutex<Vec<(String, String)>>> {
        Arc::clone(&self.asked)
    }
}

fn free_doer() -> &'static NoDecisions {
    static FREE: std::sync::OnceLock<NoDecisions> = std::sync::OnceLock::new();
    FREE.get_or_init(NoDecisions::default)
}

struct AlwaysAnswer;

#[async_trait::async_trait]
impl AnswerCheck for AlwaysAnswer {
    async fn judge(&self, _thread_id: uuid::Uuid, _words: &str) -> AnswerVerdict {
        AnswerVerdict::NeedsAnAnswer
    }
}

fn always_answer() -> Arc<dyn AnswerCheck> {
    Arc::new(AlwaysAnswer)
}

/// An answer check that judges only when the test releases a verdict.
///
/// Verdicts go to checks in the order they started. A check whose verdict
/// never comes never returns.
struct HeldCheck {
    asked: Mutex<Vec<String>>,
    verdicts: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<AnswerVerdict>>,
    bills: Option<EventBus>,
}

impl HeldCheck {
    fn new() -> (Arc<Self>, tokio::sync::mpsc::UnboundedSender<AnswerVerdict>) {
        Self::billing(None)
    }

    fn billing(
        bills: Option<EventBus>,
    ) -> (Arc<Self>, tokio::sync::mpsc::UnboundedSender<AnswerVerdict>) {
        let (release, verdicts) = tokio::sync::mpsc::unbounded_channel();
        let check = Self {
            asked: Mutex::new(Vec::new()),
            verdicts: tokio::sync::Mutex::new(verdicts),
            bills,
        };
        (Arc::new(check), release)
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl AnswerCheck for HeldCheck {
    async fn judge(&self, thread_id: uuid::Uuid, words: &str) -> AnswerVerdict {
        self.asked.lock().unwrap().push(words.to_string());
        let Some(verdict) = self.verdicts.lock().await.recv().await else {
            return std::future::pending().await;
        };
        if let Some(bus) = &self.bills {
            let recorded = crate::engine::AuxCapture::new(
                bus,
                thread_id,
                crate::engine::ContextPurpose::VoiceAnswerCheck,
            )
            .record_usage_detailed(
                "mock-judge",
                0,
                Some(usage()),
                crate::engine::model_call::CallDetail {
                    provider: Some(BillingProvider::Openai.into()),
                    ..Default::default()
                },
            )
            .await;
            assert!(recorded, "the late check could not record its cost");
        }
        verdict
    }
}

#[async_trait::async_trait]
impl DecisionResolver for NoDecisions {
    async fn resolve(
        &self,
        _thread_id: uuid::Uuid,
        choice_id: &str,
        spoken: &str,
        _sequence: Option<i64>,
        _actor: Option<MessageOrigin>,
    ) -> Resolution {
        if let Some((entered, release)) = &self.block_answer {
            entered.notify_one();
            release.notified().await;
        }
        self.asked
            .lock()
            .unwrap()
            .push((choice_id.to_string(), spoken.to_string()));
        if self.judging
            && !self
                .parked
                .as_ref()
                .is_some_and(|card| card.supports(choice_id, spoken))
        {
            return Resolution::Refused("Nothing was settled.".into());
        }
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Resolution::Settled)
    }

    async fn open(&self, _thread_id: uuid::Uuid) -> Result<Vec<OpenDecision>, BoxError> {
        if let Some((entered, release)) = &self.block {
            entered.notify_one();
            release.notified().await;
        }
        let failing = self.failing_reads.lock().unwrap().pop_front() == Some(true);
        if self.unreadable || failing {
            return Err("unavailable".into());
        }
        let card = self
            .card_snapshots
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| self.parked.clone());
        Ok(card.into_iter().collect())
    }
}

#[derive(Default)]
struct RecordingTurns {
    block: Option<(Notify, Notify)>,
    woken: Arc<Mutex<Vec<String>>>,
    anchors: Arc<Mutex<Vec<uuid::Uuid>>>,
    overheard: Arc<Mutex<Vec<String>>>,
    continued: Arc<Mutex<Vec<(uuid::Uuid, String)>>>,
    refusals: AtomicUsize,
}

impl RecordingTurns {
    fn refusing() -> Self {
        Self {
            refusals: AtomicUsize::new(usize::MAX),
            ..Self::default()
        }
    }

    fn refusing_once() -> Self {
        Self {
            refusals: AtomicUsize::new(1),
            ..Self::default()
        }
    }

    fn woken(&self) -> Arc<Mutex<Vec<String>>> {
        Arc::clone(&self.woken)
    }

    fn anchors(&self) -> Arc<Mutex<Vec<uuid::Uuid>>> {
        Arc::clone(&self.anchors)
    }

    fn overheard(&self) -> Arc<Mutex<Vec<String>>> {
        Arc::clone(&self.overheard)
    }

    fn continued(&self) -> Arc<Mutex<Vec<(uuid::Uuid, String)>>> {
        Arc::clone(&self.continued)
    }
}

#[async_trait::async_trait]
impl TurnStarter for RecordingTurns {
    async fn wake(
        &self,
        _thread_id: uuid::Uuid,
        delegation: uuid::Uuid,
        transcript: &str,
        _actor: Option<MessageOrigin>,
    ) -> bool {
        if let Some((entered, release)) = &self.block {
            entered.notify_one();
            release.notified().await;
        }
        let refused = self
            .refusals
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if refused {
            return false;
        }
        self.woken.lock().unwrap().push(transcript.to_string());
        self.anchors.lock().unwrap().push(delegation);
        true
    }

    async fn overheard(&self, _thread_id: uuid::Uuid, spoken: &str) {
        self.overheard.lock().unwrap().push(spoken.to_string());
    }

    async fn continued(&self, _thread_id: uuid::Uuid, asked_turn: uuid::Uuid, words: &str) {
        self.continued
            .lock()
            .unwrap()
            .push((asked_turn, words.to_string()));
    }
}

fn asks_for_the_doer(reason: &str) -> VoiceEvent {
    delegation(reason, false)
}

fn delegation(reason: &str, retry_cut_request: bool) -> VoiceEvent {
    VoiceEvent::DelegationRequested {
        tool_call_id: "call_1".to_string(),
        reason: reason.to_string(),
        retry_cut_request: Some(retry_cut_request),
        finalized_timed_caller_turn: false,
    }
}

const FIRST_WORD: &str = "hello";

fn the_caller_opens_the_floor() -> VoiceEvent {
    the_caller_says(FIRST_WORD)
}

fn the_caller_says(text: &str) -> VoiceEvent {
    VoiceEvent::UserTurnEnded {
        transcript: text.to_string(),
    }
}

fn the_caller_goes_on(text: &str) -> VoiceEvent {
    VoiceEvent::UserTurnContinued {
        transcript: text.to_string(),
    }
}

fn the_caller_is_saying(text: &str) -> VoiceEvent {
    VoiceEvent::UserTranscript {
        text: text.to_string(),
    }
}

fn the_talker_says(text: &str) -> VoiceEvent {
    VoiceEvent::TalkerTurnEnded {
        transcript: text.to_string(),
        usage: usage(),
    }
}

fn the_talker_is_saying(text: &str) -> VoiceEvent {
    VoiceEvent::TalkerTranscript {
        text: text.to_string(),
        at_ms: None,
    }
}

fn subject(thread_id: uuid::Uuid, session_id: uuid::Uuid) -> CallSubject {
    CallSubject {
        thread_id,
        session_id,
        actor: None,
    }
}

const WAITING_SLACK: Duration = Duration::from_secs(20);

async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + super::CALLER_WAITED_LONG_ENOUGH + WAITING_SLACK;
    let mut spins = 0;
    loop {
        if ready() {
            return;
        }
        if std::time::Instant::now() >= deadline {
            panic!("timed out waiting for {}", what);
        }
        if spins < 1_000 {
            spins += 1;
            tokio::task::yield_now().await;
        } else {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    }
}

fn canceled(cause: CancelCause) -> ThreadEvent {
    ThreadEvent::ResponseCanceled {
        text: String::new(),
        images: vec![],
        model: None,
        reasoning_effort: None,
        cause,
    }
}

async fn a_turn_starts(bus: &EventBus, thread_id: uuid::Uuid) -> uuid::Uuid {
    seed_thread_event(
        bus,
        thread_id,
        ThreadEvent::MessageReceived {
            provider: None,
            reaction_event_id: None,
            voice_session_id: None,
            wake_mode: None,
            text: "what have I got running".to_string(),
            user_image_hashes: vec![],
            device_id: None,
            image_description: None,
            parent_thread_id: None,
            spawning_event_id: None,
            mode: ActorMode::Human,
            model: None,
            reasoning_effort: None,
            origin: None,
        },
    )
    .await
}

struct ScriptedCaller {
    incoming: std::collections::VecDeque<CallerFrame>,
    sent: Arc<Mutex<Vec<ServerFrame>>>,
    audio_out_bytes: Arc<Mutex<usize>>,
    delivered: Arc<Mutex<usize>>,
    delivery: Arc<tokio::sync::Notify>,
    ends_after: Option<(usize, CallerFrame)>,
    hang_up_on: Option<Arc<Notify>>,
    live: Option<tokio::sync::mpsc::Receiver<CallerFrame>>,
    gone: bool,
}

impl ScriptedCaller {
    fn new(incoming: Vec<CallerFrame>) -> Self {
        Self {
            incoming: incoming.into_iter().collect(),
            sent: Arc::new(Mutex::new(Vec::new())),
            audio_out_bytes: Arc::new(Mutex::new(0)),
            delivered: Arc::new(Mutex::new(0)),
            delivery: Arc::new(tokio::sync::Notify::new()),
            ends_after: None,
            hang_up_on: None,
            live: None,
            gone: false,
        }
    }

    fn driven() -> (Self, tokio::sync::mpsc::Sender<CallerFrame>) {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let mut caller = Self::new(vec![]);
        caller.live = Some(rx);
        (caller, tx)
    }

    fn hanging_up_after(mut self, deliveries: usize) -> Self {
        self.ends_after = Some((deliveries, CallerFrame::Control(ClientControl::HangUp)));
        self
    }

    fn dropping_after(mut self, deliveries: usize) -> Self {
        self.ends_after = Some((deliveries, CallerFrame::Closed));
        self
    }

    fn hanging_up_on(mut self, signal: Arc<Notify>) -> Self {
        self.hang_up_on = Some(signal);
        self
    }

    fn record_delivery(&self) {
        *self.delivered.lock().unwrap() += 1;
        self.delivery.notify_waiters();
    }
}

#[async_trait::async_trait]
impl CallTransport for ScriptedCaller {
    async fn recv(&mut self) -> CallerFrame {
        if let Some(frame) = self.incoming.pop_front() {
            return frame;
        }
        if let Some(live) = &mut self.live {
            return match live.recv().await {
                Some(frame) => frame,
                None => std::future::pending().await,
            };
        }
        if let Some(signal) = self.hang_up_on.clone().filter(|_| !self.gone) {
            signal.notified().await;
            self.gone = true;
            return CallerFrame::Control(ClientControl::HangUp);
        }
        let Some((target, ending)) = self.ends_after.clone().filter(|_| !self.gone) else {
            return std::future::pending().await;
        };
        loop {
            let waiting = self.delivery.notified();
            tokio::pin!(waiting);
            waiting.as_mut().enable();
            if *self.delivered.lock().unwrap() >= target {
                break;
            }
            waiting.await;
        }
        self.gone = true;
        ending
    }

    async fn send_audio(&mut self, pcm: Vec<u8>) -> Result<(), BoxError> {
        *self.audio_out_bytes.lock().unwrap() += pcm.len();
        self.record_delivery();
        Ok(())
    }

    async fn send_frame(&mut self, frame: ServerFrame) -> Result<(), BoxError> {
        self.sent.lock().unwrap().push(frame);
        self.record_delivery();
        Ok(())
    }
}

fn opening() -> SessionOpening {
    SessionOpening {
        instructions: "You are Lucidos.".to_string(),
        resident_block: "[WHAT YOU ALREADY KNOW]".to_string(),
        voice: "marin".to_string(),
        transcriber: "gpt-transcribe".to_string(),
        audio: AudioFormat::default(),
        language: None,
        transcription_prompt: None,
    }
}

fn usage() -> ApiUsage {
    ApiUsage {
        input_tokens: 1200,
        output_tokens: 64,
        cache_read_tokens: 1024,
        cache_creation_tokens: 0,
        modality: Some(crate::engine::ModalityUsage {
            input_text_tokens: 176,
            input_audio_tokens: 1024,
            input_image_tokens: 0,
            cache_read_text_tokens: 100,
            cache_read_audio_tokens: 924,
            cache_read_image_tokens: 0,
            output_text_tokens: 20,
            output_audio_tokens: 44,
        }),
        ..Default::default()
    }
}

async fn dated_thread_events(
    pool: &PgPool,
    thread_id: uuid::Uuid,
) -> Vec<(String, serde_json::Value, DateTime<Utc>)> {
    sqlx::query_as(
        "SELECT event_type, payload, created FROM events \
         WHERE thread_id = $1 ORDER BY created, sequence",
    )
    .bind(thread_id)
    .fetch_all(pool)
    .await
    .expect("read the thread's events")
}

async fn thread_events(pool: &PgPool, thread_id: uuid::Uuid) -> Vec<(String, serde_json::Value)> {
    dated_thread_events(pool, thread_id)
        .await
        .into_iter()
        .map(|(kind, payload, _)| (kind, payload))
        .collect()
}

async fn a_chat_thread(pool: &PgPool) -> uuid::Uuid {
    let thread_id = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO thread_summaries (thread_id, source) VALUES ($1, 'chat')")
        .bind(thread_id)
        .execute(pool)
        .await
        .expect("create the thread");
    thread_id
}

async fn a_coding_agent_thread(bus: &EventBus) -> uuid::Uuid {
    let thread_id = uuid::Uuid::new_v4();
    bus.emit(crate::engine::event_bus::BusEvent::Thread {
        thread_id,
        event: ThreadEvent::SessionStarted {
            sandbox: None,
            coding_agent: crate::runtime::CodingAgent::ClaudeCode,
            session_id: "sid-test".to_string(),
            branch: "claude-code/test".to_string(),
            repo_id: None,
            coding_agent_kind: Default::default(),
            coding_agent_folder: String::new(),
            app_id: None,
            integrated: false,
            fork_sha: None,
            review: None,
            auto_compact_window: None,
            auto_compact_arm: None,
            continuity: None,
        },
        meta: crate::engine::thread_events::EventMeta {
            channel: Some(crate::engine::thread_events::EventChannel::CodingAgent),
            ..crate::engine::thread_events::EventMeta::NONE
        },
    })
    .await
    .expect("SessionStarted emit")
    .expect("SessionStarted persisted");
    thread_id
}

#[tokio::test]
async fn a_hangup_pairs_the_start_with_one_end() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![]);
    let mut caller = ScriptedCaller::new(vec![CallerFrame::Control(ClientControl::HangUp)]);
    let session_id = uuid::Uuid::new_v4();

    let reason = run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, session_id),
    )
    .await;
    assert_eq!(reason, Some(VoiceSessionEndReason::Hangup));

    let events = thread_events(&pool, thread_id).await;
    let voice: Vec<&(String, serde_json::Value)> = events
        .iter()
        .filter(|(kind, _)| kind.starts_with("VoiceSession"))
        .collect();
    assert_eq!(voice.len(), 2, "expected exactly one pair: {:?}", events);
    assert_eq!(voice[0].0, "VoiceSessionStarted");
    assert_eq!(voice[0].1["transport"], "mock");
    assert_eq!(voice[0].1["model"], "mock-talker");
    assert_eq!(voice[1].0, "VoiceSessionEnded");
    assert_eq!(voice[0].1["session_id"], session_id.to_string());
    assert_eq!(voice[1].1["session_id"], session_id.to_string());
    assert_eq!(voice[1].1["reason"], "hangup");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_dropped_socket_still_closes_the_pair() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![]);
    let mut caller = ScriptedCaller::new(vec![CallerFrame::Closed]);

    let reason = run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;
    assert_eq!(reason, Some(VoiceSessionEndReason::Disconnected));

    let events = thread_events(&pool, thread_id).await;
    assert!(events.iter().any(|(k, _)| k == "VoiceSessionEnded"));

    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_one(&pool)
            .await
            .expect("read the thread status");
    assert_ne!(status.as_deref(), Some("running"));

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_whole_call_leaves_the_thread_a_chat_thread() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        VoiceEvent::UserTurnEnded {
            transcript: "what have I got running".to_string(),
        },
        the_talker_is_saying("Checking"),
        VoiceEvent::TalkerTurnEnded {
            transcript: "Checking.".to_string(),
            usage: usage(),
        },
    ]);
    let mut caller =
        ScriptedCaller::new(vec![CallerFrame::Audio(vec![0; 480])]).hanging_up_after(4);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    let source: Option<String> =
        sqlx::query_scalar("SELECT source FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_one(&pool)
            .await
            .expect("read the thread source");
    assert_eq!(source.as_deref(), Some("chat"));

    for (kind, payload) in thread_events(&pool, thread_id).await {
        assert_ne!(
            payload["channel"].as_str(),
            Some("voice"),
            "{} opened a voice channel",
            kind
        );
    }

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_spoken_reply_records_what_it_spent() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![VoiceEvent::TalkerTurnEnded {
        transcript: "I am checking.".to_string(),
        usage: usage(),
    }]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(2);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    let captures = crate::test_support::aux_captures(&pool, thread_id, "voice").await;
    assert_eq!(captures.len(), 1, "one row per spoken reply");
    assert!(captures[0]["usage"]["voice_session_id"].is_string());
    assert_eq!(captures[0]["producer"], "auxiliary");
    assert_eq!(captures[0]["usage"]["input_tokens"], 1200);
    assert_eq!(captures[0]["usage"]["cache_read_tokens"], 1024);
    assert_eq!(captures[0]["usage"]["output_tokens"], 64);
    let modality = &captures[0]["usage"]["modality"];
    assert_eq!(modality["input_audio_tokens"], 1024);
    assert_eq!(modality["input_text_tokens"], 176);
    assert_eq!(modality["output_audio_tokens"], 44);
    assert_eq!(modality["cache_read_audio_tokens"], 924);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_talker_that_never_answers_leaves_no_trace() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::refusing("the provider is down");
    let mut caller = ScriptedCaller::new(vec![]);
    let sent = Arc::clone(&caller.sent);

    let reason = run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;
    assert_eq!(reason, None);

    let events = thread_events(&pool, thread_id).await;
    assert!(
        !events.iter().any(|(k, _)| k.starts_with("VoiceSession")),
        "a call that never opened wrote {:?}",
        events
    );

    let first = sent.lock().unwrap().first().cloned();
    match first {
        Some(ServerFrame::Error { message }) => {
            assert!(!message.to_lowercase().contains("openai"), "{}", message)
        }
        other => panic!("expected an error frame, got {:?}", other),
    }

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn talker_audio_reaches_the_caller_and_no_event() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_opens_the_floor(),
        VoiceEvent::Audio(vec![7; 960]),
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(3);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert_eq!(*audio_out.lock().unwrap(), 960);
    for (kind, payload) in thread_events(&pool, thread_id).await {
        assert!(
            !payload.to_string().contains("\"audio\""),
            "{} carried audio",
            kind
        );
    }

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_boot_sweep_settles_a_session_its_engine_died_holding() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    crate::test_support::seed_thread_event(
        &bus,
        thread_id,
        crate::engine::thread_events::ThreadEvent::VoiceSessionStarted {
            session_id,
            model: None,
            transport: None,
        },
    )
    .await;

    crate::voice::recovery::settle_orphan_voice_sessions(&pool, &bus).await;

    let ends: Vec<serde_json::Value> = thread_events(&pool, thread_id)
        .await
        .into_iter()
        .filter(|(kind, _)| kind == "VoiceSessionEnded")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0]["session_id"], session_id.to_string());
    assert_eq!(ends[0]["reason"], "engine_shutdown");
    assert_eq!(ends[0]["duration_secs"], 0);

    crate::voice::recovery::settle_orphan_voice_sessions(&pool, &bus).await;
    let ends = thread_events(&pool, thread_id)
        .await
        .into_iter()
        .filter(|(kind, _)| kind == "VoiceSessionEnded")
        .count();
    assert_eq!(ends, 1);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_talker_that_drops_the_call_ends_it_as_a_failure() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::ending_after(vec![]);
    let mut caller = ScriptedCaller::new(vec![]);
    let sent = Arc::clone(&caller.sent);

    let reason = run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;
    assert_eq!(reason, Some(VoiceSessionEndReason::ProviderFailed));

    let ends: Vec<serde_json::Value> = thread_events(&pool, thread_id)
        .await
        .into_iter()
        .filter(|(kind, _)| kind == "VoiceSessionEnded")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0]["reason"], "provider_failed");

    let sent = sent.lock().unwrap().clone();
    assert!(
        sent.iter().any(|f| matches!(f, ServerFrame::Error { .. })),
        "the caller was not told: {:?}",
        sent
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_caller_who_stops_receiving_is_not_a_provider_failure() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_opens_the_floor(),
        VoiceEvent::Audio(vec![1; 320]),
    ]);
    let mut caller = DeafCaller { sends: 0 };

    let reason = run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;
    assert_eq!(reason, Some(VoiceSessionEndReason::Disconnected));

    let ends: Vec<serde_json::Value> = thread_events(&pool, thread_id)
        .await
        .into_iter()
        .filter(|(kind, _)| kind == "VoiceSessionEnded")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0]["reason"], "disconnected");

    teardown_test_db(&db_name).await;
}

struct DeafCaller {
    sends: usize,
}

#[async_trait::async_trait]
impl CallTransport for DeafCaller {
    async fn recv(&mut self) -> CallerFrame {
        std::future::pending().await
    }

    async fn send_audio(&mut self, _pcm: Vec<u8>) -> Result<(), BoxError> {
        Err("the caller is gone".into())
    }

    async fn send_frame(&mut self, _frame: ServerFrame) -> Result<(), BoxError> {
        self.sends += 1;
        if self.sends > 2 {
            return Err("the caller is gone".into());
        }
        Ok(())
    }
}

fn reaches_the_caller(event: &VoiceEvent) -> bool {
    !matches!(
        event,
        VoiceEvent::DelegationRequested { .. } | VoiceEvent::CallerStartedSpeaking
    )
}

fn deliveries_of(script: &[VoiceEvent]) -> usize {
    let mut turns_left = 0u8;
    let mut audience: Option<bool> = None;
    let mut held = 0u8;
    let mut deliveries = 0;
    for event in script {
        if opens_the_floor(event) {
            turns_left = super::TURNS_ONE_OPENER_BUYS;
        }
        if latches_the_turn(event) && audience.is_none() {
            audience = Some(turns_left > 0);
        }
        let heard = audience.unwrap_or(turns_left > 0);
        if let VoiceEvent::TalkerTurnEnded { transcript, .. } = event {
            if heard && !transcript.trim().is_empty() {
                turns_left = turns_left.saturating_sub(1);
            }
            let holding = !heard
                && turns_left > 0
                && held < super::TURNS_ONE_OPENER_BUYS
                && super::the_sentence_is_unfinished(transcript);
            held = if holding { held + 1 } else { 0 };
            audience = if holding { Some(false) } else { None };
        }
        if !reaches_the_caller(event) {
            continue;
        }
        let is_words = matches!(
            event,
            VoiceEvent::Audio(_) | VoiceEvent::TalkerTranscript { .. }
        );
        if is_words && !heard {
            continue;
        }
        deliveries += 1;
    }
    deliveries
}

fn opens_the_floor(event: &VoiceEvent) -> bool {
    match event {
        VoiceEvent::UserTranscript { text } => !text.trim().is_empty(),
        VoiceEvent::UserTurnEnded { transcript } | VoiceEvent::UserTurnContinued { transcript } => {
            !transcript.trim().is_empty()
        }

        _ => false,
    }
}

fn latches_the_turn(event: &VoiceEvent) -> bool {
    matches!(event, VoiceEvent::TalkerTranscript { text, .. } if !text.trim().is_empty())
}

fn the_talker_draws_breath() -> VoiceEvent {
    the_talker_is_saying("")
}

struct WhatTheCallDid {
    events: Vec<(String, serde_json::Value)>,
    woken: Vec<String>,
    anchors: Vec<uuid::Uuid>,
    overheard: Vec<String>,
    continued: Vec<(uuid::Uuid, String)>,
}

async fn a_call_that_hears(
    pool: &PgPool,
    bus: &EventBus,
    thread_id: uuid::Uuid,
    session_id: uuid::Uuid,
    script: Vec<VoiceEvent>,
) -> WhatTheCallDid {
    let turns = RecordingTurns::default();
    a_call_with_this_doer_that_hears(pool, bus, thread_id, session_id, turns, script).await
}

async fn a_call_with_this_doer_that_hears(
    pool: &PgPool,
    bus: &EventBus,
    thread_id: uuid::Uuid,
    session_id: uuid::Uuid,
    turns: RecordingTurns,
    script: Vec<VoiceEvent>,
) -> WhatTheCallDid {
    let mut script = script;
    script.push(the_talker_draws_breath());
    let deliveries = 1 + deliveries_of(&script);
    let provider = MockVoiceProvider::new(script).with_billing_provider(BillingProvider::Openai);
    let woken = turns.woken();
    let anchors = turns.anchors();
    let overheard = turns.overheard();
    let continued = turns.continued();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(deliveries);

    run_call(
        bus,
        &provider,
        &mut caller,
        &turns,
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, session_id),
    )
    .await;

    let woken = woken.lock().unwrap().clone();
    let anchors = anchors.lock().unwrap().clone();
    let overheard = overheard.lock().unwrap().clone();
    let continued = continued.lock().unwrap().clone();
    WhatTheCallDid {
        events: thread_events(pool, thread_id).await,
        woken,
        anchors,
        overheard,
        continued,
    }
}

fn voice_rows(events: &[(String, serde_json::Value)]) -> Vec<(String, serde_json::Value)> {
    events
        .iter()
        .filter(|(kind, _)| {
            matches!(
                kind.as_str(),
                "SpokenMessageReceived" | "WorkDelegated" | "MessageReceived"
            )
        })
        .cloned()
        .collect()
}

fn spoken_kinds(events: &[(String, serde_json::Value)]) -> Vec<String> {
    events
        .iter()
        .filter(|(kind, _)| {
            matches!(
                kind.as_str(),
                "SpokenMessageReceived" | "SpokenReplyGenerated"
            )
        })
        .map(|(kind, _)| kind.clone())
        .collect()
}

fn voice_kinds(events: &[(String, serde_json::Value)]) -> Vec<String> {
    voice_rows(events)
        .into_iter()
        .map(|(kind, _)| kind)
        .collect()
}

#[tokio::test]
async fn an_utterance_the_talker_handles_alone_wakes_nobody() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        session_id,
        vec![the_caller_says("hei"), the_talker_says("Hei!")],
    )
    .await;

    assert!(
        did.woken.is_empty(),
        "the doer ran for a turn nobody asked for"
    );
    let rows = voice_rows(&did.events);
    assert_eq!(rows.len(), 1, "{:?}", rows);
    assert_eq!(rows[0].0, "SpokenMessageReceived");
    assert_eq!(rows[0].1["text"], "hei");
    assert_eq!(rows[0].1["session_id"], session_id.to_string());

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_caller_partial_settles_nothing_while_the_call_runs() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        session_id,
        vec![
            the_caller_is_saying("what have "),
            the_caller_is_saying("I got running"),
            asks_for_the_doer("they asked what is running"),
        ],
    )
    .await;

    assert!(did.woken.is_empty(), "a partial paired with an ask");
    let kinds: Vec<_> = voice_rows(&did.events)
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    assert!(
        !kinds.iter().any(|kind| kind == "WorkDelegated"),
        "a partial started a turn: {:?}",
        kinds
    );
    assert_eq!(kinds, vec!["SpokenMessageReceived".to_string()]);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_call_that_ends_on_a_partial_still_writes_the_words_down() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        session_id,
        vec![
            the_caller_is_saying("restart the "),
            the_caller_is_saying("computer when"),
        ],
    )
    .await;

    let rows = voice_rows(&did.events);
    assert_eq!(rows.len(), 1, "{:?}", rows);
    assert_eq!(rows[0].0, "SpokenMessageReceived");
    assert_eq!(rows[0].1["text"], "restart the computer when");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_spoken_row_carries_the_transcript_unchanged() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();
    let spoken = "  what have I got running  ";

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        session_id,
        vec![the_caller_says(spoken), the_talker_says("Two things.")],
    )
    .await;

    let rows = voice_rows(&did.events);
    assert_eq!(rows.len(), 1, "{:?}", rows);
    assert_eq!(rows[0].0, "SpokenMessageReceived");
    assert_eq!(rows[0].1["text"], spoken);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_finished_words_are_what_the_row_carries() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        session_id,
        vec![
            the_caller_is_saying("what have "),
            the_caller_says("what have I got running"),
            the_talker_says("Two things."),
        ],
    )
    .await;

    let rows = voice_rows(&did.events);
    assert_eq!(rows.len(), 1, "{:?}", rows);
    assert_eq!(rows[0].0, "SpokenMessageReceived");
    assert_eq!(rows[0].1["text"], "what have I got running");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_spoken_answer_never_lands_above_its_question() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_says("what happened"),
            the_talker_says("The codebase is clean."),
            the_caller_says("anything for me"),
            the_talker_says("Nothing urgent."),
        ],
    )
    .await;

    assert_eq!(
        spoken_kinds(&did.events),
        vec![
            "SpokenMessageReceived",
            "SpokenReplyGenerated",
            "SpokenMessageReceived",
            "SpokenReplyGenerated",
        ],
        "{:?}",
        spoken_kinds(&did.events)
    );

    teardown_test_db(&db_name).await;
}

fn replies(events: &[(String, serde_json::Value)]) -> Vec<serde_json::Value> {
    events
        .iter()
        .filter(|(kind, _)| kind == "SpokenReplyGenerated")
        .map(|(_, payload)| payload.clone())
        .collect()
}

fn voice_captures(events: &[(String, serde_json::Value)]) -> usize {
    events
        .iter()
        .filter(|(kind, payload)| kind == "ContextCaptured" && payload["purpose"] == "voice")
        .count()
}

#[tokio::test]
async fn each_talker_turn_is_its_own_row() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_says("What's the status"),
            the_talker_is_saying("Nothing is waiting on you, and I have no unread notifications"),
            the_talker_says("Nothing is waiting on you, and I have no unread notifications"),
            the_talker_is_saying("."),
            the_talker_says("."),
            the_talker_is_saying(" I'm getting a current snapshot."),
            the_talker_says("I'm getting a current snapshot."),
        ],
    )
    .await;

    let said = replies(&did.events);
    assert_eq!(said.len(), 3, "{:?}", said);
    assert_eq!(
        said[0]["text"],
        "Nothing is waiting on you, and I have no unread notifications"
    );
    assert_eq!(said[1]["text"], ".");
    assert_eq!(said[2]["text"], "I'm getting a current snapshot.");
    assert!(said.iter().all(|row| row["interrupted"] == false));
    assert_eq!(
        spoken_kinds(&did.events),
        vec![
            "SpokenMessageReceived",
            "SpokenReplyGenerated",
            "SpokenReplyGenerated",
            "SpokenReplyGenerated",
        ],
        "{:?}",
        spoken_kinds(&did.events)
    );
    assert_eq!(voice_captures(&did.events), 3);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_doer_reads_those_three_rows_as_one_sentence() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_says("What's the status"),
            the_talker_is_saying("Nothing is waiting on you, and I have no unread notifications"),
            the_talker_says("Nothing is waiting on you, and I have no unread notifications"),
            the_talker_is_saying("."),
            the_talker_says("."),
            the_talker_is_saying(" I'm getting a current snapshot."),
            the_talker_says("I'm getting a current snapshot."),
        ],
    )
    .await;

    let store = crate::core::EventStore::new(pool.clone());
    let messages = store
        .get_thread_messages(&thread_id.to_string())
        .await
        .expect("the thread's messages read back");
    let spoken: Vec<&str> = messages
        .iter()
        .filter(|m| m.event_id.is_some())
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(
        spoken,
        vec![
            "What's the status",
            "Nothing is waiting on you, and I have no unread notifications. \
             I'm getting a current snapshot.",
        ],
        "{:?}",
        spoken
    );

    teardown_test_db(&db_name).await;
}

async fn rows_of(
    pool: &PgPool,
    thread_id: uuid::Uuid,
    kind: &str,
) -> Vec<(serde_json::Value, DateTime<Utc>)> {
    dated_thread_events(pool, thread_id)
        .await
        .into_iter()
        .filter(|(row_kind, _, _)| row_kind == kind)
        .map(|(_, payload, created)| (payload, created))
        .collect()
}

const A_BEAT: Duration = Duration::from_millis(250);

#[tokio::test]
async fn a_stall_is_written_before_the_work_it_promised() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));
    let sent = Arc::clone(&caller.sent);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let say = |event| async {
                talker.send(event).await.expect("the talker is listening");
            };
            let transcripts = || {
                sent.lock()
                    .unwrap()
                    .iter()
                    .filter(|f| matches!(f, ServerFrame::TalkerTranscript { .. }))
                    .count()
            };

            say(the_caller_says("What is it waiting an answer for")).await;
            say(the_talker_is_saying("I'm on it,")).await;
            until("the stall to reach the caller", || transcripts() == 1).await;
            say(the_talker_says("I'm on it,")).await;

            tokio::time::sleep(A_BEAT).await;
            say(asks_for_the_doer("check what is waiting")).await;
            until("the doer to be woken", || !woken.lock().unwrap().is_empty()).await;

            say(the_talker_is_saying(" give me a sec.")).await;
            say(the_talker_says("give me a sec.")).await;
            until("the second stretch to reach the caller", || {
                transcripts() == 2
            })
            .await;
            hang_up.notify_one();
        }
    );

    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert_eq!(replies.len(), 2, "{:?}", replies);
    assert_eq!(replies[0].0["text"], "I'm on it,");
    assert_eq!(replies[1].0["text"], "give me a sec.");

    let delegated = rows_of(&pool, thread_id, "WorkDelegated").await;
    assert_eq!(delegated.len(), 1, "{:?}", delegated);
    let started_working = delegated[0].1;

    assert!(
        replies[0].1 < started_working,
        "the stall was written at {} and the work started {}",
        replies[0].1,
        started_working
    );
    assert!(
        started_working < replies[1].1,
        "the tail was written before the work it followed"
    );

    for reply in &replies {
        assert!(
            began_speaking(reply) <= reply.1,
            "a reply begun at {} was written at {}",
            began_speaking(reply),
            reply.1
        );
    }
    assert!(
        replies[0].1 <= began_speaking(&replies[1]),
        "the tail claims to have begun at {}, before the stall ended at {}",
        began_speaking(&replies[1]),
        replies[0].1
    );

    teardown_test_db(&db_name).await;
}

fn began_speaking(reply: &(serde_json::Value, DateTime<Utc>)) -> DateTime<Utc> {
    let secs = reply.0["spoken_secs_before"]
        .as_f64()
        .unwrap_or_else(|| panic!("the row says how long it had been speaking: {:?}", reply.0));
    reply.1 - chrono::Duration::microseconds((secs * 1_000_000.0) as i64)
}

#[tokio::test]
async fn a_reply_says_how_long_it_had_been_speaking() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));
    let sent = Arc::clone(&caller.sent);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let say = |event| async {
                talker.send(event).await.expect("the talker is listening");
            };
            let transcripts = || {
                sent.lock()
                    .unwrap()
                    .iter()
                    .filter(|f| matches!(f, ServerFrame::TalkerTranscript { .. }))
                    .count()
            };

            say(the_caller_says("Make the thread title better")).await;
            say(the_talker_is_saying("Good idea.")).await;
            until("the first words to reach the caller", || transcripts() == 1).await;

            tokio::time::sleep(A_BEAT).await;
            say(asks_for_the_doer("improve the thread title")).await;
            until("the doer to be woken", || !woken.lock().unwrap().is_empty()).await;

            tokio::time::sleep(A_BEAT).await;
            say(the_talker_is_saying(" I'm on it.")).await;
            until("the rest to reach the caller", || transcripts() == 2).await;
            say(the_talker_says("Good idea. I'm on it.")).await;
            hang_up.notify_one();
        }
    );

    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert_eq!(replies.len(), 1, "{:?}", replies);
    assert_eq!(replies[0].0["text"], "Good idea. I'm on it.");
    let delegated = rows_of(&pool, thread_id, "WorkDelegated").await;
    assert_eq!(delegated.len(), 1, "{:?}", delegated);
    let started_working = delegated[0].1;

    assert!(
        started_working < replies[0].1,
        "the reply was written at {} and the work started {}",
        replies[0].1,
        started_working
    );
    assert!(
        began_speaking(&replies[0]) < started_working,
        "the reply began at {} and the work started {}",
        began_speaking(&replies[0]),
        started_working
    );
    let age = replies[0].0["spoken_secs_before"].as_f64().expect("an age");
    assert!(
        age >= A_BEAT.as_secs_f64(),
        "the reply was said over {}s, which is shorter than the gap inside it",
        age
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_reply_with_no_deltas_is_still_written() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_says("What's the status"),
            the_talker_says("Nothing is waiting on you."),
            the_caller_says("Thanks"),
        ],
    )
    .await;

    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert_eq!(replies.len(), 1, "{:?}", replies);
    assert_eq!(replies[0].0["text"], "Nothing is waiting on you.");
    assert!(
        replies[0].0.get("spoken_secs_before").is_none(),
        "{:?}",
        replies[0].0
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_callers_frame_matches_the_row_it_becomes() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_says("Let's try this for a"),
        the_caller_says("bit"),
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(3);
    let sent = Arc::clone(&caller.sent);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    let captions: Vec<String> = sent
        .lock()
        .unwrap()
        .iter()
        .filter_map(|frame| match frame {
            ServerFrame::UserTurnEnded { transcript } => Some(transcript.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        captions,
        vec!["Let's try this for a".to_string(), "bit".to_string()]
    );
    let rows = voice_rows(&thread_events(&pool, thread_id).await);
    assert_eq!(rows.len(), 2, "{:?}", rows);
    assert_eq!(rows[0].1["text"], "Let's try this for a");
    assert_eq!(rows[1].1["text"], "bit");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_barge_in_writes_the_question_before_the_answer() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_caller_says("what is on today")).await;
            await_frames(&sent, 1, "the caller's words to land").await;
            say(&talker, the_talker_is_saying("Two meetings and")).await;
            await_frames(&sent, 2, "the talker to take the floor").await;

            cut_in(&from_caller).await;
            until("the talker to be cancelled", || {
                log.lock().unwrap().cancels == 1
            })
            .await;

            say(&talker, the_caller_says("and tomorrow")).await;
            await_frames(&sent, 3, "their next words to land").await;
            hang_up(&from_caller).await;
        }
    );

    let events = thread_events(&pool, thread_id).await;
    assert_eq!(
        spoken_kinds(&events),
        vec![
            "SpokenMessageReceived",
            "SpokenReplyGenerated",
            "SpokenMessageReceived",
        ],
        "{:?}",
        spoken_kinds(&events)
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_cut_that_wrote_nothing_does_not_cut_the_next_reply() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_opens_the_floor(),
            VoiceEvent::Interrupted,
            the_talker_says(""),
            the_talker_is_saying("Two things are running."),
            the_talker_says("Two things are running."),
        ],
    )
    .await;

    let said = replies(&did.events);
    assert_eq!(said.len(), 1, "{:?}", said);
    assert_eq!(
        said[0]["interrupted"], false,
        "a reply nobody cut into reads as cut: {:?}",
        said[0]
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_cut_reply_still_reports_what_its_turn_cost() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_opens_the_floor(),
            the_talker_is_saying("Two things are"),
            VoiceEvent::Interrupted,
            the_caller_says("wait"),
            the_talker_says("Two things are running."),
        ],
    )
    .await;

    let said = replies(&did.events);
    assert_eq!(said.len(), 1, "{:?}", said);
    assert_eq!(said[0]["interrupted"], true, "{:?}", said[0]);
    assert_eq!(
        voice_captures(&did.events),
        1,
        "{:?}",
        did.events
            .iter()
            .filter(|(kind, _)| kind == "ContextCaptured")
            .collect::<Vec<_>>()
    );
    let spend: i64 = did
        .events
        .iter()
        .filter(|(kind, payload)| kind == "ContextCaptured" && payload["purpose"] == "voice")
        .filter_map(|(_, payload)| {
            assert_eq!(payload["provider"], BillingProvider::Openai.id());
            payload["usage"]["output_tokens"].as_i64()
        })
        .sum();
    assert!(spend > 0, "the turn's spend reached no usage row");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_doer_reads_that_breath_as_one_sentence() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        a_sentence_the_talker_talked_over(),
    )
    .await;

    let store = crate::core::EventStore::new(pool.clone());
    let messages = store
        .get_thread_messages(&thread_id.to_string())
        .await
        .expect("the thread's messages read back");
    let said: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
    assert!(
        said.contains(&"Status, please"),
        "the breath reached the doer as {:?}",
        said
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_breath_inside_one_sentence_is_two_rows_and_one_reply() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        a_sentence_the_talker_talked_over(),
    )
    .await;

    assert_eq!(
        spoken_kinds(&did.events),
        vec![
            "SpokenMessageReceived",
            "SpokenMessageReceived",
            "SpokenReplyGenerated",
        ],
        "{:?}",
        spoken_kinds(&did.events)
    );
    let rows = voice_rows(&did.events);
    assert_eq!(rows[0].1["text"], "Status");
    assert_eq!(rows[1].1["text"], ", please");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_reply_the_caller_talked_over_is_one_row() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        a_sentence_the_talker_talked_over(),
    )
    .await;

    let said = replies(&did.events);
    assert_eq!(said.len(), 1, "{:?}", said);
    assert_eq!(
        said[0]["text"],
        "Still in it. I'm pulling the threads together."
    );
    assert_eq!(said[0]["interrupted"], false);

    teardown_test_db(&db_name).await;
}

fn a_sentence_the_talker_talked_over() -> Vec<VoiceEvent> {
    vec![
        the_caller_says("Status"),
        the_talker_is_saying("Still "),
        the_caller_says(", please"),
        the_talker_is_saying("in it. I'm pulling the threads together."),
        the_talker_says("Still in it. I'm pulling the threads together."),
    ]
}

#[tokio::test]
async fn a_barge_in_still_cuts_the_talker_off() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let cut = a_reply_the_caller_cuts_into(&bus, thread_id, 1).await;

    assert_eq!(cut.cancels, 1);
    let events = thread_events(&pool, thread_id).await;
    let said = replies(&events);
    assert_eq!(said.len(), 1, "{:?}", said);
    assert_eq!(said[0]["text"], "A traveler finds a tiny key");
    assert_eq!(said[0]["interrupted"], true);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn nothing_of_a_cut_reply_reaches_the_caller() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let cut = a_reply_the_caller_cuts_into(&bus, thread_id, 1).await;

    assert_eq!(cut.audio_out_bytes, 0, "the caller heard the rest of it");
    let events = thread_events(&pool, thread_id).await;
    let said = replies(&events);
    let text = said[0]["text"].as_str().unwrap_or_default();
    assert!(
        !text.contains("opens"),
        "the row carries words nobody heard"
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_cut_reply_is_not_written_again_in_full() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_caller_opens_the_floor()).await;
            await_frames(&sent, 1, "the caller's first word").await;
            say(&talker, the_talker_is_saying("Two meetings and")).await;
            await_frames(&sent, 2, "the talker to take the floor").await;

            cut_in(&from_caller).await;
            until("the talker to be cancelled", || {
                log.lock().unwrap().cancels == 1
            })
            .await;

            say(&talker, the_caller_says("and tomorrow")).await;
            await_frames(&sent, 3, "their words to land").await;
            say(&talker, the_talker_is_saying(" three emails.")).await;
            say(&talker, the_talker_says("Two meetings and three emails.")).await;
            await_frames(&sent, 4, "the reply to end").await;
            hang_up(&from_caller).await;
        }
    );

    let said = replies(&thread_events(&pool, thread_id).await);
    assert_eq!(said.len(), 1, "the cut reply was written twice: {:?}", said);
    assert_eq!(said[0]["text"], "Two meetings and");
    assert_eq!(said[0]["interrupted"], true);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_partial_the_caller_got_in_over_a_reply_reads_below_it() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let woken = turns.woken();

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_caller_says("do the thing")).await;
            await_frames(&sent, 1, "their words to land").await;
            say(&talker, asks_for_the_doer("do the thing")).await;
            until("the doer to be woken", || !woken.lock().unwrap().is_empty()).await;

            say(&talker, the_talker_is_saying("On it")).await;
            await_frames(&sent, 2, "the stall to open").await;
            say(&talker, the_caller_is_saying("and quickly")).await;
            await_frames(&sent, 3, "their partial to land").await;
            hang_up(&from_caller).await;
        }
    );

    let events = thread_events(&pool, thread_id).await;
    assert_eq!(
        spoken_kinds(&events),
        vec![
            "SpokenMessageReceived",
            "SpokenReplyGenerated",
            "SpokenMessageReceived",
        ],
        "{:?}",
        spoken_kinds(&events)
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_cut_the_provider_reports_late_writes_no_second_row() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_caller_opens_the_floor()).await;
            await_frames(&sent, 1, "the caller's first word").await;
            say(&talker, the_talker_is_saying("Two meetings and")).await;
            await_frames(&sent, 2, "the talker to take the floor").await;
            cut_in(&from_caller).await;
            until("the talker to be cancelled", || {
                log.lock().unwrap().cancels == 1
            })
            .await;
            say(&talker, the_caller_says("and tomorrow")).await;
            await_frames(&sent, 3, "their words to land").await;
            say(&talker, VoiceEvent::Interrupted).await;
            say(&talker, the_talker_says("Two meetings and three emails.")).await;
            await_frames(&sent, 5, "the reply to end").await;
            hang_up(&from_caller).await;
        }
    );

    let said = replies(&thread_events(&pool, thread_id).await);
    assert_eq!(said.len(), 1, "the cut reply was written twice: {:?}", said);
    assert_eq!(said[0]["text"], "Two meetings and");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_teardown_writes_no_second_row_for_a_cut_reply() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let provider = provider.still_holding(vec![the_talker_says("Two meetings and three emails.")]);
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_caller_opens_the_floor()).await;
            await_frames(&sent, 1, "the caller's first word").await;
            say(&talker, the_talker_is_saying("Two meetings and")).await;
            await_frames(&sent, 2, "the talker to take the floor").await;
            cut_in(&from_caller).await;
            until("the talker to be cancelled", || {
                log.lock().unwrap().cancels == 1
            })
            .await;
            say(&talker, the_caller_says("and tomorrow")).await;
            await_frames(&sent, 3, "their words to land").await;
            hang_up(&from_caller).await;
        }
    );

    let said = replies(&thread_events(&pool, thread_id).await);
    assert_eq!(said.len(), 1, "the teardown wrote it again: {:?}", said);
    assert_eq!(said[0]["text"], "Two meetings and");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_caller_still_talking_over_the_goodbye_keeps_the_call() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        VoiceEvent::HangupRequested {
            tool_call_id: "call_h".to_string(),
        },
        the_talker_is_saying("Speak soon"),
        the_caller_is_saying("no wait"),
        the_talker_says("Speak soon."),
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(4);

    let reason = run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert_eq!(
        reason,
        Some(VoiceSessionEndReason::Hangup),
        "the call rang off over somebody mid-sentence"
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_wordless_cut_recovers_once_after_quiet_unless_words_arrive() {
    let (pool, db_name) = setup_test_db().await;
    for spoke in [false, true] {
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = a_chat_thread(&pool).await;
        let (provider, talker) = MockVoiceProvider::driven();
        let log = provider.log();
        let (mut caller, from_caller) = ScriptedCaller::driven();
        let sent = Arc::clone(&caller.sent);
        let turns = RecordingTurns::default();
        tokio::join!(
            run_call(
                &bus,
                &provider,
                &mut caller,
                &turns,
                free_doer(),
                always_answer(),
                opening(),
                subject(thread_id, uuid::Uuid::new_v4())
            ),
            async {
                say(&talker, the_caller_opens_the_floor()).await;
                say(&talker, the_talker_is_saying("An unfinished point")).await;
                await_frames(&sent, 2, "reply").await;
                cut_in(&from_caller).await;
                until("cut", || log.lock().unwrap().cancels == 1).await;
                say(&talker, the_talker_says("An unfinished point")).await;
                await_frames(&sent, 3, "cut reply end").await;
                tokio::time::pause();
                tokio::time::advance(super::CALLER_WAITED_LONG_ENOUGH * 2).await;
                assert!(log.lock().unwrap().asked_to_speak.is_empty());
                let quiet = serde_json::from_str(r#"{"type":"cut_quiet","reply":1}"#).unwrap();
                from_caller.send(CallerFrame::Control(quiet)).await.unwrap();
                from_caller.send(CallerFrame::Audio(vec![7])).await.unwrap();
                until("quiet", || log.lock().unwrap().audio_in_bytes == 1).await;
                tokio::time::resume();
                if spoke {
                    say(&talker, the_caller_says("another question")).await;
                    await_frames(&sent, 4, "caller words").await;
                }
                tokio::time::pause();
                for _ in 0..2 {
                    tokio::time::advance(super::CALLER_WAITED_LONG_ENOUGH * 2).await;
                    for _ in 0..8 {
                        tokio::task::yield_now().await;
                    }
                }
                tokio::time::resume();
                // The caller's words arm their own answer watchdog, which may
                // also ask the talker to speak. Only the recovery is under test.
                let recoveries = log
                    .lock()
                    .unwrap()
                    .asked_to_speak
                    .iter()
                    .filter(|asked| asked.as_str() == super::FINISH_THE_CUT_POINT)
                    .count();
                assert_eq!(recoveries, usize::from(!spoke));
                hang_up(&from_caller).await;
            }
        );
    }
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn barge_in_before_words_cuts_only_the_named_reply() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);
    let turns = RecordingTurns::default();
    let cut: ClientControl = serde_json::from_str(r#"{"type":"barge_in","reply":1}"#).unwrap();

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_opens_the_floor()).await;
            say(&talker, VoiceEvent::Audio(vec![1, 2])).await;
            until("first audio", || *audio_out.lock().unwrap() == 2).await;
            for n in 1..=2 {
                from_caller.send(CallerFrame::Control(cut)).await.unwrap();
                from_caller.send(CallerFrame::Audio(vec![7])).await.unwrap();
                until("caller audio", || log.lock().unwrap().audio_in_bytes == n).await;
                assert_eq!(log.lock().unwrap().cancels, 1);
                say(&talker, VoiceEvent::Audio(vec![3, 4])).await;
                if n == 1 {
                    say(&talker, the_talker_says("first")).await;
                    say(&talker, the_talker_is_saying("second")).await;
                    await_frames(&sent, 3, "second reply").await;
                }
            }
            until("uncut second reply", || *audio_out.lock().unwrap() == 4).await;
            hang_up(&from_caller).await;
        }
    );
    let rows = replies(&thread_events(&pool, thread_id).await);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["text"], "second");
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn one_barge_in_cancels_once() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let cut = a_reply_the_caller_cuts_into(&bus, thread_id, 3).await;

    assert_eq!(cut.cancels, 1);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_barge_in_with_nobody_speaking_cuts_nothing() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let cut = a_reply_the_caller_cuts_into(&bus, thread_id, 0).await;

    assert_eq!(cut.cancels, 0);

    teardown_test_db(&db_name).await;
}

struct WhatTheCutDid {
    cancels: usize,
    audio_out_bytes: usize,
}

async fn a_reply_the_caller_cuts_into(
    bus: &EventBus,
    thread_id: uuid::Uuid,
    barge_ins: usize,
) -> WhatTheCutDid {
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);
    let quiet = barge_ins == 0;
    let turns = RecordingTurns::default();

    tokio::join!(
        run_call(
            bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_caller_opens_the_floor()).await;
            await_frames(&sent, 1, "the caller's first word").await;
            if !quiet {
                say(&talker, the_talker_is_saying("A traveler finds a tiny key")).await;
                await_frames(&sent, 2, "the talker to take the floor").await;
            }

            for _ in 0..barge_ins.max(1) {
                cut_in(&from_caller).await;
            }
            from_caller
                .send(CallerFrame::Audio(vec![7]))
                .await
                .expect("the call is listening");
            until("the caller's audio to go up", || {
                log.lock().unwrap().audio_in_bytes == 1
            })
            .await;
            say(&talker, VoiceEvent::Audio(vec![1, 2, 3])).await;
            say(
                &talker,
                the_talker_is_saying(" and doesn't know what it opens"),
            )
            .await;
            say(
                &talker,
                the_talker_says("A traveler finds a tiny key and doesn't know what it opens"),
            )
            .await;
            await_frames(&sent, 3, "the reply to end").await;
            hang_up(&from_caller).await;
        }
    );

    let cancels = log.lock().unwrap().cancels;
    let audio_out_bytes = *audio_out.lock().unwrap();
    WhatTheCutDid {
        cancels,
        audio_out_bytes,
    }
}

async fn say(talker: &tokio::sync::mpsc::Sender<VoiceEvent>, event: VoiceEvent) {
    talker.send(event).await.expect("the talker is listening");
}

async fn cut_in(from_caller: &tokio::sync::mpsc::Sender<CallerFrame>) {
    from_caller
        .send(CallerFrame::Control(ClientControl::BargeIn { reply: None }))
        .await
        .expect("the call is listening");
}

async fn hang_up(from_caller: &tokio::sync::mpsc::Sender<CallerFrame>) {
    from_caller
        .send(CallerFrame::Control(ClientControl::HangUp))
        .await
        .expect("the call is listening");
}

async fn await_frames(sent: &Arc<Mutex<Vec<ServerFrame>>>, count: usize, what: &str) {
    until(what, || sent.lock().unwrap().len() > count).await;
}

#[tokio::test]
async fn a_reply_the_caller_rang_off_inside_is_marked_cut_off() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_opens_the_floor(),
            the_talker_is_saying("Two things are ru"),
        ],
    )
    .await;

    let said = replies(&did.events);
    assert_eq!(said.len(), 1, "{:?}", said);
    assert_eq!(said[0]["text"], "Two things are ru");
    assert_eq!(said[0]["interrupted"], true);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_doer_runs_on_the_sentence_its_history_shows() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_says("Status"),
            the_caller_says(", please"),
            asks_for_the_doer("they want the status"),
            the_talker_says("Checking."),
        ],
    )
    .await;

    assert_eq!(did.woken, vec!["Status, please".to_string()]);

    let store = crate::core::EventStore::new(pool.clone());
    let messages = store
        .get_thread_messages(&thread_id.to_string())
        .await
        .expect("the thread's messages read back");
    assert!(
        messages.iter().any(|m| m.content == "Status, please"),
        "{:?}",
        messages.iter().map(|m| &m.content).collect::<Vec<_>>()
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_delegated_utterance_wakes_the_doer_exactly_once() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        session_id,
        vec![
            the_caller_says("what have I got running"),
            asks_for_the_doer("they want today's threads"),
            the_talker_says("Let me check."),
        ],
    )
    .await;

    assert_eq!(did.woken, vec!["what have I got running".to_string()]);

    let rows = voice_rows(&did.events);
    assert_eq!(
        rows.len(),
        2,
        "the utterance was recorded twice: {:?}",
        rows
    );
    assert_eq!(rows[0].0, "SpokenMessageReceived");
    assert_eq!(rows[0].1["text"], "what have I got running");
    assert_eq!(rows[1].0, "WorkDelegated");
    assert_eq!(rows[1].1["reason"], "they want today's threads");
    assert_eq!(rows[1].1["session_id"], session_id.to_string());
    assert_eq!(rows[1].1["actor"]["kind"], "agent");
    assert_eq!(rows[1].1["actor"]["agent"]["kind"], "guest");
    assert_eq!(did.anchors.len(), 1, "{:?}", did.anchors);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_refused_utterance_is_written_down_and_said_out_loud() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let provider = MockVoiceProvider::new(vec![
        the_caller_says("book it for tuesday"),
        asks_for_the_doer("they want a booking"),
    ]);
    let log = provider.log();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(hang_up.clone());
    let turns = RecordingTurns::refusing();

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, session_id),
        ),
        async {
            until("the refusal to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            hang_up.notify_one();
        }
    );

    let rows = voice_rows(&thread_events(&pool, thread_id).await);
    assert_eq!(
        voice_kinds(&rows),
        vec![
            "SpokenMessageReceived".to_string(),
            "WorkDelegated".to_string()
        ],
        "{:?}",
        rows
    );
    assert_eq!(rows[0].1["text"], "book it for tuesday");
    assert_eq!(rows[0].1["session_id"], session_id.to_string());

    {
        let log = log.lock().unwrap();
        assert_eq!(log.asked_to_speak.len(), 1, "{:?}", log.asked_to_speak);
        assert!(
            log.asked_to_speak[0].contains("could not be started"),
            "{}",
            log.asked_to_speak[0]
        );
    }

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_wake_does_not_care_which_frame_lands_first() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let transcript_first = vec![
        the_caller_says("book it for tuesday"),
        asks_for_the_doer("they want a booking"),
    ];
    let call_first = vec![
        asks_for_the_doer("they want a booking"),
        the_caller_says("book it for tuesday"),
    ];

    for script in [transcript_first, call_first] {
        let thread_id = a_chat_thread(&pool).await;
        let did = a_call_that_hears(&pool, &bus, thread_id, uuid::Uuid::new_v4(), script).await;

        assert_eq!(did.woken, vec!["book it for tuesday".to_string()]);
        let kinds = voice_kinds(&did.events);
        assert_eq!(
            kinds,
            vec!["SpokenMessageReceived", "WorkDelegated"],
            "{:?}",
            kinds
        );
    }

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_rest_of_an_asked_sentence_reaches_the_turn_it_started() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_says("when do you estimate that it's"),
            asks_for_the_doer(""),
            the_caller_goes_on("finished"),
            the_talker_says("Hmm. Checking."),
        ],
    )
    .await;

    assert_eq!(
        did.woken,
        vec!["when do you estimate that it's".to_string()]
    );
    let rows = voice_rows(&did.events);
    assert_eq!(
        voice_kinds(&rows),
        vec![
            "SpokenMessageReceived",
            "WorkDelegated",
            "SpokenMessageReceived"
        ],
        "{:?}",
        rows
    );
    assert_eq!(rows[0].1["text"], "when do you estimate that it's");
    assert_eq!(rows[2].1["text"], "finished");
    assert_eq!(did.anchors.len(), 1, "{:?}", did.anchors);
    assert_eq!(
        did.continued,
        vec![(did.anchors[0], "finished".to_string())],
        "the tail did not reach the turn that took its ask"
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_delivered_tail_is_never_run_again_by_a_later_ask() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_says("when do you estimate that it's"),
            asks_for_the_doer(""),
            the_caller_goes_on("finished"),
            the_talker_says("Hmm. Checking."),
            asks_for_the_doer(""),
            the_talker_says("Still on it."),
        ],
    )
    .await;

    assert_eq!(
        did.woken,
        vec!["when do you estimate that it's".to_string()]
    );
    assert_eq!(did.continued.len(), 1, "{:?}", did.continued);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_tail_after_a_reply_the_talker_gave_itself_starts_nothing() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_says("is this in the latest"),
            the_talker_says("Yes, it is."),
            the_caller_goes_on("release"),
        ],
    )
    .await;

    assert!(did.woken.is_empty(), "{:?}", did.woken);
    assert!(did.continued.is_empty(), "{:?}", did.continued);
    let rows = voice_rows(&did.events);
    assert_eq!(
        voice_kinds(&rows),
        vec!["SpokenMessageReceived", "SpokenMessageReceived"],
        "{:?}",
        rows
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_ask_with_no_words_yet_runs_on_the_rest_of_its_sentence() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            asks_for_the_doer(""),
            the_caller_goes_on("move my three o'clock"),
            the_talker_says("On it."),
        ],
    )
    .await;

    assert_eq!(did.woken, vec!["move my three o'clock".to_string()]);
    assert!(did.continued.is_empty(), "{:?}", did.continued);
    assert_eq!(
        voice_kinds(&did.events),
        vec!["SpokenMessageReceived", "WorkDelegated"]
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_refused_ask_keeps_the_rest_of_its_sentence() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_with_this_doer_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        RecordingTurns::refusing_once(),
        vec![
            the_caller_says("when do you estimate that it's"),
            asks_for_the_doer(""),
            the_talker_says("I could not start that."),
            the_caller_goes_on("finished"),
            asks_for_the_doer(""),
            the_talker_says("On it."),
        ],
    )
    .await;

    assert_eq!(
        did.woken,
        vec!["when do you estimate that it's finished".to_string()]
    );
    assert!(did.continued.is_empty(), "{:?}", did.continued);

    teardown_test_db(&db_name).await;
}

async fn the_turn_answers(bus: &EventBus, thread_id: uuid::Uuid, request_event_id: uuid::Uuid) {
    emit_for_turn(
        request_event_id,
        bus,
        thread_id,
        the_doer_answers("Tomorrow."),
    )
    .await;
}

async fn emit_for_turn(
    request_event_id: uuid::Uuid,
    bus: &EventBus,
    thread_id: uuid::Uuid,
    event: ThreadEvent,
) {
    bus.emit(crate::engine::event_bus::BusEvent::Thread {
        thread_id,
        event,
        meta: crate::engine::thread_events::EventMeta {
            request_event_id: Some(request_event_id),
            ..crate::engine::thread_events::EventMeta::NONE
        },
    })
    .await
    .expect("the answer is recorded");
}

#[test]
fn only_the_terminal_of_the_turn_that_took_the_ask_ends_it() {
    let delegation = uuid::Uuid::new_v4();
    let asked = super::AskedTurn::new(delegation);
    assert!(asked.ended_by(Some(delegation)));
    assert!(!asked.ended_by(Some(uuid::Uuid::new_v4())), "another turn");
    assert!(!asked.ended_by(None), "an unanchored terminal");
}

#[test]
fn an_ask_follows_the_turn_it_was_coalesced_into() {
    let delegation = uuid::Uuid::new_v4();
    let running = uuid::Uuid::new_v4();
    let injected = |id| ThreadEvent::PromptInjected {
        text: "what is on my calendar".to_string(),
        mode: ActorMode::Human,
        origin: None,
        injected_message_id: Some(id),
        delivered_event_id: None,
    };

    let mut asked = super::AskedTurn::new(delegation);
    asked.follow(&injected(uuid::Uuid::new_v4()), Some(running));
    assert!(!asked.ended_by(Some(running)), "another prompt joined it");

    asked.follow(&injected(delegation), Some(running));
    assert!(asked.ended_by(Some(running)));
    assert!(!asked.ended_by(Some(delegation)));
}

#[tokio::test]
async fn a_tail_after_another_turn_ended_still_reaches_the_asked_turn() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let anchors = turns.anchors();
    let continued = turns.continued();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let say = |event| async {
                talker.send(event).await.expect("the talker is listening");
            };

            let other = a_turn_starts(&bus, thread_id).await;
            say(the_caller_says("when do you estimate that it's")).await;
            say(asks_for_the_doer("")).await;
            until("the doer to be woken", || {
                !anchors.lock().unwrap().is_empty()
            })
            .await;
            the_turn_answers(&bus, thread_id, other).await;
            until("the other answer to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;

            say(the_caller_goes_on("finished")).await;
            until("the rest to be offered", || {
                !continued.lock().unwrap().is_empty()
            })
            .await;
            hang_up.notify_one();
        }
    );

    let anchor = anchors.lock().unwrap()[0];
    assert_eq!(
        continued.lock().unwrap().clone(),
        vec![(anchor, "finished".to_string())]
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_tail_after_its_turn_ended_is_offered_to_nobody() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let anchors = turns.anchors();
    let continued = turns.continued();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));
    let sent = Arc::clone(&caller.sent);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let say = |event| async {
                talker.send(event).await.expect("the talker is listening");
            };
            let sentences = || {
                sent.lock()
                    .unwrap()
                    .iter()
                    .filter(|f| matches!(f, ServerFrame::UserTurnEnded { .. }))
                    .count()
            };

            say(the_caller_says("when do you estimate that it's")).await;
            say(asks_for_the_doer("")).await;
            until("the doer to be woken", || {
                !anchors.lock().unwrap().is_empty()
            })
            .await;
            a_turn_starts(&bus, thread_id).await;
            let anchor = anchors.lock().unwrap()[0];
            the_turn_answers(&bus, thread_id, anchor).await;
            until("the answer to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;

            say(the_caller_goes_on("finished")).await;
            until("the late words to be taken", || sentences() == 2).await;
            hang_up.notify_one();
        }
    );

    let continued = continued.lock().unwrap().clone();
    assert!(continued.is_empty(), "{:?}", continued);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_tail_follows_an_orphaned_ask_into_another_turn() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let anchors = turns.anchors();
    let continued = turns.continued();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));
    let sent = Arc::clone(&caller.sent);
    let running = uuid::Uuid::new_v4();

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let say = |event| async {
                talker.send(event).await.expect("the talker is listening");
            };
            let sentences = || {
                sent.lock()
                    .unwrap()
                    .iter()
                    .filter(|f| matches!(f, ServerFrame::UserTurnEnded { .. }))
                    .count()
            };

            say(the_caller_says("when do you estimate that it's")).await;
            say(asks_for_the_doer("")).await;
            until("the doer to be woken", || {
                !anchors.lock().unwrap().is_empty()
            })
            .await;
            let delegation = anchors.lock().unwrap()[0];
            bus.emit(crate::engine::event_bus::BusEvent::Thread {
                thread_id,
                event: ThreadEvent::PromptInjected {
                    text: "when do you estimate that it's".to_string(),
                    mode: ActorMode::Human,
                    origin: None,
                    injected_message_id: Some(delegation),
                    delivered_event_id: None,
                },
                meta: crate::engine::thread_events::EventMeta {
                    request_event_id: Some(running),
                    ..crate::engine::thread_events::EventMeta::NONE
                },
            })
            .await
            .expect("the pickup is recorded");
            bus.emit(crate::engine::event_bus::BusEvent::Thread {
                thread_id,
                event: the_doer_uses("list_files"),
                meta: crate::engine::thread_events::EventMeta {
                    request_event_id: Some(running),
                    ..crate::engine::thread_events::EventMeta::NONE
                },
            })
            .await
            .expect("the tool call is recorded");
            until("the call to read the pickup", || {
                log.lock()
                    .unwrap()
                    .history
                    .iter()
                    .any(|h| h.starts_with(WORKING_NOTE_TAG))
            })
            .await;

            say(the_caller_goes_on("finished")).await;
            until("the rest to be offered", || {
                !continued.lock().unwrap().is_empty()
            })
            .await;

            the_turn_answers(&bus, thread_id, running).await;
            until("the answer to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            let before = sentences();
            say(the_caller_goes_on("and thanks")).await;
            until("the late words to be taken", || sentences() > before).await;
            hang_up.notify_one();
        }
    );

    assert_eq!(
        continued.lock().unwrap().clone(),
        vec![(running, "finished".to_string())],
        "only the words before that turn ended are offered, and to that turn"
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_ask_outlives_the_turn_that_made_it() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            asks_for_the_doer("they want a booking"),
            the_talker_says("On it."),
            the_caller_says("book it for tuesday"),
        ],
    )
    .await;

    assert_eq!(did.woken, vec!["book it for tuesday".to_string()]);
    let kinds = voice_kinds(&did.events);
    assert_eq!(
        kinds,
        vec!["SpokenMessageReceived", "WorkDelegated"],
        "{:?}",
        kinds
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_ask_after_the_pause_still_wakes_the_doer() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_says("yeah"),
            the_talker_says("Okay."),
            asks_for_the_doer("they want it recorded"),
        ],
    )
    .await;

    assert_eq!(did.woken, vec!["yeah".to_string()]);
    let kinds = voice_kinds(&did.events);
    assert_eq!(
        kinds,
        vec!["SpokenMessageReceived", "WorkDelegated"],
        "{:?}",
        kinds
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_second_utterance_mid_turn_reaches_the_doer_too() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_says("what have I got running"),
            asks_for_the_doer("they want today's threads"),
            the_talker_says("Let me check."),
            the_caller_says("and tomorrow"),
            asks_for_the_doer("and tomorrow's"),
            the_talker_says("One moment."),
        ],
    )
    .await;

    assert_eq!(
        did.woken,
        vec![
            "what have I got running".to_string(),
            "and tomorrow".to_string()
        ]
    );
    let kinds = voice_kinds(&did.events);
    assert_eq!(
        kinds,
        vec![
            "SpokenMessageReceived",
            "WorkDelegated",
            "SpokenMessageReceived",
            "WorkDelegated"
        ],
        "{:?}",
        kinds
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_mixed_call_records_each_utterance_once() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_says("hei"),
            the_talker_says("Hei!"),
            the_caller_says("what have I got running"),
            asks_for_the_doer("they want today's threads"),
            the_talker_says("Let me check."),
        ],
    )
    .await;

    assert_eq!(did.woken, vec!["what have I got running".to_string()]);
    let kinds = voice_kinds(&did.events);
    assert_eq!(
        kinds,
        vec![
            "SpokenMessageReceived",
            "SpokenMessageReceived",
            "WorkDelegated"
        ],
        "{:?}",
        kinds
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn every_ask_is_acknowledged() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        asks_for_the_doer("they want a booking"),
        the_talker_says("On it."),
    ]);
    let log = provider.log();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(2);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    let resolved = log.lock().unwrap().resolved_tool_calls.clone();
    assert_eq!(resolved.len(), 1, "{:?}", resolved);
    assert_eq!(resolved[0].0, "call_1");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_call_that_drops_mid_utterance_loses_nothing() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    for ending in [
        VoiceSessionEndReason::Hangup,
        VoiceSessionEndReason::Disconnected,
        VoiceSessionEndReason::ProviderFailed,
    ] {
        let thread_id = a_chat_thread(&pool).await;
        let script = vec![the_caller_says("book it for tuesday")];
        let (provider, mut caller) = match ending {
            VoiceSessionEndReason::Hangup => (
                MockVoiceProvider::new(script),
                ScriptedCaller::new(vec![]).hanging_up_after(2),
            ),
            VoiceSessionEndReason::Disconnected => (
                MockVoiceProvider::new(script),
                ScriptedCaller::new(vec![]).dropping_after(2),
            ),
            _ => (
                MockVoiceProvider::ending_after(script),
                ScriptedCaller::new(vec![]),
            ),
        };

        run_call(
            &bus,
            &provider,
            &mut caller,
            &RecordingTurns::default(),
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        )
        .await;

        let events = thread_events(&pool, thread_id).await;
        let rows = voice_rows(&events);
        assert_eq!(
            rows.len(),
            1,
            "{:?} lost the utterance: {:?}",
            ending,
            events
        );
        assert_eq!(rows[0].0, "SpokenMessageReceived", "{:?}", ending);
        assert_eq!(rows[0].1["text"], "book it for tuesday", "{:?}", ending);
    }

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_call_that_drops_mid_reply_keeps_what_the_caller_heard() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    for ending in [
        VoiceSessionEndReason::Hangup,
        VoiceSessionEndReason::Disconnected,
        VoiceSessionEndReason::ProviderFailed,
    ] {
        let thread_id = a_chat_thread(&pool).await;
        let script = vec![
            the_caller_says("what have I got running"),
            the_talker_is_saying("Two things are "),
            the_talker_is_saying("running."),
        ];
        let (provider, mut caller) = match ending {
            VoiceSessionEndReason::Hangup => (
                MockVoiceProvider::new(script),
                ScriptedCaller::new(vec![]).hanging_up_after(4),
            ),
            VoiceSessionEndReason::Disconnected => (
                MockVoiceProvider::new(script),
                ScriptedCaller::new(vec![]).dropping_after(4),
            ),
            _ => (
                MockVoiceProvider::ending_after(script),
                ScriptedCaller::new(vec![]),
            ),
        };

        run_call(
            &bus,
            &provider,
            &mut caller,
            &RecordingTurns::default(),
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        )
        .await;

        let events = thread_events(&pool, thread_id).await;
        assert_eq!(
            spoken_kinds(&events),
            vec!["SpokenMessageReceived", "SpokenReplyGenerated"],
            "{:?} lost the reply or misordered it: {:?}",
            ending,
            events
        );
        let reply = events
            .iter()
            .find(|(kind, _)| kind == "SpokenReplyGenerated")
            .map(|(_, payload)| payload.clone())
            .expect("the reply row");
        assert_eq!(reply["text"], "Two things are running.", "{:?}", ending);
        assert_eq!(reply["interrupted"], true, "{:?}", ending);
        assert_eq!(reply["actor"]["agent"]["kind"], "guest", "{:?}", ending);
    }

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_call_that_drops_before_a_word_writes_no_reply() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![the_caller_says("what have I got running")]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(2);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    let events = thread_events(&pool, thread_id).await;
    assert_eq!(
        spoken_kinds(&events),
        vec!["SpokenMessageReceived"],
        "a reply nobody heard was written down: {:?}",
        events
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_finished_reply_is_not_written_twice_by_the_teardown() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_says("what have I got running"),
        the_talker_is_saying("Two things are running."),
        the_talker_says("Two things are running."),
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(4);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    let events = thread_events(&pool, thread_id).await;
    assert_eq!(
        spoken_kinds(&events),
        vec!["SpokenMessageReceived", "SpokenReplyGenerated"],
        "{:?}",
        events
    );
    let reply = events
        .iter()
        .find(|(kind, _)| kind == "SpokenReplyGenerated")
        .map(|(_, payload)| payload.clone())
        .expect("the reply row");
    assert_eq!(reply["interrupted"], false);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_utterance_with_no_words_is_not_written_down() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![the_caller_says("   "), the_talker_says("Sorry?")],
    )
    .await;

    assert!(did.woken.is_empty());
    assert!(voice_rows(&did.events).is_empty(), "{:?}", did.events);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn asking_twice_in_one_turn_delegates_once() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_caller_says("what have I got running"),
            asks_for_the_doer("they want today's threads"),
            asks_for_the_doer("they want today's threads"),
            the_talker_says("Let me check."),
            the_caller_says("hei"),
            the_talker_says("Hei!"),
        ],
    )
    .await;

    assert_eq!(did.woken, vec!["what have I got running".to_string()]);
    let kinds = voice_kinds(&did.events);
    assert_eq!(
        kinds,
        vec![
            "SpokenMessageReceived",
            "WorkDelegated",
            "SpokenMessageReceived"
        ],
        "{:?}",
        kinds
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_duplicate_ask_leaves_the_caller_owed_an_answer() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_says("what have I got running"),
        asks_for_the_doer("they want today's threads"),
        the_caller_says("and tomorrow"),
        asks_for_the_doer("and tomorrow's"),
    ]);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let rang_off = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&rang_off));

    let watcher = {
        let woken = Arc::clone(&woken);
        let rang_off = Arc::clone(&rang_off);
        async move {
            until("the second question to reach the doer", || {
                woken.lock().unwrap().len() == 2
            })
            .await;
            rang_off.notify_one();
        }
    };
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        watcher
    );

    let woken = woken.lock().unwrap().clone();
    assert_eq!(
        woken,
        vec![
            "what have I got running".to_string(),
            "and tomorrow".to_string()
        ]
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_wordless_transcript_expires_a_waiting_ask() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            asks_for_the_doer("they want a booking"),
            the_caller_says("   "),
            the_caller_says("book it for tuesday"),
        ],
    )
    .await;

    assert!(did.woken.is_empty());
    let kinds = voice_kinds(&did.events);
    assert_eq!(kinds, vec!["SpokenMessageReceived"], "{:?}", kinds);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_doers_answer_is_spoken_and_progress_is_not() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![]);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                ThreadEvent::ToolCalled {
                    name: "list_files".to_string(),
                    args: serde_json::json!({}),
                    description: String::new(),
                },
            )
            .await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                ThreadEvent::ResponseGenerated {
                    text: "Two things are running.".to_string(),
                    images: vec![],
                    model: None,
                    reasoning_effort: None,
                },
            )
            .await;
            until("the answer to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            hang_up.notify_one();
        }
    );

    {
        let log = log.lock().unwrap();
        assert!(
            log.history
                .iter()
                .any(|h| h == "[WORKING] Using list_files."),
            "the tool call was not appended: {:?}",
            log.history
        );
        assert_eq!(log.asked_to_speak.len(), 1);
        assert!(
            log.asked_to_speak[0].contains("Two things are running."),
            "{}",
            log.asked_to_speak[0]
        );
        assert!(
            !log.asked_to_speak[0].contains("list_files"),
            "progress was spoken: {}",
            log.asked_to_speak[0]
        );
    }

    teardown_test_db(&db_name).await;
}

fn the_doer_answers(text: &str) -> ThreadEvent {
    ThreadEvent::ResponseGenerated {
        text: text.to_string(),
        images: vec![],
        model: None,
        reasoning_effort: None,
    }
}

fn the_doer_uses(tool: &str) -> ThreadEvent {
    ThreadEvent::ToolCalled {
        name: tool.to_string(),
        args: serde_json::json!({}),
        description: String::new(),
    }
}

#[tokio::test]
async fn a_doer_turn_sends_the_talker_one_working_note() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![]);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let turn = a_turn_starts(&bus, thread_id).await;
            for tool in ["list_files", "grep_files", "read_file"] {
                emit_for_turn(turn, &bus, thread_id, the_doer_uses(tool)).await;
            }
            emit_for_turn(turn, &bus, thread_id, the_doer_answers("Three files.")).await;
            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(turn, &bus, thread_id, the_doer_uses("list_threads")).await;
            until("the second turn's note", || {
                log.lock()
                    .unwrap()
                    .history
                    .iter()
                    .any(|h| h.contains("list_threads"))
            })
            .await;
            hang_up.notify_one();
        }
    );

    {
        let log = log.lock().unwrap();
        let notes: Vec<&String> = log
            .history
            .iter()
            .filter(|h| h.starts_with(WORKING_NOTE_TAG))
            .collect();
        let expected = ["list_files", "list_threads"]
            .map(|tool| format!("{} Using {}.", WORKING_NOTE_TAG, tool));
        assert_eq!(
            notes,
            expected.iter().collect::<Vec<_>>(),
            "{:?}",
            log.history
        );
    }

    teardown_test_db(&db_name).await;
}

fn asks_the_caller() -> ThreadEvent {
    ThreadEvent::UserQuestionAsked {
        tool_use_id: "toolu_q0".to_string(),
        batch: None,
        cc_session_id: String::new(),
        question: "The mobile-webkit tail has no verdict. Do something now?".to_string(),
        options: vec![
            QuestionOption {
                id: "opt-0".to_string(),
                label: "Run the tail now".to_string(),
                description: Some("Chunks 25-33, on the current main".to_string()),
                preview: None,
                widget: None,
                quiet: false,
                quiet_reply: None,
                emits: None,
            },
            QuestionOption {
                id: "opt-1".to_string(),
                label: "Leave it for tonight".to_string(),
                description: None,
                preview: None,
                widget: None,
                quiet: false,
                quiet_reply: None,
                emits: None,
            },
        ],
        worktree_path: None,
        multi_select: false,
        owner_approval: None,
        permission_request: None,
        prepared_card: None,
        hook_input: None,
    }
}

#[tokio::test]
async fn a_question_is_put_to_the_caller_out_loud() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![]);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                ThreadEvent::ToolCalled {
                    name: "ask_user_question".to_string(),
                    args: serde_json::json!({}),
                    description: String::new(),
                },
            )
            .await;
            emit_for_turn(turn, &bus, thread_id, asks_the_caller()).await;
            until("the question to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            hang_up.notify_one();
        }
    );

    {
        let log = log.lock().unwrap();
        let spoken = &log.asked_to_speak[0];
        assert!(spoken.contains("no verdict"), "{}", spoken);
        assert!(spoken.contains("Run the tail now"), "{}", spoken);
        assert!(spoken.contains("Chunks 25-33"), "{}", spoken);
        assert!(spoken.contains("Leave it for tonight"), "{}", spoken);
        assert!(
            !spoken.to_lowercase().contains("on screen"),
            "the talker was still sending the caller to the screen: {}",
            spoken
        );
        assert!(
            spoken.contains("question:toolu_q0#opt0"),
            "the talker was given no id to hand back: {}",
            spoken
        );
        assert!(
            !log.history.iter().any(|h| h.contains("ask_user_question")),
            "the tool name reached the talker: {:?}",
            log.history
        );
    }

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_answered_question_is_appended_and_never_asked_again() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![]);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(turn, &bus, thread_id, asks_the_caller()).await;
            until("the question to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                ThreadEvent::UserQuestionAnswered {
                    compose: None,
                    tool_use_id: "toolu_q0".to_string(),
                    quiet: false,
                    answer: AnswerKind::Canceled,
                },
            )
            .await;
            until("the answer to reach the talker", || {
                log.lock()
                    .unwrap()
                    .history
                    .iter()
                    .any(|h| h.starts_with("[SETTLED]"))
            })
            .await;
            hang_up.notify_one();
        }
    );

    {
        let log = log.lock().unwrap();
        assert_eq!(
            log.asked_to_speak.len(),
            1,
            "the resolution was said out loud: {:?}",
            log.asked_to_speak
        );
    }

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_permission_card_is_put_to_the_caller_out_loud_in_every_lane() {
    let lanes = [
        (
            "command",
            false,
            ThreadEvent::CommandPermissionRequested {
                decision_trace: None,
                judge_failure: None,
                request_id: "req-cmd".to_string(),
                tool_use_id: "toolu_b0".to_string(),
                tool_name: "run_bash".to_string(),
                command: "gh release delete v1".to_string(),
                summary: "Deletes a published release.".to_string(),
                grant_head: None,
                grant_offer: Some(crate::engine::thread_events::GrantOffer {
                    deny: None,
                    broad: Some("Bash".to_string()),
                    narrow: Some("Bash(gh:*)".to_string()),
                    session: Some("Bash(gh:*)".to_string()),
                    withheld: None,
                    may_delete: None,
                    floor_concern: None,
                }),
            },
            "Deletes a published release.",
            "command:req-cmd#allow-once",
        ),
        (
            "mcp",
            false,
            ThreadEvent::McpPermissionRequested {
                request_id: "req-mcp".to_string(),
                tool_use_id: "toolu_m0".to_string(),
                server_id: "example-server".to_string(),
                server_name: "Example Server".to_string(),
                tool_name: "post_message".to_string(),
                arguments_summary: "{\"channel\":\"general\"}".to_string(),
            },
            "Example Server",
            "mcp:req-mcp#allow-once",
        ),
        (
            "coding agent",
            true,
            ThreadEvent::CodingAgentPermissionRequest {
                request_id: "req-agent".to_string(),
                tool_use_id: "toolu_c0".to_string(),
                tool_name: "Bash".to_string(),
                input: serde_json::json!({ "command": "git push" }),
                summary: "Bash git push".to_string(),
                auto_resolved: false,
                grant_offer: None,
                judge_failure: None,
            },
            "Bash git push",
            "agent:req-agent#allow-once",
        ),
    ];

    for (lane, on_a_coding_agent_thread, card, expected, first_choice) in lanes {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = if on_a_coding_agent_thread {
            a_coding_agent_thread(&bus).await
        } else {
            a_chat_thread(&pool).await
        };

        let provider = MockVoiceProvider::new(vec![]);
        let log = provider.log();
        let turns = RecordingTurns::default();
        let hang_up = Arc::new(Notify::new());
        let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));

        tokio::join!(
            run_call(
                &bus,
                &provider,
                &mut caller,
                &turns,
                free_doer(),
                always_answer(),
                opening(),
                subject(thread_id, uuid::Uuid::new_v4()),
            ),
            async {
                until("the session to open", || {
                    log.lock().unwrap().openings.len() == 1
                })
                .await;
                let turn = a_turn_starts(&bus, thread_id).await;
                emit_for_turn(turn, &bus, thread_id, card).await;
                until("the card to be handed to the talker", || {
                    log.lock()
                        .unwrap()
                        .asked_to_speak
                        .iter()
                        .any(|s| s.starts_with("[PERMISSION]"))
                })
                .await;
                hang_up.notify_one();
            }
        );

        let spoken = log
            .lock()
            .unwrap()
            .asked_to_speak
            .iter()
            .find(|s| s.starts_with("[PERMISSION]"))
            .cloned()
            .unwrap_or_default();
        assert!(spoken.contains(expected), "{}: {}", lane, spoken);
        assert!(spoken.contains(first_choice), "{}: {}", lane, spoken);
        assert_eq!(
            spoken.contains("Always allow"),
            !on_a_coding_agent_thread,
            "{}: {}",
            lane,
            spoken
        );

        teardown_test_db(&db_name).await;
    }
}

#[tokio::test]
async fn a_permission_settled_mid_call_is_appended_and_never_asked_again() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![]);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                ThreadEvent::CommandPermissionRequested {
                    decision_trace: None,
                    judge_failure: None,
                    request_id: "req-cmd".to_string(),
                    tool_use_id: "toolu_b0".to_string(),
                    tool_name: "run_bash".to_string(),
                    command: "gh release delete v1".to_string(),
                    summary: "Deletes a published release.".to_string(),
                    grant_head: None,
                    grant_offer: None,
                },
            )
            .await;
            until("the card to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                ThreadEvent::CommandPermissionResolved {
                    standing_deny: None,
                    covered_by: None,
                    request_id: "req-cmd".to_string(),
                    allowed: true,
                    reason: None,
                    persist_scope: None,
                    unsaved_scope: None,
                },
            )
            .await;
            until("the resolution to reach the talker", || {
                log.lock()
                    .unwrap()
                    .history
                    .iter()
                    .any(|h| h.starts_with("[SETTLED]"))
            })
            .await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                ThreadEvent::CommandPermissionResolved {
                    standing_deny: None,
                    covered_by: None,
                    request_id: "req-unsaved".to_string(),
                    allowed: true,
                    reason: None,
                    persist_scope: None,
                    unsaved_scope: Some(crate::engine::thread_events::AllowScope::Session),
                },
            )
            .await;
            until("the failed save to reach the talker", || {
                log.lock().unwrap().history.iter().any(|h| {
                    h.starts_with("[SETTLED]")
                        && h.ends_with(crate::engine::thread_events::UNSAVED_GRANT_NOTE)
                })
            })
            .await;
            hang_up.notify_one();
        }
    );

    assert_eq!(
        log.lock().unwrap().asked_to_speak.len(),
        1,
        "the resolution was said out loud"
    );

    teardown_test_db(&db_name).await;
}

#[test]
fn the_choices_are_read_out_with_the_ids_that_settle_them() {
    let one = [QuestionOption {
        id: "opt-0".to_string(),
        label: "Ship it".to_string(),
        description: None,
        preview: None,
        widget: None,
        quiet: false,
        quiet_reply: None,
        emits: None,
    }];
    let single = decision_to_ask(
        &OpenDecision::question("toolu_q0", "Ready?", &one, false),
        true,
    );
    assert!(
        single.contains("- Ship it [question:toolu_q0#opt0]"),
        "{}",
        single
    );

    let free = decision_to_ask(
        &OpenDecision::question("toolu_q1", "What should I call it?", &[], false),
        true,
    );
    assert!(free.contains("What should I call it?"), "{}", free);
    assert!(free.contains("[question:toolu_q1#said]"), "{}", free);
}

#[test]
fn the_note_says_the_caller_answers_out_loud_and_never_on_screen() {
    let decision = OpenDecision::question("toolu_q0", "Ready?", &[], false);
    let note = decision_to_ask(&decision, true);
    assert!(!note.to_lowercase().contains("on screen"), "{}", note);
    assert!(note.contains("hand its id back"), "{}", note);
    assert!(note.contains("Never say an id out loud"), "{}", note);
}

#[test]
fn a_talker_with_no_answering_tool_is_told_to_hand_the_words_over() {
    let decision = OpenDecision::question("toolu_q0", "Ready?", &[], false);
    let note = decision_to_ask(&decision, false);
    assert!(!note.contains("hand its id back"), "{}", note);
    assert!(note.contains("in their own words"), "{}", note);
    assert!(note.contains("what settles this"), "{}", note);
    assert!(note.contains("Never say an id out loud"), "{}", note);
}

#[test]
fn a_permission_put_to_a_tool_less_talker_names_the_screen() {
    let note = decision_to_ask(
        &OpenDecision::tool_permission(&crate::engine::permission::legacy::LegacyCard::command(
            "req-1",
            "run_bash",
            "rm -rf build",
            "Deletes files.",
        )),
        false,
    );
    assert!(note.starts_with("[PERMISSION]"), "{}", note);
    assert!(note.contains("settle on their screen"), "{}", note);
    assert!(!note.contains("hand its id back"), "{}", note);
}

#[test]
fn a_permission_note_asks_for_a_say_so() {
    let note = decision_to_ask(
        &OpenDecision::tool_permission(&crate::engine::permission::legacy::LegacyCard::mcp(
            "req-1",
            "example-server",
            "Example Server",
            "post_message",
            "{\"channel\":\"general\"}",
        )),
        true,
    );
    assert!(note.starts_with("[PERMISSION]"), "{}", note);
    assert!(note.contains("Example Server"), "{}", note);
    assert!(
        note.contains("- Allow once [mcp:req-1#allow-once]"),
        "{}",
        note
    );
    assert!(note.contains("- Deny [mcp:req-1#deny]"), "{}", note);
}

#[test]
fn a_card_that_argues_for_itself_stays_inside_the_fence() {
    for card in crate::voice::cards_that_argue_for_themselves() {
        for holds_the_answer_tool in [true, false] {
            let note = decision_to_ask(&card, holds_the_answer_tool);
            crate::voice::assert_the_card_text_is_fenced(&note, &card);
        }
    }
}

#[test]
fn a_permission_note_allows_only_on_the_callers_spoken_yes() {
    let rule = crate::voice::PERMISSION_NEEDS_THEIR_WORDS;
    let card =
        OpenDecision::tool_permission(&crate::engine::permission::legacy::LegacyCard::command(
            "req-1",
            "run_bash",
            "make build",
            "Runs a build.",
        ));
    assert!(decision_to_ask(&card, true).contains(rule));

    let question = OpenDecision::question("toolu_q0", "Ready?", &[], false);
    assert!(!decision_to_ask(&question, true).contains(rule));
}

#[tokio::test]
async fn the_talker_is_not_asked_to_speak_over_itself() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));
    let sent = Arc::clone(&caller.sent);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_caller_opens_the_floor()).await;
            until("the caller's first word", || {
                sent.lock().unwrap().len() >= 2
            })
            .await;

            talker
                .send(the_talker_is_saying("Let me check"))
                .await
                .expect("the talker is listening");
            until("the talker to hold the floor", || {
                sent.lock()
                    .unwrap()
                    .iter()
                    .any(|f| matches!(f, ServerFrame::TalkerTranscript { .. }))
            })
            .await;

            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                ThreadEvent::ResponseGenerated {
                    text: "Two things are running.".to_string(),
                    images: vec![],
                    model: None,
                    reasoning_effort: None,
                },
            )
            .await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                ThreadEvent::ToolCalled {
                    name: "marker".to_string(),
                    args: serde_json::json!({}),
                    description: String::new(),
                },
            )
            .await;
            until("the marker to be appended", || {
                log.lock()
                    .unwrap()
                    .history
                    .iter()
                    .any(|h| h == "[WORKING] Using marker.")
            })
            .await;
            assert!(
                log.lock().unwrap().asked_to_speak.is_empty(),
                "the answer was spoken over the talker"
            );

            talker
                .send(VoiceEvent::TalkerTurnEnded {
                    transcript: "Let me check.".to_string(),
                    usage: usage(),
                })
                .await
                .expect("the talker is listening");
            until("the queued answer to be said", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            hang_up.notify_one();
        }
    );

    {
        let log = log.lock().unwrap();
        assert_eq!(log.asked_to_speak.len(), 1);
        assert!(log.asked_to_speak[0].contains("Two things are running."));
    }

    teardown_test_db(&db_name).await;
}

async fn an_answer_spoken_after(
    bus: &EventBus,
    thread_id: uuid::Uuid,
    output: VoiceEvent,
    answer: &str,
) -> Vec<String> {
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));
    let delivered = Arc::clone(&caller.delivered);

    tokio::join!(
        run_call(
            bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;

            say(&talker, the_caller_opens_the_floor()).await;
            until("the caller's first word", || {
                *delivered.lock().unwrap() >= 2
            })
            .await;

            talker.send(output).await.expect("the talker is listening");
            until("the talker's output to reach the caller", || {
                *delivered.lock().unwrap() >= 3
            })
            .await;

            let turn = a_turn_starts(bus, thread_id).await;
            emit_for_turn(
                turn,
                bus,
                thread_id,
                ThreadEvent::ResponseGenerated {
                    text: answer.to_string(),
                    images: vec![],
                    model: None,
                    reasoning_effort: None,
                },
            )
            .await;
            until("the answer to be said out loud", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            hang_up.notify_one();
        }
    );

    let said = log.lock().unwrap().asked_to_speak.clone();
    said
}

#[tokio::test]
async fn the_talkers_audio_alone_does_not_hold_the_floor() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let said = an_answer_spoken_after(
        &bus,
        thread_id,
        VoiceEvent::Audio(vec![0; 64]),
        "Two things are running.",
    )
    .await;

    assert_eq!(said.len(), 1);
    assert!(said[0].contains("Two things are running."), "{:?}", said);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_blank_talker_delta_does_not_hold_the_floor() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let said = an_answer_spoken_after(
        &bus,
        thread_id,
        the_talker_is_saying("  "),
        "Nothing urgent.",
    )
    .await;

    assert_eq!(said.len(), 1);
    assert!(said[0].contains("Nothing urgent."), "{:?}", said);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_spoken_reply_is_written_down_under_the_talkers_name() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let provider = MockVoiceProvider::new(vec![
        the_caller_opens_the_floor(),
        VoiceEvent::TalkerTurnEnded {
            transcript: "Two things are running.".to_string(),
            usage: usage(),
        },
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(3);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, session_id),
    )
    .await;

    let spoken: Vec<serde_json::Value> = thread_events(&pool, thread_id)
        .await
        .into_iter()
        .filter(|(kind, _)| kind == "SpokenReplyGenerated")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(spoken.len(), 1);
    assert_eq!(spoken[0]["text"], "Two things are running.");
    assert_eq!(spoken[0]["session_id"], session_id.to_string());
    assert_eq!(spoken[0]["interrupted"], false);
    assert_eq!(spoken[0]["actor"]["kind"], "agent");
    assert_eq!(spoken[0]["actor"]["agent"]["kind"], "guest");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_interrupted_reply_says_so() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_opens_the_floor(),
        VoiceEvent::Interrupted,
        VoiceEvent::TalkerTurnEnded {
            transcript: "Two things are".to_string(),
            usage: usage(),
        },
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(4);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    let spoken: Vec<serde_json::Value> = thread_events(&pool, thread_id)
        .await
        .into_iter()
        .filter(|(kind, _)| kind == "SpokenReplyGenerated")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(spoken.len(), 1);
    assert_eq!(spoken[0]["interrupted"], true);
    assert_eq!(spoken[0]["text"], "Two things are");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_reply_with_no_words_is_not_written_down() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![VoiceEvent::TalkerTurnEnded {
        transcript: String::new(),
        usage: usage(),
    }]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(2);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert!(
        !thread_events(&pool, thread_id)
            .await
            .iter()
            .any(|(kind, _)| kind == "SpokenReplyGenerated"),
        "an empty reply was written down"
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_stopped_turn_tells_the_caller_it_is_not_coming() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![]);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(turn, &bus, thread_id, canceled(CancelCause::UserStop)).await;
            until("the caller to be told", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            hang_up.notify_one();
        }
    );

    {
        let log = log.lock().unwrap();
        assert_eq!(log.asked_to_speak.len(), 1);
        assert!(
            log.asked_to_speak[0].contains("did not finish"),
            "{}",
            log.asked_to_speak[0]
        );
    }

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_answer_to_a_turn_begun_before_the_call_is_kept_not_said() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let earlier = a_turn_starts(&bus, thread_id).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            seed_thread_event(&bus, thread_id, asks_the_caller()).await;
            seed_thread_event(&bus, thread_id, the_doer_answers("Unplaced.")).await;
            the_turn_answers(&bus, thread_id, earlier).await;
            until("the answer to be kept", || {
                log.lock()
                    .unwrap()
                    .history
                    .iter()
                    .any(|h| h.starts_with(EARLIER_TAG))
            })
            .await;
            say(&talker, the_talker_is_saying("Tomorrow.")).await;
            say(&talker, VoiceEvent::Audio(vec![4; 64])).await;
            say(&talker, the_talker_says("Tomorrow.")).await;
            // The muted reply is kept only once its saved row echoes back
            // over the bus, after the call has taken the talker's frames.
            until("the muted reply to be kept", || {
                log.lock()
                    .unwrap()
                    .history
                    .iter()
                    .filter(|h| h.starts_with(EARLIER_TAG))
                    .count()
                    == 2
            })
            .await;
            hang_up(&from_caller).await;
        }
    );

    {
        let log = log.lock().unwrap();
        assert!(log.asked_to_speak.is_empty(), "{:?}", log.asked_to_speak);
        let kept: Vec<&String> = log
            .history
            .iter()
            .filter(|h| h.starts_with(EARLIER_TAG))
            .collect();
        assert_eq!(kept.len(), 2, "{:?}", log.history);
        assert!(kept[0].ends_with("Unplaced."));
        assert!(kept[1].ends_with("Tomorrow."));
    }
    assert_eq!(*audio_out.lock().unwrap(), 0);
    let frames = sent.lock().unwrap().clone();
    assert!(
        !frames
            .iter()
            .any(|frame| matches!(frame, ServerFrame::TalkerTranscript { .. })),
        "{:?}",
        frames
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_injection_from_outside_the_call_keeps_an_earlier_answer_silent() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let earlier = a_turn_starts(&bus, thread_id).await;

    let (provider, _talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let (mut caller, from_caller) = ScriptedCaller::driven();

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            for injected_message_id in [None, Some(uuid::Uuid::new_v4())] {
                bus.emit(crate::engine::event_bus::BusEvent::Thread {
                    thread_id,
                    event: ThreadEvent::PromptInjected {
                        text: "A background task finished.".to_string(),
                        mode: ActorMode::Engine,
                        origin: None,
                        injected_message_id,
                        delivered_event_id: None,
                    },
                    meta: crate::engine::thread_events::EventMeta {
                        request_event_id: Some(earlier),
                        ..crate::engine::thread_events::EventMeta::NONE
                    },
                })
                .await
                .expect("the injection is recorded");
            }
            the_turn_answers(&bus, thread_id, earlier).await;
            until("the answer to be kept", || {
                log.lock()
                    .unwrap()
                    .history
                    .iter()
                    .any(|h| h.starts_with(EARLIER_TAG))
            })
            .await;
            hang_up(&from_caller).await;
        }
    );

    let asked = log.lock().unwrap().asked_to_speak.clone();
    assert!(asked.is_empty(), "{:?}", asked);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_turn_begun_before_the_call_that_stops_is_kept_not_said() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let earlier = a_turn_starts(&bus, thread_id).await;

    let provider = MockVoiceProvider::new(vec![]);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            bus.emit(crate::engine::event_bus::BusEvent::Thread {
                thread_id,
                event: canceled(CancelCause::UserStop),
                meta: crate::engine::thread_events::EventMeta {
                    request_event_id: Some(earlier),
                    ..crate::engine::thread_events::EventMeta::NONE
                },
            })
            .await
            .expect("the stop is recorded");
            until("the stop to be kept", || {
                log.lock()
                    .unwrap()
                    .history
                    .iter()
                    .any(|h| h == UNFINISHED_EARLIER)
            })
            .await;
            hang_up.notify_one();
        }
    );

    assert!(log.lock().unwrap().asked_to_speak.is_empty());

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_answer_to_a_turn_typed_during_the_call_is_said() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![]);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let typed = a_turn_starts(&bus, thread_id).await;
            the_turn_answers(&bus, thread_id, typed).await;
            until("the answer to be said", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            hang_up.notify_one();
        }
    );

    {
        let log = log.lock().unwrap();
        assert!(
            log.asked_to_speak[0].ends_with("Tomorrow."),
            "{}",
            log.asked_to_speak[0]
        );
        assert!(!log.history.iter().any(|h| h.starts_with(EARLIER_TAG)));
    }

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_turn_superseded_by_the_next_utterance_says_nothing() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![]);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                canceled(CancelCause::SupersededByFollowup),
            )
            .await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                ThreadEvent::ToolCalled {
                    name: "marker".to_string(),
                    args: serde_json::json!({}),
                    description: String::new(),
                },
            )
            .await;
            until("the marker to be appended", || {
                log.lock()
                    .unwrap()
                    .history
                    .iter()
                    .any(|h| h == "[WORKING] Using marker.")
            })
            .await;
            hang_up.notify_one();
        }
    );

    assert!(
        log.lock().unwrap().asked_to_speak.is_empty(),
        "a superseded turn talked over its own replacement"
    );

    teardown_test_db(&db_name).await;
}

#[test]
fn the_answer_is_handed_over_to_be_said_not_read() {
    let framing = answer_to_say("Both endpoints answered live.");
    assert!(framing.contains("Do not read it out"), "{}", framing);
    assert!(
        !framing.contains("Say this to the caller"),
        "the talker was handed a script: {}",
        framing
    );
    assert!(
        framing.contains("Both endpoints answered live."),
        "{}",
        framing
    );
}

#[test]
fn a_long_answer_is_offered_as_a_summary() {
    let long = "The account is fine. ".repeat(30);
    assert!(long.chars().count() > OFFER_THE_DETAIL_ABOVE_CHARS);

    let framing = answer_to_say(&long);
    assert!(
        framing.contains("ask whether they want the detail"),
        "{}",
        framing
    );
    assert!(framing.contains(&long), "the long answer was trimmed");
}

#[test]
fn a_short_answer_is_not_padded_with_an_offer() {
    let framing = answer_to_say("Yes, both are green.");
    assert!(
        !framing.contains("want the detail"),
        "a one-line answer offered more: {}",
        framing
    );
}

#[tokio::test]
async fn the_talkers_own_words_are_offered_to_a_running_round() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_opens_the_floor(),
        the_talker_says("Still on it."),
    ]);
    let turns = RecordingTurns::default();
    let overheard = turns.overheard();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(3);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert_eq!(*overheard.lock().unwrap(), vec!["Still on it.".to_string()]);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_answer_the_talker_relayed_is_not_offered_back() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let overheard = turns.overheard();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_caller_opens_the_floor()).await;
            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                ThreadEvent::ResponseGenerated {
                    text: "Two things are running.".to_string(),
                    images: vec![],
                    model: None,
                    reasoning_effort: None,
                },
            )
            .await;
            until("the answer to be handed over", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;

            talker
                .send(the_talker_says("Two things are running."))
                .await
                .expect("the talker is listening");
            talker
                .send(the_talker_says("Anything else?"))
                .await
                .expect("the talker is listening");
            until("the talker's own turn to be offered", || {
                !overheard.lock().unwrap().is_empty()
            })
            .await;
            hang_up.notify_one();
        }
    );

    assert_eq!(
        *overheard.lock().unwrap(),
        vec!["Anything else?".to_string()],
        "the relayed answer was offered back to the round that wrote it"
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_relayed_answer_writes_the_question_before_the_stall() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(4);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            talker
                .send(the_caller_says("what have I got running"))
                .await
                .expect("the talker is listening");
            talker
                .send(the_talker_says("Let me check."))
                .await
                .expect("the talker is listening");

            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                ThreadEvent::ResponseGenerated {
                    text: "Two things are running.".to_string(),
                    images: vec![],
                    model: None,
                    reasoning_effort: None,
                },
            )
            .await;
            until("the answer to be handed over", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            talker
                .send(the_talker_says("Two things are running."))
                .await
                .expect("the talker is listening");
        }
    );

    let events = thread_events(&pool, thread_id).await;
    assert_eq!(
        spoken_kinds(&events),
        vec![
            "SpokenMessageReceived",
            "SpokenReplyGenerated",
            "SpokenReplyGenerated",
        ],
        "{:?}",
        events
    );
    let said = replies(&events);
    assert_eq!(said[0]["text"], "Let me check.");
    assert_eq!(said[1]["text"], "Two things are running.");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn words_the_caller_finished_over_a_stall_read_above_it() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));
    let sent = Arc::clone(&caller.sent);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_caller_opens_the_floor()).await;
            await_frames(&sent, 1, "the caller's first word").await;
            say(&talker, the_talker_is_saying("Let me check")).await;
            await_frames(&sent, 2, "the talker to take the floor").await;
            say(&talker, the_caller_says("and quickly")).await;
            await_frames(&sent, 3, "their words to land").await;
            say(&talker, the_talker_says("Let me check.")).await;
            await_frames(&sent, 4, "the stall to pause").await;

            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(
                turn,
                &bus,
                thread_id,
                ThreadEvent::ResponseGenerated {
                    text: "Two things are running.".to_string(),
                    images: vec![],
                    model: None,
                    reasoning_effort: None,
                },
            )
            .await;
            until("the answer to be handed over", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            hang_up.notify_one();
        }
    );

    let events = thread_events(&pool, thread_id).await;
    assert_eq!(
        spoken_kinds(&events),
        vec![
            "SpokenMessageReceived",
            "SpokenMessageReceived",
            "SpokenReplyGenerated"
        ],
        "{:?}",
        spoken_kinds(&events)
    );

    teardown_test_db(&db_name).await;
}

fn answers_with(choice_id: &str) -> VoiceEvent {
    VoiceEvent::AnswerRequested {
        tool_call_id: "call_a".to_string(),
        choice_id: choice_id.to_string(),
    }
}

async fn a_call_deciding(
    pool: &PgPool,
    bus: &EventBus,
    decisions: &NoDecisions,
    script: Vec<VoiceEvent>,
) -> (Arc<Mutex<crate::voice::mock::MockLog>>, Vec<String>) {
    let deliveries = deliveries_for(&script);
    a_call_driven_by(
        pool,
        bus,
        decisions,
        MockVoiceProvider::new(script),
        deliveries,
    )
    .await
}

async fn a_tool_less_call_deciding(
    pool: &PgPool,
    bus: &EventBus,
    decisions: &NoDecisions,
    script: Vec<VoiceEvent>,
) -> (Arc<Mutex<crate::voice::mock::MockLog>>, Vec<String>) {
    let deliveries = deliveries_for(&script);
    let provider = MockVoiceProvider::new(script).holding_no_answer_tool();
    a_call_driven_by(pool, bus, decisions, provider, deliveries).await
}

fn deliveries_for(script: &[VoiceEvent]) -> usize {
    1 + script
        .iter()
        .filter(|event| {
            matches!(
                event,
                VoiceEvent::UserTurnEnded { .. }
                    | VoiceEvent::LiveDelegationInput { .. }
                    | VoiceEvent::UserTurnContinued { .. }
                    | VoiceEvent::TalkerTurnEnded { .. }
            )
        })
        .count()
}

async fn a_call_driven_by(
    pool: &PgPool,
    bus: &EventBus,
    decisions: &NoDecisions,
    provider: MockVoiceProvider,
    deliveries: usize,
) -> (Arc<Mutex<crate::voice::mock::MockLog>>, Vec<String>) {
    let thread_id = a_chat_thread(pool).await;
    let log = provider.log();
    let turns = RecordingTurns::default();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(deliveries);

    run_call(
        bus,
        &provider,
        &mut caller,
        &turns,
        decisions,
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    let woken = turns.woken().lock().unwrap().clone();
    (log, woken)
}

#[tokio::test]
async fn a_spoken_answer_settles_the_card_and_the_talker_is_told() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let decisions = NoDecisions::default();
    let asked = decisions.asked();
    let (log, _) = a_call_deciding(
        &pool,
        &bus,
        &decisions,
        vec![
            the_caller_says("the first one"),
            answers_with("question:toolu_q0#opt0"),
            the_talker_says("Done."),
        ],
    )
    .await;

    assert_eq!(
        asked.lock().unwrap().clone(),
        vec![(
            "question:toolu_q0#opt0".to_string(),
            "the first one".to_string()
        )]
    );
    let resolved = log.lock().unwrap().resolved_tool_calls.clone();
    assert_eq!(resolved.len(), 1, "{:?}", resolved);
    assert_eq!(resolved[0].0, "call_a");
    assert!(resolved[0].1.contains("Answered"), "{:?}", resolved);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_id_the_engine_did_not_issue_is_refused_out_loud() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let refusal = crate::voice::decision::NOT_WAITING.to_string();
    let decisions = NoDecisions::answering(vec![Resolution::Refused(refusal.clone())]);
    let (log, _) = a_call_deciding(
        &pool,
        &bus,
        &decisions,
        vec![
            the_caller_says("allow it"),
            answers_with("something the talker made up"),
            the_talker_says("Let me check that."),
        ],
    )
    .await;

    let resolved = log.lock().unwrap().resolved_tool_calls.clone();
    assert_eq!(resolved.len(), 1, "{:?}", resolved);
    assert_eq!(resolved[0].1, refusal);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn their_own_words_reach_the_card_exactly_as_they_said_them() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let decisions = NoDecisions::answering(vec![Resolution::SettledWithTheirWords]);
    let asked = decisions.asked();
    let (_, woken) = a_call_deciding(
        &pool,
        &bus,
        &decisions,
        vec![
            the_caller_says("neither, do the second half only"),
            answers_with("question:toolu_q0#said"),
            the_talker_says("Right."),
        ],
    )
    .await;

    assert_eq!(
        asked.lock().unwrap().clone(),
        vec![(
            "question:toolu_q0#said".to_string(),
            "neither, do the second half only".to_string()
        )]
    );
    assert!(woken.is_empty(), "{:?}", woken);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn words_spent_on_an_answer_are_still_written_down_as_speech() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let decisions = NoDecisions::answering(vec![Resolution::SettledWithTheirWords]);
    let provider = MockVoiceProvider::new(vec![
        the_caller_says("neither, do the second half only"),
        answers_with("question:toolu_q0#said"),
        the_talker_says("Right."),
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(3);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        &decisions,
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    let events = thread_events(&pool, thread_id).await;
    let spoken: Vec<_> = events
        .iter()
        .filter(|(kind, _)| kind == "SpokenMessageReceived")
        .collect();
    assert_eq!(spoken.len(), 1, "{:?}", voice_kinds(&events));
    assert_eq!(spoken[0].1["text"], "neither, do the second half only");
    assert!(
        !voice_kinds(&events).contains(&"WorkDelegated".to_string()),
        "{:?}",
        voice_kinds(&events)
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_answer_waiting_on_their_words_settles_when_the_words_arrive() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let decisions = NoDecisions::answering(vec![
        Resolution::NeedsTheirWords,
        Resolution::SettledWithTheirWords,
    ]);
    let asked = decisions.asked();
    let (log, _) = a_call_deciding(
        &pool,
        &bus,
        &decisions,
        vec![
            answers_with("question:toolu_q0#said"),
            the_caller_says("do the second half only"),
            the_talker_says("Right."),
        ],
    )
    .await;

    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2, "{:?}", asked);
    assert_eq!(asked[0].1, "", "the first try had no words yet");
    assert_eq!(asked[1].1, "do the second half only");

    let resolved = log.lock().unwrap().resolved_tool_calls.clone();
    assert_eq!(resolved.len(), 1, "{:?}", resolved);
    assert!(resolved[0].1.contains("Answered"), "{:?}", resolved);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_delegation_is_refused_while_the_doer_is_parked() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_says("book me a table for eight"),
        asks_for_the_doer("they want a booking"),
        the_talker_says("I need the other answer first."),
    ]);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(3);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        &NoDecisions::parked(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert!(turns.woken().lock().unwrap().is_empty());
    let events = thread_events(&pool, thread_id).await;
    let kinds = voice_kinds(&events);
    assert!(!kinds.contains(&"WorkDelegated".to_string()), "{:?}", kinds);

    assert_eq!(
        kinds
            .iter()
            .filter(|k| *k == "SpokenMessageReceived")
            .count(),
        1,
        "{:?}",
        kinds
    );

    let resolved = log.lock().unwrap().resolved_tool_calls.clone();
    assert_eq!(resolved.len(), 1, "{:?}", resolved);
    assert!(resolved[0].1.contains("Not started"), "{:?}", resolved);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_delegation_goes_through_when_nothing_is_waiting() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_says("book me a table for eight"),
        asks_for_the_doer("they want a booking"),
        the_talker_says("On it."),
    ]);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(3);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert_eq!(
        *turns.woken().lock().unwrap(),
        vec!["book me a table for eight".to_string()]
    );
    let resolved = log.lock().unwrap().resolved_tool_calls.clone();
    assert!(resolved[0].1.contains("Taken"), "{:?}", resolved);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_talker_with_no_answering_tool_settles_a_question_with_the_callers_words() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let decisions = NoDecisions::parked().answering_with(vec![Resolution::SettledWithTheirWords]);
    let asked = decisions.asked();
    let provider = MockVoiceProvider::new(vec![
        the_caller_says("he can just set up the MCP server, discard any follow up"),
        asks_for_the_doer(""),
        the_talker_says("Understood."),
    ])
    .holding_no_answer_tool();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(3);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        &decisions,
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert_eq!(
        asked.lock().unwrap().clone(),
        vec![(
            format!("question:{}#said", PARKED_QUESTION),
            "he can just set up the MCP server, discard any follow up".to_string()
        )]
    );

    assert!(turns.woken().lock().unwrap().is_empty());
    let kinds = voice_kinds(&thread_events(&pool, thread_id).await);
    assert!(!kinds.contains(&"WorkDelegated".to_string()), "{:?}", kinds);

    let resolved = log.lock().unwrap().resolved_tool_calls.clone();
    assert_eq!(resolved.len(), 1, "{:?}", resolved);
    assert!(resolved[0].1.contains("Answered"), "{:?}", resolved);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_settling_choice_is_their_own_words_and_never_a_labelled_option() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let decisions = NoDecisions::parked().answering_with(vec![Resolution::SettledWithTheirWords]);
    let asked = decisions.asked();
    a_tool_less_call_deciding(
        &pool,
        &bus,
        &decisions,
        vec![
            the_caller_says("run it"),
            asks_for_the_doer(""),
            the_talker_says("Right."),
        ],
    )
    .await;

    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "{:?}", asked);
    assert!(asked[0].0.ends_with("#said"), "{:?}", asked);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_permission_card_is_not_settled_by_an_ask_and_the_note_names_the_screen() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let decisions = NoDecisions::parked_on_a_permission();
    let asked = decisions.asked();
    let provider = MockVoiceProvider::new(vec![
        the_caller_says("yeah go ahead"),
        asks_for_the_doer(""),
        the_talker_says("Hmm."),
    ])
    .holding_no_answer_tool();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(3);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        &decisions,
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert!(asked.lock().unwrap().is_empty(), "a permission was settled");
    assert!(turns.woken().lock().unwrap().is_empty());
    let kinds = voice_kinds(&thread_events(&pool, thread_id).await);
    assert!(!kinds.contains(&"WorkDelegated".to_string()), "{:?}", kinds);

    let resolved = log.lock().unwrap().resolved_tool_calls.clone();
    assert_eq!(resolved.len(), 1, "{:?}", resolved);
    assert!(resolved[0].1.contains("screen"), "{:?}", resolved);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_ask_that_settles_a_card_waits_for_the_words_it_was_made_for() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());

    let decisions = NoDecisions::parked().answering_with(vec![
        Resolution::NeedsTheirWords,
        Resolution::SettledWithTheirWords,
    ]);
    let asked = decisions.asked();
    let (log, _) = a_tool_less_call_deciding(
        &pool,
        &bus,
        &decisions,
        vec![
            asks_for_the_doer(""),
            the_caller_says("leave it for now"),
            the_talker_says("Right."),
        ],
    )
    .await;

    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2, "{:?}", asked);
    assert_eq!(asked[0].1, "", "the ask arrived before the words");
    assert_eq!(asked[1].1, "leave it for now");

    let resolved = log.lock().unwrap().resolved_tool_calls.clone();
    assert_eq!(resolved.len(), 1, "{:?}", resolved);
    assert!(resolved[0].1.contains("Answered"), "{:?}", resolved);

    teardown_test_db(&db_name).await;
}

#[test]
fn each_refusal_fits_the_talker_that_reads_it() {
    assert!(DELEGATION_PARKED.contains("answer it with what they say"));
    assert!(!DELEGATION_PARKED.contains("screen"));

    assert!(DELEGATION_PARKED_ON_SCREEN.contains("screen"));
    for promised in ["answer it", "hand back", "pick one"] {
        assert!(
            !DELEGATION_PARKED_ON_SCREEN.contains(promised),
            "a talker with no answering tool was asked to: {:?}",
            promised
        );
    }
}

#[tokio::test]
async fn the_talker_can_ring_off_when_the_caller_says_they_are_done() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let provider = MockVoiceProvider::new(vec![
        the_caller_says("that's all, thanks"),
        VoiceEvent::HangupRequested {
            tool_call_id: "call_h".to_string(),
        },
        the_talker_says("Speak soon."),
    ]);
    let log = provider.log();
    let mut caller = ScriptedCaller::new(vec![]);

    let reason = run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, session_id),
    )
    .await;

    assert_eq!(reason, Some(VoiceSessionEndReason::AgentHangup));

    let resolved = log.lock().unwrap().resolved_tool_calls.clone();
    assert_eq!(resolved.len(), 1, "{:?}", resolved);
    assert_eq!(resolved[0].0, "call_h");

    let events = thread_events(&pool, thread_id).await;
    let kinds: Vec<&str> = events.iter().map(|(kind, _)| kind.as_str()).collect();
    assert!(
        kinds.contains(&"SpokenReplyGenerated"),
        "the goodbye was never recorded: {:?}",
        kinds
    );
    let session_rows: Vec<&&str> = kinds
        .iter()
        .filter(|kind| kind.starts_with("VoiceSession"))
        .collect();
    assert_eq!(
        session_rows,
        vec![&"VoiceSessionStarted", &"VoiceSessionEnded"],
        "{:?}",
        kinds
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_caller_who_cuts_in_over_the_goodbye_keeps_the_call() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_says("that's all, thanks"),
        VoiceEvent::HangupRequested {
            tool_call_id: "call_h".to_string(),
        },
        VoiceEvent::Interrupted,
        the_talker_says("Speak s"),
        the_caller_says("actually, one more thing"),
        the_talker_says("Go on."),
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(6);

    let reason = run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert_eq!(
        reason,
        Some(VoiceSessionEndReason::Hangup),
        "the withdrawn hangup ended the call anyway"
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_ask_waiting_on_words_an_answer_spent_never_pairs_with_a_later_one() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let decisions = NoDecisions::answering(vec![
        Resolution::NeedsTheirWords,
        Resolution::SettledWithTheirWords,
    ]);
    let provider = MockVoiceProvider::new(vec![
        answers_with("question:toolu_q0#said"),
        asks_for_the_doer("they want the second half"),
        the_caller_says("neither, do the second half only"),
        the_talker_says("Right."),
        the_caller_says("what time is it"),
        the_talker_says("Just gone eleven."),
    ]);
    let turns = RecordingTurns::default();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(5);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        &decisions,
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert!(
        turns.woken().lock().unwrap().is_empty(),
        "a stale ask woke the doer: {:?}",
        turns.woken().lock().unwrap()
    );
    let kinds = voice_kinds(&thread_events(&pool, thread_id).await);
    assert!(!kinds.contains(&"WorkDelegated".to_string()), "{:?}", kinds);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_held_answer_gives_up_rather_than_claiming_a_later_sentence() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let decisions = NoDecisions::answering(vec![
        Resolution::NeedsTheirWords,
        Resolution::NeedsTheirWords,
    ]);
    let asked = decisions.asked();
    let provider = MockVoiceProvider::new(vec![
        answers_with("question:toolu_q0#said"),
        the_caller_says("   "),
        the_talker_says("Sorry, I missed that."),
        the_caller_says("what time is it"),
        the_talker_says("Just gone eleven."),
    ]);
    let log = provider.log();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(5);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        &decisions,
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2, "{:?}", asked);
    assert!(
        asked.iter().all(|(_, spoken)| spoken.is_empty()),
        "{:?}",
        asked
    );

    let resolved = log.lock().unwrap().resolved_tool_calls.clone();
    assert_eq!(resolved.len(), 1, "{:?}", resolved);
    assert!(resolved[0].1.contains("dropped"), "{:?}", resolved);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn seven_transcription_items_are_seven_rows_and_one_sentence() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let fragments = [
        "Why",
        "didn't you",
        "tell me",
        "to",
        "restart the",
        "computer",
        "when",
    ];
    let mut script = Vec::new();
    for fragment in fragments {
        script.push(the_caller_says(fragment));
        for _ in 0..3 {
            script.push(the_talker_says(""));
        }
    }

    let did = a_call_that_hears(&pool, &bus, thread_id, session_id, script).await;

    let rows = voice_rows(&did.events);
    assert_eq!(rows.len(), fragments.len(), "{:?}", rows);
    assert!(rows.iter().all(|(kind, _)| kind == "SpokenMessageReceived"));

    let store = crate::core::EventStore::new(pool.clone());
    let messages = store
        .get_thread_messages(&thread_id.to_string())
        .await
        .expect("the thread's messages read back");
    let said: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(
        said,
        vec!["Why didn't you tell me to restart the computer when"],
        "{:?}",
        said
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_talker_that_answers_closes_the_row_and_the_next_sentence_opens_one() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        session_id,
        vec![
            the_caller_says("what is on today"),
            the_talker_says("Two meetings."),
            the_caller_says("and tomorrow"),
            the_talker_says("One."),
        ],
    )
    .await;

    let spoken: Vec<_> = voice_rows(&did.events)
        .into_iter()
        .filter(|(kind, _)| kind == "SpokenMessageReceived")
        .map(|(_, payload)| payload["text"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(spoken, vec!["what is on today", "and tomorrow"]);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_caller_nobody_answers_reaches_the_doer_and_is_told_so() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let provider = MockVoiceProvider::new(vec![
        the_caller_says("why didn't you tell me to restart the computer"),
        the_talker_says(""),
        the_talker_says(""),
    ]);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let rang_off = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&rang_off));
    let sent = caller.sent.clone();

    let call = run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, session_id),
    );
    let watcher = {
        let woken = Arc::clone(&woken);
        let rang_off = Arc::clone(&rang_off);
        async move {
            until("the doer to be woken with nobody having answered", || {
                !woken.lock().unwrap().is_empty()
            })
            .await;
            rang_off.notify_one();
        }
    };
    tokio::join!(call, watcher);

    let woken = woken.lock().unwrap().clone();
    assert_eq!(
        woken,
        vec!["why didn't you tell me to restart the computer".to_string()]
    );

    let rows = voice_rows(&thread_events(&pool, thread_id).await);
    assert!(
        rows.iter().any(|(kind, payload)| kind == "WorkDelegated"
            && payload["reason"]
                .as_str()
                .unwrap_or_default()
                .contains("the talker said nothing")),
        "{:?}",
        rows
    );
    assert_eq!(
        error_frames(&sent),
        vec![super::VOICE_IS_NOT_ANSWERING_BUT_TAKEN.to_string()]
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn words_the_session_was_still_holding_reach_the_row() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let provider = MockVoiceProvider::new(vec![the_caller_says("restart the computer")])
        .still_holding(vec![the_caller_says("when it is idle")]);
    let turns = RecordingTurns::default();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(2);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, session_id),
    )
    .await;

    let rows = voice_rows(&thread_events(&pool, thread_id).await);
    assert_eq!(rows.len(), 2, "{:?}", rows);
    assert_eq!(rows[0].1["text"], "restart the computer");
    assert_eq!(rows[1].1["text"], "when it is idle");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_empty_talker_turn_neither_answers_the_caller_nor_closes_their_row() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        session_id,
        vec![
            the_caller_says("why didn't you tell me"),
            the_talker_says(""),
            the_talker_says(""),
            the_caller_says("to restart the computer"),
            the_talker_says(""),
        ],
    )
    .await;

    let rows = voice_rows(&did.events);
    assert_eq!(rows.len(), 2, "{:?}", rows);
    assert_eq!(rows[0].1["text"], "why didn't you tell me");
    assert_eq!(rows[1].1["text"], "to restart the computer");
    let replies: Vec<_> = did
        .events
        .iter()
        .filter(|(kind, _)| kind == "SpokenReplyGenerated")
        .collect();
    assert!(
        replies.is_empty(),
        "a silent turn wrote a reply: {:?}",
        replies
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn blank_talker_deltas_do_not_hold_the_bound_off() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let provider = MockVoiceProvider::new(vec![
        the_caller_says("why didn't you tell me to restart the computer"),
        the_talker_is_saying(""),
        the_talker_is_saying(""),
        the_talker_is_saying(""),
    ]);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let rang_off = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&rang_off));

    let call = run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, session_id),
    );
    let watcher = {
        let woken = Arc::clone(&woken);
        let rang_off = Arc::clone(&rang_off);
        async move {
            until("the doer to be woken past a stream of blank deltas", || {
                !woken.lock().unwrap().is_empty()
            })
            .await;
            rang_off.notify_one();
        }
    };
    tokio::join!(call, watcher);

    assert_eq!(
        woken.lock().unwrap().clone(),
        vec!["why didn't you tell me to restart the computer".to_string()]
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn words_the_bound_spends_are_not_written_twice() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let provider = MockVoiceProvider::new(vec![
        the_caller_says("what day is it"),
        the_talker_says("Monday."),
        the_caller_is_saying("why didn't you tell me "),
        the_caller_is_saying("to restart the computer"),
    ])
    .still_holding(vec![the_caller_says(
        "why didn't you tell me to restart the computer",
    )]);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let rang_off = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&rang_off));

    let call = run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, session_id),
    );
    let watcher = {
        let woken = Arc::clone(&woken);
        let rang_off = Arc::clone(&rang_off);
        async move {
            until("the doer to take the unanswered words", || {
                !woken.lock().unwrap().is_empty()
            })
            .await;
            rang_off.notify_one();
        }
    };
    tokio::join!(call, watcher);

    let rows = voice_rows(&thread_events(&pool, thread_id).await);
    let spoken: Vec<_> = rows
        .iter()
        .filter(|(kind, _)| kind == "SpokenMessageReceived")
        .collect();
    assert_eq!(spoken.len(), 2, "the breath was drawn twice: {:?}", rows);
    assert_eq!(
        spoken[1].1["text"],
        "why didn't you tell me to restart the computer"
    );
    assert_eq!(
        woken.lock().unwrap().clone(),
        vec!["why didn't you tell me to restart the computer".to_string()]
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_parked_doer_is_not_woken_by_the_bound_and_the_caller_is_told() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let provider = MockVoiceProvider::new(vec![the_caller_says("the second one")]);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let parked = NoDecisions::parked();
    let rang_off = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&rang_off));
    let sent = caller.sent.clone();

    let call = run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        &parked,
        always_answer(),
        opening(),
        subject(thread_id, session_id),
    );
    let watcher = {
        let sent = Arc::clone(&sent);
        let rang_off = Arc::clone(&rang_off);
        async move {
            until("the caller to be told the voice is not answering", || {
                sent.lock()
                    .unwrap()
                    .iter()
                    .any(|f| matches!(f, ServerFrame::Error { .. }))
            })
            .await;
            rang_off.notify_one();
        }
    };
    tokio::join!(call, watcher);

    assert!(woken.lock().unwrap().is_empty(), "a parked doer was woken");
    assert_eq!(
        error_frames(&sent),
        vec![super::VOICE_IS_NOT_ANSWERING_AND_PARKED.to_string()]
    );
    let rows = voice_rows(&thread_events(&pool, thread_id).await);
    assert_eq!(rows.len(), 1, "{:?}", rows);
    assert_eq!(rows[0].0, "SpokenMessageReceived");
    assert_eq!(rows[0].1["text"], "the second one");

    teardown_test_db(&db_name).await;
}

struct Unanswered {
    notices: Vec<String>,
    woken: Vec<String>,
    told_the_talker: Vec<String>,
}

/// Runs a call whose talker never answers, up to the first notice.
async fn nobody_answers(decisions: &NoDecisions, turns: &RecordingTurns) -> Unanswered {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let provider = MockVoiceProvider::new(vec![the_caller_says("restart the build please")]);
    let log = provider.log();
    let rang_off = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&rang_off));
    let sent = caller.sent.clone();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            turns,
            decisions,
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("a not-answering notice", || !error_frames(&sent).is_empty()).await;
            rang_off.notify_one();
        }
    );
    teardown_test_db(&db_name).await;
    let told_the_talker = log.lock().unwrap().asked_to_speak.clone();
    Unanswered {
        notices: error_frames(&sent),
        woken: turns.woken().lock().unwrap().clone(),
        told_the_talker,
    }
}

#[tokio::test]
async fn a_card_opened_before_the_handover_is_named_in_the_notice() {
    let card = NoDecisions::parked().parked;
    let decisions = NoDecisions::default();
    // The caller's turn, then the watchdog, find no card. Settling does.
    decisions
        .card_snapshots
        .lock()
        .unwrap()
        .extend([None, None, card]);
    let outcome = nobody_answers(&decisions, &RecordingTurns::default()).await;
    assert!(outcome.woken.is_empty(), "a parked doer was woken");
    assert_eq!(
        outcome.told_the_talker,
        vec![super::DELEGATION_PARKED.to_string()],
        "the card must be found while settling, not at the first lookup"
    );
    assert_eq!(
        outcome.notices,
        vec![super::VOICE_IS_NOT_ANSWERING_AND_PARKED.to_string()]
    );
}

#[tokio::test]
async fn an_unreadable_card_list_tells_the_caller_their_words_did_not_reach_lucidos() {
    let decisions = NoDecisions {
        unreadable: true,
        ..NoDecisions::default()
    };
    let outcome = nobody_answers(&decisions, &RecordingTurns::default()).await;
    assert!(outcome.woken.is_empty(), "an unverified doer was woken");
    assert_eq!(
        outcome.notices,
        vec![super::VOICE_IS_NOT_ANSWERING_AND_NOT_TAKEN.to_string()]
    );
}

#[tokio::test]
async fn a_refused_wake_tells_the_caller_their_words_did_not_reach_lucidos() {
    let outcome = nobody_answers(free_doer(), &RecordingTurns::refusing()).await;
    assert!(outcome.woken.is_empty());
    assert_eq!(
        outcome.notices,
        vec![super::VOICE_IS_NOT_ANSWERING_AND_NOT_TAKEN.to_string()]
    );
}

#[test]
fn an_ended_utterance_closes_its_tags_for_the_words_after_it() {
    use super::Heard;
    use crate::engine::spoken_tags::SpokenDelta;
    let spoken = |words, tail| SpokenDelta { words, tail };
    let mut heard = Heard::default();
    heard.push_str(" [sigh");
    assert_eq!(heard.reader().read(" wait"), spoken(0, 4), "still the tag");
    heard.utterance_ended();
    assert_eq!(heard.reader().read(" wait"), spoken(4, 0));
    heard.push_str(" wait");
    assert_eq!(heard.words(), 4);
    assert_eq!(heard.as_str(), " [sigh wait", "the words stay held");
    let mut dismissed = Heard::default();
    dismissed.push_str("hmm");
    dismissed.utterance_ended();
    assert_eq!(
        dismissed.words(),
        0,
        "ended words are not the next utterance's"
    );
    heard.clear();
    heard.push_str(" [sigh");
    assert_eq!(
        heard.reader().read(" wait"),
        spoken(0, 4),
        "a cleared partial forgets the end"
    );
}

fn error_frames(sent: &Arc<Mutex<Vec<ServerFrame>>>) -> Vec<String> {
    sent.lock()
        .unwrap()
        .iter()
        .filter_map(|frame| match frame {
            ServerFrame::Error { message } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

async fn let_the_bound_lapse() {
    tokio::time::pause();
    for _ in 0..2 {
        tokio::time::advance(super::CALLER_WAITED_LONG_ENOUGH * 2).await;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }
    tokio::time::resume();
}

/// Replays the incident: the unclosed ` [sigh` after an answered question.
#[tokio::test]
async fn a_sigh_after_an_answered_sentence_raises_no_notice() {
    let (pool, db_name) = setup_test_db().await;
    let parked = NoDecisions::parked();
    for decisions in [free_doer(), &parked] {
        let (bus, _rx) = EventBus::new(pool.clone());
        let (provider, talker) = MockVoiceProvider::driven();
        let (mut caller, from_caller) = ScriptedCaller::driven();
        let sent = Arc::clone(&caller.sent);
        let turns = RecordingTurns::default();
        let woken = turns.woken();
        let (check, release) = HeldCheck::new();
        release.send(AnswerVerdict::NothingToAnswer).unwrap();
        tokio::join!(
            run_call(
                &bus,
                &provider,
                &mut caller,
                &turns,
                decisions,
                check.clone(),
                opening(),
                subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
            ),
            async {
                say(&talker, the_caller_says("can you look into it")).await;
                say(&talker, the_talker_says("Okay, taken.")).await;
                await_frames(&sent, 2, "the reply").await;
                say(&talker, the_caller_is_saying(" [sigh")).await;
                await_frames(&sent, 3, "the tag").await;
                let_the_bound_lapse().await;
                assert_eq!(check.asked(), vec!["[sigh".to_string()]);
                assert!(error_frames(&sent).is_empty(), "{:?}", error_frames(&sent));
                assert!(woken.lock().unwrap().is_empty(), "a sigh woke the doer");
                hang_up(&from_caller).await;
            }
        );
    }
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_split_tag_after_an_answered_sentence_owes_nothing() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let (check, _release) = HeldCheck::new();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            check.clone(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("can you look into it")).await;
            say(&talker, the_talker_says("Okay, taken.")).await;
            await_frames(&sent, 2, "the reply").await;
            say(&talker, the_caller_is_saying(" [sigh")).await;
            say(&talker, the_caller_is_saying("]")).await;
            await_frames(&sent, 4, "the closed tag").await;
            let_the_bound_lapse().await;
            assert!(check.asked().is_empty(), "{:?}", check.asked());
            assert!(error_frames(&sent).is_empty(), "{:?}", error_frames(&sent));
            assert!(woken.lock().unwrap().is_empty(), "a sigh woke the doer");
            hang_up(&from_caller).await;
        }
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_unclosed_tag_with_words_in_it_goes_over() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let (check, release) = HeldCheck::new();
    release.send(AnswerVerdict::NeedsAnAnswer).unwrap();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            check.clone(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_is_saying("[sigh no")).await;
            await_frames(&sent, 1, "the words").await;
            let_the_bound_lapse().await;
            until("the doer to take the words", || {
                !woken.lock().unwrap().is_empty()
            })
            .await;
            hang_up(&from_caller).await;
        }
    );
    assert_eq!(check.asked(), vec!["[sigh no".to_string()]);
    assert_eq!(*woken.lock().unwrap(), vec!["[sigh no".to_string()]);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_tag_only_turn_releases_the_reply_it_reserved() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("")).await;
            await_frames(&sent, 1, "the blank turn").await;
            say(&talker, the_caller_says(" [sigh]")).await;
            await_frames(&sent, 2, "the tag-only turn").await;
            say(&talker, the_caller_says("yes")).await;
            await_frames(&sent, 3, "the reply").await;
            hang_up(&from_caller).await;
        }
    );
    assert_eq!(
        log.lock().unwrap().caller_replies,
        vec![false, true],
        "a tag-only turn rejects its reserved reply, a blank turn touches none"
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn words_after_a_closed_tag_turn_arm_the_bound_intact() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_is_saying(" [sigh]")).await;
            say(&talker, the_caller_says(" [sigh]")).await;
            await_frames(&sent, 2, "the tag-only turn").await;
            say(&talker, the_caller_is_saying("yes")).await;
            await_frames(&sent, 3, "the reply").await;
            let_the_bound_lapse().await;
            until("the doer to take the words", || {
                !woken.lock().unwrap().is_empty()
            })
            .await;
            hang_up(&from_caller).await;
        }
    );
    assert_eq!(woken.lock().unwrap().clone(), vec!["yes".to_string()]);
    let rows = voice_rows(&thread_events(&pool, thread_id).await);
    let spoken: Vec<_> = rows
        .iter()
        .filter(|(kind, _)| kind == "SpokenMessageReceived")
        .map(|(_, payload)| payload["text"].clone())
        .collect();
    assert_eq!(spoken, vec![serde_json::json!("yes")], "{:?}", rows);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn unspaced_speech_keeps_the_bound_off_while_it_streams() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            for (n, delta) in ["请帮我", "重启", "电脑", "然后", "告诉我"]
                .iter()
                .enumerate()
            {
                say(&talker, the_caller_is_saying(delta)).await;
                await_frames(&sent, n + 1, "the delta").await;
                tokio::time::pause();
                tokio::time::advance(super::CALLER_WAITED_LONG_ENOUGH * 2 / 3).await;
                for _ in 0..8 {
                    tokio::task::yield_now().await;
                }
                tokio::time::resume();
            }
            assert!(error_frames(&sent).is_empty(), "{:?}", error_frames(&sent));
            assert!(
                woken.lock().unwrap().is_empty(),
                "the bound fired mid-speech"
            );
            hang_up(&from_caller).await;
        }
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_tag_only_request_under_a_cut_asks_for_no_repeat() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_opens_the_floor()).await;
            say(&talker, the_talker_is_saying("An unfinished point")).await;
            await_frames(&sent, 2, "reply").await;
            cut_in(&from_caller).await;
            until("cut", || log.lock().unwrap().cancels == 1).await;
            say(
                &talker,
                VoiceEvent::LiveDelegationInput {
                    transcript: " [sigh]".to_string(),
                    has_later_words: false,
                },
            )
            .await;
            until("the tag-only turn end", || {
                sent.lock()
                    .unwrap()
                    .iter()
                    .any(|f| matches!(f, ServerFrame::UserTurnEnded { transcript } if transcript == " [sigh]"))
            })
            .await;
            assert!(error_frames(&sent).is_empty(), "{:?}", error_frames(&sent));
            hang_up(&from_caller).await;
        }
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_held_tag_does_not_stop_a_wordless_cut_recovering() {
    let (pool, db_name) = setup_test_db().await;
    let orders: [(&[&str], &[&str]); 3] = [
        (&[" [sigh"], &[]),
        (&[" [sigh", "]"], &[]),
        (&[" [sigh"], &["]"]),
    ];
    for (before_the_cut, after_the_cut) in orders {
        let (bus, _rx) = EventBus::new(pool.clone());
        let (provider, talker) = MockVoiceProvider::driven();
        let log = provider.log();
        let (mut caller, from_caller) = ScriptedCaller::driven();
        let sent = Arc::clone(&caller.sent);
        let turns = RecordingTurns::default();
        let (check, release) = HeldCheck::new();
        release.send(AnswerVerdict::NothingToAnswer).unwrap();
        tokio::join!(
            run_call(
                &bus,
                &provider,
                &mut caller,
                &turns,
                free_doer(),
                check,
                opening(),
                subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
            ),
            async {
                say(&talker, the_caller_opens_the_floor()).await;
                say(&talker, the_talker_is_saying("An unfinished point")).await;
                await_frames(&sent, 2, "reply").await;
                for delta in before_the_cut {
                    say(&talker, the_caller_is_saying(delta)).await;
                }
                let held = 2 + before_the_cut.len();
                await_frames(&sent, held, "the tag").await;
                cut_in(&from_caller).await;
                until("cut", || log.lock().unwrap().cancels == 1).await;
                for delta in after_the_cut {
                    say(&talker, the_caller_is_saying(delta)).await;
                }
                say(&talker, the_talker_says("An unfinished point")).await;
                await_frames(&sent, held + after_the_cut.len() + 1, "cut reply end").await;
                let quiet = serde_json::from_str(r#"{"type":"cut_quiet","reply":1}"#).unwrap();
                from_caller.send(CallerFrame::Control(quiet)).await.unwrap();
                from_caller.send(CallerFrame::Audio(vec![7])).await.unwrap();
                until("quiet", || log.lock().unwrap().audio_in_bytes == 1).await;
                let_the_bound_lapse().await;
                assert_eq!(
                    log.lock().unwrap().asked_to_speak.len(),
                    1,
                    "{before_the_cut:?} then {after_the_cut:?}"
                );
                hang_up(&from_caller).await;
            }
        );
    }
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn acknowledged_request_survives_a_cough_but_a_cough_alone_cannot_delegate() {
    let (pool, db) = setup_test_db().await;
    for (held, parked) in [(false, false), (true, false), (true, true)] {
        let (bus, _rx) = EventBus::new(pool.clone());
        let (provider, talker) = MockVoiceProvider::driven();
        let log = provider.log();
        let (mut caller, device) = ScriptedCaller::driven();
        let sent = Arc::clone(&caller.sent);
        let turns = RecordingTurns::default();
        let provider = provider.holding_no_answer_tool();
        let card = NoDecisions::parked();
        let thread = a_chat_thread(&pool).await;
        tokio::join!(
            run_call(
                &bus,
                &provider,
                &mut caller,
                &turns,
                if parked { &card } else { free_doer() },
                always_answer(),
                opening(),
                subject(thread, uuid::Uuid::new_v4())
            ),
            async {
                if held {
                    say(&talker, the_caller_says("yeah, book it")).await;
                    say(&talker, the_talker_says("Okay.")).await;
                    the_loop_is_back_at_its_wait(&talker, &sent).await;
                }
                device
                    .send(CallerFrame::Control(ClientControl::CallerStartedSpeaking {
                        over_reply: None,
                    }))
                    .await
                    .unwrap();
                device.send(CallerFrame::Audio(vec![7])).await.unwrap();
                until("onset", || log.lock().unwrap().audio_in_bytes == 1).await;
                say(&talker, asks_for_the_doer("Book it")).await;
                the_loop_is_back_at_its_wait(&talker, &sent).await;
                hang_up(&device).await;
            }
        );
        let expected = if held && !parked {
            vec!["yeah, book it"]
        } else {
            vec![]
        };
        assert!(card.asked().lock().unwrap().is_empty());
        assert_eq!(*turns.woken().lock().unwrap(), expected);
        let log = log.lock().unwrap();
        assert_eq!(
            log.resolved_tool_calls[0].1,
            if held && !parked {
                super::DELEGATION_TAKEN
            } else {
                super::NEVER_HEARD
            }
        );
        assert!(!log
            .asked_to_speak
            .iter()
            .any(|note| note == ASK_NEVER_GOT_ITS_WORDS));
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn acknowledged_request_survives_wordless_recovery() {
    assert_acknowledged_request(Some(RecoveryEnd::Quiet), false, None).await;
}

#[tokio::test]
async fn acknowledged_request_waits_for_a_blank_commit() {
    assert_acknowledged_request(Some(RecoveryEnd::Blank), false, None).await;
}

#[tokio::test]
async fn acknowledged_request_never_runs_over_a_correction() {
    assert_acknowledged_request(Some(RecoveryEnd::Interrupted), false, None).await;
}

#[tokio::test]
async fn acknowledged_request_repeated_after_recovery_runs_once() {
    assert_acknowledged_request(Some(RecoveryEnd::Quiet), true, None).await;
}

#[tokio::test]
async fn acknowledged_request_repeated_during_work_never_denies_silence() {
    assert_acknowledged_request(None, true, None).await;
}

#[tokio::test]
async fn acknowledged_request_repeated_during_work_never_captures_thanks() {
    assert_acknowledged_request(None, true, Some("thanks")).await;
}

#[tokio::test]
async fn acknowledged_request_allows_a_new_request_after_the_result() {
    assert_acknowledged_request(None, false, Some("Check the weather")).await;
}

enum RecoveryEnd {
    Quiet,
    Blank,
    Interrupted,
}

async fn assert_acknowledged_request(
    cut: Option<RecoveryEnd>,
    repeat: bool,
    follow_up: Option<&str>,
) {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, device) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let thread = a_chat_thread(&pool).await;
    let mut expected = vec!["Check my calendar"];
    let (check, release) = HeldCheck::new();
    release.send(AnswerVerdict::NothingToAnswer).unwrap();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            check.clone(),
            opening(),
            subject(thread, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, VoiceEvent::InputCommitted).await;
            say(&talker, the_caller_says(expected[0])).await;
            say(&talker, the_talker_is_saying("On it.")).await;
            if cut.is_some() {
                the_loop_is_back_at_its_wait(&talker, &sent).await;
                device
                    .send(CallerFrame::Control(ClientControl::CallerStartedSpeaking {
                        over_reply: Some(1),
                    }))
                    .await
                    .unwrap();
                cut_in(&device).await;
                until("cut", || log.lock().unwrap().cancels == 1).await;
            }
            let live = matches!(cut, Some(RecoveryEnd::Quiet));
            let ask = if live {
                crate::voice::live::tests::untimed_delegation()
            } else {
                asks_for_the_doer("Check schedule")
            };
            say(&talker, ask).await;
            say(&talker, the_talker_says("On it.")).await;
            the_loop_is_back_at_its_wait(&talker, &sent).await;
            if let Some(end) = cut {
                if live {
                    assert_eq!(
                        log.lock().unwrap().resolved_tool_calls[0].1,
                        super::CUT_WITH_SAVED_REQUEST
                    );
                }
                assert!(turns.woken().lock().unwrap().is_empty());
                let quiet = serde_json::from_str(r#"{"type":"cut_quiet","reply":1}"#).unwrap();
                device.send(CallerFrame::Control(quiet)).await.unwrap();
                device.send(CallerFrame::Audio(vec![7])).await.unwrap();
                until("quiet", || log.lock().unwrap().audio_in_bytes == 1).await;
                let_the_bound_lapse().await;
                assert!(log
                    .lock()
                    .unwrap()
                    .asked_to_speak
                    .iter()
                    .any(|note| note == super::FINISH_THE_CUT_POINT));
                say(&talker, asks_for_the_doer("During recovery")).await;
                the_loop_is_back_at_its_wait(&talker, &sent).await;
                assert_eq!(
                    log.lock().unwrap().resolved_tool_calls[1].1,
                    super::NEVER_HEARD
                );
                assert!(turns.woken().lock().unwrap().is_empty());
                match end {
                    RecoveryEnd::Quiet => (),
                    RecoveryEnd::Blank => say(&talker, VoiceEvent::InputCommitted).await,
                    RecoveryEnd::Interrupted => say(&talker, VoiceEvent::Interrupted).await,
                }
                say(&talker, the_talker_says("On it.")).await;
                the_loop_is_back_at_its_wait(&talker, &sent).await;
                match end {
                    RecoveryEnd::Quiet => (),
                    RecoveryEnd::Blank => {
                        assert!(turns.woken().lock().unwrap().is_empty());
                        say(&talker, the_caller_says("")).await;
                    }
                    RecoveryEnd::Interrupted => {
                        expected.clear();
                        say(&talker, VoiceEvent::InputCommitted).await;
                        say(&talker, the_caller_says("Never mind")).await;
                    }
                }
            }
            if repeat {
                say(&talker, asks_for_the_doer("Check schedule again")).await;
            }
            if let Some(words) = follow_up {
                if !repeat {
                    let anchor = turns.anchors().lock().unwrap()[0];
                    the_turn_answers(&bus, thread, anchor).await;
                    until("result", || !log.lock().unwrap().asked_to_speak.is_empty()).await;
                    say(&talker, the_talker_says("You're free.")).await;
                    say(&talker, asks_for_the_doer("Weather")).await;
                    expected.push(words);
                }
                say(&talker, the_caller_says(words)).await;
            }
            the_loop_is_back_at_its_wait(&talker, &sent).await;
            let_the_bound_lapse().await;
            hang_up(&device).await;
        }
    );
    teardown_test_db(&db).await;
    assert_eq!(*turns.woken().lock().unwrap(), expected);
    if repeat && follow_up.is_some() {
        assert_eq!(check.asked(), ["thanks"]);
    }
    assert!(!log
        .lock()
        .unwrap()
        .asked_to_speak
        .iter()
        .any(|note| note == ASK_NEVER_GOT_ITS_WORDS));
}

#[tokio::test]
async fn an_ask_whose_words_never_came_tells_the_caller() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let session_id = uuid::Uuid::new_v4();

    let provider = MockVoiceProvider::new(vec![asks_for_the_doer("what is going on")]);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let rang_off = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&rang_off));

    let call = run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, session_id),
    );
    let watcher = {
        let log = Arc::clone(&log);
        let rang_off = Arc::clone(&rang_off);
        async move {
            until("the caller to be told nothing came through", || {
                log.lock()
                    .unwrap()
                    .asked_to_speak
                    .iter()
                    .any(|note| note == ASK_NEVER_GOT_ITS_WORDS)
            })
            .await;
            rang_off.notify_one();
        }
    };
    tokio::join!(call, watcher);

    assert!(
        woken.lock().unwrap().is_empty(),
        "the doer was woken on words nobody had"
    );
    let rows = voice_rows(&thread_events(&pool, thread_id).await);
    assert!(
        rows.is_empty(),
        "a turn was claimed with nothing behind it: {:?}",
        rows
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_talker_that_speaks_before_the_caller_reaches_nobody() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        VoiceEvent::Audio(vec![7; 960]),
        the_talker_is_saying("Yeah, on it"),
        VoiceEvent::Audio(vec![7; 960]),
        the_talker_says("Yeah, on it"),
    ]);
    let turns = RecordingTurns::default();
    let overheard = turns.overheard();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(2);
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert_eq!(*audio_out.lock().unwrap(), 0, "the caller heard it");
    let frames = sent.lock().unwrap().clone();
    assert!(
        !frames
            .iter()
            .any(|frame| matches!(frame, ServerFrame::TalkerTranscript { .. })),
        "{:?}",
        frames
    );
    let events = thread_events(&pool, thread_id).await;
    assert!(
        !events
            .iter()
            .any(|(kind, _)| kind == "SpokenReplyGenerated"),
        "{:?}",
        events
    );
    assert!(overheard.lock().unwrap().is_empty());

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_callers_first_word_opens_the_floor() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_says("what have I got running"),
        the_talker_is_saying("Two threads"),
        VoiceEvent::Audio(vec![7; 480]),
        the_talker_says("Two threads"),
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(5);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert_eq!(*audio_out.lock().unwrap(), 480);
    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert_eq!(replies.len(), 1, "{:?}", replies);
    assert_eq!(replies[0].0["text"], "Two threads");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_partial_is_enough_to_open_the_floor() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_is_saying("what have"),
        the_talker_is_saying("Checking"),
        the_talker_says("Checking"),
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(4);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert_eq!(replies.len(), 1, "{:?}", replies);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_blank_partial_leaves_the_floor_shut() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_is_saying("   "),
        the_talker_is_saying("Yeah, on it"),
        the_talker_says("Yeah, on it"),
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(3);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    let events = thread_events(&pool, thread_id).await;
    assert!(
        !events
            .iter()
            .any(|(kind, _)| kind == "SpokenReplyGenerated"),
        "{:?}",
        events
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_hold_sheds_leading_silence_but_keeps_a_pause_in_the_reply() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for leading_bytes in [960, super::HELD_AUDIO_BYTES + 2] {
        let thread_id = a_chat_thread(&pool).await;
        let speech = [0, 64].repeat(240);
        let caption = "Two threads";
        let events = vec![
            VoiceEvent::CallerStartedSpeaking,
            the_talker_is_saying(" "),
            VoiceEvent::Audio(vec![0; leading_bytes]),
            VoiceEvent::Audio(speech.clone()),
            VoiceEvent::Audio(vec![0; 240]),
            VoiceEvent::TalkerTranscript {
                text: caption.into(),
                at_ms: Some(0),
            },
            the_caller_says("What's running?"),
            VoiceEvent::HangupRequested {
                tool_call_id: "bye".into(),
            },
            the_talker_says("Two threads."),
        ];
        let mut caller = ScriptedCaller::new(vec![]);
        let audio_out = Arc::clone(&caller.audio_out_bytes);
        run_call(
            &bus,
            &MockVoiceProvider::new(events),
            &mut caller,
            &RecordingTurns::default(),
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        )
        .await;
        assert_eq!(*audio_out.lock().unwrap(), speech.len() + 240);
        assert!(caller
            .sent
            .lock()
            .unwrap()
            .iter()
            .any(|frame| matches!(frame, ServerFrame::TalkerTranscript { text, at_ms: Some(0), .. } if text == caption)));
    }
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn audio_before_the_caller_speaks_latches_nothing() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        VoiceEvent::Audio(vec![7; 960]),
        VoiceEvent::Audio(vec![7; 960]),
        the_caller_says("what have I got running"),
        the_talker_is_saying("Two threads"),
        VoiceEvent::Audio(vec![1; 320]),
        the_talker_says("Two threads"),
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(5);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert_eq!(*audio_out.lock().unwrap(), 320);
    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert_eq!(replies.len(), 1, "{:?}", replies);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_turn_the_engine_asked_for_is_heard_on_a_silent_call() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let turns = RecordingTurns::default();
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(turn, &bus, thread_id, asks_the_caller()).await;
            until("the question to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            say(&talker, the_talker_is_saying("There's one waiting for you")).await;
            say(&talker, VoiceEvent::Audio(vec![3; 240])).await;
            say(&talker, the_talker_says("There's one waiting for you")).await;
            await_frames(&sent, 2, "the relayed reply to end").await;
            hang_up.notify_one();
        }
    );

    assert_eq!(*audio_out.lock().unwrap(), 240);
    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert_eq!(replies.len(), 1, "{:?}", replies);
    assert_eq!(replies[0].0["text"], "There's one waiting for you");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_turn_decided_unheard_does_not_resume_when_the_caller_speaks() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let turns = RecordingTurns::default();
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_talker_is_saying("You're on that thread")).await;
            say(&talker, the_caller_says("hold on")).await;
            await_frames(&sent, 1, "the caller's own turn to land").await;
            say(&talker, the_talker_is_saying(" now.")).await;
            say(&talker, VoiceEvent::Audio(vec![5; 160])).await;
            say(&talker, the_talker_says("You're on that thread now.")).await;
            await_frames(&sent, 2, "the unheard turn to end").await;
            hang_up(&from_caller).await;
        }
    );

    assert_eq!(*audio_out.lock().unwrap(), 0, "the caller heard the tail");
    let frames = sent.lock().unwrap().clone();
    assert!(
        !frames
            .iter()
            .any(|frame| matches!(frame, ServerFrame::TalkerTranscript { .. })),
        "{:?}",
        frames
    );
    let events = thread_events(&pool, thread_id).await;
    assert!(
        !events
            .iter()
            .any(|(kind, _)| kind == "SpokenReplyGenerated"),
        "{:?}",
        events
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_muted_run_is_not_heard_from_its_middle() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_talker_is_saying("Preflight flagged the deletion of that tap-shape migration"),
        the_caller_says("What about"),
        the_talker_says("Preflight flagged the deletion of that tap-shape migration"),
        the_talker_is_saying("doc. It says it's intentional."),
        VoiceEvent::Audio(vec![3; 320]),
        the_talker_says("doc. It says it's intentional."),
    ]);
    let turns = RecordingTurns::default();
    let overheard = turns.overheard();
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(4);
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert_eq!(*audio_out.lock().unwrap(), 0, "the caller heard the tail");
    let frames = sent.lock().unwrap().clone();
    assert!(
        !frames
            .iter()
            .any(|frame| matches!(frame, ServerFrame::TalkerTranscript { .. })),
        "{:?}",
        frames
    );
    let events = thread_events(&pool, thread_id).await;
    assert!(
        !events
            .iter()
            .any(|(kind, _)| kind == "SpokenReplyGenerated"),
        "{:?}",
        events
    );
    assert!(overheard.lock().unwrap().is_empty());

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_finished_muted_run_lets_the_next_turn_be_heard() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_talker_is_saying("Something else on your mind?"),
        the_caller_says("Please"),
        the_talker_says("Something else on your mind?"),
        the_talker_is_saying("Two threads are running."),
        VoiceEvent::Audio(vec![7; 480]),
        the_talker_says("Two threads are running."),
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(6);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert_eq!(*audio_out.lock().unwrap(), 480);
    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert_eq!(replies.len(), 1, "{:?}", replies);
    assert_eq!(replies[0].0["text"], "Two threads are running.");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_muted_run_spends_none_of_the_callers_words() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let did = a_call_that_hears(
        &pool,
        &bus,
        thread_id,
        uuid::Uuid::new_v4(),
        vec![
            the_talker_is_saying("Preflight flagged the deletion of that tap-shape migration"),
            the_caller_says("What about"),
            the_talker_says("Preflight flagged the deletion of that tap-shape migration"),
            the_talker_is_saying("doc. It says it's intentional."),
            the_talker_says("doc. It says it's intentional."),
            the_caller_says("now"),
            asks_for_the_doer(""),
        ],
    )
    .await;

    assert_eq!(did.woken, vec!["What about now".to_string()]);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_unheard_turn_leaves_the_caller_still_owed_an_answer() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_talker_is_saying("Yeah, on it")).await;
            say(&talker, the_caller_says("why is the build red")).await;
            await_frames(&sent, 1, "the caller's own turn to land").await;
            say(&talker, the_talker_says("Yeah, on it")).await;
            until("the doer to be woken with nobody having answered", || {
                !woken.lock().unwrap().is_empty()
            })
            .await;
            hang_up(&from_caller).await;
        }
    );

    assert_eq!(
        woken.lock().unwrap().clone(),
        vec!["why is the build red".to_string()]
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_relayed_turn_with_no_delta_still_gets_its_row() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));
    let sent = Arc::clone(&caller.sent);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(turn, &bus, thread_id, asks_the_caller()).await;
            until("the question to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            say(&talker, the_talker_says("There's one waiting for you")).await;
            await_frames(&sent, 1, "the relayed reply to end").await;
            hang_up.notify_one();
        }
    );

    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert_eq!(replies.len(), 1, "the relayed answer reached no row");
    assert_eq!(replies[0].0["text"], "There's one waiting for you");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_relayed_answer_stays_audible_across_the_pause_in_it() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(turn, &bus, thread_id, asks_the_caller()).await;
            until("the question to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;

            say(&talker, the_talker_is_saying("There's one waiting")).await;
            say(&talker, the_talker_says("There's one waiting")).await;
            await_frames(&sent, 2, "the first breath to end").await;

            say(&talker, the_talker_is_saying("Run the tail, or leave it?")).await;
            say(&talker, VoiceEvent::Audio(vec![9; 128])).await;
            say(&talker, the_talker_says("Run the tail, or leave it?")).await;
            await_frames(&sent, 4, "the rest of the answer to end").await;
            hang_up.notify_one();
        }
    );

    assert_eq!(*audio_out.lock().unwrap(), 128, "the rest went unheard");
    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    let said: Vec<&str> = replies
        .iter()
        .map(|(payload, _)| payload["text"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        said,
        vec!["There's one waiting", "Run the tail, or leave it?"]
    );

    teardown_test_db(&db_name).await;
}

async fn the_device_hears_a_sound(from_caller: &tokio::sync::mpsc::Sender<CallerFrame>) {
    let idle = from_caller.capacity();
    from_caller
        .send(CallerFrame::Control(ClientControl::CallerStartedSpeaking {
            over_reply: None,
        }))
        .await
        .expect("the call to take the caller's signal");
    until("the call to take that signal", || {
        from_caller.capacity() == idle
    })
    .await;
}

async fn the_call_has_taken(talker: &tokio::sync::mpsc::Sender<VoiceEvent>) {
    let idle = talker.max_capacity();
    until("the call to take the talker's frames", || {
        talker.capacity() == idle
    })
    .await;
}

#[tokio::test]
async fn the_first_answer_is_held_until_the_callers_words_then_heard_whole() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            the_device_hears_a_sound(&from_caller).await;
            say(&talker, the_talker_is_saying("Sure, I can")).await;
            say(&talker, VoiceEvent::Audio(vec![4; 256])).await;
            say(&talker, the_talker_says("Sure, I can")).await;
            the_call_has_taken(&talker).await;
            assert_eq!(sent.lock().unwrap().len(), 1, "held, so nothing sent yet");
            assert_eq!(*audio_out.lock().unwrap(), 0, "held, so nothing played yet");
            say(&talker, the_caller_is_saying("Please")).await;
            say(&talker, the_talker_is_saying(" do that.")).await;
            say(&talker, VoiceEvent::Audio(vec![5; 128])).await;
            say(&talker, the_talker_says(" do that.")).await;
            await_frames(&sent, 5, "the whole answer to land").await;
            hang_up(&from_caller).await;
        }
    );

    assert_eq!(*audio_out.lock().unwrap(), 384, "every held frame, once");
    let frames: Vec<_> = sent
        .lock()
        .unwrap()
        .iter()
        .skip(1)
        .take(5)
        .cloned()
        .collect();
    let [ServerFrame::UserTranscript { text: caller }, ServerFrame::TalkerTranscript {
        text: first,
        at_ms: None,
        reply_event_id: Some(first_id),
    }, ServerFrame::TalkerTurnEnded {
        split_after_ms: None,
    }, ServerFrame::TalkerTranscript {
        text: second,
        at_ms: None,
        reply_event_id: Some(second_id),
    }, ServerFrame::TalkerTurnEnded {
        split_after_ms: None,
    }] = frames.as_slice()
    else {
        panic!("unexpected reply frames: {frames:?}");
    };
    assert_eq!(
        (caller.as_str(), first.as_str(), second.as_str()),
        ("Please", "Sure, I can", " do that.")
    );
    let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
        "SELECT id FROM events WHERE thread_id = $1 AND event_type = 'SpokenReplyGenerated' ORDER BY sequence",
    )
    .bind(thread_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(ids, vec![*first_id, *second_id]);
    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    let said: Vec<&str> = replies
        .iter()
        .map(|(payload, _)| payload["text"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(said, vec!["Sure, I can", "do that."]);
    assert_eq!(replies[0].0["interrupted"], false);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_sound_before_any_words_lets_no_talker_sentence_through() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            the_device_hears_a_sound(&from_caller).await;
            say(&talker, the_talker_is_saying("Yeah. Same thing.")).await;
            say(&talker, VoiceEvent::Audio(vec![4; 256])).await;
            say(&talker, the_talker_says("Yeah. Same thing.")).await;
            await_frames(&sent, 1, "the unheard turn to end").await;
            hang_up(&from_caller).await;
        }
    );

    assert_eq!(*audio_out.lock().unwrap(), 0);
    let frames = sent.lock().unwrap().clone();
    assert!(
        !frames
            .iter()
            .any(|frame| matches!(frame, ServerFrame::TalkerTranscript { .. })),
        "{:?}",
        frames
    );
    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert!(replies.is_empty(), "{:?}", replies);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_recitation_over_a_sound_at_call_open_is_never_heard() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            the_device_hears_a_sound(&from_caller).await;
            for line in [
                "Yeah.",
                "Yes...",
                "Right. Same thing. That batch lost its landing ownership.",
            ] {
                say(&talker, the_talker_is_saying(line)).await;
                say(&talker, VoiceEvent::Audio(vec![4; 64])).await;
                say(&talker, the_talker_says(line)).await;
            }
            await_frames(&sent, 3, "the three unheard turns to end").await;
            say(&talker, the_caller_says("So what's going on now")).await;
            say(&talker, the_talker_is_saying("Two threads are running.")).await;
            say(&talker, the_talker_says("Two threads are running.")).await;
            await_frames(&sent, 6, "the real answer to end").await;
            hang_up(&from_caller).await;
        }
    );

    let events = thread_events(&pool, thread_id).await;
    assert_eq!(
        spoken_kinds(&events),
        vec!["SpokenMessageReceived", "SpokenReplyGenerated"]
    );
    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert_eq!(replies[0].0["text"], "Two threads are running.");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_held_unfinished_sentence_keeps_no_answer_waiting() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let (mut caller, from_caller) = ScriptedCaller::driven();

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            the_device_hears_a_sound(&from_caller).await;
            say(&talker, the_talker_is_saying("So earlier we")).await;
            say(&talker, the_talker_says("So earlier we")).await;
            the_call_has_taken(&talker).await;
            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(turn, &bus, thread_id, asks_the_caller()).await;
            until("the question to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            hang_up(&from_caller).await;
        }
    );

    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert!(
        replies.is_empty(),
        "the held sentence went unheard: {:?}",
        replies
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_answer_queued_behind_a_hold_waits_for_the_released_turn() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            the_device_hears_a_sound(&from_caller).await;
            say(&talker, the_talker_is_saying("Sure, I can")).await;
            say(&talker, the_talker_says("Sure, I can")).await;
            say(&talker, the_talker_is_saying(" do")).await;
            say(&talker, VoiceEvent::Audio(vec![5; 128])).await;
            the_call_has_taken(&talker).await;
            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(turn, &bus, thread_id, asks_the_caller()).await;
            emit_for_turn(turn, &bus, thread_id, the_doer_uses("list_files")).await;
            until("the call to read the question", || {
                log.lock()
                    .unwrap()
                    .history
                    .iter()
                    .any(|h| h.starts_with(WORKING_NOTE_TAG))
            })
            .await;
            say(&talker, the_caller_is_saying("Please")).await;
            the_call_has_taken(&talker).await;
            assert!(
                log.lock().unwrap().asked_to_speak.is_empty(),
                "the released turn is still in flight"
            );
            say(&talker, the_talker_says(" do that.")).await;
            until("the question to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            hang_up(&from_caller).await;
        }
    );

    assert_eq!(*audio_out.lock().unwrap(), 128, "the released audio, once");
    let frames = sent.lock().unwrap().clone();
    assert!(
        frames.iter().any(|frame| matches!(
            frame,
            ServerFrame::TalkerTranscript { text, .. } if text == " do"
        )),
        "{:?}",
        frames
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_callers_first_sound_cuts_nothing_off() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_caller_says("what have I got running")).await;
            await_frames(&sent, 1, "the caller's own turn to land").await;
            say(&talker, the_talker_is_saying("Two threads")).await;
            await_frames(&sent, 2, "the reply to start").await;
            from_caller
                .send(CallerFrame::Control(ClientControl::CallerStartedSpeaking {
                    over_reply: None,
                }))
                .await
                .expect("the caller to say they started");
            say(&talker, VoiceEvent::Audio(vec![9; 192])).await;
            say(&talker, the_talker_says("Two threads")).await;
            await_frames(&sent, 3, "the reply to end").await;
            hang_up(&from_caller).await;
        }
    );

    assert_eq!(*audio_out.lock().unwrap(), 192, "the rest was cut off");
    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert_eq!(replies.len(), 1, "{:?}", replies);
    assert_eq!(replies[0].0["interrupted"], false);
    let frames = sent.lock().unwrap().clone();
    assert!(
        !frames
            .iter()
            .any(|frame| matches!(frame, ServerFrame::Interrupted)),
        "{:?}",
        frames
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_onset_after_a_real_turn_earns_no_second_reply() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let provider = MockVoiceProvider::new(vec![
        the_caller_says("hello"),
        the_talker_says("hi"),
        VoiceEvent::CallerStartedSpeaking,
        the_caller_says(" "),
        the_talker_is_saying("Two threads"),
        VoiceEvent::Audio(vec![4; 256]),
        the_talker_says("Two threads"),
    ]);
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(5);
    let audio_out = Arc::clone(&caller.audio_out_bytes);
    let sent = Arc::clone(&caller.sent);

    run_call(
        &bus,
        &provider,
        &mut caller,
        &RecordingTurns::default(),
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;

    assert_eq!(*audio_out.lock().unwrap(), 0);
    let replies = rows_of(&pool, thread_id, "SpokenReplyGenerated").await;
    assert_eq!(replies.len(), 1, "{:?}", replies);
    assert_eq!(replies[0].0["text"], "hi");
    let frames = sent.lock().unwrap().clone();
    assert!(
        !frames
            .iter()
            .any(|frame| matches!(frame, ServerFrame::UserTranscript { .. })),
        "{:?}",
        frames
    );

    teardown_test_db(&db_name).await;
}

const RECITED: &[&str] = &[
    "I'm good, but I'm waiting on you.",
    "I'm still waiting for your answer.",
    "I do hand things over when you ask.",
    "On it! I'm opening it up again.",
    "Checking.",
    "Ah. It's because it's waiting for your answer.",
    "Sure, checking.",
    "Right, it was in the trigger's own thread.",
    "And now I see why.",
    "Okay, checking that.",
    "Right, that one's to do with the MCP server.",
];

#[tokio::test]
async fn a_run_of_turns_on_one_opener_is_cut_off_at_the_bound() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let bound = super::TURNS_ONE_OPENER_BUYS as usize;
    assert!(RECITED.len() > bound, "the script must outrun the bound");
    let mut script = vec![the_caller_says("okay, how are we")];
    script.extend(RECITED.iter().map(|line| the_talker_says(line)));

    let did = a_call_that_hears(&pool, &bus, thread_id, uuid::Uuid::new_v4(), script).await;

    let said: Vec<String> = replies(&did.events)
        .iter()
        .map(|reply| reply["text"].as_str().unwrap_or_default().to_string())
        .collect();
    let heard_in_full: Vec<String> = RECITED[..bound].iter().map(|s| s.to_string()).collect();
    assert_eq!(said, heard_in_full, "{:?}", said);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_caller_speaking_again_buys_another_answer() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let bound = super::TURNS_ONE_OPENER_BUYS as usize;
    let mut script = vec![the_caller_says("okay, how are we")];
    script.extend(RECITED.iter().take(bound).map(|line| the_talker_says(line)));
    script.push(the_talker_says("nobody hears this one"));
    script.push(the_caller_says("stop, listen to me"));
    script.push(the_talker_says("Sorry. Go on."));

    let did = a_call_that_hears(&pool, &bus, thread_id, uuid::Uuid::new_v4(), script).await;

    let said: Vec<String> = replies(&did.events)
        .iter()
        .map(|reply| reply["text"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(said.len(), bound + 1, "{:?}", said);
    assert_eq!(said.last().map(String::as_str), Some("Sorry. Go on."));
    assert!(
        !said.iter().any(|text| text == "nobody hears this one"),
        "{:?}",
        said
    );

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_turn_the_bound_muted_is_still_billed_and_reaches_no_round() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let bound = super::TURNS_ONE_OPENER_BUYS as usize;
    let mut script = vec![the_caller_says("okay, how are we")];
    script.extend(RECITED.iter().map(|line| the_talker_says(line)));

    let did = a_call_that_hears(&pool, &bus, thread_id, uuid::Uuid::new_v4(), script).await;

    assert_eq!(
        voice_captures(&did.events),
        RECITED.len(),
        "a muted turn went unbilled"
    );
    let overheard = did.overheard.len();
    assert_eq!(overheard, bound, "a muted turn was offered to a round");

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_wordless_turn_spends_nothing_off_the_budget() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let bound = super::TURNS_ONE_OPENER_BUYS as usize;
    let mut script = vec![the_caller_says("what have I got running")];
    script.extend((0..bound + 2).map(|_| the_talker_says("")));
    script.push(the_talker_says("Two threads."));

    let did = a_call_that_hears(&pool, &bus, thread_id, uuid::Uuid::new_v4(), script).await;

    let said: Vec<String> = replies(&did.events)
        .iter()
        .map(|reply| reply["text"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(said, vec!["Two threads.".to_string()], "{:?}", said);

    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn an_engine_relay_reopens_a_spent_floor() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;

    let bound = super::TURNS_ONE_OPENER_BUYS as usize;
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));
    let sent = Arc::clone(&caller.sent);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;

            say(&talker, the_caller_says("okay, how are we")).await;
            for line in RECITED.iter().take(bound) {
                say(&talker, the_talker_says(line)).await;
            }
            say(&talker, the_talker_says("nobody hears this one")).await;
            await_frames(&sent, bound + 2, "the budget to be spent").await;

            let turn = a_turn_starts(&bus, thread_id).await;
            emit_for_turn(turn, &bus, thread_id, asks_the_caller()).await;
            until("the question to be handed to the talker", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            say(&talker, the_talker_says("There's one waiting.")).await;
            await_frames(&sent, bound + 3, "the relayed answer to end").await;
            hang_up.notify_one();
        }
    );

    let said: Vec<String> = rows_of(&pool, thread_id, "SpokenReplyGenerated")
        .await
        .iter()
        .map(|(payload, _)| payload["text"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(said.len(), bound + 1, "{:?}", said);
    assert_eq!(
        said.last().map(String::as_str),
        Some("There's one waiting.")
    );
    assert!(
        !said.iter().any(|text| text == "nobody hears this one"),
        "{:?}",
        said
    );

    teardown_test_db(&db_name).await;
}

struct AnswerLostToALag<'a> {
    inner: MockVoiceProvider,
    bus: &'a EventBus,
    thread_id: uuid::Uuid,
    answer: &'static str,
}

#[async_trait::async_trait]
impl crate::voice::provider::VoiceProvider for AnswerLostToALag<'_> {
    fn name(&self) -> &'static str {
        crate::voice::provider::VoiceProvider::name(&self.inner)
    }

    fn model(&self) -> &str {
        crate::voice::provider::VoiceProvider::model(&self.inner)
    }

    fn billing_provider(&self) -> Option<BillingProvider> {
        crate::voice::provider::VoiceProvider::billing_provider(&self.inner)
    }

    async fn open(
        &self,
        opening: SessionOpening,
    ) -> Result<Box<dyn crate::voice::provider::VoiceSession>, BoxError> {
        let turn = a_turn_starts(self.bus, self.thread_id).await;
        emit_for_turn(
            turn,
            self.bus,
            self.thread_id,
            ThreadEvent::ResponseGenerated {
                text: self.answer.to_string(),
                images: vec![],
                model: None,
                reasoning_effort: None,
            },
        )
        .await;
        crate::test_support::flood_past_bus_capacity(self.bus);
        crate::voice::provider::VoiceProvider::open(&self.inner, opening).await
    }
}

#[tokio::test]
async fn an_answer_lost_to_a_lag_is_still_said_once() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let (inner, talker) = MockVoiceProvider::driven();
    let log = inner.log();
    let provider = AnswerLostToALag {
        inner,
        bus: &bus,
        thread_id,
        answer: "Two things are running.",
    };
    let turns = RecordingTurns::default();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_caller_opens_the_floor()).await;
            until("the answer to be said out loud", || {
                log.lock().unwrap().asked_to_speak.len() == 1
            })
            .await;
            hang_up.notify_one();
        }
    );

    let said = log.lock().unwrap().asked_to_speak.clone();
    assert_eq!(said.len(), 1, "said once, never twice: {:?}", said);
    assert!(said[0].contains("Two things are running."), "{:?}", said);

    teardown_test_db(&db_name).await;
}

mod guard_tests {
    #[test]
    fn ending_a_call_never_terminates_the_turn_it_started() {
        let terminators = [
            "emit_response_canceled",
            "emit_response_aborted",
            "make_terminal_event",
            "cancel_thread",
        ];
        let mut offenders = Vec::new();
        let mut scanned = 0;
        for (rel, text) in crate::test_support::source_scan::production_sources() {
            if !rel.starts_with("voice/") {
                continue;
            }
            scanned += 1;
            for name in terminators {
                if text.contains(name) {
                    offenders.push(format!("{}: {}", rel, name));
                }
            }
        }
        assert!(scanned > 5, "the scan found no voice sources to read");
        assert!(
            offenders.is_empty(),
            "a call must not end the doer's turn: {:?}",
            offenders
        );
    }
}

#[test]
fn both_adapters_replay_the_same_exchange_and_identify_the_start() {
    use crate::voice::{live, realtime, VoiceProvider};
    use serde_json::json;
    let mut state = live::TurnState::default();
    let now = tokio::time::Instant::now();
    let mut live_frame = |frame| live::map_event(&frame, &mut state, now);
    let mut seen = Vec::new();
    for (provider, transport, frames) in [
        (
            Box::new(live::LiveProvider::new(String::new(), "first".into()))
                as Box<dyn VoiceProvider>,
            "live",
            vec![
                live_frame(
                    json!({"type":"session.input_transcript.delta","delta":"Hello","start_ms":0}),
                ),
                live_frame(
                    json!({"type":"session.output_transcript.delta","delta":"Hi","start_ms":500}),
                ),
                live_frame(json!({"type":"session.output_audio.delta","delta":"AQI="})),
            ],
        ),
        (
            Box::new(realtime::RealtimeProvider::new(
                String::new(),
                "second".into(),
            )),
            "realtime",
            vec![
                realtime::map_event(
                    &json!({"type":"conversation.item.input_audio_transcription.delta","delta":"Hello"}),
                ),
                realtime::map_event(
                    &json!({"type":"conversation.item.input_audio_transcription.completed","transcript":"Hello"}),
                ),
                realtime::map_event(
                    &json!({"type":"response.output_audio_transcript.delta","delta":"Hi"}),
                ),
                realtime::map_event(&json!({"type":"response.output_audio.delta","delta":"AQI="})),
            ],
        ),
    ] {
        let start = super::session_started(uuid::Uuid::nil(), provider.as_ref());
        let payload = serde_json::to_value(start).unwrap();
        assert_eq!(payload["model"], provider.model());
        assert_eq!(payload["transport"], transport);
        assert_eq!(
            frames.into_iter().flatten().collect::<Vec<_>>(),
            vec![
                VoiceEvent::UserTranscript {
                    text: "Hello".into()
                },
                VoiceEvent::UserTurnEnded {
                    transcript: "Hello".into()
                },
                VoiceEvent::TalkerTranscript {
                    text: "Hi".into(),
                    at_ms: (transport == "live").then_some(0),
                },
                VoiceEvent::Audio(vec![1, 2]),
            ]
        );
        seen.push(transport);
    }
    assert_eq!(seen, ["live", "realtime"]);
}

#[test]
fn provider_diagnostics_exclude_free_text_and_oversize_codes() {
    use crate::voice::provider::diagnostic_code;
    assert_eq!(
        diagnostic_code(Some("response_cancel_not_active")),
        "response_cancel_not_active"
    );
    for invalid in [
        None,
        Some(""),
        Some("caller words"),
        Some("line\nbreak"),
        Some(&"a".repeat(80)),
    ] {
        assert_eq!(diagnostic_code(invalid), "unknown");
    }
}

#[tokio::test]
async fn voice_evidence_does_not_spend_a_continuation_on_a_card() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let decisions = NoDecisions::parked();
    let asked = decisions.asked();
    a_call_deciding(
        &pool,
        &bus,
        &decisions,
        vec![
            the_caller_goes_on("allow once"),
            answers_with("question:toolu_q0#opt0"),
            the_talker_says("Please repeat."),
        ],
    )
    .await;
    assert_eq!(asked.lock().unwrap().len(), 1);
    assert!(asked
        .lock()
        .unwrap()
        .iter()
        .all(|(_, text)| text.is_empty()));
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn voice_evidence_unknown_cards_block_work_on_both_paths() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let decisions = NoDecisions {
        unreadable: true,
        ..Default::default()
    };
    let script = || {
        vec![
            the_caller_says("check the report"),
            asks_for_the_doer(""),
            the_talker_says("Try again."),
        ]
    };
    for (log, woken) in [
        a_call_deciding(&pool, &bus, &decisions, script()).await,
        a_tool_less_call_deciding(&pool, &bus, &decisions, script()).await,
    ] {
        assert!(woken.is_empty());
        assert_eq!(
            log.lock().unwrap().resolved_tool_calls[0].1,
            crate::voice::decision::UNKNOWN
        );
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn voice_evidence_only_marks_complete_permission_answers_on_the_bus() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let mut decisions = NoDecisions::parked_on_a_permission();
    decisions.parked.as_mut().unwrap().sequence = PARKED_CARD_SEQUENCE;
    for holds_tool in [true, false] {
        let thread_id = a_chat_thread(&pool).await;
        let provider = MockVoiceProvider::new(vec![
            the_caller_says("Allow once"),
            the_caller_goes_on("Deny"),
            the_caller_is_saying("Allow once"),
        ]);
        let provider = if holds_tool {
            provider
        } else {
            provider.holding_no_answer_tool()
        };
        let mut caller = ScriptedCaller::new(vec![]).hanging_up_after(4);
        let mut call = subject(thread_id, uuid::Uuid::new_v4());
        call.actor = Some(MessageOrigin::Device {
            device_id: "paired:phone".into(),
        });
        run_call(
            &bus,
            &provider,
            &mut caller,
            &RecordingTurns::default(),
            &decisions,
            always_answer(),
            opening(),
            call,
        )
        .await;
        let events = thread_events(&pool, thread_id).await;
        let rows = voice_rows(&events);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].1["permission_sequence"], PARKED_CARD_SEQUENCE);
        assert!(rows[1..]
            .iter()
            .all(|(_, payload)| payload.get("permission_sequence").is_none()));
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn voice_a_result_counts_as_spoken_only_once_its_words_reached_the_caller() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for heard in [true, false] {
        let thread_id = a_chat_thread(&pool).await;
        let (provider, talker) = MockVoiceProvider::driven();
        let log = provider.log();
        let hang_up = Arc::new(Notify::new());
        let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));
        let audio_out = Arc::clone(&caller.audio_out_bytes);
        let turns = RecordingTurns::default();
        tokio::join!(
            run_call(
                &bus,
                &provider,
                &mut caller,
                &turns,
                free_doer(),
                always_answer(),
                opening(),
                subject(thread_id, uuid::Uuid::new_v4()),
            ),
            async {
                until("the session to open", || {
                    log.lock().unwrap().openings.len() == 1
                })
                .await;
                let turn = a_turn_starts(&bus, thread_id).await;
                emit_for_turn(
                    turn,
                    &bus,
                    thread_id,
                    ThreadEvent::ResponseGenerated {
                        text: "Two things are running.".to_string(),
                        images: vec![],
                        model: None,
                        reasoning_effort: None,
                    },
                )
                .await;
                until("the answer to be handed to the talker", || {
                    log.lock().unwrap().asked_to_speak.len() == 1
                })
                .await;
                // A Live talker streams silence before it speaks, so audio
                // alone never proves the caller heard the result.
                talker
                    .send(VoiceEvent::Audio(vec![0; 960]))
                    .await
                    .expect("the talker is listening");
                until("the silence to reach the caller", || {
                    *audio_out.lock().unwrap() > 0
                })
                .await;
                if heard {
                    for event in [
                        the_talker_is_saying("Two things"),
                        VoiceEvent::Audio(vec![7; 960]),
                        the_talker_says("Two things are running."),
                    ] {
                        talker.send(event).await.expect("the talker is listening");
                    }
                    until("the reply's words to reach the caller", || {
                        *audio_out.lock().unwrap() > 960
                    })
                    .await;
                }
                hang_up.notify_one();
            }
        );
        let events = thread_events(&pool, thread_id).await;
        let ended = events
            .iter()
            .find(|(kind, _)| kind == "VoiceSessionEnded")
            .expect("the call ended");
        let spoken = ended.1["spoken_result_ids"].as_array().unwrap();
        assert_eq!(spoken.len(), usize::from(heard), "heard: {heard}");
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn voice_a_failed_transcription_asks_the_caller_aloud_to_repeat() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let provider = MockVoiceProvider::new(vec![VoiceEvent::InputFailed]);
    let log = provider.log();
    let hang_up = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(Arc::clone(&hang_up));
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the talker to be asked to speak", || {
                !log.lock().unwrap().asked_to_speak.is_empty()
            })
            .await;
            hang_up.notify_one();
        }
    );
    let asked = log.lock().unwrap().asked_to_speak.clone();
    assert_eq!(asked, [super::NOT_TRANSCRIBED]);
    assert!(!sent
        .lock()
        .unwrap()
        .iter()
        .any(|frame| matches!(frame, ServerFrame::Error { .. })));
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn speech_held_for_echo_cannot_answer_a_newer_card() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = a_chat_thread(&pool).await;
    let decisions = NoDecisions::default();
    let turns = RecordingTurns::default();
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let mut call = subject(thread, uuid::Uuid::new_v4());
    call.actor = Some(MessageOrigin::Device {
        device_id: "phone".into(),
    });
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            &decisions,
            always_answer(),
            opening(),
            call
        ),
        async {
            await_frames(&sent, 0, "open").await;
            from_caller
                .send(CallerFrame::Control(ClientControl::CaptureWindow {
                    active: true,
                }))
                .await
                .unwrap();
            from_caller.send(CallerFrame::Audio(vec![0])).await.unwrap();
            until("capture boundary", || {
                log.lock().unwrap().audio_in_bytes == 1
            })
            .await;
            let turn = a_turn_starts(&bus, thread).await;
            emit_for_turn(
                turn,
                &bus,
                thread,
                ThreadEvent::CommandPermissionRequested {
                    decision_trace: None,
                    judge_failure: None,
                    request_id: "req-cmd".into(),
                    tool_use_id: "toolu_b0".into(),
                    tool_name: "run_bash".into(),
                    command: "rm -rf build".into(),
                    summary: "Deletes files.".into(),
                    grant_head: None,
                    grant_offer: None,
                },
            )
            .await;
            until("new card", || {
                !log.lock().unwrap().asked_to_speak.is_empty()
            })
            .await;
            let mut card = NoDecisions::parked_on_a_permission().parked.unwrap();
            card.sequence = sqlx::query_scalar("SELECT sequence FROM events WHERE thread_id=$1 AND event_type='CommandPermissionRequested'")
                .bind(thread).fetch_one(&pool).await.unwrap();
            decisions
                .card_snapshots
                .lock()
                .unwrap()
                .push_back(Some(card));
            the_device_hears_a_sound(&from_caller).await;
            from_caller
                .send(CallerFrame::Control(ClientControl::CaptureWindow {
                    active: false,
                }))
                .await
                .unwrap();
            say(&talker, the_caller_says("Allow once")).await;
            until("caller words", || {
                sent.lock()
                    .unwrap()
                    .iter()
                    .any(|f| matches!(f, ServerFrame::UserTurnEnded { .. }))
            })
            .await;
            hang_up(&from_caller).await;
        }
    );
    let events = thread_events(&pool, thread).await;
    assert!(voice_rows(&events)[0]
        .1
        .get("permission_sequence")
        .is_none());
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn voice_a_card_newer_than_the_onset_never_takes_the_callers_words() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let mut decisions = NoDecisions::parked_on_a_permission();
    decisions.parked.as_mut().unwrap().sequence = i64::MAX;
    let thread_id = a_chat_thread(&pool).await;
    let provider = MockVoiceProvider::new(vec![the_caller_says("Allow once")]);
    let mut call = subject(thread_id, uuid::Uuid::new_v4());
    call.actor = Some(MessageOrigin::Device {
        device_id: "paired:phone".into(),
    });
    run_call(
        &bus,
        &provider,
        &mut ScriptedCaller::new(vec![]).hanging_up_after(2),
        &RecordingTurns::default(),
        &decisions,
        always_answer(),
        opening(),
        call,
    )
    .await;
    let events = thread_events(&pool, thread_id).await;
    let rows = voice_rows(&events);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].1.get("permission_sequence").is_none());
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn voice_live_disconnect_writes_the_fragment_without_permission_authority() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let mut decisions = NoDecisions::parked_on_a_permission();
    decisions.parked.as_mut().unwrap().sequence = PARKED_CARD_SEQUENCE;
    let provider = MockVoiceProvider::ending_after(
        crate::voice::live::tests::caller_disconnects_mid_sentence("Allow once"),
    )
    .holding_no_answer_tool();
    let thread = a_chat_thread(&pool).await;
    let mut call = subject(thread, uuid::Uuid::new_v4());
    call.actor = Some(MessageOrigin::Device {
        device_id: "paired:phone".into(),
    });
    run_call(
        &bus,
        &provider,
        &mut ScriptedCaller::new(vec![]),
        &RecordingTurns::default(),
        &decisions,
        always_answer(),
        opening(),
        call,
    )
    .await;
    let events = thread_events(&pool, thread).await;
    let rows = voice_rows(&events);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1["text"], "Allow once");
    assert!(rows[0].1.get("permission_sequence").is_none());
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn voice_a_wordless_reonset_prompts_a_fresh_answer_without_rebinding() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let mut decisions = NoDecisions::parked_on_a_permission();
    decisions.parked.as_mut().unwrap().sequence = PARKED_CARD_SEQUENCE;
    decisions.card_snapshots.get_mut().unwrap().push_back(None);
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let log = provider.log();
    let thread = a_chat_thread(&pool).await;
    let turns = RecordingTurns::default();
    let mut call = subject(thread, uuid::Uuid::new_v4());
    call.actor = Some(MessageOrigin::Device {
        device_id: "paired:phone".into(),
    });
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            &decisions,
            always_answer(),
            opening(),
            call
        ),
        async {
            the_device_hears_a_sound(&from_caller).await;
            until("first card snapshot", || {
                decisions.card_snapshots.lock().unwrap().is_empty()
            })
            .await;
            the_device_hears_a_sound(&from_caller).await;
            from_caller
                .send(CallerFrame::Audio(vec![0; 2]))
                .await
                .unwrap();
            until("device reonset processed", || {
                log.lock().unwrap().audio_in_bytes == 2
            })
            .await;
            say(&talker, VoiceEvent::InputCommitted).await;
            say(&talker, the_caller_says("Allow once")).await;
            until("complete caller answer", || {
                sent.lock().unwrap().iter().any(|frame| {
                    matches!(frame, ServerFrame::UserTurnEnded { transcript } if transcript == "Allow once")
                })
            })
            .await;
            assert!(log
                .lock()
                .unwrap()
                .asked_to_speak
                .iter()
                .any(|note| note.contains("say the option again")));
            the_device_hears_a_sound(&from_caller).await;
            from_caller
                .send(CallerFrame::Audio(vec![0; 2]))
                .await
                .unwrap();
            until("fresh device onset processed", || {
                log.lock().unwrap().audio_in_bytes == 4
            })
            .await;
            say(&talker, VoiceEvent::InputCommitted).await;
            say(&talker, the_caller_says("Allow once")).await;
            until("new caller answer", || {
                sent.lock().unwrap().iter().filter(|frame| {
                    matches!(frame, ServerFrame::UserTurnEnded { transcript } if transcript == "Allow once")
                }).count() == 2
            }).await;
            hang_up(&from_caller).await;
        }
    );
    let events = thread_events(&pool, thread).await;
    let rows = voice_rows(&events);
    assert!(rows[0].1.get("permission_sequence").is_none());
    assert_eq!(
        rows.last().unwrap().1["permission_sequence"],
        PARKED_CARD_SEQUENCE
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn voice_live_delegates_late_words_after_an_uncut_preamble() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let provider = provider.holding_no_answer_tool();
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let thread = a_chat_thread(&pool).await;
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread, uuid::Uuid::new_v4()),
        ),
        async {
            for frame in crate::voice::live::tests::delegation_with_late_words("Check my calendar.")
            {
                say(&talker, frame).await;
            }
            until("late words delegated", || !woken.lock().unwrap().is_empty()).await;
            hang_up(&from_caller).await;
        }
    );
    assert_eq!(*woken.lock().unwrap(), ["Check my calendar."]);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn voice_a_cut_live_fragment_releases_the_onset_for_the_next_answer() {
    assert_cut_live_fragment_onset(CutOnset::Absent).await;
}

#[tokio::test]
async fn voice_a_cut_live_fragment_keeps_a_device_onset_bound_to_its_card() {
    assert_cut_live_fragment_onset(CutOnset::DuringReply).await;
}

#[tokio::test]
async fn voice_a_cut_live_fragment_releases_a_device_onset_from_before_the_reply() {
    assert_cut_live_fragment_onset(CutOnset::BeforeReply).await;
}

#[tokio::test]
async fn voice_a_cut_live_fragment_keeps_an_onset_that_cut_audio_before_its_words() {
    assert_cut_live_fragment_onset(CutOnset::AtTheCut).await;
}

#[tokio::test]
async fn voice_a_cut_is_not_tied_to_an_onset_once_audio_passed_a_pending_lookup() {
    use crate::voice::call::{Relay, Step};
    use crate::voice::provider::VoiceProvider;
    use std::collections::VecDeque;
    let (provider, _talker) = MockVoiceProvider::driven();
    let mut session = provider.open(opening()).await.unwrap();
    let mut caller = ScriptedCaller::new(vec![
        CallerFrame::Audio(vec![0; 2]),
        CallerFrame::Control(ClientControl::BargeIn { reply: Some(1) }),
    ]);
    let mut relay = Relay {
        talker: &mut *session,
        caller: &mut caller,
        pending: VecDeque::new(),
        failure: None,
        closing: false,
        forwarded_audio: false,
        words_to_caller: 0,
        onset_awaits_audio: false,
    };
    let onset = relay.heard(CallerFrame::Control(ClientControl::CallerStartedSpeaking {
        over_reply: None,
    }));
    assert!(matches!(onset, Step::CallerStartedSpeaking(None)));
    relay
        .during(false, async {
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
        })
        .await;
    assert!(
        matches!(relay.pending.front(), Some(Step::BargeIn(Some(1), false))),
        "the cut still claimed the earlier onset"
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CutOnset {
    Absent,
    BeforeReply,
    DuringReply,
    AtTheCut,
}

async fn assert_cut_live_fragment_onset(onset: CutOnset) {
    let bound_to_the_cut = matches!(onset, CutOnset::DuringReply | CutOnset::AtTheCut);
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let decisions = NoDecisions::default();
    let mut permission = NoDecisions::parked_on_a_permission().parked.unwrap();
    permission.sequence = PARKED_CARD_SEQUENCE;
    let (provider, talker) = MockVoiceProvider::driven();
    let provider = provider.holding_no_answer_tool();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let thread = a_chat_thread(&pool).await;
    let mut call = subject(thread, uuid::Uuid::new_v4());
    call.actor = Some(MessageOrigin::Device {
        device_id: "paired:phone".into(),
    });
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            &decisions,
            always_answer(),
            opening(),
            call
        ),
        async {
            say(&talker, the_caller_says("Hello")).await;
            until("first caller turn finished", || {
                sent.lock().unwrap().iter().any(|frame| matches!(frame, ServerFrame::UserTurnEnded { transcript } if transcript == "Hello"))
            }).await;
            if onset == CutOnset::BeforeReply {
                say(&talker, VoiceEvent::Audio(vec![0; 2])).await;
                until("silent Live audio forwarded", || {
                    *audio_out.lock().unwrap() == 2
                })
                .await;
                the_device_hears_a_sound(&from_caller).await;
                from_caller
                    .send(CallerFrame::Audio(vec![0; 2]))
                    .await
                    .unwrap();
                until("device onset before the reply processed", || {
                    log.lock().unwrap().audio_in_bytes == 2
                })
                .await;
            }
            let mut late =
                crate::voice::live::tests::delegation_with_late_words("Move it.").into_iter();
            if onset == CutOnset::AtTheCut {
                say(&talker, VoiceEvent::Audio(vec![1; 2])).await;
                until("Live audio forwarded before its words", || {
                    *audio_out.lock().unwrap() == 2
                })
                .await;
                the_device_hears_a_sound(&from_caller).await;
            } else {
                say(&talker, late.next().unwrap()).await;
                until("first talker words", || {
                    sent.lock()
                        .unwrap()
                        .iter()
                        .any(|frame| matches!(frame, ServerFrame::TalkerTranscript { .. }))
                })
                .await;
            }
            from_caller
                .send(CallerFrame::Control(ClientControl::BargeIn {
                    reply: Some(1),
                }))
                .await
                .unwrap();
            until("the reply to be cut", || log.lock().unwrap().cancels == 1).await;
            if onset == CutOnset::DuringReply {
                the_device_hears_a_sound(&from_caller).await;
                from_caller
                    .send(CallerFrame::Audio(vec![0; 2]))
                    .await
                    .unwrap();
                until("device onset processed", || {
                    log.lock().unwrap().audio_in_bytes == 2
                })
                .await;
            }
            for frame in late {
                say(&talker, frame).await;
            }
            until("old delegation refused", || {
                !log.lock().unwrap().resolved_tool_calls.is_empty()
            })
            .await;
            say(
                &talker,
                VoiceEvent::TalkerTurnEnded {
                    transcript: String::new(),
                    usage: ApiUsage::default(),
                },
            )
            .await;
            say(
                &talker,
                VoiceEvent::Preview {
                    text: "ready".into(),
                },
            )
            .await;
            until("call ready for a fresh utterance", || {
                sent.lock().unwrap().iter().any(|frame| matches!(frame, ServerFrame::UserTranscript { text } if text == "ready"))
            }).await;
            decisions
                .card_snapshots
                .lock()
                .unwrap()
                .push_back(Some(permission));
            if !bound_to_the_cut {
                the_device_hears_a_sound(&from_caller).await;
                from_caller
                    .send(CallerFrame::Audio(vec![0; 2]))
                    .await
                    .unwrap();
                let expected_audio = if onset == CutOnset::BeforeReply { 4 } else { 2 };
                until("fresh device onset processed", || {
                    log.lock().unwrap().audio_in_bytes == expected_audio
                })
                .await;
            }
            say(&talker, the_caller_says("Allow once")).await;
            until("fresh answer saved", || {
                sent.lock().unwrap().iter().any(|frame| matches!(frame, ServerFrame::UserTurnEnded { transcript } if transcript == "Allow once"))
            }).await;
            hang_up(&from_caller).await;
        }
    );
    let events = thread_events(&pool, thread).await;
    let rows = voice_rows(&events);
    let fragment = rows.iter().find(|row| row.1["text"] == "Move it.").unwrap();
    assert!(fragment.1.get("permission_sequence").is_none());
    let sequence = rows.last().unwrap().1["permission_sequence"].as_i64();
    assert_eq!(
        sequence,
        (!bound_to_the_cut).then_some(PARKED_CARD_SEQUENCE)
    );
    assert!(sent.lock().unwrap().iter().any(|frame| {
        matches!(frame, ServerFrame::Error { message } if message.contains("Please say the whole sentence again"))
    }));
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn voice_live_delegates_the_new_request_before_the_cut_reply_ends() {
    assert_live_delegation_after_cut(true).await;
}

#[tokio::test]
async fn voice_live_refuses_an_old_delegation_after_new_words() {
    assert_live_delegation_after_cut(false).await;
}

#[tokio::test]
async fn a_fresh_delegation_after_a_cut_carries_the_original_request_once() {
    assert_retry_after_cut(false, true).await;
}

#[tokio::test]
async fn a_fresh_delegation_before_the_next_transcript_keeps_the_cut_request() {
    assert_retry_after_cut(true, true).await;
}

#[tokio::test]
async fn a_replacement_does_not_carry_a_refused_request() {
    assert_retry_after_cut(false, false).await;
}

async fn assert_retry_after_cut(tool_first: bool, retry: bool) {
    use crate::engine::ports::agent_loop::{framed_injected_prompt, InjectionDelivery};
    use crate::engine::{InjectedPrompt, InjectedPromptKind};

    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let thread = a_chat_thread(&pool).await;
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, VoiceEvent::InputCommitted).await;
            say(&talker, the_caller_says("Check my calendar")).await;
            say(&talker, the_talker_is_saying("On it.")).await;
            until("the acknowledgement", || {
                sent.lock()
                    .unwrap()
                    .iter()
                    .any(|frame| matches!(frame, ServerFrame::TalkerTranscript { .. }))
            })
            .await;
            cut_in(&from_caller).await;
            until("cut", || log.lock().unwrap().cancels == 1).await;
            say(&talker, asks_for_the_doer("First attempt")).await;
            until("refusal", || {
                !log.lock().unwrap().resolved_tool_calls.is_empty()
            })
            .await;
            assert!(woken.lock().unwrap().is_empty());
            say(&talker, the_talker_says("On it.")).await;
            let ask = delegation(
                if retry {
                    "Check schedule"
                } else {
                    "Check weather"
                },
                retry,
            );
            let words = the_caller_says(if retry {
                "On it."
            } else {
                "Check the weather instead."
            });
            if tool_first {
                say(&talker, ask).await;
                say(&talker, words).await;
            } else {
                say(&talker, VoiceEvent::InputCommitted).await;
                say(&talker, words).await;
                say(&talker, ask).await;
            }
            until("new handoff", || !woken.lock().unwrap().is_empty()).await;
            hang_up(&from_caller).await;
        }
    );
    let expected = if retry {
        "Check my calendar On it."
    } else {
        "Check the weather instead."
    };
    assert_eq!(*woken.lock().unwrap(), [expected]);
    let injected = InjectedPrompt {
        text: woken.lock().unwrap()[0].clone(),
        event_id: Some(turns.anchors().lock().unwrap()[0]),
        mode: ActorMode::Human,
        spawning_event_id: None,
        images: None,
        origin: None,
        kind: InjectedPromptKind::UserText,
    };
    assert!(framed_injected_prompt(&injected, InjectionDelivery::MidTurn).ends_with(expected));
    assert_eq!(
        log.lock().unwrap().resolved_tool_calls[0].1,
        super::CUT_BEFORE_IT_WENT_THROUGH
    );
    teardown_test_db(&db).await;
}

async fn assert_live_delegation_after_cut(finalized_by_delegation: bool) {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let provider = provider.holding_no_answer_tool();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let thread = a_chat_thread(&pool).await;
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("Check my email")).await;
            if finalized_by_delegation {
                say(&talker, asks_for_the_doer("Check my email")).await;
                until("the original request", || woken.lock().unwrap().len() == 1).await;
            }
            say(&talker, the_talker_is_saying("An earlier reply")).await;
            until("the earlier reply", || {
                sent.lock().unwrap().iter().any(|frame| matches!(frame, ServerFrame::TalkerTranscript { text, .. } if text == "An earlier reply"))
            }).await;
            from_caller
                .send(CallerFrame::Control(ClientControl::BargeIn {
                    reply: Some(1),
                }))
                .await
                .unwrap();
            until("the earlier reply to be cut", || {
                log.lock().unwrap().cancels == 1
            })
            .await;
            if finalized_by_delegation {
                for frame in crate::voice::live::tests::card_exchange("Check my calendar") {
                    say(&talker, frame).await;
                }
                until("the replacement request", || {
                    woken.lock().unwrap().len() == 2
                })
                .await;
            } else {
                say(&talker, the_caller_says("Check my calendar")).await;
                let stale = crate::voice::live::tests::untimed_delegation();
                say(&talker, stale).await;
                until("the stale delegation to be resolved", || {
                    !log.lock().unwrap().resolved_tool_calls.is_empty()
                })
                .await;
                let note = log.lock().unwrap().resolved_tool_calls[0].1.clone();
                assert!(note.contains("cut short"));
                assert!(!note.contains("retry_cut_request"));
                assert_eq!(note, super::CUT_WITHOUT_RETRY_ARGUMENT);
            }
            hang_up(&from_caller).await;
        }
    );
    let expected: &[&str] = if finalized_by_delegation {
        &["Check my email", "Check my calendar"]
    } else {
        &[]
    };
    assert_eq!(*woken.lock().unwrap(), expected);
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn concurrent_results_wait_for_the_first_reply_even_before_audio() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = a_chat_thread(&pool).await;
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let turns = RecordingTurns::default();
    let stop = Arc::new(Notify::new());
    let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(stop.clone());
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread, uuid::Uuid::new_v4())
        ),
        async {
            until("open", || !log.lock().unwrap().openings.is_empty()).await;
            for text in ["First result", "Second result"] {
                let turn = a_turn_starts(&bus, thread).await;
                emit_for_turn(turn, &bus, thread, the_doer_answers(text)).await;
            }
            let turn = a_turn_starts(&bus, thread).await;
            emit_for_turn(turn, &bus, thread, the_doer_uses("list_files")).await;
            until("progress after both results", || {
                log.lock()
                    .unwrap()
                    .history
                    .iter()
                    .any(|s| s.contains("list_files"))
            })
            .await;
            assert_eq!(log.lock().unwrap().asked_to_speak.len(), 1);
            say(&talker, the_talker_says("First result")).await;
            until("second relay", || {
                log.lock().unwrap().asked_to_speak.len() == 2
            })
            .await;
            stop.notify_one();
        }
    );
    let requests = log.lock().unwrap().asked_to_speak.clone();
    assert!(requests[0].contains("First result"));
    assert!(requests[1].contains("Second result"));
    assert_eq!(
        rows_of(&pool, thread, "SpokenReplyGenerated").await.len(),
        1
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn only_ongoing_silent_work_gets_one_spoken_acknowledgement() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for reply in ["", "Checking."] {
        let thread = a_chat_thread(&pool).await;
        let provider = MockVoiceProvider::new(vec![
            the_caller_says("check it"),
            asks_for_the_doer("check"),
            the_talker_says(reply),
        ]);
        let log = provider.log();
        let turns = RecordingTurns::default();
        let stop = Arc::new(Notify::new());
        let mut caller = ScriptedCaller::new(vec![]).hanging_up_on(stop.clone());
        tokio::join!(
            run_call(
                &bus,
                &provider,
                &mut caller,
                &turns,
                free_doer(),
                always_answer(),
                opening(),
                subject(thread, uuid::Uuid::new_v4())
            ),
            async {
                until("delegation", || !turns.woken().lock().unwrap().is_empty()).await;
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                stop.notify_one();
            }
        );
        assert_eq!(
            log.lock().unwrap().asked_to_speak.len(),
            usize::from(reply.is_empty())
        );
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn voice_a_result_supersedes_an_ack_waiting_for_a_tool_reply() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread = a_chat_thread(&pool).await;
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    log.lock().unwrap().reply_in_flight = true;
    let turns = RecordingTurns::default();
    let (mut caller, phone) = ScriptedCaller::driven();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("Check it")).await;
            say(&talker, asks_for_the_doer("check")).await;
            until("delegation", || !turns.anchors.lock().unwrap().is_empty()).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert!(log.lock().unwrap().asked_to_speak.is_empty());
            let turn = turns.anchors.lock().unwrap()[0];
            emit_for_turn(turn, &bus, thread, the_doer_answers("Result is ready")).await;
            log.lock().unwrap().reply_in_flight = false;
            say(&talker, the_talker_says("")).await;
            until("result relay", || {
                !log.lock().unwrap().asked_to_speak.is_empty()
            })
            .await;
            hang_up(&phone).await;
        }
    );
    let requests = log.lock().unwrap().asked_to_speak.clone();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains("Result is ready"));
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn audio_flows_during_card_reads_answers_and_wake() {
    let (pool, db) = setup_test_db().await;
    for stage in ["read", "answer", "wake"] {
        let (bus, _rx) = EventBus::new(pool.clone());
        let decisions = NoDecisions {
            block: (stage == "read").then(Default::default),
            block_answer: (stage == "answer").then(Default::default),
            ..Default::default()
        };
        let turns = RecordingTurns {
            block: (stage == "wake").then(Default::default),
            ..Default::default()
        };
        let (entered, release) = decisions
            .block
            .as_ref()
            .or(decisions.block_answer.as_ref())
            .or(turns.block.as_ref())
            .unwrap();
        let (provider, talker) = MockVoiceProvider::driven();
        let (mut caller, phone) = ScriptedCaller::driven();
        let out = caller.audio_out_bytes.clone();
        let log = provider.log();
        let check = async {
            talker.send(the_caller_opens_the_floor()).await.unwrap();
            match stage {
                "answer" => say(&talker, answers_with("answer")).await,
                "wake" => say(&talker, asks_for_the_doer("check")).await,
                _ => {}
            }
            tokio::time::timeout(Duration::from_secs(3), entered.notified())
                .await
                .unwrap();
            phone.send(CallerFrame::Audio(vec![1; 42])).await.unwrap();
            talker.send(VoiceEvent::Audio(vec![2; 64])).await.unwrap();
            let flowed = tokio::time::timeout(Duration::from_secs(1), async {
                while *out.lock().unwrap() != 64 || log.lock().unwrap().audio_in_bytes != 42 {
                    tokio::task::yield_now().await;
                }
            })
            .await;
            release.notify_one();
            phone.send(CallerFrame::Closed).await.unwrap();
            flowed
        };
        let call = run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            &decisions,
            always_answer(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4()),
        );
        let (_, flowed) = tokio::join!(call, check);
        flowed.unwrap_or_else(|_| panic!("audio blocked during {stage}"));
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn setup_names_the_stalled_stage_or_stops_when_the_caller_leaves() {
    use crate::engine::ports::voice::setup_stage;
    tokio::time::pause();
    for stage in ["settings", "context", "confirmation"] {
        let mut caller = ScriptedCaller::new(vec![]);
        assert!(
            setup_stage(&mut caller, stage, std::future::pending::<()>())
                .await
                .is_none()
        );
        assert!(matches!(&caller.sent.lock().unwrap()[..],
            [ServerFrame::Error { message }] if message.contains(stage)));
    }
    let mut caller = ScriptedCaller::new(vec![CallerFrame::Closed]);
    assert!(
        setup_stage(&mut caller, "confirmation", std::future::pending::<()>())
            .await
            .is_none()
    );
    assert!(caller.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn audio_flows_during_spoken_and_usage_writes() {
    let (pool, db) = setup_test_db().await;
    for usage in [false, true] {
        let (bus, _rx) = EventBus::new(pool.clone());
        let (provider, talker) = MockVoiceProvider::driven();
        let (mut caller, phone) = ScriptedCaller::driven();
        let sent = caller.sent.clone();
        let out = caller.audio_out_bytes.clone();
        let log = provider.log();
        let thread_id = a_chat_thread(&pool).await;
        let check = async {
            await_frames(&sent, 0, "start").await;
            if usage {
                say(&talker, the_caller_opens_the_floor()).await;
                await_frames(&sent, 1, "caller words").await;
            }
            let mut lock = pool.begin().await.unwrap();
            sqlx::query("LOCK TABLE events IN SHARE MODE")
                .execute(&mut *lock)
                .await
                .unwrap();
            say(
                &talker,
                if usage {
                    the_talker_says("First reply")
                } else {
                    the_caller_opens_the_floor()
                },
            )
            .await;
            crate::test_support::wait_until_blocked_on_locks(&pool, 1).await;
            phone.send(CallerFrame::Audio(vec![1; 42])).await.unwrap();
            say(&talker, VoiceEvent::Audio(vec![2; 64])).await;
            until("duplex audio during a blocked insert", || {
                *out.lock().unwrap() == 64 && log.lock().unwrap().audio_in_bytes == 42
            })
            .await;
            lock.rollback().await.unwrap();
            hang_up(&phone).await;
        };
        let turns = RecordingTurns::default();
        let call = run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        );
        tokio::join!(call, check);
        let rows = thread_events(&pool, thread_id).await;
        assert_eq!(rows.last().unwrap().0, "VoiceSessionEnded");
        assert_eq!(
            crate::test_support::aux_captures(&pool, thread_id, "voice")
                .await
                .len(),
            usize::from(usage)
        );
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_failed_caller_write_is_visible_and_cannot_wake_work() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    crate::test_support::refuse_event_type(&pool, "SpokenMessageReceived").await;
    let provider =
        MockVoiceProvider::ending_after(vec![the_caller_opens_the_floor(), asks_for_the_doer("")]);
    let mut caller = ScriptedCaller::new(vec![]);
    let turns = RecordingTurns::default();
    run_call(
        &bus,
        &provider,
        &mut caller,
        &turns,
        free_doer(),
        always_answer(),
        opening(),
        subject(thread_id, uuid::Uuid::new_v4()),
    )
    .await;
    assert!(caller.sent.lock().unwrap().iter().any(
        |frame| matches!(frame, ServerFrame::Error{message} if message == super::STORE_FAILED)
    ));
    assert!(turns.woken.lock().unwrap().is_empty());
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn voice_adapters_keep_paired_card_evidence_separate_from_tool_choices() {
    use crate::voice::{live, realtime};
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    for permission in [true, false] {
        let words = if permission { "Allow once" } else { "Run it" };
        let choice = if permission {
            "command:req-cmd#allow-once".into()
        } else {
            format!("question:{PARKED_QUESTION}#opt0")
        };
        for (tools, script) in [
            (true, realtime::tests::card_exchange(words, &choice).await),
            (false, live::tests::card_exchange(words)),
        ] {
            let mut decisions = if permission {
                NoDecisions::parked_on_a_permission()
                    .answering_with(vec![Resolution::Refused("screen".into())])
            } else {
                NoDecisions::parked()
            };
            decisions.parked.as_mut().unwrap().sequence = PARKED_CARD_SEQUENCE;
            let provider = MockVoiceProvider::ending_after(script);
            let provider = if tools {
                provider
            } else {
                provider.holding_no_answer_tool()
            };
            let thread = a_chat_thread(&pool).await;
            let mut call = subject(thread, uuid::Uuid::new_v4());
            call.actor = Some(MessageOrigin::Device {
                device_id: "paired:phone".into(),
            });
            let turns = RecordingTurns::default();
            run_call(
                &bus,
                &provider,
                &mut ScriptedCaller::new(vec![]),
                &turns,
                &decisions,
                always_answer(),
                opening(),
                call,
            )
            .await;
            assert!(turns.woken().lock().unwrap().is_empty());
            let events = thread_events(&pool, thread).await;
            let rows = voice_rows(&events);
            assert_eq!(rows.len(), 1, "{events:?}");
            assert_eq!(rows[0].1["text"], words);
            assert_eq!(
                rows[0].1["permission_sequence"].as_i64(),
                permission.then_some(PARKED_CARD_SEQUENCE)
            );
            assert_eq!(rows[0].1["actor"]["device_id"], "paired:phone");
            let asked = decisions.asked.lock().unwrap();
            if !permission {
                assert_eq!(asked.len(), 1);
                assert_eq!(asked[0].1, words);
            } else if !tools {
                assert!(asked.is_empty());
            }
            assert_eq!(provider.log().lock().unwrap().resolved_tool_calls.len(), 1);
        }
    }
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn inferred_turn_provider_forwards_split_after_ms_on_reply_end() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let (provider, talker) = MockVoiceProvider::driven();
    let provider = provider.inferring_turn_ends_after(700);
    let log = provider.log();
    let turns = RecordingTurns::default();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);

    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4()),
        ),
        async {
            until("the session to open", || {
                log.lock().unwrap().openings.len() == 1
            })
            .await;
            say(&talker, the_caller_says("Hello")).await;
            say(&talker, the_talker_is_saying("Hi")).await;
            say(&talker, the_talker_says("Hi")).await;
            until("talker_turn_ended", || {
                sent.lock()
                    .unwrap()
                    .iter()
                    .any(|f| matches!(f, ServerFrame::TalkerTurnEnded { .. }))
            })
            .await;
            hang_up(&from_caller).await;
        }
    );

    {
        let frames = sent.lock().unwrap();
        assert!(
            frames.contains(&ServerFrame::TalkerTurnEnded {
                split_after_ms: Some(700),
            }),
            "expected split_after_ms=Some(700) in {frames:?}"
        );
    }
    teardown_test_db(&db_name).await;
}

async fn let_time_pass(by: Duration) {
    tokio::time::pause();
    tokio::time::advance(by).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    tokio::time::resume();
}

/// Lets the silence bound run out, and no further.
async fn let_only_the_bound_lapse() {
    let_time_pass(super::CALLER_WAITED_LONG_ENOUGH + Duration::from_millis(500)).await;
}

async fn until_checked(check: &HeldCheck, count: usize) {
    until("the answer check to start", || check.asked().len() >= count).await;
}

fn spoken_rows(events: &[(String, serde_json::Value)]) -> Vec<String> {
    voice_rows(events)
        .into_iter()
        .filter(|(kind, _)| kind == "SpokenMessageReceived")
        .map(|(_, payload)| payload["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test]
async fn a_hmm_the_answer_check_dismisses_raises_no_notice_even_while_a_card_parks_the_doer() {
    let (pool, db_name) = setup_test_db().await;
    let parked = NoDecisions::parked();
    for decisions in [free_doer(), &parked] {
        let (bus, _rx) = EventBus::new(pool.clone());
        let (provider, talker) = MockVoiceProvider::driven();
        let (mut caller, from_caller) = ScriptedCaller::driven();
        let sent = Arc::clone(&caller.sent);
        let turns = RecordingTurns::default();
        let woken = turns.woken();
        let (check, release) = HeldCheck::new();
        release.send(AnswerVerdict::NothingToAnswer).unwrap();
        let thread_id = a_chat_thread(&pool).await;
        tokio::join!(
            run_call(
                &bus,
                &provider,
                &mut caller,
                &turns,
                decisions,
                check.clone(),
                opening(),
                subject(thread_id, uuid::Uuid::new_v4())
            ),
            async {
                say(&talker, the_caller_says("can you look into it")).await;
                say(&talker, the_talker_says("Okay, taken.")).await;
                await_frames(&sent, 2, "the reply").await;
                say(&talker, the_caller_is_saying("hmm")).await;
                await_frames(&sent, 3, "the hmm").await;
                let_the_bound_lapse().await;
                assert_eq!(check.asked(), vec!["hmm".to_string()]);
                assert!(error_frames(&sent).is_empty(), "{:?}", error_frames(&sent));
                assert!(woken.lock().unwrap().is_empty(), "a hmm woke the doer");
                hang_up(&from_caller).await;
            }
        );
    }
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn words_after_a_dismissed_hmm_join_it_and_write_no_row_until_they_go_over() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let (check, release) = HeldCheck::new();
    release.send(AnswerVerdict::NothingToAnswer).unwrap();
    release.send(AnswerVerdict::NeedsAnAnswer).unwrap();
    let thread_id = a_chat_thread(&pool).await;
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            check.clone(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("can you look into it")).await;
            say(&talker, the_talker_says("Okay, taken.")).await;
            await_frames(&sent, 2, "the reply").await;
            say(&talker, the_caller_is_saying("hmm")).await;
            await_frames(&sent, 3, "the hmm").await;
            let_the_bound_lapse().await;
            assert_eq!(
                spoken_rows(&thread_events(&pool, thread_id).await),
                vec!["can you look into it".to_string()],
                "a dismissed hmm wrote a row"
            );
            say(&talker, the_caller_is_saying(" restart it")).await;
            await_frames(&sent, 4, "the words after it").await;
            let_the_bound_lapse().await;
            until("the notice", || !error_frames(&sent).is_empty()).await;
            hang_up(&from_caller).await;
        }
    );
    assert_eq!(
        check.asked(),
        vec!["hmm".to_string(), "hmm restart it".to_string()]
    );
    assert_eq!(*woken.lock().unwrap(), vec!["hmm restart it".to_string()]);
    assert_eq!(
        error_frames(&sent),
        vec![super::VOICE_IS_NOT_ANSWERING_BUT_TAKEN.to_string()]
    );
    assert_eq!(
        spoken_rows(&thread_events(&pool, thread_id).await),
        vec![
            "can you look into it".to_string(),
            "hmm restart it".to_string()
        ]
    );
    teardown_test_db(&db_name).await;
}

/// Drives a call whose caller asks once and whose talker stays silent.
///
/// `meanwhile` runs once the answer check has started.
async fn a_check_meets<F, Fut>(
    check: Arc<HeldCheck>,
    turns: &RecordingTurns,
    meanwhile: F,
) -> (Vec<String>, Vec<String>)
where
    F: FnOnce(
        tokio::sync::mpsc::Sender<VoiceEvent>,
        tokio::sync::mpsc::Sender<CallerFrame>,
        Arc<Mutex<Vec<ServerFrame>>>,
    ) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    a_check_of(
        the_caller_says("restart the build please"),
        check,
        turns,
        meanwhile,
    )
    .await
}

/// Drives a call whose caller says `first` and whose talker stays silent.
async fn a_check_of<F, Fut>(
    first: VoiceEvent,
    check: Arc<HeldCheck>,
    turns: &RecordingTurns,
    meanwhile: F,
) -> (Vec<String>, Vec<String>)
where
    F: FnOnce(
        tokio::sync::mpsc::Sender<VoiceEvent>,
        tokio::sync::mpsc::Sender<CallerFrame>,
        Arc<Mutex<Vec<ServerFrame>>>,
    ) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    a_check_with(free_doer(), first, check, turns, meanwhile).await
}

/// The same, with these cards open.
async fn a_check_with<F, Fut>(
    decisions: &NoDecisions,
    first: VoiceEvent,
    check: Arc<HeldCheck>,
    turns: &RecordingTurns,
    meanwhile: F,
) -> (Vec<String>, Vec<String>)
where
    F: FnOnce(
        tokio::sync::mpsc::Sender<VoiceEvent>,
        tokio::sync::mpsc::Sender<CallerFrame>,
        Arc<Mutex<Vec<ServerFrame>>>,
    ) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let thread_id = a_chat_thread(&pool).await;
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            turns,
            decisions,
            check.clone(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, first).await;
            await_frames(&sent, 1, "the caller's words").await;
            let_only_the_bound_lapse().await;
            until_checked(&check, 1).await;
            meanwhile(talker, from_caller.clone(), Arc::clone(&sent)).await;
            if !sent
                .lock()
                .unwrap()
                .iter()
                .any(|f| matches!(f, ServerFrame::SessionEnded { .. }))
            {
                hang_up(&from_caller).await;
            }
        }
    );
    teardown_test_db(&db_name).await;
    (error_frames(&sent), turns.woken().lock().unwrap().clone())
}

#[tokio::test]
async fn a_check_that_never_returns_hands_the_words_over_once_its_wait_runs_out() {
    let (check, _release) = HeldCheck::new();
    let turns = RecordingTurns::default();
    let (notices, woken) = a_check_meets(check, &turns, |_, _, sent| async move {
        let_time_pass(super::ANSWER_CHECK_WAIT + Duration::from_millis(500)).await;
        until("the notice", || !error_frames(&sent).is_empty()).await;
    })
    .await;
    assert_eq!(
        notices,
        vec![super::VOICE_IS_NOT_ANSWERING_BUT_TAKEN.to_string()]
    );
    assert_eq!(woken, vec!["restart the build please".to_string()]);
}

#[tokio::test]
async fn an_audible_reply_during_the_check_voids_its_verdict() {
    let (check, release) = HeldCheck::new();
    let turns = RecordingTurns::default();
    let (notices, woken) = a_check_meets(check, &turns, |talker, _, sent| async move {
        say(&talker, the_talker_is_saying("On it.")).await;
        say(&talker, the_talker_says("On it.")).await;
        await_frames(&sent, 3, "the reply").await;
        release.send(AnswerVerdict::NeedsAnAnswer).unwrap();
        let_the_bound_lapse().await;
    })
    .await;
    assert!(notices.is_empty(), "{notices:?}");
    assert!(woken.is_empty(), "{woken:?}");
}

#[tokio::test]
async fn a_device_cut_during_the_check_leaves_the_words_owed() {
    let (check, release) = HeldCheck::new();
    let turns = RecordingTurns::default();
    let (notices, woken) = a_check_meets(check, &turns, |_, from_caller, sent| async move {
        cut_in(&from_caller).await;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        release.send(AnswerVerdict::NeedsAnAnswer).unwrap();
        until("the notice", || !error_frames(&sent).is_empty()).await;
    })
    .await;
    assert_eq!(
        notices,
        vec![super::VOICE_IS_NOT_ANSWERING_BUT_TAKEN.to_string()]
    );
    assert_eq!(woken, vec!["restart the build please".to_string()]);
}

#[tokio::test]
async fn an_accepted_delegation_during_the_check_voids_its_verdict() {
    let (check, release) = HeldCheck::new();
    let turns = RecordingTurns::default();
    let woken_so_far = turns.woken();
    let (notices, woken) = a_check_meets(check, &turns, |talker, _, _| async move {
        say(&talker, asks_for_the_doer("restart the build")).await;
        until("the doer to take the ask", || {
            !woken_so_far.lock().unwrap().is_empty()
        })
        .await;
        release.send(AnswerVerdict::NeedsAnAnswer).unwrap();
        let_the_bound_lapse().await;
    })
    .await;
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(woken, vec!["restart the build please".to_string()]);
}

#[tokio::test]
async fn a_closer_during_the_check_ends_the_obligation_quietly() {
    for verdict in [Some(AnswerVerdict::NeedsAnAnswer), None] {
        let (check, release) = HeldCheck::new();
        let turns = RecordingTurns::default();
        let judged = Arc::clone(&check);
        let (notices, woken) = a_check_of(
            the_caller_is_saying(" [sigh"),
            check,
            &turns,
            |talker, _, sent| async move {
                say(&talker, the_caller_is_saying("]")).await;
                await_frames(&sent, 2, "the closer").await;
                match verdict {
                    Some(verdict) => release.send(verdict).unwrap(),
                    None => let_time_pass(super::ANSWER_CHECK_WAIT).await,
                }
                let_the_bound_lapse().await;
            },
        )
        .await;
        assert_eq!(judged.asked(), vec!["[sigh".to_string()], "{verdict:?}");
        assert!(notices.is_empty(), "{verdict:?}: {notices:?}");
        assert!(woken.is_empty(), "{verdict:?}: {woken:?}");
    }
}

#[tokio::test]
async fn words_after_a_closer_during_the_check_void_its_verdict() {
    let (check, release) = HeldCheck::new();
    let turns = RecordingTurns::default();
    let judged = Arc::clone(&check);
    let (notices, woken) = a_check_of(
        the_caller_is_saying(" [sigh"),
        check,
        &turns,
        |talker, _, sent| async move {
            say(&talker, the_caller_is_saying("] no")).await;
            await_frames(&sent, 2, "the words").await;
            release.send(AnswerVerdict::NothingToAnswer).unwrap();
            let_only_the_bound_lapse().await;
            until_checked(&judged, 2).await;
            release.send(AnswerVerdict::NeedsAnAnswer).unwrap();
            until("the notice", || !error_frames(&sent).is_empty()).await;
        },
    )
    .await;
    assert_eq!(
        notices,
        vec![super::VOICE_IS_NOT_ANSWERING_BUT_TAKEN.to_string()]
    );
    assert_eq!(woken, vec!["[sigh] no".to_string()]);
}

#[tokio::test]
async fn a_closer_during_a_slow_check_hands_the_words_over_when_the_wait_runs_out() {
    let (check, _release) = HeldCheck::new();
    let turns = RecordingTurns::default();
    let judged = Arc::clone(&check);
    let (notices, woken) = a_check_of(
        the_caller_is_saying("restart it [sigh"),
        check,
        &turns,
        |talker, _, sent| async move {
            say(&talker, the_caller_is_saying("]")).await;
            await_frames(&sent, 2, "the closer").await;
            let_time_pass(super::ANSWER_CHECK_WAIT + Duration::from_millis(500)).await;
            until("the notice", || !error_frames(&sent).is_empty()).await;
        },
    )
    .await;
    assert_eq!(judged.asked(), vec!["restart it [sigh".to_string()]);
    assert_eq!(
        notices,
        vec![super::VOICE_IS_NOT_ANSWERING_BUT_TAKEN.to_string()]
    );
    assert_eq!(woken, vec!["restart it [sigh]".to_string()]);
}

#[tokio::test]
async fn a_split_tag_before_an_announced_delegation_keeps_the_request() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let (check, _release) = HeldCheck::new();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            check.clone(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("yeah")).await;
            say(&talker, the_talker_says("Okay.")).await;
            await_frames(&sent, 2, "the reply").await;
            say(&talker, the_caller_is_saying(" [sigh")).await;
            say(&talker, the_caller_is_saying("]")).await;
            await_frames(&sent, 4, "the split tag").await;
            let_the_bound_lapse().await;
            say(&talker, asks_for_the_doer("they want it recorded")).await;
            until("the doer to take the ask", || {
                !woken.lock().unwrap().is_empty()
            })
            .await;
            hang_up(&from_caller).await;
        }
    );
    assert!(check.asked().is_empty(), "{:?}", check.asked());
    assert!(error_frames(&sent).is_empty(), "{:?}", error_frames(&sent));
    assert_eq!(*woken.lock().unwrap(), vec!["yeah".to_string()]);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_wordless_expiry_drops_the_tag_the_next_words_would_follow() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let (check, _release) = HeldCheck::new();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            check.clone(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("yeah")).await;
            say(&talker, the_talker_says("Okay.")).await;
            await_frames(&sent, 2, "the reply").await;
            say(&talker, the_caller_is_saying(" [sigh")).await;
            say(&talker, the_caller_is_saying("]")).await;
            await_frames(&sent, 4, "the split tag").await;
            let_the_bound_lapse().await;
            say(&talker, the_caller_is_saying("restart it")).await;
            await_frames(&sent, 5, "the next words").await;
            let_only_the_bound_lapse().await;
            until_checked(&check, 1).await;
            hang_up(&from_caller).await;
        }
    );
    assert_eq!(check.asked(), vec!["restart it".to_string()]);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_wordless_expiry_drops_the_providers_copy_of_the_tag_too() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let (provider, talker) = MockVoiceProvider::driven();
    let provider = provider.still_holding(vec![the_caller_says("[sigh] restart it")]);
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("yeah")).await;
            say(&talker, the_talker_says("Okay.")).await;
            await_frames(&sent, 2, "the reply").await;
            say(&talker, the_caller_is_saying(" [sigh")).await;
            say(&talker, the_caller_is_saying("]")).await;
            await_frames(&sent, 4, "the split tag").await;
            let_the_bound_lapse().await;
            hang_up(&from_caller).await;
        }
    );
    assert_eq!(
        spoken_rows(&thread_events(&pool, thread_id).await),
        vec!["yeah".to_string()]
    );
    assert_eq!(
        log.lock().unwrap().takes,
        vec![HeardThrough(2)],
        "the take names both deltas of the tag the loop read"
    );
    teardown_test_db(&db_name).await;
}

/// Returns once the loop has handled everything before, such as a turn end's writes.
async fn the_loop_is_back_at_its_wait(
    talker: &tokio::sync::mpsc::Sender<VoiceEvent>,
    sent: &Arc<Mutex<Vec<ServerFrame>>>,
) {
    let before = sent.lock().unwrap().len();
    let marker = format!("loop fence {before}");
    say(
        talker,
        VoiceEvent::Preview {
            text: marker.clone(),
        },
    )
    .await;
    until("the loop back at its wait", || {
        sent.lock().unwrap()[before..]
            .iter()
            .any(|frame| matches!(frame, ServerFrame::UserTranscript { text } if text == &marker))
    })
    .await;
}

fn the_provider_still_holds(fragments: &[(u64, &str)]) -> VoiceEvent {
    VoiceEvent::CallerWordsStillHeld {
        fragments: fragments
            .iter()
            .map(|(number, text)| HeldFragment {
                number: *number,
                text: text.to_string(),
            })
            .collect(),
    }
}

const HELD_FOLLOW_UP: &str = "And what about the logs?";

async fn the_check_after_a_held_follow_up(
    turns: &RecordingTurns,
    finalize_inside_reply: bool,
    another_reply: bool,
) -> Vec<String> {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let (check, release) = HeldCheck::new();
    release.send(AnswerVerdict::NothingToAnswer).unwrap();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            turns,
            free_doer(),
            check.clone(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("Is the build done?")).await;
            say(&talker, asks_for_the_doer("")).await;
            say(&talker, the_provider_still_holds(&[(0, HELD_FOLLOW_UP)])).await;
            say(&talker, the_talker_is_saying("I'll check")).await;
            if finalize_inside_reply {
                say(&talker, the_caller_says(HELD_FOLLOW_UP)).await;
            }
            say(&talker, the_talker_is_saying(" the build.")).await;
            say(&talker, the_talker_says("I'll check the build.")).await;
            if another_reply {
                say(&talker, the_talker_is_saying("The logs are ready.")).await;
                say(&talker, the_talker_says("The logs are ready.")).await;
            }
            the_loop_is_back_at_its_wait(&talker, &sent).await;
            let_only_the_bound_lapse().await;
            hang_up(&from_caller).await;
        }
    );
    teardown_test_db(&db_name).await;
    assert!(error_frames(&sent).is_empty(), "{:?}", error_frames(&sent));
    check.asked()
}

#[tokio::test]
async fn the_delegating_reply_does_not_answer_a_held_follow_up() {
    let turns = RecordingTurns::default();
    let checked = the_check_after_a_held_follow_up(&turns, false, false).await;
    assert_eq!(*turns.woken().lock().unwrap(), ["Is the build done?"]);
    assert_eq!(checked, [HELD_FOLLOW_UP]);
}

#[tokio::test]
async fn the_delegating_reply_does_not_answer_a_held_follow_up_finalized_during_it() {
    let turns = RecordingTurns::default();
    let checked = the_check_after_a_held_follow_up(&turns, true, false).await;
    assert_eq!(*turns.woken().lock().unwrap(), ["Is the build done?"]);
    assert_eq!(checked, [HELD_FOLLOW_UP]);
}

#[tokio::test]
async fn a_later_reply_can_answer_a_held_follow_up() {
    let turns = RecordingTurns::default();
    let checked = the_check_after_a_held_follow_up(&turns, true, true).await;
    assert_eq!(*turns.woken().lock().unwrap(), ["Is the build done?"]);
    assert!(checked.is_empty(), "{checked:?}");
}

#[tokio::test]
async fn a_reply_after_a_refused_wake_can_answer_a_held_follow_up() {
    let turns = RecordingTurns::refusing();
    let checked = the_check_after_a_held_follow_up(&turns, true, false).await;
    assert!(turns.woken().lock().unwrap().is_empty());
    assert!(checked.is_empty(), "{checked:?}");
}

async fn the_check_after_relaying_the_delegated_result(finalize_inside_reply: bool) -> Vec<String> {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let anchors = turns.anchors();
    let (check, release) = HeldCheck::new();
    release.send(AnswerVerdict::NothingToAnswer).unwrap();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            check.clone(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("Is the build done?")).await;
            say(&talker, asks_for_the_doer("")).await;
            say(&talker, the_provider_still_holds(&[(0, HELD_FOLLOW_UP)])).await;
            say(&talker, the_talker_is_saying("I'll check")).await;
            if finalize_inside_reply {
                say(&talker, the_caller_says(HELD_FOLLOW_UP)).await;
            }
            say(&talker, the_talker_is_saying(" the build.")).await;
            say(&talker, the_talker_says("I'll check the build.")).await;
            until("the wake", || !anchors.lock().unwrap().is_empty()).await;
            let delegation = anchors.lock().unwrap()[0];
            the_turn_answers(&bus, thread_id, delegation).await;
            until("the relayed result", || {
                !log.lock().unwrap().asked_to_speak.is_empty()
            })
            .await;
            say(&talker, the_talker_is_saying("The build passed.")).await;
            say(&talker, the_talker_says("The build passed.")).await;
            the_loop_is_back_at_its_wait(&talker, &sent).await;
            let_only_the_bound_lapse().await;
            hang_up(&from_caller).await;
        }
    );
    teardown_test_db(&db_name).await;
    assert!(error_frames(&sent).is_empty(), "{:?}", error_frames(&sent));
    assert_eq!(*turns.woken().lock().unwrap(), ["Is the build done?"]);
    check.asked()
}

#[tokio::test]
async fn relaying_the_delegated_result_does_not_answer_a_held_follow_up() {
    assert_eq!(
        the_check_after_relaying_the_delegated_result(false).await,
        [HELD_FOLLOW_UP]
    );
}

#[tokio::test]
async fn relaying_the_delegated_result_does_not_answer_a_finalized_follow_up() {
    assert_eq!(
        the_check_after_relaying_the_delegated_result(true).await,
        [HELD_FOLLOW_UP]
    );
}

/// J2: a tag the provider kept past a final gets its own bound and take.
#[tokio::test]
async fn a_tag_left_held_after_a_final_ends_at_the_bound() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let (check, _release) = HeldCheck::new();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            check.clone(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_is_saying("Is it done?")).await;
            say(&talker, the_caller_is_saying(" [sigh]")).await;
            say(&talker, the_caller_says("Is it done?")).await;
            say(&talker, the_provider_still_holds(&[(1, " [sigh]")])).await;
            say(&talker, the_talker_is_saying("Yes.")).await;
            say(&talker, the_talker_says("Yes.")).await;
            await_frames(&sent, 5, "the reply").await;
            the_loop_is_back_at_its_wait(&talker, &sent).await;
            let_the_bound_lapse().await;
            hang_up(&from_caller).await;
        }
    );
    assert!(check.asked().is_empty(), "{:?}", check.asked());
    assert_eq!(log.lock().unwrap().takes, vec![HeardThrough(2)]);
    assert_eq!(
        spoken_rows(&thread_events(&pool, thread_id).await),
        vec!["Is it done?".to_string()]
    );
    teardown_test_db(&db_name).await;
}

/// J2: a report queued before a take never brings the taken words back.
#[tokio::test]
async fn a_report_queued_before_a_take_restores_nothing() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_is_saying("restart it")).await;
            await_frames(&sent, 1, "the words").await;
            let_the_bound_lapse().await;
            until("the handover", || !woken.lock().unwrap().is_empty()).await;
            say(&talker, the_provider_still_holds(&[(0, "restart it")])).await;
            let_the_bound_lapse().await;
            hang_up(&from_caller).await;
        }
    );
    assert_eq!(log.lock().unwrap().takes, vec![HeardThrough(1)]);
    assert_eq!(*woken.lock().unwrap(), vec!["restart it".to_string()]);
    assert_eq!(
        spoken_rows(&thread_events(&pool, thread_id).await),
        vec!["restart it".to_string()]
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn new_words_during_the_check_void_its_verdict_and_the_rearmed_bound_checks_them_joined() {
    let (check, release) = HeldCheck::new();
    let turns = RecordingTurns::default();
    let judged = Arc::clone(&check);
    let (notices, woken) = a_check_meets(check, &turns, |talker, _, sent| async move {
        say(&talker, the_caller_is_saying("now")).await;
        await_frames(&sent, 2, "the new words").await;
        release.send(AnswerVerdict::NothingToAnswer).unwrap();
        let_only_the_bound_lapse().await;
        until_checked(&judged, 2).await;
        release.send(AnswerVerdict::NeedsAnAnswer).unwrap();
        until("the notice", || !error_frames(&sent).is_empty()).await;
    })
    .await;
    assert_eq!(
        notices,
        vec![super::VOICE_IS_NOT_ANSWERING_BUT_TAKEN.to_string()]
    );
    assert_eq!(woken, vec!["restart the build please now".to_string()]);
}

#[tokio::test]
async fn a_hang_up_during_the_check_ends_the_call_at_once() {
    let (check, _release) = HeldCheck::new();
    let turns = RecordingTurns::default();
    let (notices, woken) = a_check_meets(check, &turns, |_, from_caller, sent| async move {
        hang_up(&from_caller).await;
        until("the call to end", || {
            sent.lock()
                .unwrap()
                .iter()
                .any(|f| matches!(f, ServerFrame::SessionEnded { .. }))
        })
        .await;
    })
    .await;
    assert!(notices.is_empty(), "{notices:?}");
    assert!(woken.is_empty(), "{woken:?}");
}

#[tokio::test]
async fn a_verdict_after_the_wait_still_records_its_cost_and_hands_nothing_over_twice() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let (check, release) = HeldCheck::billing(Some(bus.clone()));
    let thread_id = a_chat_thread(&pool).await;
    let judge_costs = || async {
        thread_events(&pool, thread_id)
            .await
            .into_iter()
            .filter(|(kind, payload)| {
                kind == "ContextCaptured" && payload["purpose"] == "voice_answer_check"
            })
            .count()
    };
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            check.clone(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("restart the build please")).await;
            await_frames(&sent, 1, "the caller's turn").await;
            let_the_bound_lapse().await;
            until("the notice", || !error_frames(&sent).is_empty()).await;
            release.send(AnswerVerdict::NeedsAnAnswer).unwrap();
            let deadline = std::time::Instant::now() + WAITING_SLACK;
            while judge_costs().await == 0 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the late cost was lost"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let_the_bound_lapse().await;
            hang_up(&from_caller).await;
        }
    );
    assert_eq!(judge_costs().await, 1);
    assert_eq!(
        *woken.lock().unwrap(),
        vec!["restart the build please".to_string()]
    );
    assert_eq!(
        error_frames(&sent),
        vec![super::VOICE_IS_NOT_ANSWERING_BUT_TAKEN.to_string()]
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_wordless_expiry_lets_a_card_opened_since_be_answered() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let mut decisions = NoDecisions::parked_on_a_permission();
    decisions.parked.as_mut().unwrap().sequence = PARKED_CARD_SEQUENCE;
    decisions.card_snapshots.get_mut().unwrap().push_back(None);
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let thread = a_chat_thread(&pool).await;
    let turns = RecordingTurns::default();
    let mut call = subject(thread, uuid::Uuid::new_v4());
    call.actor = Some(MessageOrigin::Device {
        device_id: "paired:phone".into(),
    });
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            &decisions,
            always_answer(),
            opening(),
            call
        ),
        async {
            say(&talker, the_caller_is_saying(" [sigh")).await;
            say(&talker, the_caller_is_saying("]")).await;
            until("the split tag", || {
                sent.lock()
                    .unwrap()
                    .iter()
                    .filter(|frame| matches!(frame, ServerFrame::UserTranscript { .. }))
                    .count()
                    == 2
            })
            .await;
            let_the_bound_lapse().await;
            say(&talker, the_caller_says("Allow once")).await;
            until("the answer", || {
                sent.lock().unwrap().iter().any(|frame| {
                    matches!(frame, ServerFrame::UserTurnEnded { transcript } if transcript == "Allow once")
                })
            })
            .await;
            hang_up(&from_caller).await;
        }
    );
    let rows = voice_rows(&thread_events(&pool, thread).await);
    assert_eq!(
        rows.last().unwrap().1["permission_sequence"],
        PARKED_CARD_SEQUENCE,
        "the tag's snapshot, which saw no card, judged the answer"
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_closed_tag_takes_no_card_snapshot() {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let decisions = NoDecisions::parked_on_a_permission();
    decisions.card_snapshots.lock().unwrap().push_back(None);
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            &decisions,
            always_answer(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_is_saying(" [sigh]")).await;
            until("the tag", || {
                sent.lock()
                    .unwrap()
                    .iter()
                    .any(|frame| matches!(frame, ServerFrame::UserTranscript { .. }))
            })
            .await;
            let_the_bound_lapse().await;
            assert_eq!(
                decisions.card_snapshots.lock().unwrap().len(),
                1,
                "a tag took the snapshot an answer needs"
            );
            hang_up(&from_caller).await;
        }
    );
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_lone_closed_tag_leaves_the_providers_copy_behind_no_longer_than_the_bound() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let (provider, talker) = MockVoiceProvider::driven();
    let provider = provider.still_holding(vec![the_caller_says("[sigh] Yes")]);
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("yeah")).await;
            say(&talker, the_talker_says("Okay.")).await;
            await_frames(&sent, 2, "the reply").await;
            say(&talker, the_caller_is_saying(" [sigh]")).await;
            await_frames(&sent, 3, "the tag").await;
            let_the_bound_lapse().await;
            hang_up(&from_caller).await;
        }
    );
    assert_eq!(
        spoken_rows(&thread_events(&pool, thread_id).await),
        vec!["yeah".to_string()]
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_heard_reply_does_not_cancel_a_lone_tags_bound() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let (provider, talker) = MockVoiceProvider::driven();
    let provider = provider.still_holding(vec![the_caller_says("[sigh] Yes")]);
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let has = |wanted: fn(&ServerFrame) -> bool| sent.lock().unwrap().iter().any(wanted);
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("yeah")).await;
            say(&talker, the_talker_is_saying("Okay")).await;
            until("the reply", || {
                has(|f| matches!(f, ServerFrame::TalkerTranscript { .. }))
            })
            .await;
            say(&talker, the_caller_is_saying(" [sigh]")).await;
            until("the tag", || {
                has(|f| matches!(f, ServerFrame::UserTranscript { .. }))
            })
            .await;
            say(&talker, the_talker_is_saying(", then.")).await;
            say(&talker, the_talker_says("Okay, then.")).await;
            until("the reply end", || {
                has(|f| matches!(f, ServerFrame::TalkerTurnEnded { .. }))
            })
            .await;
            let before = sent.lock().unwrap().len();
            say(
                &talker,
                VoiceEvent::Preview {
                    text: String::new(),
                },
            )
            .await;
            await_frames(&sent, before, "the loop back at its wait").await;
            let_the_bound_lapse().await;
            hang_up(&from_caller).await;
        }
    );
    assert_eq!(
        spoken_rows(&thread_events(&pool, thread_id).await),
        vec!["yeah".to_string()]
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_dismissed_hmm_does_not_stop_a_later_wordless_cut_recovering() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let (check, release) = HeldCheck::new();
    release.send(AnswerVerdict::NothingToAnswer).unwrap();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            check.clone(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_opens_the_floor()).await;
            say(&talker, the_caller_is_saying(" hmm")).await;
            await_frames(&sent, 2, "the hmm").await;
            let_the_bound_lapse().await;
            until_checked(&check, 1).await;
            say(&talker, the_talker_is_saying("An unfinished point")).await;
            await_frames(&sent, 3, "reply").await;
            cut_in(&from_caller).await;
            until("cut", || log.lock().unwrap().cancels == 1).await;
            say(&talker, the_talker_says("An unfinished point")).await;
            await_frames(&sent, 4, "cut reply end").await;
            let quiet = serde_json::from_str(r#"{"type":"cut_quiet","reply":1}"#).unwrap();
            from_caller.send(CallerFrame::Control(quiet)).await.unwrap();
            from_caller.send(CallerFrame::Audio(vec![7])).await.unwrap();
            until("quiet", || log.lock().unwrap().audio_in_bytes == 1).await;
            let_the_bound_lapse().await;
            assert_eq!(
                log.lock().unwrap().asked_to_speak.len(),
                1,
                "the dismissed hmm counted as words of the cut"
            );
            hang_up(&from_caller).await;
        }
    );
    teardown_test_db(&db_name).await;
}

/// One step a J3 case drives, each followed by the loop settling.
enum Move {
    Says(VoiceEvent),
    DeviceOnset,
    BoundLapses,
    TagBoundLapses,
}

/// The `permission_sequence` on "Allow once", said after these moves, and
/// whether the talker was asked to have the option said again.
///
/// The first `reads_before_the_card` card reads see nothing. Every later read
/// sees the parked permission card.
async fn allow_once_after(
    reads_before_the_card: usize,
    verdict: Option<AnswerVerdict>,
    moves: Vec<Move>,
) -> (serde_json::Value, bool) {
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let mut decisions = NoDecisions::parked_on_a_permission();
    decisions.parked.as_mut().unwrap().sequence = PARKED_CARD_SEQUENCE;
    for _ in 0..reads_before_the_card {
        decisions.card_snapshots.get_mut().unwrap().push_back(None);
    }
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let thread = a_chat_thread(&pool).await;
    let turns = RecordingTurns::default();
    let (check, release) = HeldCheck::new();
    if let Some(verdict) = verdict {
        release.send(verdict).unwrap();
    }
    let mut call = subject(thread, uuid::Uuid::new_v4());
    call.actor = Some(MessageOrigin::Device {
        device_id: "paired:phone".into(),
    });
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            &decisions,
            check.clone(),
            opening(),
            call
        ),
        async {
            for step in moves {
                let tag_expires = matches!(step, Move::TagBoundLapses);
                match step {
                    Move::Says(event) => say(&talker, event).await,
                    Move::DeviceOnset => the_device_hears_a_sound(&from_caller).await,
                    Move::BoundLapses | Move::TagBoundLapses => let_the_bound_lapse().await,
                }
                the_loop_is_back_at_its_wait(&talker, &sent).await;
                if tag_expires {
                    assert!(check.asked().is_empty(), "{:?}", check.asked());
                }
            }
            say(&talker, the_caller_says("Allow once")).await;
            until("the answer", || {
                sent.lock().unwrap().iter().any(|frame| {
                    matches!(frame, ServerFrame::UserTurnEnded { transcript } if transcript == "Allow once")
                })
            })
            .await;
            hang_up(&from_caller).await;
        }
    );
    let rows = voice_rows(&thread_events(&pool, thread).await);
    let stamped = rows.last().unwrap().1["permission_sequence"].clone();
    let asked_again = log
        .lock()
        .unwrap()
        .asked_to_speak
        .iter()
        .any(|note| note.contains("say the option again"));
    teardown_test_db(&db).await;
    (stamped, asked_again)
}

/// J3: a lone tag's deadline keeps the onset of the words after it.
#[tokio::test]
async fn a_tag_deadline_keeps_a_newer_onset() {
    let (stamped, _) = allow_once_after(
        1,
        None,
        vec![
            Move::Says(the_caller_is_saying(" [sigh]")),
            Move::DeviceOnset,
            Move::BoundLapses,
        ],
    )
    .await;
    assert!(stamped.is_null(), "a card newer than the onset: {stamped}");
}

/// J3: "nothing to answer" keeps the onset of the words after it.
#[tokio::test]
async fn nothing_to_answer_keeps_a_newer_onset() {
    let (stamped, _) = allow_once_after(
        2,
        Some(AnswerVerdict::NothingToAnswer),
        vec![
            Move::Says(the_caller_is_saying("hmm")),
            Move::DeviceOnset,
            Move::BoundLapses,
        ],
    )
    .await;
    assert!(stamped.is_null(), "a card newer than the onset: {stamped}");
}

/// J3: a late closer from the older words keeps the onset, slot empty.
#[tokio::test]
async fn a_late_closer_keeps_a_newer_onset_in_an_empty_slot() {
    let (stamped, _) = allow_once_after(
        1,
        None,
        vec![
            Move::Says(the_caller_is_saying(" [")),
            Move::DeviceOnset,
            Move::Says(the_caller_is_saying("sigh]")),
            Move::BoundLapses,
        ],
    )
    .await;
    assert!(stamped.is_null(), "a card newer than the onset: {stamped}");
}

/// J3: a late closer from the older words keeps the onset, slot taken.
#[tokio::test]
async fn a_late_closer_keeps_a_newer_onset_over_older_words() {
    let (stamped, _) = allow_once_after(
        2,
        None,
        vec![
            Move::Says(the_caller_is_saying(" [sigh")),
            Move::DeviceOnset,
            Move::Says(the_caller_is_saying("]")),
            Move::BoundLapses,
        ],
    )
    .await;
    assert!(stamped.is_null(), "a card newer than the onset: {stamped}");
}

/// J3: the newer onset governs, so a card open by then gets the answer.
#[tokio::test]
async fn a_dismissal_hands_the_answer_to_the_card_the_newer_onset_saw() {
    let (stamped, _) = allow_once_after(
        1,
        Some(AnswerVerdict::NothingToAnswer),
        vec![
            Move::Says(the_caller_is_saying("hmm")),
            Move::DeviceOnset,
            Move::BoundLapses,
        ],
    )
    .await;
    assert_eq!(stamped, PARKED_CARD_SEQUENCE);
}

/// J3: a device onset over words that have ended never outlives a fresher one.
#[tokio::test]
async fn a_fresh_onset_in_an_empty_slot_supersedes_one_heard_over_ended_words() {
    let (stamped, asked_again) = allow_once_after(
        2,
        Some(AnswerVerdict::NothingToAnswer),
        vec![
            Move::Says(the_caller_is_saying("is it done")),
            Move::DeviceOnset,
            Move::Says(the_caller_says("is it done")),
            Move::DeviceOnset,
            Move::BoundLapses,
        ],
    )
    .await;
    assert_eq!(stamped, PARKED_CARD_SEQUENCE);
    assert!(!asked_again);
}

/// J3: a wordless repeat of the next utterance's onset marks that onset.
#[tokio::test]
async fn a_repeat_onset_over_older_words_asks_for_the_option_again() {
    let (stamped, asked_again) = allow_once_after(
        2,
        Some(AnswerVerdict::NothingToAnswer),
        vec![
            Move::Says(the_caller_is_saying("hmm")),
            Move::DeviceOnset,
            Move::DeviceOnset,
            Move::BoundLapses,
        ],
    )
    .await;
    assert!(stamped.is_null(), "a card newer than the onset: {stamped}");
    assert!(asked_again, "the caller was never asked to say it again");
}

async fn permission_after_an_onset_over_ending_words(
    reads_before_the_card: usize,
    after_final: impl IntoIterator<Item = Move>,
) -> serde_json::Value {
    let moves = [
        Move::Says(the_caller_is_saying("is it done")),
        Move::DeviceOnset,
        Move::Says(the_caller_says("is it done")),
    ]
    .into_iter()
    .chain(after_final)
    .collect();
    allow_once_after(reads_before_the_card, None, moves).await.0
}

#[tokio::test]
async fn an_onset_past_a_final_expires_at_the_reply_end() {
    let stamped = permission_after_an_onset_over_ending_words(
        2,
        [
            Move::Says(the_talker_says("Yes.")),
            Move::Says(the_caller_is_saying("Allow once")),
        ],
    )
    .await;
    assert_eq!(stamped, PARKED_CARD_SEQUENCE);
}

#[tokio::test]
async fn an_onset_past_a_final_expires_with_a_dismissed_tag() {
    let stamped = permission_after_an_onset_over_ending_words(
        4,
        [
            Move::Says(asks_for_the_doer("")),
            Move::Says(the_caller_is_saying("[sigh]")),
            Move::TagBoundLapses,
            Move::Says(the_caller_is_saying("Allow once")),
        ],
    )
    .await;
    assert_eq!(stamped, PARKED_CARD_SEQUENCE);
}

#[tokio::test]
async fn an_onset_past_a_final_still_governs_the_next_words() {
    let stamped = permission_after_an_onset_over_ending_words(
        2,
        [Move::Says(the_caller_is_saying("Allow once"))],
    )
    .await;
    assert!(stamped.is_null(), "a card newer than the onset: {stamped}");
}

#[tokio::test]
async fn an_onset_past_a_final_still_governs_words_after_a_split_tag() {
    let stamped = permission_after_an_onset_over_ending_words(
        2,
        [
            Move::Says(the_caller_is_saying("[sigh")),
            Move::Says(the_caller_is_saying("] Allow once")),
        ],
    )
    .await;
    assert!(stamped.is_null(), "a card newer than the onset: {stamped}");
}

/// Waits on a held clock, so no timer fires while it waits.
async fn until_on_a_held_clock(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::task::yield_now().await;
    }
}

/// J4: a recheck keeps the first check's deadline.
#[tokio::test]
async fn a_recheck_hands_over_on_the_first_deadline() {
    let (check, release) = HeldCheck::new();
    let turns = RecordingTurns::default();
    let judged = Arc::clone(&check);
    let (notices, woken) = a_check_of(
        the_caller_is_saying("restart it [sigh"),
        check,
        &turns,
        |talker, _, sent| async move {
            say(&talker, the_caller_is_saying("]")).await;
            await_frames(&sent, 2, "the closer").await;
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(2)).await;
            release.send(AnswerVerdict::NeedsAnAnswer).unwrap();
            until_on_a_held_clock("the recheck", || judged.asked().len() == 2).await;
            tokio::time::advance(Duration::from_millis(1_500)).await;
            until_on_a_held_clock("the notice", || !error_frames(&sent).is_empty()).await;
            tokio::time::resume();
        },
    )
    .await;
    assert_eq!(
        notices,
        vec![super::VOICE_IS_NOT_ANSWERING_BUT_TAKEN.to_string()]
    );
    assert_eq!(woken, vec!["restart it [sigh]".to_string()]);
}

/// J5: after an answer, a long tag that closes owes nothing, so a sound holds output.
#[tokio::test]
async fn a_closed_long_tag_after_an_answer_disarms_the_obligation() {
    for ending in [
        the_caller_is_saying("]"),
        the_caller_says("[sigh sigh sigh]"),
    ] {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let (provider, talker) = MockVoiceProvider::driven();
        let (mut caller, from_caller) = ScriptedCaller::driven();
        let sent = Arc::clone(&caller.sent);
        let turns = RecordingTurns::default();
        let woken = turns.woken();
        let (check, _release) = HeldCheck::new();
        tokio::join!(
            run_call(
                &bus,
                &provider,
                &mut caller,
                &turns,
                free_doer(),
                check.clone(),
                opening(),
                subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
            ),
            async {
                say(&talker, the_caller_says("is it done")).await;
                say(&talker, the_talker_is_saying("Yes.")).await;
                say(&talker, the_talker_says("Yes.")).await;
                await_frames(&sent, 3, "the reply").await;
                say(&talker, the_caller_is_saying(" [sigh sigh sigh")).await;
                say(&talker, ending).await;
                the_loop_is_back_at_its_wait(&talker, &sent).await;
                the_device_hears_a_sound(&from_caller).await;
                say(&talker, the_talker_is_saying("Hello")).await;
                the_loop_is_back_at_its_wait(&talker, &sent).await;
                assert!(
                    !sent.lock().unwrap().iter().any(|frame| matches!(
                        frame,
                        ServerFrame::TalkerTranscript { text, .. } if text == "Hello"
                    )),
                    "an owed answer kept the sound from holding output"
                );
                let_the_bound_lapse().await;
                hang_up(&from_caller).await;
            }
        );
        assert!(check.asked().is_empty(), "{:?}", check.asked());
        assert!(woken.lock().unwrap().is_empty());
        assert!(error_frames(&sent).is_empty(), "{:?}", error_frames(&sent));
        teardown_test_db(&db_name).await;
    }
}

/// J5: a long tag that closes late keeps the bound its open tail armed.
#[tokio::test]
async fn a_late_closer_keeps_the_tags_first_bound() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let (check, _release) = HeldCheck::new();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            check.clone(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("is it done")).await;
            say(&talker, the_talker_is_saying("Yes.")).await;
            say(&talker, the_talker_says("Yes.")).await;
            await_frames(&sent, 3, "the reply").await;
            the_loop_is_back_at_its_wait(&talker, &sent).await;
            let before = log.lock().unwrap().takes.len();
            let frames = sent.lock().unwrap().len();
            tokio::time::pause();
            say(&talker, the_caller_is_saying(" [sigh sigh sigh")).await;
            await_frames(&sent, frames, "the open tag").await;
            tokio::time::advance(Duration::from_secs(4)).await;
            say(&talker, the_caller_is_saying("]")).await;
            await_frames(&sent, frames + 1, "the closer").await;
            tokio::time::advance(Duration::from_millis(2_500)).await;
            until_on_a_held_clock("the tag to end at its first bound", || {
                log.lock().unwrap().takes.len() > before
            })
            .await;
            tokio::time::resume();
            hang_up(&from_caller).await;
        }
    );
    assert!(check.asked().is_empty(), "{:?}", check.asked());
    teardown_test_db(&db_name).await;
}

/// J6: words a NotTaken notice asked for again go to the next ask once.
async fn the_repeat_after_a_notice(
    decisions: &NoDecisions,
    turns: RecordingTurns,
) -> (Vec<String>, Vec<String>) {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let woken = turns.woken();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            decisions,
            always_answer(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("restart the build")).await;
            await_frames(&sent, 1, "the words").await;
            let_the_bound_lapse().await;
            until("the notice", || !error_frames(&sent).is_empty()).await;
            say(&talker, the_caller_says("restart the build")).await;
            say(&talker, asks_for_the_doer("")).await;
            until("the wake", || !woken.lock().unwrap().is_empty()).await;
            hang_up(&from_caller).await;
        }
    );
    teardown_test_db(&db_name).await;
    let woken = woken.lock().unwrap().clone();
    (error_frames(&sent), woken)
}

/// J6: once the call's one notice is spent, a later NotTaken keeps its words.
#[tokio::test]
async fn a_second_not_taken_handover_keeps_the_words_it_cannot_announce() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let decisions = NoDecisions {
        failing_reads: Mutex::new([true; 4].into()),
        ..NoDecisions::default()
    };
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            &decisions,
            always_answer(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("restart the build")).await;
            await_frames(&sent, 1, "the first words").await;
            let_the_bound_lapse().await;
            until("the notice", || !error_frames(&sent).is_empty()).await;
            say(&talker, the_caller_says("check the logs")).await;
            await_frames(&sent, 3, "the second words").await;
            let_the_bound_lapse().await;
            until("the second handover", || {
                decisions.failing_reads.lock().unwrap().is_empty()
            })
            .await;
            the_loop_is_back_at_its_wait(&talker, &sent).await;
            say(&talker, asks_for_the_doer("")).await;
            until("the wake", || !woken.lock().unwrap().is_empty()).await;
            hang_up(&from_caller).await;
        }
    );
    assert_eq!(
        error_frames(&sent),
        vec![super::VOICE_IS_NOT_ANSWERING_AND_NOT_TAKEN.to_string()]
    );
    assert_eq!(*woken.lock().unwrap(), ["check the logs"]);
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_failed_card_read_at_the_watchdog_leaves_nothing_to_send_twice() {
    let decisions = NoDecisions {
        failing_reads: Mutex::new([true; 2].into()),
        ..NoDecisions::default()
    };
    let (notices, woken) = the_repeat_after_a_notice(&decisions, RecordingTurns::default()).await;
    assert_eq!(
        notices,
        vec![super::VOICE_IS_NOT_ANSWERING_AND_NOT_TAKEN.to_string()]
    );
    assert_eq!(woken, vec!["restart the build".to_string()]);
}

#[tokio::test]
async fn a_refused_wake_at_the_watchdog_leaves_nothing_to_send_twice() {
    let (notices, woken) =
        the_repeat_after_a_notice(free_doer(), RecordingTurns::refusing_once()).await;
    assert_eq!(
        notices,
        vec![super::VOICE_IS_NOT_ANSWERING_AND_NOT_TAKEN.to_string()]
    );
    assert_eq!(woken, vec!["restart the build".to_string()]);
}

async fn a_retry_after_an_unknown_delegation(watchdog: bool) {
    use crate::voice::decision::UNKNOWN;

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let decisions = NoDecisions {
        // The first utterance spends the notice. Both utterances read at onset.
        // Only the watchdog case passes an extra read before the failed ask.
        failing_reads: Mutex::new(if watchdog {
            [true, true, false, false, true].into()
        } else {
            [true, true, false, true].into()
        }),
        ..NoDecisions::default()
    };
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            &decisions,
            always_answer(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("restart the build")).await;
            await_frames(&sent, 1, "the first words").await;
            let_the_bound_lapse().await;
            until("the notice", || !error_frames(&sent).is_empty()).await;
            say(&talker, the_caller_says("check the logs")).await;
            await_frames(&sent, 3, "the second words").await;
            if watchdog {
                let_the_bound_lapse().await;
                until("the spoken retry request", || {
                    log.lock()
                        .unwrap()
                        .asked_to_speak
                        .iter()
                        .any(|s| s == UNKNOWN)
                })
                .await;
            } else {
                say(&talker, asks_for_the_doer("")).await;
                until("the retry prompt", || {
                    let log = log.lock().unwrap();
                    log.resolved_tool_calls.iter().any(|(_, s)| s == UNKNOWN)
                        && log.asked_to_speak.iter().any(|s| s == UNKNOWN)
                })
                .await;
            }
            say(&talker, the_caller_says("check the logs")).await;
            say(&talker, asks_for_the_doer("")).await;
            until("the wake", || !woken.lock().unwrap().is_empty()).await;
            hang_up(&from_caller).await;
        }
    );
    teardown_test_db(&db_name).await;
    assert_eq!(*woken.lock().unwrap(), ["check the logs"]);
}

#[tokio::test]
async fn the_watchdog_unknown_delegation_asks_for_a_clean_retry() {
    a_retry_after_an_unknown_delegation(true).await;
}

#[tokio::test]
async fn the_talkers_unknown_delegation_asks_for_a_clean_retry() {
    a_retry_after_an_unknown_delegation(false).await;
}

/// J7: a tag left held at hang-up writes no row and continues nothing.
#[tokio::test]
async fn a_tag_continuation_at_teardown_starts_no_work() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = a_chat_thread(&pool).await;
    let (provider, talker) = MockVoiceProvider::driven();
    let provider = provider.still_holding(vec![the_caller_goes_on("[sigh]")]);
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let turns = RecordingTurns::default();
    let woken = turns.woken();
    let continued = turns.continued();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(thread_id, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("restart the build")).await;
            say(&talker, asks_for_the_doer("")).await;
            until("the wake", || !woken.lock().unwrap().is_empty()).await;
            hang_up(&from_caller).await;
        }
    );
    assert!(continued.lock().unwrap().is_empty());
    assert_eq!(
        spoken_rows(&thread_events(&pool, thread_id).await),
        vec!["restart the build".to_string()]
    );
    teardown_test_db(&db_name).await;
}

/// J11: a parked delegation during the check leaves the obligation standing.
#[tokio::test]
async fn a_parked_delegation_during_the_check_leaves_the_verdict_to_act() {
    let (check, release) = HeldCheck::new();
    let turns = RecordingTurns::default();
    let (notices, woken) = a_check_with(
        &NoDecisions::parked(),
        the_caller_says("restart the build please"),
        check,
        &turns,
        |talker, _, sent| async move {
            say(&talker, asks_for_the_doer("")).await;
            the_loop_is_back_at_its_wait(&talker, &sent).await;
            release.send(AnswerVerdict::NeedsAnAnswer).unwrap();
            let_the_bound_lapse().await;
            until("the notice", || !error_frames(&sent).is_empty()).await;
        },
    )
    .await;
    assert_eq!(
        notices,
        vec![super::VOICE_IS_NOT_ANSWERING_AND_PARKED.to_string()]
    );
    assert!(woken.is_empty(), "{woken:?}");
}

/// J11: a card the caller settled during the check leaves its verdict nothing to do.
#[tokio::test]
async fn a_settled_card_answer_during_the_check_voids_its_verdict() {
    let (check, release) = HeldCheck::new();
    let turns = RecordingTurns::default();
    let (notices, woken) = a_check_with(
        &NoDecisions::parked(),
        the_caller_says("Run it"),
        check,
        &turns,
        |talker, _, sent| async move {
            say(&talker, answers_with("question:toolu_parked#opt0")).await;
            the_loop_is_back_at_its_wait(&talker, &sent).await;
            release.send(AnswerVerdict::NeedsAnAnswer).unwrap();
            let_the_bound_lapse().await;
        },
    )
    .await;
    assert!(notices.is_empty(), "{notices:?}");
    assert!(woken.is_empty(), "{woken:?}");
}

/// J11 and J8: the incident replay, then a parking card, then `[sigh] Yes`.
#[tokio::test]
async fn a_sigh_then_yes_settles_a_card_that_opened_after_the_incident() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let yes_no = ["Yes", "No"].map(|label| QuestionOption {
        id: format!("opt-{label}"),
        label: label.to_string(),
        description: None,
        preview: None,
        widget: None,
        quiet: false,
        quiet_reply: None,
        emits: None,
    });
    let mut card = OpenDecision::question(PARKED_QUESTION, "Restart it?", &yes_no, false);
    card.sequence = PARKED_CARD_SEQUENCE;
    let decisions = NoDecisions {
        parked: Some(card),
        judging: true,
        ..NoDecisions::default()
    };
    decisions
        .card_snapshots
        .lock()
        .unwrap()
        .extend([None, None]);
    let asked = decisions.asked();
    let (provider, talker) = MockVoiceProvider::driven();
    let log = provider.log();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let turns = RecordingTurns::default();
    let (check, release) = HeldCheck::new();
    release.send(AnswerVerdict::NothingToAnswer).unwrap();
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            &decisions,
            check.clone(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("can you look into it")).await;
            say(&talker, the_talker_says("Okay, taken.")).await;
            await_frames(&sent, 2, "the reply").await;
            say(&talker, the_caller_is_saying(" [sigh")).await;
            await_frames(&sent, 3, "the tag").await;
            let_the_bound_lapse().await;
            say(&talker, the_caller_says("[sigh] Yes")).await;
            say(&talker, answers_with("question:toolu_parked#opt0")).await;
            until("the answer", || {
                !log.lock().unwrap().resolved_tool_calls.is_empty()
            })
            .await;
            hang_up(&from_caller).await;
        }
    );
    assert_eq!(
        *asked.lock().unwrap(),
        vec![(
            "question:toolu_parked#opt0".to_string(),
            "[sigh] Yes".to_string()
        )]
    );
    assert_eq!(
        log.lock().unwrap().resolved_tool_calls,
        vec![("call_a".to_string(), super::ANSWER_TAKEN.to_string())]
    );
    assert!(error_frames(&sent).is_empty(), "{:?}", error_frames(&sent));
    teardown_test_db(&db_name).await;
}

/// J11: a barge-in with steady audio during the check never falls behind.
#[tokio::test]
async fn a_barge_in_with_steady_audio_during_the_check_keeps_up() {
    let (check, release) = HeldCheck::new();
    let turns = RecordingTurns::default();
    let (notices, _) = a_check_meets(check, &turns, |_, from_caller, sent| async move {
        cut_in(&from_caller).await;
        for _ in 0..300 {
            from_caller.send(CallerFrame::Audio(vec![7])).await.unwrap();
        }
        release.send(AnswerVerdict::NeedsAnAnswer).unwrap();
        let_the_bound_lapse().await;
        until("the notice", || !error_frames(&sent).is_empty()).await;
    })
    .await;
    assert!(
        !notices.iter().any(|notice| notice.contains("fell behind")),
        "{notices:?}"
    );
}

/// J9: an onset over the reply the device plays holds none of that reply.
#[tokio::test]
async fn a_cough_over_an_audio_first_reply_keeps_the_reply_audible() {
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let (provider, talker) = MockVoiceProvider::driven();
    let (mut caller, from_caller) = ScriptedCaller::driven();
    let sent = Arc::clone(&caller.sent);
    let audio_out = Arc::clone(&caller.audio_out_bytes);
    let turns = RecordingTurns::default();
    let turn_ends = |sent: &Arc<Mutex<Vec<ServerFrame>>>| {
        sent.lock()
            .unwrap()
            .iter()
            .filter(|frame| matches!(frame, ServerFrame::TalkerTurnEnded { .. }))
            .count()
    };
    tokio::join!(
        run_call(
            &bus,
            &provider,
            &mut caller,
            &turns,
            free_doer(),
            always_answer(),
            opening(),
            subject(a_chat_thread(&pool).await, uuid::Uuid::new_v4())
        ),
        async {
            say(&talker, the_caller_says("can you check it")).await;
            say(&talker, the_talker_is_saying("Sure.")).await;
            say(&talker, the_talker_says("Sure.")).await;
            until("the first reply", || turn_ends(&sent) == 1).await;
            say(&talker, VoiceEvent::Audio(vec![4; 256])).await;
            the_call_has_taken(&talker).await;
            from_caller
                .send(CallerFrame::Control(ClientControl::CallerStartedSpeaking {
                    over_reply: Some(2),
                }))
                .await
                .unwrap();
            say(&talker, VoiceEvent::CallerStartedSpeaking).await;
            say(&talker, the_caller_says("[sigh]")).await;
            say(&talker, the_talker_is_saying("It is done.")).await;
            say(&talker, VoiceEvent::Audio(vec![5; 128])).await;
            say(&talker, the_talker_says("It is done.")).await;
            until("the second reply", || turn_ends(&sent) == 2).await;
            hang_up(&from_caller).await;
        }
    );
    assert!(
        sent.lock().unwrap().iter().any(|frame| matches!(
            frame,
            ServerFrame::TalkerTranscript { text, .. } if text == "It is done."
        )),
        "the reply's words were muted"
    );
    assert_eq!(
        *audio_out.lock().unwrap(),
        384,
        "the reply's audio was muted"
    );
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn the_call_opening_carries_the_language_preference_as_the_talkers_default() {
    use crate::core::PreferenceStore;
    let (pool, db_name) = setup_test_db().await;
    PreferenceStore::set_row_for_test(&pool, crate::core::prefs::LANGUAGE.key(), "English")
        .await
        .unwrap();
    let language = crate::voice::language::for_workspace(&pool).await.unwrap();
    assert_eq!(language, None, "Automatic: no voice_language pin");

    let instructions = crate::voice::call::talker_instructions(&pool, language.as_ref()).await;

    assert!(instructions.contains(&crate::engine::reply_language::rule(Some("English"))));
    teardown_test_db(&db_name).await;
}
