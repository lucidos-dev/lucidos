//! Positive proof-of-read verifier for *review sub-threads* (ADR 0681).
//!
//! A review sub-thread's verdict counts only when its final answer carries a
//! structured JSON object with `status == "reviewed"` and a `changed_files` set
//! matching `git -c core.quotePath=false diff --no-renames --name-only <base>...<head> --`.
//! Invalid model output records `NoVerdict` with the concrete rejection cause.
//! An engine refusal before review can start records `Unavailable`.

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

/// Canonical JSON schema shared by every review sub-thread across all harnesses.
pub const REVIEW_FINDINGS_SCHEMA_JSON: &str = r#"{"type":"object","additionalProperties":false,"properties":{"status":{"type":"string","enum":["reviewed","unable"]},"summary":{"type":"string"},"changed_files":{"type":"array","items":{"type":"string"}},"findings":{"type":"array","items":{"type":"object","additionalProperties":false,"properties":{"file":{"type":"string"},"line":{"type":"integer"},"summary":{"type":"string"},"failure_scenario":{"type":"string"},"category":{"type":"string","enum":["correctness","compliance","cleanup"]}},"required":["file","line","summary","failure_scenario","category"]}}},"required":["status","summary","changed_files","findings"]}"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewStatus {
    Reviewed,
    Unable,
}

