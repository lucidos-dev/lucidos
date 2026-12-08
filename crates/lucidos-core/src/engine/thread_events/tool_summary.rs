use std::sync::LazyLock;

use regex::Regex;

use super::{ToolFailureKind, ToolResultOutcome};
use crate::core::shell::TaskOutcome;

const MAX_SUMMARY_CHARS: usize = 180;

pub const TOOL_EVIDENCE_GAP_INSTRUCTION: &str =
    "Before recommending, say what relevant facts the tools did not verify.";

/// INVARIANT: The header uses only the typed outcome and its already sanitized summary.
pub fn annotate_tool_result(
    outcome: ToolResultOutcome,
    summary: Option<&str>,
    text: &str,
) -> String {
    let status = match outcome {
        ToolResultOutcome::Success => return text.to_string(),
        ToolResultOutcome::Empty => "empty",
        ToolResultOutcome::Partial => "partial",
        ToolResultOutcome::Error => "error",
    };
    let mut content = format!("[tool_outcome: {status}]");
    if let Some(summary) = summary.filter(|summary| !summary.is_empty()) {
        content.push(' ');
        content.push_str(summary);
    }
    if !text.is_empty() && Some(text) != summary {
        content.push('\n');
        content.push_str(text);
    }
    content
}

pub fn http_tool_failure(code: u16) -> String {
    let reason = match code {
        401 => "Authentication failed",
        403 => "Access refused",
        404 => "Not found",
        408 | 504 => "Request timed out",
        429 => "Rate-limited",
        500..=599 => "Upstream service failed",
        _ => "Request failed",
    };
    format!("{reason} (HTTP {code})")
}

pub fn classify_command_failure(outcome: TaskOutcome) -> (ToolFailureKind, Option<String>) {
    use ToolFailureKind::{Actionable, Routine};
    match outcome {
        TaskOutcome::Signaled(_) | TaskOutcome::Exited(..=-1 | 130 | 137 | 143) => {
            (Actionable, Some("Tool interrupted".into()))
        }
        TaskOutcome::Exited(code) if code != 0 => {
            (Routine, Some(format!("Command exited with code {code}")))
        }
        TaskOutcome::Exited(_) | TaskOutcome::Unknown => (Actionable, None),
    }
}

/// INVARIANT: Never copy arbitrary tool output into an inline summary.
/// Classification may retain a status number, but never the response body.
pub fn classify_tool_failure(output: &str) -> (ToolFailureKind, Option<String>) {
    use ToolFailureKind::{Actionable, Routine};
    static HTTP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\bHTTP(?: Error| status)?[ /]*(?:[123](?:\.\d)? )?([45]\d\d)\b")
            .expect("HTTP failure regex")
    });
    static EXIT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:command )?(?:exit_code:|exit(?:ed)? (?:with )?code:?)\s*(-?[0-9]+)\b")
            .expect("exit code regex")
    });
    let mut lines = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let first = lines.next().unwrap_or_default();
    let last = lines.next_back().unwrap_or(first);
    let edges = [first, last].map(str::to_ascii_lowercase);
    let any = |test: fn(&str) -> bool| {
        edges
            .iter()
            .any(|line| test(line.strip_prefix("error: ").unwrap_or(line)))
    };
    let known = |kind, summary: &str| (kind, Some(summary.to_owned()));

    if any(|line| line.starts_with("command timed out")) {
        return known(Actionable, "Tool timed out");
    }
    if any(|line| line.starts_with("(abandoned") || line == "killed" || line == "terminated") {
        return known(Actionable, "Tool interrupted");
    }
    if any(|line| line.starts_with("folder access refused")) {
        return known(Actionable, "Folder access refused");
    }
    if let Some(code) = [first, last]
        .into_iter()
        .find_map(|line| HTTP.captures(line).and_then(|m| m[1].parse().ok()))
    {
        return (Actionable, Some(http_tool_failure(code)));
    }
    if any(|line| line.contains("deny rule")) {
        return known(Actionable, "Permission refused");
    }
    if any(|line| line.contains("question card not shown")) {
        return known(Routine, "Question not shown");
    }
    if any(|line| {
        line.contains("pretooluse")
            || line.contains("blocked by hook")
            || line.contains("cc-bash-guard")
            || line.starts_with("edit blocked: this branch has no implementation-plan marker")
            || line.starts_with("edit blocked: the implementation plan on this branch is awaiting")
            || line.starts_with("edit blocked: the plan changed after approval")
    }) {
        return known(Routine, "Blocked by hook");
    }
    if any(|line| {
        line.contains("not allowed")
            || line.contains("permission denied")
            || line.contains("permission refused")
            || line.contains("operation not permitted")
            || line.starts_with("sandbox refused a write to ")
    }) {
        return known(Actionable, "Permission refused");
    }
    if let Some(code) = [last, first].into_iter().find_map(|line| {
        EXIT.captures(line)
            .and_then(|m| m[1].parse::<i32>().ok())
            .filter(|&code| code != 0)
    }) {
        return classify_command_failure(TaskOutcome::Exited(code));
    }
    if any(|line| line.contains("timed out") || line.contains("timeout")) {
        known(Actionable, "Tool timed out")
    } else if any(|line| {
        line.contains("no such file or directory") || line.starts_with("path not found")
    }) {
        known(Routine, "Path not found")
    } else if any(|line| line.contains("modified since read")) {
        known(Routine, "File modified since read")
    } else {
        (Actionable, None)
    }
}

