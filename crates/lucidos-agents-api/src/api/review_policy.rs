//! Deterministic diff risk-tier classification and Round 2+ reassessment
//! for review sub-threads (ADR 0854).

use std::path::Path;

use tokio::process::Command;

use crate::core::store::review::CycleReviewOutcome;
use crate::runtime::agent_runtime::CodingAgent;
use crate::runtime::review_roster::ReviewTier;

/// Per-file line churn parsed from `git diff --no-renames --numstat`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffFileStat {
    pub path: String,
    pub added: usize,
    pub deleted: usize,
}

impl DiffFileStat {
    pub fn changed_lines(&self) -> usize {
        self.added.saturating_add(self.deleted)
    }
}

/// Parsed verdict summary from a prior review sub-thread in the current cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PriorReviewVerdict {
    pub coding_agent: CodingAgent,
    pub review_head_sha: Option<String>,
    pub no_verdict: bool,
    pub correctness_findings: usize,
    pub compliance_findings: usize,
    pub cleanup_findings: usize,
}

impl PriorReviewVerdict {
    pub fn total_findings(&self) -> usize {
        self.correctness_findings + self.compliance_findings + self.cleanup_findings
    }

    fn severity_key(&self) -> (usize, usize, usize) {
        (
            self.correctness_findings,
            self.compliance_findings,
            self.cleanup_findings,
        )
    }
}

/// Engine decision for a `scope=delta` (Round 2+) review spawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DeltaDecision {
    /// Review was already clean and the delta is strictly mechanical.
    Skip { reason: String },
    /// Spawn delta reviewers at `tier`, optionally preferring `preferred_family`.
    Run {
        tier: ReviewTier,
        preferred_family: Option<CodingAgent>,
        reason: String,
    },
}

/// Returns true only when `base_sha...head_sha` has zero non-whitespace token
/// changes. Fails closed (`false`) on any git error so substantive code edits
/// can never be misclassified as formatting-only.
pub(crate) async fn is_whitespace_only_diff(
    repo_root: &Path,
    base_sha: &str,
    head_sha: &str,
) -> bool {
    let range = format!("{base_sha}...{head_sha}");
    Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args([
            "diff",
            "--ignore-all-space",
            "--ignore-blank-lines",
            "--quiet",
            &range,
            "--",
        ])
        .status()
        .await
        .is_ok_and(|status| status.success())
}

/// Collect `--numstat` entries for `base_sha...head_sha` in `repo_root`.
pub(crate) async fn collect_diff_stats(
    repo_root: &Path,
    base_sha: &str,
    head_sha: &str,
) -> Result<Vec<DiffFileStat>, String> {
    let range = format!("{base_sha}...{head_sha}");
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-renames",
            "--numstat",
            &range,
            "--",
        ])
        .output()
        .await
        .map_err(|e| format!("failed to run git diff --numstat: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git diff --numstat failed: {}", stderr.trim()));
    }
    Ok(parse_numstat(&String::from_utf8_lossy(&out.stdout)))
}

/// Parse `git diff --no-renames --numstat` output into per-file stats.
pub(crate) fn parse_numstat(stdout: &str) -> Vec<DiffFileStat> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let added_raw = parts.next()?;
            let deleted_raw = parts.next()?;
            let path = parts.next()?.trim();
            if path.is_empty() {
                return None;
            }
            let added = added_raw.trim().parse::<usize>().unwrap_or(0);
            let deleted = deleted_raw.trim().parse::<usize>().unwrap_or(0);
            Some(DiffFileStat {
                path: path.to_string(),
                added,
                deleted,
            })
        })
        .collect()
}

fn is_doc_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".txt")
}

fn is_plan_or_adr(path: &str) -> bool {
    path.starts_with("docs/plans/") || path.starts_with("docs/adr/")
}

fn is_css_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".css") || lower.ends_with(".scss")
}

fn is_test_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with("_test.rs")
        || lower.ends_with("_tests.rs")
        || lower.ends_with(".test.ts")
        || lower.ends_with(".test.tsx")
        || lower.ends_with(".spec.ts")
        || lower.ends_with(".spec.tsx")
        || lower.ends_with("_test.sh")
        || lower.contains("/tests/")
        || lower.contains("/__tests__/")
        || lower.contains("/e2e/")
        || lower.starts_with("tests/")
        || lower.starts_with("e2e/")
}

