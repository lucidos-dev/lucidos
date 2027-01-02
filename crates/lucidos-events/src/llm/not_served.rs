//! A *not-served model*: the provider answered that it has no such model. It
//! was retired, never enabled for the project, or misspelled.
//!
//! The error is typed because callers branch on it: an auxiliary call moves an
//! unset default to its next recommended model, and the command judge names
//! the refusal on its card. Decision: ADR 0403.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use crate::llm::model_registry::ProviderKind;
use crate::llm::provider_error::ProviderError;

/// How long a not-found answer keeps a model out of reach. After it, the next
/// call tries the model again, so enabling it in the provider's console takes
/// effect with no restart.
pub const NOT_SERVED_WINDOW: Duration = Duration::from_secs(6 * 60 * 60);

/// A provider's answer that it does not serve the requested model. Its text is
/// the provider's own failure message, rewritten into advice where we have one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelNotServed {
    message: String,
    refused_by: Option<(ProviderKind, String)>,
}

impl ModelNotServed {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            refused_by: None,
        }
    }

    /// Name the provider and the registry model that refused. The router
    /// stamps this, because only it knows which model it actually sent.
    pub fn refused_by(mut self, provider: ProviderKind, model: impl Into<String>) -> Self {
        self.refused_by = Some((provider, model.into()));
        self
    }

    /// The provider and model that refused, when the router stamped them.
    pub fn refusal(&self) -> Option<(ProviderKind, &str)> {
        self.refused_by
            .as_ref()
            .map(|(provider, model)| (*provider, model.as_str()))
    }
}

impl fmt::Display for ModelNotServed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ModelNotServed {}

/// The router would have sent a call pinned to `pinned` on `next`, another
/// version of it, so it sent nothing. The caller decides whether `next` may run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationStepRefused {
    pub pinned: String,
    pub next: String,
}

impl fmt::Display for GenerationStepRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the call may run only on '{}', and '{}' would have served it",
            self.pinned, self.next
        )
    }
}

impl std::error::Error for GenerationStepRefused {}

/// The `(provider, model)` pairs that answered not-found within
/// [`NOT_SERVED_WINDOW`]. One shared ledger is what the router, default
/// selection and Settings read, so they resolve the same model.
///
/// It lives in memory. The engine seeds it at boot from the
/// `ModelNotServedObserved` events, so the window survives a restart.
#[derive(Clone, Debug, Default)]
pub struct NotServedLedger(Arc<RwLock<HashMap<(ProviderKind, String), SystemTime>>>);

impl NotServedLedger {
    /// Record a not-found answer from `provider` for `model`, now.
    pub fn mark(&self, provider: ProviderKind, model: &str) {
        self.seed(provider, model, Duration::ZERO);
    }

    /// Record a not-found answer observed `age` ago. An answer older than the
    /// window is dropped.
    pub fn seed(&self, provider: ProviderKind, model: &str, age: Duration) {
        let Some(at) = SystemTime::now()
            .checked_sub(age)
            .filter(|_| age < NOT_SERVED_WINDOW)
        else {
            return;
        };
        if let Ok(mut map) = self.0.write() {
            let entry = map.entry((provider, model.to_string())).or_insert(at);
            *entry = (*entry).max(at);
        }
    }

    /// Whether `provider` answered not-found for `model` within the window.
    pub fn refused(&self, provider: ProviderKind, model: &str) -> bool {
        self.0
            .read()
            .ok()
            .and_then(|map| map.get(&(provider, model.to_string())).copied())
            .is_some_and(within_window)
    }

