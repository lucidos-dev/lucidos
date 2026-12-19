use async_trait::async_trait;
use std::sync::Arc;

use crate::engine::thread_events::{http_tool_failure, tool_failure_summary};
use crate::llm::api_usage::ApiUsage;
use crate::llm::chatgpt_plan_error::{ChatGptPlanError, ChatGptPlanFailure};
use crate::llm::metered::CallToken;
use crate::llm::{ProviderError, ProviderErrorKind};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchAnswer {
    Data(String),
    Empty,
}

impl SearchAnswer {
    pub const EMPTY_TEXT: &'static str = "No search results found.";

    pub fn as_str(&self) -> &str {
        match self {
            Self::Data(text) => text,
            Self::Empty => Self::EMPTY_TEXT,
        }
    }
}

pub struct WebSearchResult {
    pub answer: SearchAnswer,
    pub recovery: Option<SearchRecovery>,
    pub usage: Option<ApiUsage>,
    pub model: String,
    pub provider: Option<crate::llm::billing_provider::BillingProvider>,
}

pub struct SearchRecovery {
    pub backend: &'static str,
    pub failures: Vec<String>,
}

impl SearchRecovery {
    pub fn summary(&self, empty: bool) -> String {
        let recovered = if empty {
            "No results after fallback to"
        } else {
            "Recovered via"
        };
        format!("{recovered} {}: {}", self.backend, self.failures.join("; "))
    }
}

#[derive(Debug)]
pub struct SearchBackendsFailed(Vec<String>);

impl std::fmt::Display for SearchBackendsFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Search failed: {}", self.0.join("; "))
    }
}

impl std::error::Error for SearchBackendsFailed {}

fn search_failure_reason(error: &(dyn std::error::Error + 'static)) -> String {
    if let Some(error) = error.downcast_ref::<ProviderError>() {
        if let Some(status) = error.status {
            return http_tool_failure(status);
        }
        return match error.kind {
            ProviderErrorKind::Internal => "Provider failed",
            ProviderErrorKind::Overloaded => "Provider overloaded",
            ProviderErrorKind::RateLimited => "Rate-limited",
            ProviderErrorKind::Timeout => "Search timed out",
            ProviderErrorKind::RequestTooLarge => "Search request too large",
            ProviderErrorKind::InvalidRequest => "Invalid search request",
            ProviderErrorKind::Authentication => "Authentication failed",
            ProviderErrorKind::Permission => "Access refused",
            ProviderErrorKind::NotFound => "Not found",
            ProviderErrorKind::Unknown(_) => "Search backend failed",
        }
        .into();
    }
    if let Some(error) = error.downcast_ref::<ChatGptPlanError>() {
        if let Some(status) = error.status {
            return http_tool_failure(status);
        }
        return match error.failure {
            ChatGptPlanFailure::LimitReached => "Plan usage limit reached",
            ChatGptPlanFailure::Unavailable => "Plan usage unavailable",
            ChatGptPlanFailure::NotEligible => "Plan not eligible",
            ChatGptPlanFailure::UnsupportedCapability { .. } => "Search not supported by plan",
            ChatGptPlanFailure::InvalidUser => "Authentication failed",
            ChatGptPlanFailure::NotConfigured => "Plan route not configured",
        }
        .into();
    }
    tool_failure_summary(&error.to_string()).unwrap_or_else(|| "Search backend failed".into())
}

#[async_trait]
pub trait WebSearchProvider: Send + Sync {
    async fn search(
        &self,
        query: &str,
        max_results: usize,
        call: CallToken,
    ) -> Result<WebSearchResult, BoxError>;

    /// INVARIANT: Stable identifier for log lines and the exhausted-chain error. Never
    /// contains any part of a credential.
    fn id(&self) -> &'static str;

    fn model(&self) -> Option<&str> {
        None
    }
}

pub const SEARCH_SYSTEM_PROMPT: &str =
    "You are a web search assistant. Search the web thoroughly and return comprehensive, \
     detailed results with sources. Focus on finding and presenting relevant information from \
     search results rather than answering from your own knowledge.";

/// INVARIANT: Render a backend's answer into the one shape every backend returns: the
/// answer text, then a numbered `Sources:` list of `(title, url)` pairs.
///
/// Shared so the backends can't drift into several slightly different renderings
/// of the same result. Callers do their own selection (capping to
/// `max_results`, de-duplicating) before handing the pairs over.
///
/// INVARIANT: A result with no answer or sources stops the chain as `Empty`.
pub fn format_search_result(answer: &str, sources: &[(String, String)]) -> SearchAnswer {
    let answer = answer.trim();
    if answer.is_empty() && sources.is_empty() {
        return SearchAnswer::Empty;
    }
    let mut out = String::from(answer);
    if !sources.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("Sources:\n\n");
        let rendered: Vec<String> = sources
            .iter()
            .enumerate()
            .map(|(i, (title, url))| format!("{}. {}\n   {}", i + 1, title, url))
            .collect();
        out.push_str(&rendered.join("\n\n"));
    }
    SearchAnswer::Data(out)
}