fn is_migration_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.starts_with("migrations/") || lower.contains("/migrations/") || lower.ends_with(".sql")
}

fn is_security_or_gate_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    const TOKENS: &[&str] = &[
        "sandbox",
        "permission",
        "secret",
        "auth",
        "crypto",
        "pairing",
        "trust",
        "pi_gate",
        "cc_bash_guard",
        "cc_plan_gate",
        "/command_guard",
        "command-guard",
        "app_reach_policy",
        "loopback_ca",
        "seatbelt",
        "landlock",
        "security",
    ];
    TOKENS.iter().any(|tok| lower.contains(tok))
}

fn is_core_concurrency_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    const TOKENS: &[&str] = &[
        "recovery",
        "lifecycle",
        "event_bus",
        "event_wait",
        "thread_queue",
        "build_slot",
        "git_ops",
    ];
    TOKENS.iter().any(|tok| lower.contains(tok))
}

fn is_high_risk_code_file(path: &str) -> bool {
    if is_migration_file(path) {
        return true;
    }
    if is_doc_file(path) || is_test_file(path) {
        return false;
    }
    is_security_or_gate_file(path) || is_core_concurrency_file(path)
}

fn is_rust_file(path: &str) -> bool {
    path.ends_with(".rs") || path.ends_with("Cargo.toml") || path.ends_with("Cargo.lock")
}

fn is_frontend_ts_file(path: &str) -> bool {
    path.ends_with(".ts") || path.ends_with(".tsx")
}

/// Deterministic engine floor for Round 1 (`scope=full`) panel sizing.
pub(crate) fn classify_diff_tier(stats: &[DiffFileStat]) -> (ReviewTier, String) {
    if stats.is_empty() {
        return (ReviewTier::Light, "empty diff".to_string());
    }

    if stats.iter().all(|s| is_doc_file(&s.path)) {
        return (ReviewTier::Light, "docs-only diff".to_string());
    }
    if stats.iter().all(|s| is_css_file(&s.path)) {
        return (ReviewTier::Light, "CSS-only diff".to_string());
    }
    if stats.iter().all(|s| is_test_file(&s.path)) {
        return (ReviewTier::Light, "test-only diff".to_string());
    }

    if stats.iter().any(|s| is_migration_file(&s.path)) {
        return (
            ReviewTier::Deep,
            "migration or SQL schema change".to_string(),
        );
    }
    if stats.iter().any(|s| {
        !is_doc_file(&s.path) && !is_test_file(&s.path) && is_security_or_gate_file(&s.path)
    }) {
        return (
            ReviewTier::Deep,
            "security, sandbox, or gate change".to_string(),
        );
    }
    if stats.iter().any(|s| {
        !is_doc_file(&s.path) && !is_test_file(&s.path) && is_core_concurrency_file(&s.path)
    }) {
        return (
            ReviewTier::Deep,
            "core concurrency, recovery, or lifecycle change".to_string(),
        );
    }

    let has_plan_or_adr = stats.iter().any(|s| is_plan_or_adr(&s.path));
    let has_non_doc = stats.iter().any(|s| !is_doc_file(&s.path));
    if has_plan_or_adr && has_non_doc {
        return (
            ReviewTier::Deep,
            "plan- or ADR-backed implementation".to_string(),
        );
    }

    let file_count = stats.len();
    let changed_lines: usize = stats.iter().map(DiffFileStat::changed_lines).sum();
    if file_count >= 12 || changed_lines >= 400 {
        return (
            ReviewTier::Deep,
            format!("large diff ({file_count} files, {changed_lines} lines)"),
        );
    }

    let has_rust = stats.iter().any(|s| is_rust_file(&s.path));
    let has_frontend_ts = stats.iter().any(|s| is_frontend_ts_file(&s.path));
    if has_rust && has_frontend_ts && file_count >= 6 {
        return (
            ReviewTier::Deep,
            format!("cross-layer Rust and frontend diff ({file_count} files)"),
        );
    }

    if file_count <= 2 && changed_lines <= 40 {
        return (
            ReviewTier::Light,
            format!("small localized edit ({file_count} files, {changed_lines} lines)"),
        );
    }

    (
        ReviewTier::Standard,
        format!("standard code diff ({file_count} files, {changed_lines} lines)"),
    )
}

