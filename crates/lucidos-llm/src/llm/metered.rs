use async_trait::async_trait;
use std::sync::Arc;

use crate::llm::billing_provider::BillingProvider;
use crate::llm::spend_cap::SpendCapPolicy;

use crate::llm::call_trace::{self, CallFailure};
use crate::llm::judgment::{Judgment, JudgmentProvider, Question};
use crate::llm::prefill::PrefillBody;
use crate::llm::provider::{
    LlmProvider, LlmResponse, Message, ModelSelection, TokenCallback, ToolDefinition,
};
use crate::llm::provider_factory::{ImageProvider, ImageResult, ImageSize};
use crate::llm::web_search::{WebSearchChain, WebSearchProvider, WebSearchResult};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub use lucidos_events::llm::CallToken;

pub enum Reported<'a> {
    Chat(&'a LlmResponse),
    Judgment(&'a Judgment),
    Image {
        input_tokens: Option<u32>,
        output_tokens: Option<u32>,
    },
    Search(&'a WebSearchResult),
}

impl Reported<'_> {
    pub(crate) fn served_model(&self) -> Option<&str> {
        match self {
            Self::Chat(response) => response.served_model.as_deref(),
            Self::Judgment(judgment) => judgment.served_model.as_deref(),
            Self::Image { .. } | Self::Search(_) => None,
        }
    }
}

pub struct CallCost<'a> {
    pub model: &'a str,
    /// INVARIANT: The size of what was sent. A chat call is sized by
    /// `engine::context::request_chars`, the same count a turn's budget uses.
    pub request_chars: usize,
    pub reported: Reported<'a>,
    pub(crate) reasoning_effort: Option<&'a str>,
    pub(crate) duration_ms: Option<u64>,
    pub(crate) ttft_ms: Option<u64>,
    pub(crate) request_id: Option<&'a str>,
    pub(crate) provider: Option<BillingProvider>,
}

/// INVARIANT: How a metered chat call failed, as facts. Never the error message: a
/// provider's error body can echo request content.
pub struct CallFailed<'a> {
    pub model: &'a str,
    pub reasoning_effort: Option<&'a str>,
    pub duration_ms: u64,
    pub attempts: u32,
    pub failure: CallFailure,
    pub status_code: Option<u16>,
    pub request_id: Option<&'a str>,
    pub provider: Option<BillingProvider>,
}