pub const NO_SEARCH_BACKEND: &str = concat!(
    "web_search has no configured backend. It runs on whichever \
     LLM provider you have set up — Vertex AI (Gemini Google Search grounding), Anthropic (the \
     web_search server tool), OpenAI (Responses web search), or a signed-in ChatGPT plan. Add one under ",
    providers_settings!(),
    ". OpenRouter and local OpenAI-compatible endpoints expose no web search tool, so \
     configuring one of the providers above is required even if you chat on another provider."
);

/// INVARIANT: The configured backends in preference order, tried until one answers.
///
/// Order is fixed rather than user-selectable (Vertex → Anthropic → OpenAI key → ChatGPT plan):
/// Vertex first so existing workspaces see no change in behavior, then
/// Anthropic before OpenAI because Anthropic's server tool carries no per-call
/// fee while OpenAI's Responses `web_search` bills per call on top of tokens.
/// The plan is last, preserving existing choices when another backend is configured.
pub struct WebSearchChain {
    backends: Vec<Arc<dyn WebSearchProvider>>,
}

impl WebSearchChain {
    pub fn new(backends: Vec<Arc<dyn WebSearchProvider>>) -> Self {
        Self { backends }
    }

    pub fn empty() -> Self {
        Self::new(Vec::new())
    }

    pub fn backend_ids(&self) -> Vec<&'static str> {
        self.backends.iter().map(|b| b.id()).collect()
    }

    pub fn backend_models(&self) -> Vec<(&'static str, Option<&str>)> {
        self.backends.iter().map(|b| (b.id(), b.model())).collect()
    }
}

#[async_trait]
impl WebSearchProvider for WebSearchChain {
    /// INVARIANT: Walk the backends in order, returning the first `Ok`.
    ///
    /// Only an `Err` — an availability failure — advances to the next backend.
    /// A successful "no results found" answer stops here; falling through on it
    /// would re-run and re-bill every empty query against every configured
    /// provider.
    async fn search(
        &self,
        query: &str,
        max_results: usize,
        call: CallToken,
    ) -> Result<WebSearchResult, BoxError> {
        let mut failures: Vec<String> = Vec::new();

        for backend in &self.backends {
            crate::llm::call_trace::backend_began();
            match backend.search(query, max_results, call).await {
                Ok(mut result) => {
                    if !failures.is_empty() {
                        result.recovery = Some(SearchRecovery {
                            backend: backend.id(),
                            failures,
                        });
                    }
                    return Ok(result);
                }
                Err(e) => {
                    let reason = search_failure_reason(e.as_ref());
                    crate::log_legacy!("[Search] {} failed: {reason}", backend.id());
                    failures.push(format!("{}: {reason}", backend.id()));
                }
            }
        }

        if failures.is_empty() {
            return Err(NO_SEARCH_BACKEND.into());
        }
        Err(SearchBackendsFailed(failures).into())
    }

    fn id(&self) -> &'static str {
        "chain"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StubBackend {
        id: &'static str,
        outcome: Result<SearchAnswer, String>,
        calls: AtomicUsize,
    }

