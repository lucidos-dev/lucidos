use std::path::Path;
use uuid::Uuid;

use crate::engine::event_bus::{EventBus, SystemEvent};
use crate::engine::thread_events::{CodingAgent, ReviewRange};

pub use lucidos_events::engine::review_verdict::*;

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

#[derive(Clone, Copy)]
pub struct ReviewTurn<'a> {
    pub thread_id: Uuid,
    pub request_event_id: Option<Uuid>,
    pub family: CodingAgent,
    pub model: Option<&'a str>,
    pub range: &'a ReviewRange,
}

/// Record a validated verdict before publishing prose that wakes its parent.
pub async fn finish_review(bus: &EventBus, repo: &Path, turn: ReviewTurn<'_>, raw: &str) -> String {
    let outcome =
        match expected_changed_files(repo, &turn.range.base_sha, &turn.range.head_sha).await {
            Ok(files) => verify_and_record_review(bus, turn, raw, &files)
                .await
                .unwrap_or_else(|e| {
                    crate::log_legacy!(
                        "[ReviewVerdict] Could not record verdict for {}: {e}",
                        turn.thread_id
                    );
                    VerdictOutcome::NoVerdict {
                        cause: "could not record the verdict".into(),
                        reviewer_said: None,
                    }
                }),
            Err(e) => VerdictOutcome::NoVerdict {
                cause: format!("could not list diff files: {e}"),
                reviewer_said: None,
            },
        };
    format_verdict_report(turn.family.display_name(), &outcome)
}

async fn verify_and_record_review(
    bus: &EventBus,
    turn: ReviewTurn<'_>,
    raw: &str,
    expected: &[String],
) -> Result<VerdictOutcome, Box<dyn std::error::Error + Send + Sync>> {
    let outcome = verify_review_verdict(raw, expected);
    if let VerdictOutcome::Reviewed(verdict) = &outcome {
        let parent_thread_id: Uuid = sqlx::query_scalar(
            "SELECT parent_thread_id FROM thread_summaries WHERE thread_id = $1",
        )
        .bind(turn.thread_id)
        .fetch_one(bus.pool())
        .await?;
        let request = turn.request_event_id.unwrap_or(turn.thread_id);
        let id = Uuid::new_v5(&turn.thread_id, request.as_bytes());
        bus.emit_system_once(
            id,
            SystemEvent::ReviewVerdictRecorded {
                parent_thread_id,
                review_thread_id: turn.thread_id,
                family: turn.family,
                model: turn.model.map(str::to_string),
                range: turn.range.clone(),
                verdict: verdict.clone(),
            },
        )
        .await?;
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};

    #[tokio::test]
    async fn valid_review_verdict_is_queryable_once_and_invalid_output_is_not_recorded() {
        let (pool, db) = setup_test_db().await;
        let (bus, _events) = EventBus::new(pool.clone());
        let parent = Uuid::new_v4();
        let child = Uuid::new_v4();
        sqlx::query("INSERT INTO thread_summaries (thread_id, parent_thread_id) VALUES ($1, $2)")
            .bind(child)
            .bind(parent)
            .execute(&pool)
            .await
            .unwrap();
        let range = ReviewRange {
            base_sha: "base".to_string(),
            head_sha: "head".to_string(),
            cycle: Some("anything".to_string()),
            round: Some(2),
        };
        let mut turn = ReviewTurn {
            thread_id: child,
            request_event_id: Some(Uuid::new_v4()),
            family: CodingAgent::Pi,
            model: Some("review-model"),
            range: &range,
        };
        let output = r#"{"status":"reviewed","summary":"Needs a fix","changed_files":["lib.rs"],"findings":[{"file":"lib.rs","line":4,"category":"correctness","severity":"blocking","summary":"Invalid input accepted","failure_scenario":"Empty input passes validation"}]}"#;
        for _ in 0..2 {
            let result = verify_and_record_review(&bus, turn, output, &["lib.rs".into()])
                .await
                .unwrap();
            assert!(matches!(result, VerdictOutcome::Reviewed(_)));
        }
        turn.request_event_id = Some(Uuid::new_v4());
        let invalid = verify_and_record_review(&bus, turn, output, &["different.rs".into()])
            .await
            .unwrap();
        assert!(matches!(invalid, VerdictOutcome::NoVerdict { .. }));
        let rows: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM events WHERE aggregate = 'review' AND aggregate_id = $1 AND event_type = 'ReviewVerdictRecorded'",
        )
        .bind(parent.to_string())
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 1);
        let event = SystemEvent::from_stored(rows[0].clone()).unwrap();
        assert_eq!(event.aggregate_id(), parent.to_string());
        let row = &rows[0]["data"];
        assert_eq!(row["review_thread_id"], child.to_string());
        assert_eq!(row["cycle"], "anything");
        assert_eq!(row["round"], 2);
        assert_eq!(row["head_sha"], "head");
        assert_eq!(row["family"], "pi");
        assert_eq!(row["model"], "review-model");
        assert_eq!(row["verdict"]["findings"][0]["severity"], "blocking");
        teardown_test_db(&db).await;
    }
}
