//! The keys the live Pi sessions present to the engine's model route.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{mpsc, Notify};
use uuid::Uuid;

use crate::engine::ContextPurpose;
use crate::llm::billing_provider::BillingProvider;
use crate::llm::github_copilot::{wire_api_for_model, CopilotWireApi};
use crate::llm::model_registry::{self, ModelRegistry, ProviderKind};
use crate::llm::openai_wire::uses_responses_api;
use crate::llm::usage_wire::CallUsage;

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
}

/// The usage the route read from one upstream reply.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteCall {
    pub model: String,
    pub provider: BillingProvider,
    pub usage: CallUsage,
    pub served_model: Option<String>,
    pub duration_ms: u64,
}

/// How long a holder waits for the calls still in flight before it goes on.
const SETTLE_LIMIT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct InFlight {
    calls: Mutex<usize>,
    changed: Notify,
}

impl InFlight {
    fn enter(self: &Arc<Self>) -> InFlightGuard {
        *lock(&self.calls) += 1;
        InFlightGuard(self.clone())
    }

    async fn wait_idle(&self, timeout_message: &str) {
        let idle = async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if *lock(&self.calls) == 0 {
                    break;
                }
                changed.await;
            }
        };
        if tokio::time::timeout(SETTLE_LIMIT, idle).await.is_err() {
            crate::log_legacy!("{}", timeout_message);
        }
    }
}

/// Keeps an admitted call or its route-side capture counted until dropped.
pub struct InFlightGuard(Arc<InFlight>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut calls = lock(&self.0.calls);
        *calls = calls.saturating_sub(1);
        self.0.changed.notify_waiters();
    }
}

/// A call the route itself persists, plus the guard keeping a side-question
/// copy waiting until persistence finishes when required.
pub struct RouteCaptureTask {
    pub purpose: ContextPurpose,
    pub call: RouteCall,
    pub in_flight: Option<InFlightGuard>,
}

#[derive(Clone)]
enum CallSink {
    Turn(mpsc::UnboundedSender<RouteCall>),
    SideQuestion,
}

struct Holder {
    thread_id: Uuid,
    pinned_model: Option<Arc<str>>,
    approved_billing_provider: Option<BillingProvider>,
    sink: CallSink,
    in_flight: Arc<InFlight>,
}

/// INVARIANT: Memory only. A key dies with its pi process, and a restart kills
/// every pi process.
#[derive(Clone, Default)]
pub struct PiSessionKeys(Arc<Mutex<HashMap<String, Holder>>>);

impl PiSessionKeys {
    /// A new key for one pi process of `thread_id`, and the calls made with it.
    pub fn mint(&self, thread_id: Uuid) -> (PiSessionKey, RouteCalls) {
        let (calls, rx) = mpsc::unbounded_channel();
        let in_flight = Arc::new(InFlight::default());
        let key = self.issue(thread_id, CallSink::Turn(calls), in_flight.clone());
        (key, RouteCalls { rx, in_flight })
    }

    pub fn mint_side_question(&self, thread_id: Uuid) -> (PiSessionKey, SideQuestionCaptures) {
        let in_flight = Arc::new(InFlight::default());
        let key = self.issue(thread_id, CallSink::SideQuestion, in_flight.clone());
        (key, SideQuestionCaptures { in_flight })
    }

    fn issue(&self, thread_id: Uuid, sink: CallSink, in_flight: Arc<InFlight>) -> PiSessionKey {
        let key = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        lock(&self.0).insert(
            key.clone(),
            Holder {
                thread_id,
                pinned_model: None,
                approved_billing_provider: None,
                sink,
                in_flight,
            },
        );
        PiSessionKey {
            key,
            keys: self.clone(),
        }
    }