impl<'de> Deserialize<'de> for ReviewStatus {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "reviewed" => Ok(Self::Reviewed),
            "unable" => Ok(Self::Unable),
            _ => Err(serde::de::Error::unknown_variant(
                raw.as_str(),
                &["reviewed", "unable"],
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewFindingCategory {
    Correctness,
    Compliance,
    Cleanup,
}

impl<'de> Deserialize<'de> for ReviewFindingCategory {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "correctness" => Ok(Self::Correctness),
            "compliance" => Ok(Self::Compliance),
            "cleanup" => Ok(Self::Cleanup),
            _ => Err(serde::de::Error::unknown_variant(
                raw.as_str(),
                &["correctness", "compliance", "cleanup"],
            )),
        }
    }
}

impl ReviewFindingCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Correctness => "correctness",
            Self::Compliance => "compliance",
            Self::Cleanup => "cleanup",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewFinding {
    pub file: String,
    pub line: i64,
    pub summary: String,
    pub failure_scenario: String,
    pub category: ReviewFindingCategory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewVerdict {
    pub status: ReviewStatus,
    pub summary: String,
    pub changed_files: Vec<String>,
    pub findings: Vec<ReviewFinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum VerdictOutcome {
    Reviewed(ReviewVerdict),
    Unavailable(ReviewVerdict),
    NoVerdict {
        cause: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reviewer_said: Option<String>,
    },
}

fn normalize_path(path: &str) -> &str {
    path.trim_start_matches("./")
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_said(text: &str) -> Option<String> {
    let flat = one_line(text);
    if flat.is_empty() {
        return None;
    }
    let end = flat.floor_char_boundary(flat.len().min(240));
    Some(flat[..end].to_string())
}

/// Repairs unescaped double quotes inside inline backtick code spans
/// within JSON string literals (for example `` `"foo"` `` in a summary).
/// Called only as a fallback after strict JSON parsing fails.
fn repair_backtick_quotes(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    let mut in_string = false;
    let mut escaped = false;
    let mut in_backtick = false;
    let chars: Vec<(usize, char)> = input.char_indices().collect();

    for (pos, &(byte_idx, ch)) in chars.iter().enumerate() {
        if !in_string {
            if ch == '"' {
                in_string = true;
                in_backtick = false;
            }
            out.push(ch);
            continue;
        }
        if escaped {
            escaped = false;
            out.push(ch);
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                out.push(ch);
            }
            '`' => {
                in_backtick = !in_backtick;
                out.push(ch);
            }
            '\n' => {
                in_backtick = false;
                out.push(ch);
            }
            '"' => {
                if in_backtick {
                    let rest = &input[byte_idx + ch.len_utf8()..];
                    let next_non_ws = rest.chars().find(|c| !c.is_whitespace());
                    let looks_like_closing =
                        matches!(next_non_ws, None | Some(',' | ':' | '}' | ']'));
                    let has_closing_backtick = chars[pos + 1..]
                        .iter()
                        .take_while(|(_, c)| *c != '\n')
                        .any(|(_, c)| *c == '`');
                    if !looks_like_closing && has_closing_backtick {
                        out.push('\\');
                        out.push('"');
                        continue;
                    }
                }
                in_string = false;
                in_backtick = false;
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn parse_verdict_exact(slice: &str) -> Option<ReviewVerdict> {
    if let Ok(verdict) = serde_json::from_str::<ReviewVerdict>(slice) {
        return Some(verdict);
    }
    if slice.contains('`') {
        let repaired = repair_backtick_quotes(slice);
        if repaired != slice {
            return serde_json::from_str::<ReviewVerdict>(&repaired).ok();
        }
    }
    None
}

fn parse_verdict_prefix(slice: &str) -> Option<ReviewVerdict> {
    let parse_first = |s: &str| {
        serde_json::Deserializer::from_str(s)
            .into_iter::<ReviewVerdict>()
            .next()
            .and_then(Result::ok)
    };
    if let Some(verdict) = parse_first(slice) {
        return Some(verdict);
    }
    if slice.contains('`') {
        let repaired = repair_backtick_quotes(slice);
        if repaired != slice {
            return parse_first(&repaired);
        }
    }
    None
}

fn scan_last_verdict(slice: &str) -> Option<ReviewVerdict> {
    if let Some(verdict) = parse_verdict_exact(slice) {
        return Some(verdict);
    }
    for (idx, ch) in slice.char_indices().rev() {
        if ch == '{' {
            if let Some(verdict) = parse_verdict_prefix(&slice[idx..]) {
                return Some(verdict);
            }
        }
    }
    None
}

/// Extracts the last JSON object candidate from `raw_output`, supporting raw JSON,
/// a fenced ` ```json ... ``` ` block, or a JSON object surrounded by prose.
fn extract_verdict_json(raw_output: &str) -> Option<ReviewVerdict> {
    let trimmed = raw_output.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(verdict) = parse_verdict_exact(trimmed) {
        return Some(verdict);
    }

    // Try fenced code blocks from last to first (reviewers often put prose first,
    // then the final JSON verdict block at the end).
    let mut blocks = Vec::new();
    let mut rest = trimmed;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let body_start = after.find('\n').map(|i| i + 1).unwrap_or(after.len());
        let body = &after[body_start..];
        if let Some(end) = body.find("```") {
            blocks.push(body[..end].trim());
            rest = &body[end + 3..];
        } else {
            break;
        }
    }
    for block in blocks.into_iter().rev() {
        if let Some(verdict) = scan_last_verdict(block) {
            return Some(verdict);
        }
    }

    // Fallback: scan for the last `{ ... }` slice that parses as a ReviewVerdict.
    scan_last_verdict(trimmed)
}

/// Verifies that `raw_output` proves a full read of `expected_files` (ADR 0681).
pub fn verify_review_verdict(raw_output: &str, expected_files: &[String]) -> VerdictOutcome {
    let Some(verdict) = extract_verdict_json(raw_output) else {
        return VerdictOutcome::NoVerdict {
            cause: "no structured verdict".to_string(),
            reviewer_said: truncate_said(raw_output),
        };
    };

    if verdict.status != ReviewStatus::Reviewed {
        return VerdictOutcome::NoVerdict {
            cause: "the reviewer said it could not review".to_string(),
            reviewer_said: truncate_said(&verdict.summary),
        };
    }

    let want: BTreeSet<&str> = expected_files
        .iter()
        .map(|s| normalize_path(s.as_str()))
        .filter(|s| !s.is_empty())
        .collect();
    let got: BTreeSet<&str> = verdict
        .changed_files
        .iter()
        .map(|s| normalize_path(s.as_str()))
        .filter(|s| !s.is_empty())
        .collect();

    let mut mismatches = Vec::new();
    for missing in want.difference(&got) {
        mismatches.push(format!("missing {missing}"));
    }
    for unexpected in got.difference(&want) {
        mismatches.push(format!("unexpected {unexpected}"));
    }

    if !mismatches.is_empty() {
        let preview = mismatches
            .into_iter()
            .take(4)
            .collect::<Vec<_>>()
            .join(", ");
        return VerdictOutcome::NoVerdict {
            cause: format!("its changed files do not match the diff: {preview}"),
            reviewer_said: truncate_said(&verdict.summary),
        };
    }

    VerdictOutcome::Reviewed(verdict)
}

/// Lists changed paths in `base_sha...head_sha` with ADR 0681 flags.
/// Runs via [`crate::core::git::git_cmd`] for `GIT_TIMEOUT` and the macOS shim bypass.
pub async fn expected_changed_files(
    repo_dir: &Path,
    base_sha: &str,
    head_sha: &str,
) -> Result<Vec<String>, Box<dyn std::error::Error + Send + Sync>> {
    let range = format!("{base_sha}...{head_sha}");
    let output = crate::core::git::git_cmd(
        &["diff", "--no-renames", "--name-only", &range, "--"],
        repo_dir,
    )
    .await
    .map_err(|e| format!("git diff {range} failed: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git diff {range} failed: {}", stderr.trim()).into());
    }
    let stdout = String::from_utf8(output.stdout)?;
    Ok(stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

/// Formats the verdict outcome into concise prose for the parent
/// thread callback, never emitting a raw JSON array.
pub fn format_verdict_report(family_label: &str, outcome: &VerdictOutcome) -> String {
    match outcome {
        VerdictOutcome::Reviewed(verdict) => {
            let mut lines = Vec::new();
            lines.push(format!(
                "{family_label} review: verdict returned ({} changed files, {} findings)",
                verdict.changed_files.len(),
                verdict.findings.len()
            ));
            let summary = one_line(&verdict.summary);
            if !summary.is_empty() {
                lines.push(format!("Summary: {summary}"));
            }
            if verdict.findings.is_empty() {
                lines.push("No findings.".to_string());
            } else {
                for f in &verdict.findings {
                    lines.push(format!(
                        "- {}:{} [{}] {}: {}",
                        f.file,
                        f.line,
                        f.category.as_str(),
                        one_line(&f.summary),
                        one_line(&f.failure_scenario)
                    ));
                }
            }
            lines.join("\n")
        }
        VerdictOutcome::Unavailable(verdict) => {
            format!(
                "{family_label} review unavailable on this host. {}",
                one_line(&verdict.summary)
            )
        }
        VerdictOutcome::NoVerdict {
            cause,
            reviewer_said,
        } => {
            let said = reviewer_said.as_deref().unwrap_or("nothing");
            format!("{family_label} review: NO VERDICT ({cause}, reviewer said \"{said}\")")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn expected(files: &[&str]) -> Vec<String> {
        files.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn valid_verdict_with_findings_passes_proof_of_read() {
        let raw = r#"{
            "status": "reviewed",
            "summary": "Found one null-handling bug.",
            "changed_files": ["./src/a.rs", "src/b.rs"],
            "findings": [{
                "file": "src/a.rs",
                "line": 42,
                "summary": "Unchecked unwrap on header",
                "failure_scenario": "Missing header panics worker",
                "category": "correctness"
            }]
        }"#;
        let outcome = verify_review_verdict(raw, &expected(&["src/a.rs", "src/b.rs"]));
        match outcome {
            VerdictOutcome::Reviewed(v) => {
                assert_eq!(v.findings.len(), 1);
                assert_eq!(v.findings[0].category, ReviewFindingCategory::Correctness);
            }
            other => panic!("expected Reviewed, got {other:?}"),
        }
    }

    #[test]
    fn fenced_json_after_prose_is_extracted_and_verified() {
        let raw = "Checked all hunks.\n\n```json\n{\"status\":\"reviewed\",\"summary\":\"Clean diff.\",\"changed_files\":[\"a.rs\"],\"findings\":[]}\n```\n";
        let outcome = verify_review_verdict(raw, &expected(&["a.rs"]));
        assert!(matches!(outcome, VerdictOutcome::Reviewed(_)));
    }

    #[test]
    fn unable_status_is_rejected_as_no_verdict() {
        let raw = r#"{"status":"unable","summary":"Could not read diff","changed_files":[],"findings":[]}"#;
        let outcome = verify_review_verdict(raw, &expected(&["a.rs"]));
        match outcome {
            VerdictOutcome::NoVerdict {
                cause,
                reviewer_said,
            } => {
                assert!(cause.contains("could not review"), "{cause}");
                assert_eq!(reviewer_said.as_deref(), Some("Could not read diff"));
            }
            other => panic!("expected NoVerdict, got {other:?}"),
        }
    }

    #[test]
    fn missing_or_unexpected_changed_files_fails_proof_of_read() {
        let raw = r#"{"status":"reviewed","summary":"Looks fine","changed_files":["a.rs","extra.rs"],"findings":[]}"#;
        let outcome = verify_review_verdict(raw, &expected(&["a.rs", "b.rs"]));
        match outcome {
            VerdictOutcome::NoVerdict { cause, .. } => {
                assert!(cause.contains("missing b.rs"), "{cause}");
                assert!(cause.contains("unexpected extra.rs"), "{cause}");
            }
            other => panic!("expected NoVerdict, got {other:?}"),
        }
    }

    #[test]
    fn malformed_or_empty_output_returns_no_verdict() {
        let empty = verify_review_verdict("   ", &expected(&["a.rs"]));
        assert!(matches!(
            empty,
            VerdictOutcome::NoVerdict {
                ref cause,
                reviewer_said: None
            } if cause == "no structured verdict"
        ));

        let prose = verify_review_verdict("LGTM, no bugs found!", &expected(&["a.rs"]));
        assert!(matches!(
            prose,
            VerdictOutcome::NoVerdict {
                ref cause,
                reviewer_said: Some(ref said)
            } if cause == "no structured verdict" && said == "LGTM, no bugs found!"
        ));
    }

    #[tokio::test]
    async fn expected_changed_files_handles_non_ascii_and_renames() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);

        std::fs::write(dir.join("old.txt"), "hello world\nline 2\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);
        let base = String::from_utf8(
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();

        // Rename + add a non-ASCII filename.
        git(&["mv", "old.txt", "new.txt"]);
        std::fs::write(dir.join("café.txt"), "non-ascii\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "head"]);
        let head = String::from_utf8(
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();

        let files = expected_changed_files(dir, &base, &head).await.unwrap();
        let set: BTreeSet<&str> = files.iter().map(String::as_str).collect();
        // With --no-renames, a rename appears as both old.txt and new.txt;
        // with core.quotePath=false, café.txt is unquoted UTF-8.
        assert_eq!(set, BTreeSet::from(["café.txt", "new.txt", "old.txt"]));
    }

    #[test]
    fn format_verdict_report_produces_readable_prose_never_raw_array() {
        let reviewed = VerdictOutcome::Reviewed(ReviewVerdict {
            status: ReviewStatus::Reviewed,
            summary: "All good.".to_string(),
            changed_files: vec!["a.rs".to_string()],
            findings: vec![],
        });
        let report = format_verdict_report("Pi", &reviewed);
        assert!(report.contains("Pi review: verdict returned"));
        assert!(report.contains("No findings."));
        assert!(!report.contains("[]"));
    }

    #[test]
    fn json_surrounded_by_prose_and_case_variants_still_parse_strictly() {
        let raw = "Done reviewing.\n\n{\"status\":\" Reviewed \",\"summary\":\"Found one issue.\",\"changed_files\":[\"a.rs\"],\"findings\":[{\"file\":\"a.rs\",\"line\":9,\"summary\":\"Bad check\",\"failure_scenario\":\"Skips validation\",\"category\":\"Correctness\"}]}\n\nAll done!";
        let outcome = verify_review_verdict(raw, &expected(&["a.rs"]));
        match outcome {
            VerdictOutcome::Reviewed(v) => {
                assert_eq!(v.findings.len(), 1);
                assert_eq!(v.findings[0].category, ReviewFindingCategory::Correctness);
            }
            other => panic!("expected Reviewed, got {other:?}"),
        }

        // Unknown statuses and missing finding fields still fail closed.
        let bad_status =
            r#"{"status":"approved","summary":"ok","changed_files":["a.rs"],"findings":[]}"#;
        assert!(matches!(
            verify_review_verdict(bad_status, &expected(&["a.rs"])),
            VerdictOutcome::NoVerdict { .. }
        ));
        let missing_field = r#"{"status":"reviewed","summary":"ok","changed_files":["a.rs"],"findings":[{"file":"a.rs","line":1,"summary":"bug","category":"correctness"}]}"#;
        assert!(matches!(
            verify_review_verdict(missing_field, &expected(&["a.rs"])),
            VerdictOutcome::NoVerdict { .. }
        ));
    }

    #[test]
    fn unescaped_quotes_inside_backtick_code_spans_are_repaired_without_relaxing_schema() {
        let raw = r#"{"status":"reviewed","summary":"Check `run("x")` handling.","changed_files":["a.rs"],"findings":[{"file":"a.rs","line":12,"summary":"Call `cmd("foo")` lacks guard","failure_scenario":"Passing `env="1"` fails","category":"correctness"}]}"#;
        let outcome = verify_review_verdict(raw, &expected(&["a.rs"]));
        match outcome {
            VerdictOutcome::Reviewed(v) => {
                assert_eq!(v.findings.len(), 1);
                assert!(v.findings[0].summary.contains(r#"cmd("foo")"#));
                assert!(v.findings[0].failure_scenario.contains(r#"env="1""#));
            }
            other => panic!("expected Reviewed after backtick quote repair, got {other:?}"),
        }
    }

    #[test]
    fn later_corrected_verdict_wins_over_earlier_draft_object() {
        let raw = concat!(
            r#"{"status":"reviewed","summary":"Initial clean draft.","changed_files":["a.rs"],"findings":[]}"#,
            "\nWait, I found a bug on re-reading:\n",
            r#"{"status":"reviewed","summary":"Corrected verdict.","changed_files":["a.rs"],"findings":[{"file":"a.rs","line":7,"summary":"Null check missing","failure_scenario":"Empty input panics","category":"correctness"}]}"#,
        );
        let outcome = verify_review_verdict(raw, &expected(&["a.rs"]));
        match outcome {
            VerdictOutcome::Reviewed(v) => {
                assert_eq!(v.summary, "Corrected verdict.");
                assert_eq!(v.findings.len(), 1);
            }
            other => panic!("expected corrected Reviewed verdict, got {other:?}"),
        }
    }
}