/// Parse persisted review sub-thread outcomes from the current cycle.
pub(crate) fn parse_cycle_outcomes(rows: &[CycleReviewOutcome]) -> Vec<PriorReviewVerdict> {
    let mut verdicts = Vec::new();
    for row in rows {
        let Some(agent) = row
            .coding_agent
            .as_deref()
            .and_then(|s| s.parse::<CodingAgent>().ok())
        else {
            continue;
        };

        let Some(text) = row.response_text.as_deref() else {
            if matches!(
                row.status.as_str(),
                "failed" | "aborted" | "error" | "stopped"
            ) {
                verdicts.push(PriorReviewVerdict {
                    coding_agent: agent,
                    review_head_sha: row.review_head_sha.clone(),
                    no_verdict: true,
                    correctness_findings: 0,
                    compliance_findings: 0,
                    cleanup_findings: 0,
                });
            }
            continue;
        };

        if text.contains("review unavailable on this host") {
            continue;
        }

        if text.contains("review: NO VERDICT") {
            verdicts.push(PriorReviewVerdict {
                coding_agent: agent,
                review_head_sha: row.review_head_sha.clone(),
                no_verdict: true,
                correctness_findings: 0,
                compliance_findings: 0,
                cleanup_findings: 0,
            });
            continue;
        }

        let mut correctness = 0usize;
        let mut compliance = 0usize;
        let mut cleanup = 0usize;
        for line in text.lines() {
            if !line.starts_with("- ") {
                continue;
            }
            if line.contains(" [correctness] ") {
                correctness += 1;
            } else if line.contains(" [compliance] ") {
                compliance += 1;
            } else if line.contains(" [cleanup] ") {
                cleanup += 1;
            }
        }
        verdicts.push(PriorReviewVerdict {
            coding_agent: agent,
            review_head_sha: row.review_head_sha.clone(),
            no_verdict: false,
            correctness_findings: correctness,
            compliance_findings: compliance,
            cleanup_findings: cleanup,
        });
    }
    verdicts
}

/// Choose the cross-family reviewer that surfaced the hardest Round 1 findings.
fn hardest_finding_family(
    prior: &[PriorReviewVerdict],
    parent_agent: Option<CodingAgent>,
) -> Option<CodingAgent> {
    let best_cross = prior
        .iter()
        .filter(|p| p.total_findings() > 0 && Some(p.coding_agent) != parent_agent)
        .max_by_key(|p| p.severity_key());
    if let Some(best) = best_cross {
        return Some(best.coding_agent);
    }
    prior
        .iter()
        .filter(|p| p.total_findings() > 0)
        .max_by_key(|p| p.severity_key())
        .map(|p| p.coding_agent)
}

