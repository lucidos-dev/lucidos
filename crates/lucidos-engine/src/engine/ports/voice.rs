//! Engine-tier ports and shared wire types for `lucidos-voice`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::engine::thread_events::{MessageOrigin, VoiceSessionEndReason};
use crate::engine::thread_lifecycle::ThreadType;
use crate::engine::LucidosEngine;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Live voice sessions on this workspace, one per thread.
#[derive(Default, Clone)]
pub struct LiveVoiceSessions {
    live: Arc<Mutex<HashMap<Uuid, Uuid>>>,
}

impl LiveVoiceSessions {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn claim(&self, thread_id: Uuid, session_id: Uuid) -> Option<VoiceSessionSlot> {
        let mut live = self.live.lock().expect("voice session registry lock");
        if live.contains_key(&thread_id) {
            return None;
        }
        live.insert(thread_id, session_id);
        Some(VoiceSessionSlot {
            live: Arc::clone(&self.live),
            thread_id,
        })
    }

    pub fn is_busy(&self, thread_id: Uuid) -> bool {
        self.live
            .lock()
            .expect("voice session registry lock")
            .contains_key(&thread_id)
    }

    pub fn count(&self) -> usize {
        self.live.lock().expect("voice session registry lock").len()
    }
}

/// Guard holding a thread's voice-session slot until dropped.
pub struct VoiceSessionSlot {
    live: Arc<Mutex<HashMap<Uuid, Uuid>>>,
    thread_id: Uuid,
}

impl Drop for VoiceSessionSlot {
    fn drop(&mut self) {
        if let Ok(mut live) = self.live.lock() {
            live.remove(&self.thread_id);
        }
    }
}

/// INVARIANT: Which agent holds a thread, as far as a call is concerned.
///
/// A lookup that fails returns `Unknown`, never `LucidosAgent`. Starting the
/// wrong agent writes a chat message into a coding-agent thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadDoer {
    LucidosAgent,
    CodingAgent,
    NoSuchThread,
    Unknown,
}

/// INVARIANT: Ask a thread's projection row which agent holds it.
///
/// `thread_summaries.source` is already set before a draft's first send, so
/// composing threads with a coding destination read `CodingAgent`.
pub async fn doer_for(pool: &sqlx::PgPool, thread_id: Uuid) -> ThreadDoer {
    let source: Result<Option<(String,)>, _> =
        sqlx::query_as("SELECT source FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_optional(pool)
            .await;
    match source {
        Ok(Some((source,))) => match ThreadType::from_source(&source) {
            ThreadType::Chat => ThreadDoer::LucidosAgent,
            ThreadType::CodingAgent => ThreadDoer::CodingAgent,
        },
        Ok(None) => ThreadDoer::NoSuchThread,
        Err(e) => {
            log_legacy!(
                "[Voice] Could not read who holds thread {}: {}",
                thread_id,
                e
            );
            ThreadDoer::Unknown
        }
    }
}

/// Fixed 24 kHz mono PCM16 audio format shared across both voice directions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    pub sample_rate_hz: u32,
    pub channels: u8,
}

impl Default for AudioFormat {
    fn default() -> Self {
        Self {
            sample_rate_hz: 24_000,
            channels: 1,
        }
    }
}

/// Wire audio spec sent once at the start of a voice call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AudioSpec {
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub encoding: &'static str,
}

impl From<AudioFormat> for AudioSpec {
    fn from(format: AudioFormat) -> Self {
        Self {
            sample_rate_hz: format.sample_rate_hz,
            channels: format.channels,
            encoding: "pcm_s16le",
        }
    }
}

/// Text control frames sent from the client over `/api/v1/voice`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientControl {
    BargeIn { reply: Option<u64> },
    PlaybackStopped { reply: u64, played_ms: u64 },
    CutQuiet { reply: u64 },
    CallerStartedSpeaking,
    HangUp,
}

/// Text frames sent to the client over `/api/v1/voice`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    SessionStarted { audio: AudioSpec },
    UserTranscript { text: String },
    UserTurnEnded { transcript: String },
    TalkerTranscript { text: String },
    TalkerTurnEnded,
    Interrupted,
    SessionEnded { reason: VoiceSessionEndReason },
    Error { message: String },
}

/// Incoming caller frames delivered by a [`CallTransport`].
#[derive(Debug, Clone, PartialEq)]
pub enum CallerFrame {
    Audio(Vec<u8>),
    Control(ClientControl),
    Undecodable,
    Closed,
}

/// Transport seam between the HTTP WebSocket handler and the voice call loop.
#[async_trait]
pub trait CallTransport: Send {
    async fn recv(&mut self) -> CallerFrame;
    async fn send_audio(&mut self, pcm: Vec<u8>) -> Result<(), BoxError>;
    async fn send_frame(&mut self, frame: ServerFrame) -> Result<(), BoxError>;
}

