use std::sync::LazyLock;

use regex::Regex;

use lucidos_events::engine::thread_events::{tool_failure_summary, MAX_SUMMARY_CHARS};

pub fn sanitize_tool_summary(summary: &str, secrets: &[String]) -> String {
    static HTTP_ERROR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\s*(?:Error:\s*)?HTTP(?: Error| status)?[ /]*(?:[123](?:\.\d)? )?\d{3}\b")
            .expect("HTTP status prefix regex")
    });
    static BEARER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]+").expect("bearer token regex")
    });
    static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\b([\w.-]*(?:token|key|secret|password|passwd|credential|authorization|signature)[\w.-]*["']?\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s&#;,]+)"#)
            .expect("secret assignment regex")
    });
    let summary = crate::core::redact_subprocess_output(summary, secrets);
    if HTTP_ERROR.is_match(&summary) {
        return tool_failure_summary(&summary).unwrap_or_default();
    }
    let summary = BEARER.replace_all(&summary, "Bearer [REDACTED]");
    let summary = SENSITIVE.replace_all(&summary, "${1}[REDACTED]");
    let line = summary.lines().next().unwrap_or_default();
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = line.chars();
    let mut bounded: String = chars.by_ref().take(MAX_SUMMARY_CHARS).collect();
    if chars.next().is_some() {
        bounded.pop();
        bounded.push('…');
    }
    bounded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_summary_classifies_http_without_copying_any_body() {
        for body in [
            "<html>upstream response</html>",
            r#"{"error":"private response"}"#,
        ] {
            let raw = format!("HTTP Error 429: {body}");
            assert_eq!(sanitize_tool_summary(&raw, &[]), "Rate-limited (HTTP 429)");
        }
    }

    #[test]
    fn tool_summary_redacts_credentials_before_truncating() {
        let raw = "Bearer fake-token; X-API-Key: short; https://example.test/?access_token=opaque&ok=1; stored-secret";
        let summary = sanitize_tool_summary(raw, &["stored-secret".into()]);
        for forbidden in ["fake-token", "short", "opaque", "stored-secret"] {
            assert!(!summary.contains(forbidden), "{summary}");
        }
        assert!(summary.contains("&ok=1"));
        assert_eq!(
            sanitize_tool_summary(&"å".repeat(300), &[]).chars().count(),
            MAX_SUMMARY_CHARS
        );
    }
}