/// Reassess Round 2+ (`scope=delta`) depth from prior review verdicts and
/// fix-delta diff facts (ADR 0854).
pub(crate) fn reassess_delta_round(
    base_sha: &str,
    delta_stats: Option<&[DiffFileStat]>,
    whitespace_only: bool,
    prior: &[PriorReviewVerdict],
    parent_agent: Option<CodingAgent>,
    explicit_override: bool,
) -> DeltaDecision {
    let preferred_family = hardest_finding_family(prior, parent_agent);
    let Some(delta_stats) = delta_stats else {
        return DeltaDecision::Run {
            tier: ReviewTier::Standard,
            preferred_family,
            reason: "delta diff stats unavailable; escalating to standard".to_string(),
        };
    };

    let delta_files = delta_stats.len();
    let delta_lines: usize = delta_stats.iter().map(DiffFileStat::changed_lines).sum();
    let delta_has_high_risk = delta_stats.iter().any(|s| is_high_risk_code_file(&s.path));

    let prior_covers_base_cleanly = !prior.is_empty()
        && prior
            .iter()
            .all(|p| !p.no_verdict && p.total_findings() == 0)
        && prior
            .iter()
            .any(|p| p.review_head_sha.as_deref() == Some(base_sha));

    if !explicit_override && prior_covers_base_cleanly {
        if delta_stats.is_empty() {
            return DeltaDecision::Skip {
                reason: "prior review clean on base and fix delta is empty".to_string(),
            };
        }
        if whitespace_only {
            return DeltaDecision::Skip {
                reason: format!(
                    "prior review clean on base and delta is whitespace-only \
                     ({delta_files} files, {delta_lines} lines)"
                ),
            };
        }
        let all_mechanical_kinds = delta_stats
            .iter()
            .all(|s| is_doc_file(&s.path) || is_css_file(&s.path) || is_test_file(&s.path));
        if !delta_has_high_risk && all_mechanical_kinds && delta_lines <= 60 {
            return DeltaDecision::Skip {
                reason: format!(
                    "prior review clean on base and delta is a small mechanical edit \
                     ({delta_files} files, {delta_lines} lines)"
                ),
            };
        }
    }

    if (delta_has_high_risk && delta_lines >= 200) || delta_lines >= 400 {
        return DeltaDecision::Run {
            tier: ReviewTier::Deep,
            preferred_family,
            reason: format!(
                "large or high-risk fix delta ({delta_files} files, {delta_lines} lines)"
            ),
        };
    }

    if prior.iter().any(|p| p.no_verdict) {
        return DeltaDecision::Run {
            tier: ReviewTier::Standard,
            preferred_family,
            reason: "prior review round had NO VERDICT".to_string(),
        };
    }

    let total_correctness: usize = prior.iter().map(|p| p.correctness_findings).sum();
    let max_single_correctness = prior
        .iter()
        .map(|p| p.correctness_findings)
        .max()
        .unwrap_or(0);
    if total_correctness >= 3 || max_single_correctness >= 2 {
        return DeltaDecision::Run {
            tier: ReviewTier::Standard,
            preferred_family,
            reason: format!("dense prior correctness findings ({total_correctness} total)"),
        };
    }

    if delta_lines >= 150 || delta_files >= 6 {
        return DeltaDecision::Run {
            tier: ReviewTier::Standard,
            preferred_family,
            reason: format!("heavy fix-delta rework ({delta_files} files, {delta_lines} lines)"),
        };
    }

    if delta_has_high_risk {
        return DeltaDecision::Run {
            tier: ReviewTier::Standard,
            preferred_family,
            reason: "fix delta touches security, migration, or concurrency code".to_string(),
        };
    }

    DeltaDecision::Run {
        tier: ReviewTier::Light,
        preferred_family,
        reason: format!("clean small fix delta ({delta_files} files, {delta_lines} lines)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(path: &str, added: usize, deleted: usize) -> DiffFileStat {
        DiffFileStat {
            path: path.to_string(),
            added,
            deleted,
        }
    }

    #[test]
    fn parse_numstat_handles_normal_and_binary_lines() {
        let parsed = parse_numstat("12\t4\tcrates/foo/src/lib.rs\n-\t-\tassets/logo.png\n");
        assert_eq!(
            parsed,
            vec![
                stat("crates/foo/src/lib.rs", 12, 4),
                stat("assets/logo.png", 0, 0),
            ]
        );
    }

    #[test]
    fn classify_diff_tier_keeps_docs_css_tests_and_tiny_edits_light() {
        assert_eq!(
            classify_diff_tier(&[stat("docs/adr/0854-test.md", 120, 0)]).0,
            ReviewTier::Light
        );
        assert_eq!(
            classify_diff_tier(&[stat("crates/lucidos-app/src/styles/app.css", 90, 20)]).0,
            ReviewTier::Light
        );
        assert_eq!(
            classify_diff_tier(&[stat(
                "crates/lucidos-engine/src/engine/event_wait/background_task_tests.rs",
                80,
                5
            )])
            .0,
            ReviewTier::Light
        );
        assert_eq!(
            classify_diff_tier(&[stat("crates/lucidos-app/src/utils/format.ts", 10, 5)]).0,
            ReviewTier::Light
        );
    }

    #[test]
    fn classify_diff_tier_routes_normal_code_to_standard() {
        let stats = vec![
            stat("crates/lucidos-app/src/components/Chat.tsx", 60, 20),
            stat("crates/lucidos-app/src/store/chat.ts", 40, 10),
            stat("crates/lucidos-app/src/utils/format.ts", 15, 5),
        ];
        assert_eq!(classify_diff_tier(&stats).0, ReviewTier::Standard);
    }

    #[test]
    fn classify_diff_tier_routes_high_risk_large_and_planned_work_to_deep() {
        // Migration
        assert_eq!(
            classify_diff_tier(&[stat("migrations/0099_add_col.sql", 3, 0)]).0,
            ReviewTier::Deep
        );
        // Security / gate
        assert_eq!(
            classify_diff_tier(&[stat("crates/lucidos-cli/src/pi_gate.rs", 5, 2)]).0,
            ReviewTier::Deep
        );
        // Core concurrency / event_wait
        assert_eq!(
            classify_diff_tier(&[stat(
                "crates/lucidos-engine/src/engine/event_wait/background_task.rs",
                12,
                3
            )])
            .0,
            ReviewTier::Deep
        );
        // Plan/ADR + code
        assert_eq!(
            classify_diff_tier(&[
                stat("docs/plans/2026-12-03-feature.md", 40, 0),
                stat("crates/lucidos-app/src/store/chat.ts", 15, 5),
            ])
            .0,
            ReviewTier::Deep
        );
        // Large line count
        assert_eq!(
            classify_diff_tier(&[stat("crates/lucidos-app/src/store/chat.ts", 350, 100)]).0,
            ReviewTier::Deep
        );
    }

    #[test]
    fn parse_cycle_outcomes_counts_findings_and_detects_no_verdict_and_failed_status() {
        let rows = vec![
            CycleReviewOutcome {
                coding_agent: Some("codex".to_string()),
                status: "idle".to_string(),
                review_head_sha: Some("aaa111".to_string()),
                response_text: Some(
                    "Codex review: verdict returned (2 changed files, 2 findings)\n\
                     Summary: found issues.\n\
                     - a.rs:10 [correctness] race condition\n\
                     - b.rs:20 [cleanup] unused helper\n"
                        .to_string(),
                ),
            },
            CycleReviewOutcome {
                coding_agent: Some("pi".to_string()),
                status: "idle".to_string(),
                review_head_sha: Some("aaa111".to_string()),
                response_text: Some(
                    "Pi review: NO VERDICT (verdict did not match required JSON schema)\n"
                        .to_string(),
                ),
            },
            CycleReviewOutcome {
                coding_agent: Some("claude-code".to_string()),
                status: "failed".to_string(),
                review_head_sha: Some("aaa111".to_string()),
                response_text: None,
            },
        ];
        let parsed = parse_cycle_outcomes(&rows);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].coding_agent, CodingAgent::Codex);
        assert_eq!(parsed[0].review_head_sha.as_deref(), Some("aaa111"));
        assert!(!parsed[0].no_verdict);
        assert_eq!(parsed[0].correctness_findings, 1);
        assert_eq!(parsed[0].cleanup_findings, 1);
        assert_eq!(parsed[1].coding_agent, CodingAgent::Pi);
        assert!(parsed[1].no_verdict);
        assert_eq!(parsed[2].coding_agent, CodingAgent::ClaudeCode);
        assert!(parsed[2].no_verdict);
    }

    #[test]
    fn reassess_delta_stays_light_and_prefers_hardest_round1_family() {
        let prior = vec![
            PriorReviewVerdict {
                coding_agent: CodingAgent::Codex,
                review_head_sha: Some("base1".to_string()),
                no_verdict: false,
                correctness_findings: 0,
                compliance_findings: 0,
                cleanup_findings: 1,
            },
            PriorReviewVerdict {
                coding_agent: CodingAgent::Pi,
                review_head_sha: Some("base1".to_string()),
                no_verdict: false,
                correctness_findings: 1,
                compliance_findings: 0,
                cleanup_findings: 0,
            },
        ];
        let delta = vec![stat("crates/lucidos-app/src/store/chat.ts", 12, 4)];
        let decision = reassess_delta_round(
            "base1",
            Some(&delta),
            false,
            &prior,
            Some(CodingAgent::ClaudeCode),
            false,
        );
        assert!(matches!(
            decision,
            DeltaDecision::Run {
                tier: ReviewTier::Light,
                preferred_family: Some(CodingAgent::Pi),
                ..
            }
        ));
    }

    #[test]
    fn reassess_delta_escalates_on_dense_findings_rework_no_verdict_or_missing_diff() {
        let small_delta = vec![stat("crates/lucidos-app/src/store/chat.ts", 10, 4)];

        // Dense correctness findings -> Standard
        let dense = vec![PriorReviewVerdict {
            coding_agent: CodingAgent::Codex,
            review_head_sha: Some("base1".to_string()),
            no_verdict: false,
            correctness_findings: 2,
            compliance_findings: 0,
            cleanup_findings: 0,
        }];
        assert!(matches!(
            reassess_delta_round(
                "base1",
                Some(&small_delta),
                false,
                &dense,
                Some(CodingAgent::ClaudeCode),
                false
            ),
            DeltaDecision::Run {
                tier: ReviewTier::Standard,
                ..
            }
        ));

        // Prior NO VERDICT -> Standard
        let missing = vec![PriorReviewVerdict {
            coding_agent: CodingAgent::Pi,
            review_head_sha: Some("base1".to_string()),
            no_verdict: true,
            correctness_findings: 0,
            compliance_findings: 0,
            cleanup_findings: 0,
        }];
        assert!(matches!(
            reassess_delta_round(
                "base1",
                Some(&small_delta),
                false,
                &missing,
                Some(CodingAgent::ClaudeCode),
                false
            ),
            DeltaDecision::Run {
                tier: ReviewTier::Standard,
                ..
            }
        ));

        // Unmeasured delta (git diff failure) never skips and escalates to Standard.
        let clean = vec![PriorReviewVerdict {
            coding_agent: CodingAgent::Codex,
            review_head_sha: Some("base1".to_string()),
            no_verdict: false,
            correctness_findings: 0,
            compliance_findings: 0,
            cleanup_findings: 0,
        }];
        assert!(matches!(
            reassess_delta_round(
                "base1",
                None,
                false,
                &clean,
                Some(CodingAgent::ClaudeCode),
                false
            ),
            DeltaDecision::Run {
                tier: ReviewTier::Standard,
                ..
            }
        ));

        // Heavy rework -> Standard
        let heavy_delta = vec![stat("crates/lucidos-app/src/store/chat.ts", 140, 40)];
        let single_finding = vec![PriorReviewVerdict {
            coding_agent: CodingAgent::Codex,
            review_head_sha: Some("base1".to_string()),
            no_verdict: false,
            correctness_findings: 1,
            compliance_findings: 0,
            cleanup_findings: 0,
        }];
        assert!(matches!(
            reassess_delta_round(
                "base1",
                Some(&heavy_delta),
                false,
                &single_finding,
                Some(CodingAgent::ClaudeCode),
                false
            ),
            DeltaDecision::Run {
                tier: ReviewTier::Standard,
                ..
            }
        ));
    }

    #[test]
    fn reassess_delta_skips_only_when_clean_base_matched_and_strictly_mechanical() {
        let clean = vec![PriorReviewVerdict {
            coding_agent: CodingAgent::Codex,
            review_head_sha: Some("base1".to_string()),
            no_verdict: false,
            correctness_findings: 0,
            compliance_findings: 0,
            cleanup_findings: 0,
        }];

        // Doc/test mechanical edit on reviewed base -> Skip.
        let doc_delta = vec![stat("docs/readme.md", 4, 4)];
        assert!(matches!(
            reassess_delta_round(
                "base1",
                Some(&doc_delta),
                false,
                &clean,
                Some(CodingAgent::ClaudeCode),
                false
            ),
            DeltaDecision::Skip { .. }
        ));

        // Whitespace-only formatting edit on reviewed base -> Skip.
        let fmt_delta = vec![stat("crates/lucidos-app/src/store/chat.ts", 4, 4)];
        assert!(matches!(
            reassess_delta_round(
                "base1",
                Some(&fmt_delta),
                true,
                &clean,
                Some(CodingAgent::ClaudeCode),
                false
            ),
            DeltaDecision::Skip { .. }
        ));

        // 1-line substantive production code edit is NEVER skipped.
        let prod_one_liner = vec![stat("crates/lucidos-core/src/lib.rs", 1, 1)];
        assert!(matches!(
            reassess_delta_round(
                "base1",
                Some(&prod_one_liner),
                false,
                &clean,
                Some(CodingAgent::ClaudeCode),
                false
            ),
            DeltaDecision::Run {
                tier: ReviewTier::Light,
                ..
            }
        ));

        // Clean prior verdict on a DIFFERENT base SHA does NOT authorize skipping.
        assert!(matches!(
            reassess_delta_round(
                "other_base",
                Some(&doc_delta),
                false,
                &clean,
                Some(CodingAgent::ClaudeCode),
                false
            ),
            DeltaDecision::Run {
                tier: ReviewTier::Light,
                ..
            }
        ));

        // Explicit override (--tier / --families) prevents skipping.
        assert!(matches!(
            reassess_delta_round(
                "base1",
                Some(&doc_delta),
                false,
                &clean,
                Some(CodingAgent::ClaudeCode),
                true
            ),
            DeltaDecision::Run {
                tier: ReviewTier::Light,
                ..
            }
        ));
    }
}