#[async_trait]
pub trait CostSink: Send + Sync {
    fn spend_cap_policy(&self) -> Option<(Arc<dyn SpendCapPolicy>, bool)> {
        None
    }
    async fn record(&self, cost: CallCost<'_>);

    async fn record_failure(&self, _failure: CallFailed<'_>) {}

    /// INVARIANT: When the provider must have answered. It bounds the provider call
    /// alone, so a call that answered in time is never lost to its record.
    fn deadline(&self) -> Option<tokio::time::Instant> {
        None
    }
}

tokio::task_local! {
    static SPEND_POLICY: (Arc<dyn SpendCapPolicy>, bool, std::sync::Mutex<Option<crate::llm::ProviderKind>>);
    static CALL_DEADLINE: tokio::time::Instant;
}

/// The enclosing metered call's deadline, if any. Provider setup can use it to skip recovery.
pub fn call_deadline() -> Option<tokio::time::Instant> {
    CALL_DEADLINE.try_with(|deadline| *deadline).ok()
}

/// INVARIANT: Every actual route checks here, including a fallback inside one call.
pub async fn check_provider(provider: crate::llm::ProviderKind) -> Result<(), BoxError> {
    if let Ok((policy, interactive)) =
        SPEND_POLICY.try_with(|(policy, interactive, _)| (policy.clone(), *interactive))
    {
        policy.check(Some(provider), interactive).await?;
        SPEND_POLICY.with(|(_, _, selected)| *selected.lock().unwrap() = Some(provider));
    }
    Ok(())
}

/// INVARIANT: Observe a refusal before a search or routing fallback can consume it.
pub async fn http_spend_cap(
    provider: crate::llm::ProviderKind,
    status: u16,
    headers: &reqwest::header::HeaderMap,
    body: &str,
) -> Option<crate::llm::spend_cap::SpendCapReached> {
    let cap = crate::llm::spend_cap::spend_cap_from_http(provider, status, headers, body)?;
    if let Ok(policy) = SPEND_POLICY.try_with(|(policy, _, _)| policy.clone()) {
        policy.failed(&cap).await;
    }
    Some(cap)
}

async fn within<T>(
    sink: &dyn CostSink,
    call: impl std::future::Future<Output = Result<T, BoxError>>,
) -> Result<T, BoxError> {
    let bounded = async {
        match sink.deadline() {
            Some(deadline) => {
                let earliest = call_deadline().map_or(deadline, |outer| outer.min(deadline));
                CALL_DEADLINE
                    .scope(earliest, tokio::time::timeout_at(deadline, call))
                    .await
                    .map_err(|elapsed| Box::new(elapsed) as BoxError)?
            }
            None => call.await,
        }
    };
    let Some((policy, interactive)) = sink.spend_cap_policy() else {
        return bounded.await;
    };
    SPEND_POLICY
        .scope(
            (policy.clone(), interactive, std::sync::Mutex::new(None)),
            async {
                let result = bounded.await;
                match &result {
                    Ok(_) => {
                        let provider =
                            SPEND_POLICY.with(|(_, _, selected)| *selected.lock().unwrap());
                        policy.succeeded(provider).await;
                    }
                    Err(error) => policy.failed(error.as_ref()).await,
                }
                result
            },
        )
        .await
}

/// INVARIANT: Make one chat call and record what it cost.
///
/// The cost names the model the selection pins, else the provider's default,
/// and the tier the call went out at and the time it took. Both are read after
/// the call, since an auxiliary call can move off a not-served model. A failed
/// call reported no cost, so it records a [`CostSink::record_failure`] and
/// returns its error untouched.
#[allow(clippy::too_many_arguments)]
pub async fn chat<P: LlmProvider + ?Sized>(
    sink: &dyn CostSink,
    provider: &P,
    request_chars: usize,
    messages: Vec<Message>,
    tools: Vec<ToolDefinition>,
    selection: ModelSelection<'_>,
    system_prompt: Option<&str>,
    on_token: Option<TokenCallback>,
) -> Result<LlmResponse, BoxError> {
    // INVARIANT: Route failures must pass through the call's normal failure recording.
    let resolved = if sink.spend_cap_policy().is_some() {
        provider.resolved_provider_kind(&selection).unwrap_or(None)
    } else {
        None
    };
    if let Some((policy, interactive)) = sink.spend_cap_policy() {
        policy.check(resolved, interactive).await?;
    }
    let started = std::time::Instant::now();
    let call = provider.chat(
        messages,
        tools,
        selection,
        system_prompt,
        on_token,
        CallToken::mint_internal(),
    );
    let (outcome, trace) = call_trace::scoped(within(sink, call)).await;
    let model = selection
        .model
        .unwrap_or(provider.default_model())
        .to_string();
    let effort = provider.effort_sent(&selection);
    let response = match outcome {
        Ok(response) => response,
        Err(error) => {
            if let Some((policy, _)) = sink.spend_cap_policy() {
                policy.failed(error.as_ref()).await;
            }
            let timed_out = error.is::<tokio::time::error::Elapsed>();
            sink.record_failure(CallFailed {
                model: &model,
                reasoning_effort: effort.as_deref(),
                duration_ms: started.elapsed().as_millis() as u64,
                attempts: trace.attempts,
                failure: trace.failure(timed_out),
                status_code: trace.status,
                request_id: trace.request_id.as_deref(),
                provider: trace.observed_provider(None),
            })
            .await;
            return Err(error);
        }
    };
    if let Some((policy, _)) = sink.spend_cap_policy() {
        policy
            .succeeded(response.provider.or(trace.provider).or(resolved))
            .await;
    }
    sink.record(CallCost {
        model: &model,
        request_chars,
        reported: Reported::Chat(&response),
        reasoning_effort: effort.as_deref(),
        duration_ms: Some(started.elapsed().as_millis() as u64),
        ttft_ms: trace
            .first_delta
            .map(|first| first.saturating_duration_since(started).as_millis() as u64),
        request_id: trace.request_id.as_deref(),
        provider: trace.observed_provider(response.provider.map(Into::into)),
    })
    .await;
    Ok(response)
}

pub async fn prefill<P: LlmProvider + ?Sized>(
    sink: &dyn CostSink,
    provider: &P,
    body: &PrefillBody,
) -> Result<LlmResponse, BoxError> {
    if let Some((policy, interactive)) = sink.spend_cap_policy() {
        policy.check(body.provider, interactive).await?;
    }
    let started = std::time::Instant::now();
    let call = provider.prefill(body, CallToken::mint_internal());
    let (outcome, trace) = call_trace::scoped(within(sink, call)).await;
    let effort = body.reasoning_effort.as_deref();
    let mut response = match outcome {
        Ok(response) => response,
        Err(error) => {
            if let Some((policy, _)) = sink.spend_cap_policy() {
                policy.failed(error.as_ref()).await;
            }
            sink.record_failure(CallFailed {
                model: &body.model,
                reasoning_effort: effort,
                duration_ms: started.elapsed().as_millis() as u64,
                attempts: trace.attempts,
                failure: trace.failure(error.is::<tokio::time::error::Elapsed>()),
                status_code: trace.status,
                request_id: trace.request_id.as_deref(),
                provider: trace.observed_provider(None),
            })
            .await;
            return Err(error);
        }
    };
    response.stable_prefix_fingerprint = body.stable_prefix_fingerprint.clone();
    if let Some((policy, _)) = sink.spend_cap_policy() {
        policy.succeeded(body.provider).await;
    }
    sink.record(CallCost {
        model: &body.model,
        request_chars: body.request_chars(),
        reported: Reported::Chat(&response),
        reasoning_effort: effort,
        duration_ms: Some(started.elapsed().as_millis() as u64),
        ttft_ms: None,
        request_id: trace.request_id.as_deref(),
        provider: trace.observed_provider(response.provider.map(Into::into)),
    })
    .await;
    Ok(response)
}

pub async fn judge<J: JudgmentProvider + ?Sized>(
    sink: &dyn CostSink,
    judge: &J,
    state: serde_json::Value,
    questions: Vec<(String, Question)>,
) -> Result<Judgment, BoxError> {
    let started = std::time::Instant::now();
    let call = within(
        sink,
        judge.ask(state, questions, CallToken::mint_internal()),
    );
    let (outcome, trace) = call_trace::scoped(call).await;
    let judgment = outcome?;
    sink.record(CallCost {
        model: judgment.model.as_deref().unwrap_or_default(),
        request_chars: judgment.request_chars,
        reported: Reported::Judgment(&judgment),
        reasoning_effort: None,
        duration_ms: Some(elapsed_ms(started)),
        ttft_ms: None,
        request_id: trace.request_id.as_deref(),
        provider: trace.observed_provider(judgment.provider),
    })
    .await;
    Ok(judgment)
}

pub async fn generate<I: ImageProvider + ?Sized>(
    sink: &dyn CostSink,
    provider: &I,
    prompt: &str,
    input_images: Vec<Vec<u8>>,
    size: ImageSize,
) -> Result<ImageResult, BoxError> {
    let request_chars = prompt.chars().count() + input_images.iter().map(Vec::len).sum::<usize>();
    let started = std::time::Instant::now();
    let call = within(
        sink,
        provider.generate(prompt, input_images, size, CallToken::mint_internal()),
    );
    let (outcome, trace) = call_trace::scoped(call).await;
    let result = outcome?;
    sink.record(CallCost {
        model: &result.model,
        request_chars,
        reported: Reported::Image {
            input_tokens: result.input_tokens,
            output_tokens: result.output_tokens,
        },
        reasoning_effort: None,
        duration_ms: Some(elapsed_ms(started)),
        ttft_ms: None,
        request_id: trace.request_id.as_deref(),
        provider: trace.observed_provider(None),
    })
    .await;
    Ok(result)
}

tokio::task_local! {
    static FAILED_SEARCH_COSTS: Arc<std::sync::Mutex<Vec<WebSearchResult>>>;
}

/// INVARIANT: Record billed usage from a search backend that answered with tokens
/// but failed post-parse (incomplete or empty non-zero-token completion).
/// `metered::search` drains these before returning so spend tracking never loses
/// a paid call, whether the chain falls back or fails.
pub fn record_failed_search_usage(result: WebSearchResult) {
    let _ = FAILED_SEARCH_COSTS.try_with(|costs| {
        costs.lock().unwrap_or_else(|p| p.into_inner()).push(result);
    });
}

pub async fn search(
    sink: &dyn CostSink,
    chain: &WebSearchChain,
    query: &str,
    max_results: usize,
) -> Result<WebSearchResult, BoxError> {
    let request_chars = query.chars().count();
    let started = std::time::Instant::now();
    let failed_costs = Arc::new(std::sync::Mutex::new(Vec::new()));
    let call = FAILED_SEARCH_COSTS.scope(
        failed_costs.clone(),
        within(
            sink,
            chain.search(query, max_results, CallToken::mint_internal()),
        ),
    );
    let (outcome, trace) = call_trace::scoped(call).await;
    let recorded_failures =
        std::mem::take(&mut *failed_costs.lock().unwrap_or_else(|p| p.into_inner()));
    for failed in &recorded_failures {
        sink.record(CallCost {
            model: &failed.model,
            request_chars,
            reported: Reported::Search(failed),
            reasoning_effort: None,
            duration_ms: None,
            ttft_ms: None,
            request_id: None,
            provider: failed.provider,
        })
        .await;
    }
    let result = outcome?;
    sink.record(CallCost {
        model: &result.model,
        request_chars,
        reported: Reported::Search(&result),
        reasoning_effort: None,
        duration_ms: Some(elapsed_ms(started)),
        ttft_ms: None,
        request_id: trace.request_id.as_deref(),
        provider: result.provider,
    })
    .await;
    Ok(result)
}

fn elapsed_ms(started: std::time::Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::api_usage::ApiUsage;
    use crate::llm::web_search::SearchAnswer;

    struct RecordedSearch {
        usage: Option<ApiUsage>,
        provider: Option<BillingProvider>,
    }

    struct RecordingSink {
        records: std::sync::Mutex<Vec<RecordedSearch>>,
    }

    impl RecordingSink {
        fn new() -> Self {
            Self {
                records: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl CostSink for RecordingSink {
        async fn record(&self, cost: CallCost<'_>) {
            let usage = match cost.reported {
                Reported::Search(result) => result.usage,
                _ => None,
            };
            self.records.lock().unwrap().push(RecordedSearch {
                usage,
                provider: cost.provider,
            });
        }
    }

    struct BilledFailureBackend;

    #[async_trait]
    impl WebSearchProvider for BilledFailureBackend {
        async fn search(
            &self,
            _query: &str,
            _max_results: usize,
            _call: CallToken,
        ) -> Result<WebSearchResult, BoxError> {
            record_failed_search_usage(WebSearchResult {
                answer: SearchAnswer::Empty,
                recovery: None,
                usage: Some(ApiUsage {
                    input_tokens: 17_084,
                    output_tokens: 487,
                    ..Default::default()
                }),
                model: "gpt-6.2-sol".into(),
                provider: Some(BillingProvider::Openai),
            });
            Err("empty non-zero-token completion".into())
        }

        fn id(&self) -> &'static str {
            "openai-responses"
        }
    }

    struct SucceedingFallbackBackend;

    #[async_trait]
    impl WebSearchProvider for SucceedingFallbackBackend {
        async fn search(
            &self,
            _query: &str,
            _max_results: usize,
            _call: CallToken,
        ) -> Result<WebSearchResult, BoxError> {
            Ok(WebSearchResult {
                answer: SearchAnswer::Data("Fallback answer".into()),
                recovery: None,
                usage: Some(ApiUsage {
                    input_tokens: 100,
                    output_tokens: 20,
                    ..Default::default()
                }),
                model: "gpt-6.2-sol".into(),
                provider: Some(BillingProvider::ChatgptPlan),
            })
        }

        fn id(&self) -> &'static str {
            "chatgpt-plan-responses"
        }
    }

    #[tokio::test]
    async fn search_records_billed_usage_from_failed_backend_before_fallback() {
        let sink = RecordingSink::new();
        let chain = WebSearchChain::new(vec![
            Arc::new(BilledFailureBackend),
            Arc::new(SucceedingFallbackBackend),
        ]);
        let result = search(&sink, &chain, "test query", 2).await.unwrap();
        assert_eq!(result.answer.as_str(), "Fallback answer");
        let records = sink.records.lock().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].provider, Some(BillingProvider::Openai));
        assert_eq!(records[0].usage.unwrap().output_tokens, 487);
        assert_eq!(records[1].provider, Some(BillingProvider::ChatgptPlan));
        assert_eq!(records[1].usage.unwrap().output_tokens, 20);
    }

    #[tokio::test]
    async fn search_records_billed_usage_even_when_chain_fails() {
        let sink = RecordingSink::new();
        let chain = WebSearchChain::new(vec![Arc::new(BilledFailureBackend)]);
        let err = search(&sink, &chain, "test query", 2)
            .await
            .err()
            .expect("single failing backend must error");
        assert!(err.to_string().contains("openai-responses"), "{err}");
        let records = sink.records.lock().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].provider, Some(BillingProvider::Openai));
        assert_eq!(records[0].usage.unwrap().input_tokens, 17_084);
        assert_eq!(records[0].usage.unwrap().output_tokens, 487);
    }
}
