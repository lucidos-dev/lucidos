use crate::engine::thread_events::ProviderError;

const GATEWAY_SIGN_IN: &str = "Claude gateway sign-in";
pub const GATEWAY_UNREACHABLE_ADVICE: &str = "check that you are connected to it, then try again";

/// INVARIANT: The words of Lucidos's own model route for Pi. Pi reports them inside its
/// own error text, so the classifier looks for them anywhere in it.
pub const PI_ROUTE_UNREACHABLE: &str = "Lucidos could not reach the model for this call";
pub const PI_ROUTE_TIMED_OUT: &str = "The model did not answer this call in time";

const UNREACHABLE_CODES: [&str; 9] = [
    "connection_failed",
    "stream_idle_timeout",
    "computer_slept",
    "overloaded",
    "http_connection_failed",
    "response_stream_connection_failed",
    "response_stream_disconnected",
    "server_overloaded",
    "internal_server_error",
];

const CODES_WITHOUT_A_CAUSE: [&str; 5] = [
    "server_error",
    "unknown",
    "other",
    "query",
    "response_too_many_failed_attempts",
];

/// INVARIANT: Temporary, until Claude Code reports a structured error
/// (docs/temporary-measures.md, "CC `API Error` prefix").
const CLAUDE_CODE_PREFIX: &str = "API Error";
const CLAUDE_CODE_TEXTS: [&str; 15] = [
    "Can't reach the API server",
    "Connection closed",
    "Connection dropped",
    "Connection lost",
    "Connection refused",
    "Connection to the API was lost",
    "Part of the response never arrived",
    "Request timed out",
    "Response stalled",
    "Server error mid-response",
    "Stream idle timeout",
    "The response stalled",
    "The response stopped arriving",
    "Unable to connect to API (ECONN",
    "Your computer went to sleep",
];

const CODEX_TEXTS: [&str; 6] = [
    "Connection failed: error sending request",
    "stream disconnected before completion: Transport error",
    "stream disconnected before completion: error sending request",
    "stream disconnected before completion: idle timeout waiting for",
    "stream disconnected before completion: stream closed before response.completed",
    "stream disconnected before completion: websocket closed by server",
];

/// INVARIANT: an allowlist, because the landing lane retries this class with no limit.
/// The HTTP status decides first, then the code, then the text.
pub fn model_is_unreachable(error: &str, provider_error: Option<&ProviderError>) -> bool {
    let by_text = || text_is_unreachable(error);
    if let Some(status) = provider_error.and_then(|e| e.status).filter(is_failure) {
        return status_is_unreachable(status, error);
    }
    match provider_error.map(|e| e.code.as_str()) {
        Some(code) if UNREACHABLE_CODES.contains(&code) => true,
        Some(code) if CODES_WITHOUT_A_CAUSE.contains(&code) => by_text(),
        Some(_) => false,
        None => by_text(),
    }
}

fn is_failure(status: &u16) -> bool {
    *status >= 400
}

fn status_is_unreachable(status: u16, error: &str) -> bool {
    matches!(status, 408 | 500 | 502 | 503 | 504 | 529)
        && gateway_sign_in_is_unreachable(error).unwrap_or(true)
}

/// INVARIANT: `None` means the text names no Claude gateway sign-in failure.
fn gateway_sign_in_is_unreachable(error: &str) -> Option<bool> {
    let names_the_sign_in = error.contains(GATEWAY_SIGN_IN)
        || (error.contains("Claude gateway") && error.contains(crate::providers_settings!()));
    names_the_sign_in.then(|| error.contains(GATEWAY_UNREACHABLE_ADVICE))
}

fn text_is_unreachable(error: &str) -> bool {
    let error = error.trim();
    if let Some(unreachable) = gateway_sign_in_is_unreachable(error) {
        return unreachable;
    }
    if error.contains("Couldn't load settings from Cloud gateway") {
        return error.contains("Check your") && !error.contains("certificate");
    }
    if error.contains(PI_ROUTE_UNREACHABLE) || error.contains(PI_ROUTE_TIMED_OUT) {
        return true;
    }
    if starts_with_any(error, &CODEX_TEXTS) {
        return true;
    }
    let claude_code = error
        .strip_prefix(CLAUDE_CODE_PREFIX)
        .unwrap_or(error)
        .trim_start_matches([':', ' ']);
    match leading_status(claude_code) {
        Some(status) if error.starts_with(CLAUDE_CODE_PREFIX) => {
            status_is_unreachable(status, error)
        }
        _ => starts_with_any(claude_code, &CLAUDE_CODE_TEXTS),
    }
}

fn starts_with_any(text: &str, starts: &[&str]) -> bool {
    starts.iter().any(|start| text.starts_with(start))
}

fn leading_status(text: &str) -> Option<u16> {
    text.split(|c: char| !c.is_ascii_digit())
        .next()
        .filter(|digits| digits.len() == 3)?
        .parse()
        .ok()
}

#[cfg(test)]
#[path = "model_reachability_tests.rs"]
mod tests;