pub fn tool_failure_summary(output: &str) -> Option<String> {
    classify_tool_failure(output).1
}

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

    #[test]
    fn tool_summary_reads_the_shell_footer_after_output() {
        assert_eq!(
            classify_tool_failure("test_http_timeout ... FAILED\n\nCommand exited with code 1\n\n"),
            (
                ToolFailureKind::Routine,
                Some("Command exited with code 1".into())
            )
        );
        assert_eq!(
            classify_tool_failure("Exit code 143\nCommand timed out after 4m 0s"),
            (ToolFailureKind::Actionable, Some("Tool timed out".into()))
        );
    }

    #[test]
    fn tool_summary_uses_only_known_failure_signals_from_external_output() {
        assert_eq!(
            tool_failure_summary("exit_code: 1\nsecret stderr"),
            Some("Command exited with code 1".into())
        );
        assert_eq!(
            classify_tool_failure("private error output"),
            (ToolFailureKind::Actionable, None)
        );
    }

    #[test]
    fn tool_summary_classifies_known_failure_signals() {
        use ToolFailureKind::{Actionable, Routine};
        for (output, kind, summary) in [
            (
                "stdout\nCommand timed out after 240 seconds",
                Actionable,
                "Tool timed out",
            ),
            (
                "PreToolUse hook blocked Bash: private detail",
                Routine,
                "Blocked by hook",
            ),
            (
                "PreToolUse denied by a deny rule: private detail",
                Actionable,
                "Permission refused",
            ),
            (
                "Question card not shown: private detail",
                Routine,
                "Question not shown",
            ),
            (
                "Edit blocked: this branch has no implementation-plan marker yet. Before editing source, see private detail",
                Routine,
                "Blocked by hook",
            ),
            (
                "Folder access refused: private path\n\nCommand exited with code 1",
                Actionable,
                "Folder access refused",
            ),
            (
                "ENOENT: no such file or directory, private path",
                Routine,
                "Path not found",
            ),
            (
                "File modified since read: private path",
                Routine,
                "File modified since read",
            ),
            (
                "HTTP Error 429: permission denied in private body\n\nexit_code: 22",
                Actionable,
                "Rate-limited (HTTP 429)",
            ),
            (
                "output\nCommand exited with code 137",
                Actionable,
                "Tool interrupted",
            ),
            (
                "(abandoned: the turn ended before the tool finished)",
                Actionable,
                "Tool interrupted",
            ),
        ] {
            assert_eq!(classify_tool_failure(output), (kind, Some(summary.into())));
        }
    }
}
