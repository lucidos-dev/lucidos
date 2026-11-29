//! The keys the live Pi sessions present to the engine's model route.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{mpsc, Notify};
use uuid::Uuid;

use crate::llm::api_usage::ApiUsage;
use crate::llm::github_copilot::{wire_api_for_model, CopilotWireApi};
use crate::llm::model_registry::ProviderKind;
use crate::llm::openai_wire::uses_responses_api;

/// The routes pi's model calls arrive on, relative to the API mount.
///
/// INVARIANT: pi drops its own API version when the base URL path holds a `v<digits>`
/// part. The mount supplies that part, so none of these base paths may hold one.
pub const VERTEX_ROUTE: &str = "/coding-agents/pi/vertex";
pub const ANTHROPIC_ROUTE: &str = "/coding-agents/pi/anthropic";
pub const OPENAI_RESPONSES_ROUTE: &str = "/coding-agents/pi/openai-responses";
pub const OPENAI_COMPLETIONS_ROUTE: &str = "/coding-agents/pi/openai-completions";

/// The call routes themselves.
/// - Vertex: `:call` stands for `<model>:<method>`, as pi writes it.
/// - Anthropic Messages: `/v1/messages` (pi's Anthropic SDK appends `/v1/messages`).
/// - OpenAI Responses: `/responses`.
/// - OpenAI Chat Completions: `/chat/completions`.
pub const VERTEX_CALL_ROUTE: &str = "/coding-agents/pi/vertex/publishers/google/models/:call";
pub const ANTHROPIC_CALL_ROUTE: &str = "/coding-agents/pi/anthropic/v1/messages";
pub const OPENAI_RESPONSES_CALL_ROUTE: &str = "/coding-agents/pi/openai-responses/responses";
pub const OPENAI_COMPLETIONS_CALL_ROUTE: &str =
    "/coding-agents/pi/openai-completions/chat/completions";

pub const ALL_CALL_ROUTES: [&str; 4] = [
    VERTEX_CALL_ROUTE,
    ANTHROPIC_CALL_ROUTE,
    OPENAI_RESPONSES_CALL_ROUTE,
    OPENAI_COMPLETIONS_CALL_ROUTE,
];

/// The header pi sends its key in for Vertex calls.
pub const KEY_HEADER: &str = "x-goog-api-key";

/// The native wire protocol family a Pi model call speaks to the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PiWireFamily {
    Vertex,
    Anthropic,
    OpenAiResponses,
    OpenAiCompletions,
}

impl PiWireFamily {
    pub const ALL: [Self; 4] = [
        Self::Vertex,
        Self::Anthropic,
        Self::OpenAiResponses,
        Self::OpenAiCompletions,
    ];

    /// Determine the native wire family for a `(ProviderKind, wire_id)` pair.
    pub fn for_provider_model(provider: ProviderKind, wire_id: &str) -> Self {
        match provider {
            ProviderKind::Vertex => {
                if wire_id.starts_with("gemini-") {
                    Self::Vertex
                } else {
                    Self::Anthropic
                }
            }
            ProviderKind::Anthropic | ProviderKind::ClaudeGateway => Self::Anthropic,
            ProviderKind::OpenAi => {
                if uses_responses_api(wire_id) {
                    Self::OpenAiResponses
                } else {
                    Self::OpenAiCompletions
                }
            }
            ProviderKind::ChatGptPlan => Self::OpenAiResponses,
            ProviderKind::GitHubCopilot => match wire_api_for_model(wire_id) {
                CopilotWireApi::AnthropicMessages => Self::Anthropic,
                CopilotWireApi::OpenAiResponses => Self::OpenAiResponses,
                CopilotWireApi::OpenAiCompletions => Self::OpenAiCompletions,
            },
            ProviderKind::OpenRouter
            | ProviderKind::XAi
            | ProviderKind::Local
            | ProviderKind::OpenCodeFree => Self::OpenAiCompletions,
        }
    }