    /// Let one model call in under `key`. `None` when no live pi process holds it.
    pub fn admit(&self, key: &str) -> Option<AdmittedCall> {
        let keys = lock(&self.0);
        let holder = keys.get(key)?;
        Some(AdmittedCall {
            thread_id: holder.thread_id,
            pinned_model: holder.pinned_model.clone(),
            approved_billing_provider: holder.approved_billing_provider,
            sink: holder.sink.clone(),
            in_flight: holder.in_flight.enter(),
        })
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One model call the route let in. Dropping it marks the call as over unless
/// `report` transfers its guard to a route-side capture task.
pub struct AdmittedCall {
    thread_id: Uuid,
    pinned_model: Option<Arc<str>>,
    approved_billing_provider: Option<BillingProvider>,
    sink: CallSink,
    in_flight: InFlightGuard,
}

impl AdmittedCall {
    pub fn pinned_model(&self) -> Option<&str> {
        self.pinned_model.as_deref()
    }

    pub fn approved_route_provider(&self) -> Option<ProviderKind> {
        let billing = self.approved_billing_provider?;
        if billing == BillingProvider::AnthropicSubscription {
            return Some(ProviderKind::Anthropic);
        }
        ProviderKind::ALL
            .into_iter()
            .find(|p| BillingProvider::from(*p) == billing)
    }

    #[cfg(test)]
    pub fn approved_billing_provider(&self) -> Option<BillingProvider> {
        self.approved_billing_provider
    }

    pub fn verify_approved_billing(
        &self,
        model: &str,
        actual_provider: BillingProvider,
    ) -> Result<(), String> {
        let Some(approved) = self.approved_billing_provider else {
            return Ok(());
        };
        if let Some(pinned) = self.pinned_model.as_deref() {
            if pinned != model {
                return Err(format!(
                    "Model '{model}' does not match pinned model '{pinned}' for approved billing provider {}",
                    approved.label()
                ));
            }
        }
        if actual_provider != approved {
            return Err(format!(
                "Model '{model}' now routes via {} instead of approved provider {}; confirm or re-pick on the thread.",
                actual_provider.label(),
                approved.label()
            ));
        }
        Ok(())
    }

    pub fn thread_id(&self) -> Uuid {
        self.thread_id
    }

    /// Deliver turn usage, or return the call for the route to record now.
    pub fn report(self, call: RouteCall) -> Option<RouteCaptureTask> {
        match self.sink {
            CallSink::Turn(calls) => calls.send(call).err().map(|unsent| RouteCaptureTask {
                purpose: ContextPurpose::Proxy,
                call: unsent.0,
                in_flight: None,
            }),
            CallSink::SideQuestion => Some(RouteCaptureTask {
                purpose: ContextPurpose::SideQuestion,
                call,
                in_flight: Some(self.in_flight),
            }),
        }
    }
}

/// Tracks admitted side-question calls and their route-side billing captures.
pub struct SideQuestionCaptures {
    in_flight: Arc<InFlight>,
}

impl SideQuestionCaptures {
    /// Wait for every admitted call and its route-side capture to finish.
    pub async fn settled(&self) {
        self.in_flight
            .wait_idle(
                "[Pi] a side-question billing capture was still in flight when the copy ended",
            )
            .await;
    }
}

/// The calls made with one key, for the holder to record.
pub struct RouteCalls {
    rx: mpsc::UnboundedReceiver<RouteCall>,
    in_flight: Arc<InFlight>,
}

impl RouteCalls {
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
        self.in_flight
            .wait_idle("[Pi] a model call was still in flight when its turn ended")
            .await;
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
    pub(super) fn pin_model(&self, model: &str) {
        let mut keys = lock(&self.keys.0);
        let holder = keys.get_mut(&self.key).expect("live Pi key has a holder");
        assert!(
            holder.pinned_model.is_none(),
            "Pi key already has a model pin"
        );
        holder.pinned_model = Some(Arc::from(model));
    }

    pub fn pin_billing_provider(&self, provider: BillingProvider) {
        let mut keys = lock(&self.keys.0);
        let holder = keys.get_mut(&self.key).expect("live Pi key has a holder");
        assert!(
            holder.approved_billing_provider.is_none(),
            "Pi key already has a billing provider pin"
        );
        holder.approved_billing_provider = Some(provider);
    }

    pub fn value(&self) -> &str {
        &self.key
    }
}

impl Drop for PiSessionKey {
    fn drop(&mut self) {
        lock(&self.keys.0).remove(&self.key);
    }
}

/// Resolve which wire family pi should speak for `model` given the workspace's
/// currently configured providers.
pub fn resolve_pi_wire_family(
    registry: &ModelRegistry,
    configured: &[ProviderKind],
    model: &str,
) -> PiWireFamily {
    match model_registry::resolve_route(registry, model, None, |p| configured.contains(&p)) {
        Ok(route) => PiWireFamily::for_provider_model(route.provider, &route.wire_id),
        Err(_) => PiWireFamily::Vertex,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(input_tokens: u32) -> RouteCall {
        RouteCall {
            model: "gemini-4-neon".to_string(),
            provider: BillingProvider::Vertex,
            usage: CallUsage::Known(crate::llm::api_usage::ApiUsage {
                input_tokens,
                ..Default::default()
            }),
            served_model: None,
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
        assert!(keys.admit(first.value()).unwrap().report(call(7)).is_none());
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
            assert!(admitted.report(call(9)).is_none());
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
        assert!(keys.admit(key.value()).unwrap().report(call(5)).is_none());
        let open = keys.admit(key.value()).unwrap();
        assert_eq!(calls.closed().await, [call(5)]);
        let open_task = open.report(call(6)).expect("route captures orphan");
        assert_eq!(
            (open_task.purpose, open_task.call),
            (ContextPurpose::Proxy, call(6))
        );
        assert!(open_task.in_flight.is_none());
        let late = keys.admit(key.value()).unwrap();
        let late_task = late.report(call(7)).expect("route captures late orphan");
        assert_eq!(
            (late_task.purpose, late_task.call),
            (ContextPurpose::Proxy, call(7))
        );
        assert!(late_task.in_flight.is_none());
    }

    #[test]
    fn a_call_that_outlives_its_holder_comes_back_to_the_route() {
        let keys = PiSessionKeys::default();
        let (key, calls) = keys.mint(Uuid::new_v4());
        let admitted = keys.admit(key.value()).unwrap();
        drop(calls);
        let task = admitted.report(call(3)).expect("route captures orphan");
        assert_eq!((task.purpose, task.call), (ContextPurpose::Proxy, call(3)));
        assert!(task.in_flight.is_none());
    }

    #[tokio::test]
    async fn side_question_captures_wait_until_route_persistence_drops_the_guard() {
        let keys = PiSessionKeys::default();
        let (key, captures) = keys.mint_side_question(Uuid::new_v4());
        let admitted = keys.admit(key.value()).unwrap();
        let dropped_without_usage = keys.admit(key.value()).unwrap();
        drop(key);
        drop(dropped_without_usage);

        let task = admitted
            .report(call(11))
            .expect("route captures side question");
        assert_eq!(
            (task.purpose, task.call),
            (ContextPurpose::SideQuestion, call(11))
        );
        let guard = task
            .in_flight
            .expect("side question keeps in-flight guard until persisted");
        assert!(
            tokio::time::timeout(Duration::from_millis(50), captures.settled())
                .await
                .is_err(),
            "settled must wait while route persistence holds the guard"
        );
        drop(guard);
        tokio::time::timeout(Duration::from_millis(200), captures.settled())
            .await
            .expect("settled finishes once the guard drops");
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