    impl StubBackend {
        fn ok(id: &'static str, body: &str) -> Arc<Self> {
            Arc::new(Self {
                id,
                outcome: Ok(format_search_result(body, &[])),
                calls: AtomicUsize::new(0),
            })
        }
        fn err(id: &'static str, msg: &str) -> Arc<Self> {
            Arc::new(Self {
                id,
                outcome: Err(msg.to_string()),
                calls: AtomicUsize::new(0),
            })
        }
        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl WebSearchProvider for StubBackend {
        async fn search(
            &self,
            _query: &str,
            _max_results: usize,
            _call: CallToken,
        ) -> Result<WebSearchResult, BoxError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match &self.outcome {
                Ok(body) => Ok(WebSearchResult {
                    answer: body.clone(),
                    recovery: None,
                    usage: None,
                    model: self.id.to_string(),
                    provider: None,
                }),
                Err(msg) => Err(msg.clone().into()),
            }
        }
        fn id(&self) -> &'static str {
            self.id
        }
    }

    #[test]
    fn formatter_numbers_sources_from_one() {
        let out = format_search_result(
            "  Answer text.  ",
            &[
                ("First".to_string(), "https://a".to_string()),
                ("Second".to_string(), "https://b".to_string()),
            ],
        );
        let out = out.as_str();
        assert!(out.starts_with("Answer text."), "answer is trimmed: {out}");
        assert!(out.contains("1. First\n   https://a"), "{out}");
        assert!(out.contains("2. Second\n   https://b"), "{out}");
    }

    #[test]
    fn formatter_renders_the_no_results_line_when_wholly_empty() {
        assert_eq!(format_search_result("   ", &[]), SearchAnswer::Empty);
    }

    #[test]
    fn formatter_handles_sources_without_answer_text() {
        let out = format_search_result("", &[("Only".to_string(), "https://a".to_string())]);
        let out = out.as_str();
        assert!(out.starts_with("Sources:"), "{out}");
        assert!(out.contains("1. Only"), "{out}");
    }

    #[tokio::test]
    async fn first_backend_wins() {
        let first = StubBackend::ok("vertex-grounding", "from vertex");
        let second = StubBackend::ok("anthropic-server-tool", "from anthropic");
        let chain = WebSearchChain::new(vec![first.clone(), second.clone()]);

        assert_eq!(
            chain
                .search("q", 5, CallToken::for_test())
                .await
                .unwrap()
                .answer
                .as_str(),
            "from vertex"
        );
        assert_eq!(
            second.calls(),
            0,
            "the second backend must not be consulted"
        );
    }

    #[tokio::test]
    async fn availability_failure_falls_through() {
        let first = StubBackend::err("vertex-grounding", "HTTP 429: private response");
        let second = StubBackend::ok("anthropic-server-tool", "from anthropic");
        let chain = WebSearchChain::new(vec![first, second.clone()]);

        let result = chain.search("q", 5, CallToken::for_test()).await.unwrap();
        assert_eq!(result.answer.as_str(), "from anthropic");
        assert_eq!(
            result.recovery.unwrap().summary(false),
            "Recovered via anthropic-server-tool: vertex-grounding: Rate-limited (HTTP 429)"
        );
        assert_eq!(second.calls(), 1);
    }

    #[tokio::test]
    async fn no_results_is_terminal_not_a_fallthrough() {
        let first = StubBackend::ok("vertex-grounding", "");
        let second = StubBackend::ok("anthropic-server-tool", "from anthropic");
        let chain = WebSearchChain::new(vec![first.clone(), second.clone()]);

        let out = chain
            .search("xyzzy", 5, CallToken::for_test())
            .await
            .unwrap();
        assert_eq!(out.answer, SearchAnswer::Empty);
        assert!(out.recovery.is_none());
        assert_eq!(
            second.calls(),
            0,
            "an empty result must not re-run the query on the next backend"
        );
    }

    #[tokio::test]
    async fn empty_chain_explains_what_to_configure() {
        let err = WebSearchChain::empty()
            .search("q", 5, CallToken::for_test())
            .await
            .err()
            .expect("an empty chain must error");
        let msg = err.to_string();
        for needle in ["Vertex AI", "Anthropic", "OpenAI", providers_settings!()] {
            assert!(msg.contains(needle), "missing {needle:?} in: {msg}");
        }
    }

    #[tokio::test]
    async fn exhausted_chain_reports_every_backend() {
        let chain = WebSearchChain::new(vec![
            StubBackend::err("vertex-grounding", "HTTP 404: private response body"),
            StubBackend::err("anthropic-server-tool", "HTTP 401: Bearer fake-token"),
        ]);
        let msg = chain
            .search("q", 5, CallToken::for_test())
            .await
            .err()
            .expect("every backend failed")
            .to_string();
        assert!(
            msg.contains("vertex-grounding: Not found (HTTP 404)"),
            "{msg}"
        );
        assert!(
            msg.contains("anthropic-server-tool: Authentication failed (HTTP 401)"),
            "{msg}"
        );
        assert!(!msg.contains("private response body"), "{msg}");
        assert!(!msg.contains("fake-token"), "{msg}");
    }
}