    /// Provider ID written into pi's `models.json` and passed in `--model <provider>/<model>`.
    pub const fn pi_provider_id(self) -> &'static str {
        match self {
            Self::Vertex => "google-vertex",
            Self::Anthropic => "lucidos-anthropic",
            Self::OpenAiResponses => "lucidos-openai-responses",
            Self::OpenAiCompletions => "lucidos-openai-completions",
        }
    }

    /// Route base relative to `/api/v1`.
    pub const fn route_base(self) -> &'static str {
        match self {
            Self::Vertex => VERTEX_ROUTE,
            Self::Anthropic => ANTHROPIC_ROUTE,
            Self::OpenAiResponses => OPENAI_RESPONSES_ROUTE,
            Self::OpenAiCompletions => OPENAI_COMPLETIONS_ROUTE,
        }
    }
}

/// What the model route saw one call use, read from the upstream provider's answer.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteCall {
    /// The model id pi named, which is the one on the Pi menu.
    pub model: String,
    pub usage: ApiUsage,
    pub duration_ms: u64,
}

/// How long a holder waits for the calls still in flight before it goes on.
const SETTLE_LIMIT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct InFlight {
    calls: Mutex<usize>,
    changed: Notify,
}

struct Holder {
    thread_id: Uuid,
    calls: mpsc::UnboundedSender<RouteCall>,
    in_flight: Arc<InFlight>,
}

/// INVARIANT: Memory only. A key dies with its pi process, and a restart kills
/// every pi process.
#[derive(Clone, Default)]
pub struct PiSessionKeys(Arc<Mutex<HashMap<String, Holder>>>);

impl PiSessionKeys {
    /// A new key for one pi process of `thread_id`, and the calls made with it.
    pub fn mint(&self, thread_id: Uuid) -> (PiSessionKey, RouteCalls) {
        let key = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let (calls, rx) = mpsc::unbounded_channel();
        let in_flight = Arc::new(InFlight::default());
        lock(&self.0).insert(
            key.clone(),
            Holder {
                thread_id,
                calls,
                in_flight: in_flight.clone(),
            },
        );
        (
            PiSessionKey {
                key,
                keys: self.clone(),
            },
            RouteCalls { rx, in_flight },
        )
    }