/// The client buffers its microphone until SessionStarted. A caller that
/// leaves during setup releases its slot without waiting for the provider.
pub async fn setup_stage<T>(
    transport: &mut dyn CallTransport,
    stage: &str,
    work: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        result = tokio::time::timeout(std::time::Duration::from_secs(15), work) => match result {
            Ok(value) => Some(value),
            Err(_) => {
                let _ = transport.send_frame(ServerFrame::Error {
                    message: format!("Timed out waiting for {stage}. Try calling again."),
                }).await;
                None
            }
        },
        _ = transport.recv() => None,
    }
}

/// A voice call prepared after WebSocket upgrade, ready to drive a transport.
#[async_trait]
pub trait PreparedVoiceCall: Send {
    async fn run(
        self: Box<Self>,
        engine: Arc<LucidosEngine>,
        transport: &mut dyn CallTransport,
        thread_id: Uuid,
        session_id: Uuid,
        actor: Option<MessageOrigin>,
    );
}

/// Root-registered host driving `/api/v1/voice` sessions from `lucidos-voice`.
#[async_trait]
pub trait VoiceCallHost: Send + Sync {
    async fn prepare_call(
        &self,
        engine: &Arc<LucidosEngine>,
    ) -> Result<Box<dyn PreparedVoiceCall>, String>;
}

impl LucidosEngine {
    pub fn register_voice_call_host(&self, host: Arc<dyn VoiceCallHost>) {
        let _ = self.voice_call_host.set(host);
    }

    pub fn voice_call_host(&self) -> Option<&Arc<dyn VoiceCallHost>> {
        self.voice_call_host.get()
    }
}

/// Format `now` in the IANA timezone `tz`, or return `None` if invalid.
pub fn format_local_time(tz: &str, now: DateTime<Utc>, fmt: &str) -> Option<String> {
    let zone = tz.parse::<chrono_tz::Tz>().ok()?;
    Some(now.with_timezone(&zone).format(fmt).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};

    #[test]
    fn a_thread_holds_one_session_at_a_time() {
        let sessions = LiveVoiceSessions::new();
        let thread = Uuid::new_v4();
        let first = sessions.claim(thread, Uuid::new_v4());
        assert!(first.is_some());
        assert!(sessions.claim(thread, Uuid::new_v4()).is_none());
    }

    #[test]
    fn dropping_the_slot_frees_the_thread() {
        let sessions = LiveVoiceSessions::new();
        let thread = Uuid::new_v4();
        drop(sessions.claim(thread, Uuid::new_v4()));
        assert!(sessions.claim(thread, Uuid::new_v4()).is_some());
    }

    #[test]
    fn two_threads_can_each_hold_a_call() {
        let sessions = LiveVoiceSessions::new();
        let a = sessions.claim(Uuid::new_v4(), Uuid::new_v4());
        let b = sessions.claim(Uuid::new_v4(), Uuid::new_v4());
        assert!(a.is_some(), "the first thread takes its slot");
        assert!(b.is_some(), "a second thread is not blocked by the first");
    }

    async fn a_thread(pool: &sqlx::PgPool, source: &str, state: &str) -> Uuid {
        let thread_id = Uuid::new_v4();
        sqlx::query("INSERT INTO thread_summaries (thread_id, source, state) VALUES ($1, $2, $3)")
            .bind(thread_id)
            .bind(source)
            .bind(state)
            .execute(pool)
            .await
            .expect("create the thread");
        thread_id
    }

    #[tokio::test]
    async fn a_threads_source_names_who_holds_it() {
        let (pool, db_name) = setup_test_db().await;

        for state in ["composing", "active"] {
            assert_eq!(
                doer_for(&pool, a_thread(&pool, "chat", state).await).await,
                ThreadDoer::LucidosAgent
            );
            assert_eq!(
                doer_for(&pool, a_thread(&pool, "claude_code", state).await).await,
                ThreadDoer::CodingAgent
            );
        }

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn a_trigger_thread_is_the_lucidos_agents() {
        let (pool, db_name) = setup_test_db().await;
        let thread_id = a_thread(&pool, "trigger", "active").await;

        assert_eq!(doer_for(&pool, thread_id).await, ThreadDoer::LucidosAgent);

        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn a_missing_thread_is_its_own_answer() {
        let (pool, db_name) = setup_test_db().await;

        assert_eq!(
            doer_for(&pool, Uuid::new_v4()).await,
            ThreadDoer::NoSuchThread
        );

        teardown_test_db(&db_name).await;
    }
}