    /// The pairs inside the window, as one consistent view.
    pub fn snapshot(&self) -> Vec<(ProviderKind, String)> {
        self.0
            .read()
            .map(|map| {
                map.iter()
                    .filter(|(_, at)| within_window(**at))
                    .map(|(pair, _)| pair.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Whether an answer observed `at` is still inside [`NOT_SERVED_WINDOW`].
/// Wall-clock time, so the window keeps running while the host sleeps. A
/// clock stepped back reads as just observed.
fn within_window(at: SystemTime) -> bool {
    at.elapsed().unwrap_or_default() < NOT_SERVED_WINDOW
}

/// The phrases a 404 body carries when the missing thing is the model. Each
/// is paired with the word "model", so a 404 for a wrong path never matches.
const UNKNOWN_MODEL_PHRASES: &[&str] = &[
    // Anthropic `not_found_error`, OpenAI `model_not_found`.
    "not_found",
    // Ollama, LM Studio.
    "not found",
    // OpenAI, vLLM.
    "does not exist",
];

/// OpenRouter's 404 once no upstream serves the model. It names the model by
/// id alone, so it carries no "model" to pair with.
const NO_ENDPOINTS: &str = "no endpoints found for";

/// Whether a 400 message names a deprecated or invalid model rather than a
/// deprecated request parameter. A deprecation phrase counts only when the
/// model is its subject: `model <id> is deprecated` or
/// `requested model has been deprecated`.
fn names_deprecated_or_invalid_model_400(lower: &str) -> bool {
    lower.contains("is not a valid model id")
        || lower.contains("model_deprecated")
        || lower.contains("deprecated model")
        || lower
            .match_indices("model")
            .any(|(at, word)| model_is_deprecation_subject(&lower[..at], &lower[at + word.len()..]))
}

/// `before` and `after` surround one occurrence of "model".
fn model_is_deprecation_subject(before: &str, after: &str) -> bool {
    let deprecated = |rest: &str| {
        let rest = rest.trim_start();
        rest.starts_with("is deprecated") || rest.starts_with("has been deprecated")
    };
    if before.ends_with("requested ") && deprecated(after) {
        return true;
    }
    let Some(rest) = after.strip_prefix(' ') else {
        return false;
    };
    let (id, tail) = rest.split_at(rest.find(' ').unwrap_or(rest.len()));
    looks_like_model_id(id) && deprecated(tail)
}

/// A model id carries a version digit, a separator or quotes; a plain word
/// such as `parameter` or `is` does not.
fn looks_like_model_id(token: &str) -> bool {
    token
        .chars()
        .any(|c| c.is_ascii_digit() || matches!(c, '-' | '.' | '/' | '`' | '"' | '\''))
}

/// Whether a provider says it does not serve the model, regardless of fallback policy.
pub fn is_model_unavailable(error: &ProviderError) -> bool {
    if error.tools_unsupported() {
        return false;
    }
    let body = error.message.to_ascii_lowercase();
    let code = error
        .code
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match error.status {
        Some(404) => {
            code == "model_not_found"
                || body.contains(NO_ENDPOINTS)
                || (body.contains("model")
                    && UNKNOWN_MODEL_PHRASES
                        .iter()
                        .any(|p| body.contains(p) || code.contains(p)))
        }
        // OpenRouter answers an id it has never listed with a 400, and
        // OpenAI-compatible providers answer a retired model with a 400
        // `model_deprecated` or deprecation phrase.
        Some(400) => code == "model_deprecated" || names_deprecated_or_invalid_model_400(&body),
        _ => false,
    }
}

/// The error for a failed answer from the direct Anthropic API or an
/// OpenAI-compatible backend: [`ModelNotServed`] when it names an unknown
/// model, else the [`ProviderError`] the answer reads as.
pub fn failure(
    provider: &str,
    status: u16,
    body: &str,
    attempts: u32,
) -> Box<dyn std::error::Error + Send + Sync> {
    let error = ProviderError::from_http(provider, status, body).with_attempts(attempts);
    match is_model_unavailable(&error) {
        true => Box::new(ModelNotServed::new(error.to_string())),
        false => Box::new(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bodies recorded from each backend's answer for a model it lacks. These
    /// pin wire shapes, so the literals are the contract.
    #[test]
    fn each_backends_unknown_model_answer_classifies() {
        let cases = [
            (
                404,
                r#"{"type":"error","error":{"type":"not_found_error","message":"model: claude-haiku-4-5"}}"#,
            ),
            (
                404,
                r#"{"error":{"message":"The model `gpt-9` does not exist or you do not have access to it.","type":"invalid_request_error","param":null,"code":"model_not_found"}}"#,
            ),
            (
                404,
                r#"{"error":{"message":"No endpoints found for anthropic/claude-haiku-4.5.","code":404}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"anthropic/claude-nope is not a valid model ID","code":400}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"The requested model gemini-3.8-flash is deprecated.","code":"model_deprecated"}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"The requested model has been deprecated and is no longer available."}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"Cannot use deprecated model gemini-3.8-flash"}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"Model `gemini-3.8-flash` has been deprecated."}}"#,
            ),
            (
                404,
                r#"{"error":{"message":"model \"llama9\" not found, try pulling it first"}}"#,
            ),
        ];
        for (status, body) in cases {
            assert!(
                failure("Example", status, body, 1).is::<ModelNotServed>(),
                "{status}: {body}"
            );
        }
    }

    #[test]
    fn deprecated_model_is_not_served_but_an_unrelated_deprecation_is_not_a_model_refusal() {
        for body in [
            r#"{"error":{"code":"model_deprecated","message":"Pick a replacement."}}"#,
            r#"{"error":{"message":"The model example-v1 has been deprecated."}}"#,
            r#"{"error":{"message":"The model `example-v1` has been deprecated, learn more here."}}"#,
        ] {
            assert!(failure("Example", 400, body, 1).is::<ModelNotServed>());
            assert!(failure("Example", 429, body, 1).is::<ProviderError>());
        }
        for body in [
            r#"{"error":{"message":"The max_tokens parameter has been deprecated."}}"#,
            r#"{"error":{"message":"The max_tokens parameter for this model has been deprecated."}}"#,
            r#"{"error":{"message":"The 'functions' parameter has been deprecated for this model; use 'tools'."}}"#,
            r#"{"error":{"message":"The model's functions parameter has been deprecated."}}"#,
        ] {
            assert!(
                failure("Example", 400, body, 1).is::<ProviderError>(),
                "{body}"
            );
        }
    }

    #[test]
    fn error_codes_classify_in_any_case() {
        for (status, body) in [
            (
                404,
                r#"{"error":{"code":"MODEL_NOT_FOUND","message":"unknown"}}"#,
            ),
            (
                404,
                r#"{"error":{"code":404,"status":"NOT_FOUND","message":"model foo"}}"#,
            ),
            (
                400,
                r#"{"error":{"code":"MODEL_DEPRECATED","message":"Pick another."}}"#,
            ),
        ] {
            assert!(
                failure("Example", status, body, 1).is::<ModelNotServed>(),
                "{status}: {body}"
            );
        }
    }

    /// A credential, quota or path problem keeps the model in play.
    #[test]
    fn other_failures_do_not_classify() {
        let cases = [
            (404, r#"{"error":"Not Found"}"#),
            (404, "404 page not found"),
            (
                401,
                r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
            ),
            (
                403,
                r#"{"error":{"message":"model access denied for this key","code":403}}"#,
            ),
            (
                429,
                r#"{"type":"error","error":{"type":"rate_limit_error","message":"model rate limit not found"}}"#,
            ),
            (500, r#"{"error":{"message":"model server error"}}"#),
            (
                400,
                r#"{"error":{"message":"max_tokens: too large for model"}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"parameter X has been deprecated for this model"}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"The parameter `functions` is deprecated for this model."}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"The requested model does not support `functions`, which is deprecated; use `tools`"}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"For model gpt-5, the functions parameter is deprecated"}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"For model gemini-4-hydrogen, `thinking.type: enabled` is deprecated"}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"The max_tokens parameter is deprecated for the requested model"}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"Setting temperature for this model is deprecated"}}"#,
            ),
            (
                400,
                r#"{"model":"gpt-5","error":{"message":"The functions parameter is deprecated"}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"The model parameter is deprecated; use `models`"}}"#,
            ),
        ];
        for (status, body) in cases {
            assert!(
                failure("Example", status, body, 1).is::<ProviderError>(),
                "{status}: {body}"
            );
        }
    }

    /// The marker survives the boxing every provider returns through.
    #[test]
    fn a_boxed_refusal_still_reads_as_not_served() {
        let boxed: Box<dyn std::error::Error + Send + Sync> =
            Box::new(ModelNotServed::new("Vertex has no `x`"));
        assert!(boxed.is::<ModelNotServed>());
        assert_eq!(boxed.to_string(), "Vertex has no `x`");
        let other: Box<dyn std::error::Error + Send + Sync> = "Claude API error (404)".into();
        assert!(!other.is::<ModelNotServed>());
    }

    /// The stamp names the refusing route, and the message stays the
    /// provider's own.
    #[test]
    fn the_stamp_names_who_refused() {
        let refusal = ModelNotServed::new("Vertex has no `claude-haiku-5-5`")
            .refused_by(ProviderKind::Vertex, "claude-haiku-5-5");
        assert_eq!(
            refusal.refusal(),
            Some((ProviderKind::Vertex, "claude-haiku-5-5"))
        );
        assert_eq!(refusal.to_string(), "Vertex has no `claude-haiku-5-5`");
        assert_eq!(ModelNotServed::new("x").refusal(), None);
    }

    /// The pair is the provider AND the model, and an answer older than the
    /// window does not count.
    #[test]
    fn the_ledger_holds_pairs_inside_the_window() {
        let ledger = NotServedLedger::default();
        ledger.mark(ProviderKind::Vertex, "claude-haiku-5-5");
        ledger.seed(
            ProviderKind::Anthropic,
            "claude-haiku-4-5",
            NOT_SERVED_WINDOW + Duration::from_secs(60),
        );
        ledger.seed(
            ProviderKind::Vertex,
            "gemini-3.8-flash",
            Duration::from_secs(60),
        );
        assert!(ledger.refused(ProviderKind::Vertex, "claude-haiku-5-5"));
        assert!(!ledger.refused(ProviderKind::Anthropic, "claude-haiku-5-5"));
        assert!(!ledger.refused(ProviderKind::Anthropic, "claude-haiku-4-5"));
        assert!(ledger.refused(ProviderKind::Vertex, "gemini-3.8-flash"));
        let mut pairs = ledger.snapshot();
        pairs.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!(
            pairs,
            vec![
                (ProviderKind::Vertex, "claude-haiku-5-5".to_string()),
                (ProviderKind::Vertex, "gemini-3.8-flash".to_string()),
            ]
        );
    }
}