    /// Let one model call in under `key`. `None` when no live pi process holds it.
    pub fn admit(&self, key: &str) -> Option<AdmittedCall> {
        let keys = lock(&self.0);
        let holder = keys.get(key)?;
        *lock(&holder.in_flight.calls) += 1;
        Some(AdmittedCall {
            thread_id: holder.thread_id,
            calls: holder.calls.clone(),
            in_flight: holder.in_flight.clone(),
        })
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One model call the route let in. Dropping it marks the call as over.
pub struct AdmittedCall {
    thread_id: Uuid,
    calls: mpsc::UnboundedSender<RouteCall>,
    in_flight: Arc<InFlight>,
}

impl AdmittedCall {
    pub fn thread_id(&self) -> Uuid {
        self.thread_id
    }

    /// Hand what the call used to the key's holder, which records it.
    ///
    /// INVARIANT: A call can outlive its holder. The call comes back then, and the
    /// route must record it itself.
    pub fn report(self, call: RouteCall) -> Result<(), RouteCall> {
        self.calls.send(call).map_err(|unsent| unsent.0)
    }
}

impl Drop for AdmittedCall {
    fn drop(&mut self) {
        let mut calls = lock(&self.in_flight.calls);
        *calls = calls.saturating_sub(1);
        self.in_flight.changed.notify_waiters();
    }
}

/// The calls made with one key, for the holder to record.
pub struct RouteCalls {
    rx: mpsc::UnboundedReceiver<RouteCall>,
    in_flight: Arc<InFlight>,
}

impl RouteCalls {
    /// The next reported call. It never ends while the key lives.
    pub async fn next(&mut self) -> Option<RouteCall> {
        self.rx.recv().await
    }

    /// Every call reported so far, after the calls in flight have ended.
    ///
    /// INVARIANT: pi reads the end of an answer only after the route let the call in.
    /// So when pi says a turn ended, each of that turn's calls is counted here.
    /// The wait is bounded, since another caller can hold a call open with the key.
    pub async fn settled(&mut self) -> Vec<RouteCall> {
        self.idle().await;
        self.reported()
    }

    /// The last calls of a holder whose pi process is dead.
    ///
    /// INVARIANT: The channel closes before the last read. A call reported later comes
    /// back to the route, which records it itself.
    pub async fn closed(&mut self) -> Vec<RouteCall> {
        self.idle().await;
        self.rx.close();
        self.reported()
    }

    async fn idle(&self) {
        let idle = async {
            loop {
                let changed = self.in_flight.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if *lock(&self.in_flight.calls) == 0 {
                    break;
                }
                changed.await;
            }
        };
        if tokio::time::timeout(SETTLE_LIMIT, idle).await.is_err() {
            crate::log_legacy!("[Pi] a model call was still in flight when its turn ended");
        }
    }

    fn reported(&mut self) -> Vec<RouteCall> {
        let mut calls = Vec::new();
        while let Ok(call) = self.rx.try_recv() {
            calls.push(call);
        }
        calls
    }
}

/// One session's key. Dropping it ends the key.
pub struct PiSessionKey {
    key: String,
    keys: PiSessionKeys,
}

impl PiSessionKey {
    pub fn value(&self) -> &str {
        &self.key
    }
}

impl Drop for PiSessionKey {
    fn drop(&mut self) {
        lock(&self.keys.0).remove(&self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(input_tokens: u32) -> RouteCall {
        RouteCall {
            model: "gemini-4-neon".to_string(),
            usage: ApiUsage {
                input_tokens,
                ..ApiUsage::default()
            },
            duration_ms: 1,
        }
    }

    #[test]
    fn a_key_lets_calls_in_for_its_thread_until_its_session_ends() {
        let keys = PiSessionKeys::default();
        let thread_id = Uuid::new_v4();
        let (key, _calls) = keys.mint(thread_id);
        let value = key.value().to_string();
        assert_eq!(keys.admit(&value).map(|c| c.thread_id()), Some(thread_id));
        drop(key);
        assert!(keys.admit(&value).is_none());
    }

    #[test]
    fn two_sessions_of_one_thread_hold_different_keys() {
        let keys = PiSessionKeys::default();
        let thread_id = Uuid::new_v4();
        let (first, _first_calls) = keys.mint(thread_id);
        let (second, _second_calls) = keys.mint(thread_id);
        assert_ne!(first.value(), second.value());
        drop(first);
        assert!(keys.admit(second.value()).is_some());
    }

    #[tokio::test]
    async fn a_reported_call_reaches_the_holder_of_its_key_only() {
        let keys = PiSessionKeys::default();
        let (first, mut first_calls) = keys.mint(Uuid::new_v4());
        let (_second, mut second_calls) = keys.mint(Uuid::new_v4());
        keys.admit(first.value()).unwrap().report(call(7)).unwrap();
        assert_eq!(first_calls.settled().await, [call(7)]);
        assert_eq!(second_calls.settled().await, []);
    }

    #[tokio::test]
    async fn settling_waits_for_a_call_in_flight() {
        let keys = PiSessionKeys::default();
        let (key, mut calls) = keys.mint(Uuid::new_v4());
        let admitted = keys.admit(key.value()).unwrap();
        let reporting = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            admitted.report(call(9)).unwrap();
        });
        assert_eq!(calls.settled().await, [call(9)]);
        reporting.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn settling_gives_up_on_a_call_that_stays_open() {
        let keys = PiSessionKeys::default();
        let (key, mut calls) = keys.mint(Uuid::new_v4());
        let _open = keys.admit(key.value()).unwrap();
        assert_eq!(calls.settled().await, []);
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_reported_after_the_last_read_comes_back_to_the_route() {
        let keys = PiSessionKeys::default();
        let (key, mut calls) = keys.mint(Uuid::new_v4());
        keys.admit(key.value()).unwrap().report(call(5)).unwrap();
        let open = keys.admit(key.value()).unwrap();
        assert_eq!(calls.closed().await, [call(5)]);
        assert_eq!(open.report(call(6)), Err(call(6)));
        let late = keys.admit(key.value()).unwrap();
        assert_eq!(late.report(call(7)), Err(call(7)));
    }

    #[test]
    fn a_call_that_outlives_its_holder_comes_back_to_the_route() {
        let keys = PiSessionKeys::default();
        let (key, calls) = keys.mint(Uuid::new_v4());
        let admitted = keys.admit(key.value()).unwrap();
        drop(calls);
        assert_eq!(admitted.report(call(3)), Err(call(3)));
    }

    #[test]
    fn the_call_route_sits_under_the_base_pi_is_given() {
        assert_eq!(
            VERTEX_CALL_ROUTE.strip_prefix(VERTEX_ROUTE),
            Some("/publishers/google/models/:call")
        );
        assert_eq!(
            ANTHROPIC_CALL_ROUTE.strip_prefix(ANTHROPIC_ROUTE),
            Some("/v1/messages")
        );
        assert_eq!(
            OPENAI_RESPONSES_CALL_ROUTE.strip_prefix(OPENAI_RESPONSES_ROUTE),
            Some("/responses")
        );
        assert_eq!(
            OPENAI_COMPLETIONS_CALL_ROUTE.strip_prefix(OPENAI_COMPLETIONS_ROUTE),
            Some("/chat/completions")
        );
    }

    #[test]
    fn the_route_path_holds_no_version_part() {
        for base in [
            VERTEX_ROUTE,
            ANTHROPIC_ROUTE,
            OPENAI_RESPONSES_ROUTE,
            OPENAI_COMPLETIONS_ROUTE,
        ] {
            let versioned = base.split('/').any(|part| {
                part.strip_prefix('v').is_some_and(|rest| {
                    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
                })
            });
            assert!(
                !versioned,
                "{base} holds a version part pi would read as its own"
            );
        }
    }

    #[test]
    fn wire_family_maps_every_provider_and_copilot_model_class() {
        assert_eq!(
            PiWireFamily::for_provider_model(ProviderKind::Vertex, "gemini-4-neon"),
            PiWireFamily::Vertex
        );
        assert_eq!(
            PiWireFamily::for_provider_model(ProviderKind::Anthropic, "claude-opus-5-5"),
            PiWireFamily::Anthropic
        );
        assert_eq!(
            PiWireFamily::for_provider_model(ProviderKind::ClaudeGateway, "claude-sonnet-5-5"),
            PiWireFamily::Anthropic
        );
        assert_eq!(
            PiWireFamily::for_provider_model(ProviderKind::GitHubCopilot, "claude-opus-5.5"),
            PiWireFamily::Anthropic
        );
        assert_eq!(
            PiWireFamily::for_provider_model(ProviderKind::GitHubCopilot, "gpt-6.1-sol"),
            PiWireFamily::OpenAiResponses
        );
        assert_eq!(
            PiWireFamily::for_provider_model(ProviderKind::GitHubCopilot, "grok-4.6"),
            PiWireFamily::OpenAiResponses
        );
        assert_eq!(
            PiWireFamily::for_provider_model(ProviderKind::GitHubCopilot, "gemini-4-argon"),
            PiWireFamily::OpenAiCompletions
        );
        assert_eq!(
            PiWireFamily::for_provider_model(ProviderKind::OpenAi, "gpt-6.1-sol"),
            PiWireFamily::OpenAiResponses
        );
        assert_eq!(
            PiWireFamily::for_provider_model(ProviderKind::ChatGptPlan, "gpt-6.2-sol"),
            PiWireFamily::OpenAiResponses
        );
        assert_eq!(
            PiWireFamily::for_provider_model(ProviderKind::OpenRouter, "z-ai/glm-5.2"),
            PiWireFamily::OpenAiCompletions
        );
        assert_eq!(
            PiWireFamily::for_provider_model(ProviderKind::XAi, "grok-4.6"),
            PiWireFamily::OpenAiCompletions
        );
        assert_eq!(
            PiWireFamily::for_provider_model(ProviderKind::Local, "llama-3"),
            PiWireFamily::OpenAiCompletions
        );
        assert_eq!(
            PiWireFamily::for_provider_model(ProviderKind::OpenCodeFree, "x-preview-f-free"),
            PiWireFamily::OpenAiCompletions
        );
    }
}
