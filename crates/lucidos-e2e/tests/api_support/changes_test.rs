use crate::support::{
    as_stamped_device, base_url, commit_on_new_branch, db_url, git, git_in, http_client,
    insert_session_started, local_process_client, seed_cc_thread_summary, temp_workspace,
    user_client, workspace_path, E2E_DEVICE_ID,
};
use serde_json::json;
use uuid::Uuid;

#[allow(clippy::too_many_arguments)]
async fn seed_change_for_test(
    client: &reqwest::Client,
    change_id: Uuid,
    thread_id: Uuid,
    branch_name: &str,
    repo_root: &str,
    description: &str,
    files: &[&str],
    requires_restart: bool,
    hardened: bool,
) {
    let url = format!("{}/api/v1/internal/seed-change-for-test", base_url());
    let resp = client
        .post(&url)
        .json(&json!({
            "change_id": change_id.to_string(),
            "thread_id": thread_id.to_string(),
            "branch_name": branch_name,
            "repo_root": repo_root,
            "description": description,
            "files": files,
            "requires_restart": requires_restart,
            "hardened": hardened,
        }))
        .send()
        .await
        .expect("seed-change-for-test request failed");
    assert!(
        resp.status().is_success(),
        "seed-change-for-test returned {}: {}",
        resp.status(),
        resp.text().await.unwrap_or_default()
    );
}

async fn certify_branch(pool: &sqlx::PgPool, owner: Uuid, repo_root: &str, branch: &str) -> String {
    insert_session_started(pool, owner, branch).await;
    let head = crate::support::seed_review(
        std::path::Path::new(repo_root),
        owner,
        "main",
        branch,
        "harden",
    )
    .await;
    let response = local_process_client()
        .post(format!("{}/api/v1/internal/mark-hardened", base_url()))
        .json(&json!({ "repo_root": repo_root, "branch_name": branch, "head_sha": head }))
        .send()
        .await
        .expect("mark-hardened POST failed");
    assert!(
        response.status().is_success(),
        "mark-hardened returned {}",
        response.status()
    );
    head
}

#[tokio::test]
async fn apply_unhardened_change_emits_missing_hardening_detected() {
    let client = user_client().await;
    let ws = workspace_path();
    let repo_root = ws.to_str().unwrap();

    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");

    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let branch = format!("e2e-test/missing-harden-{}", suffix);
    let thread_id = Uuid::new_v4();
    let change_id = Uuid::new_v4();

    seed_cc_thread_summary(&pool, thread_id, "idle").await;

    seed_change_for_test(
        &client,
        change_id,
        thread_id,
        &branch,
        repo_root,
        "E2E test missing hardening",
        &["e2e-missing-harden.txt"],
        false,
        false,
    )
    .await;

    let url = format!("{}/api/v1/changes/{}/apply", base_url(), change_id);
    let resp = client
        .post(&url)
        .send()
        .await
        .expect("Apply request failed");
    let status = resp.status().as_u16();
    let body: serde_json::Value = resp.json().await.expect("Invalid JSON from apply");

    assert_eq!(
        status, 400,
        "Apply against nonexistent branch should fail (400), got {}: {:?}",
        status, body
    );
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|s| s.contains("worktree")),
        "Error should mention worktree creation: {:?}",
        body
    );

    let rows: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT event_type, payload FROM events
         WHERE aggregate_id = $1::text
           AND event_type IN ('ChangeApplyRequested', 'MissingHardeningDetected', 'ChangeApplyFailed')
         ORDER BY sequence",
    )
    .bind(thread_id)
    .fetch_all(&pool)
    .await
    .expect("failed to query events");

    assert_eq!(
        rows.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(),
        [
            "ChangeApplyRequested",
            "MissingHardeningDetected",
            "ChangeApplyFailed"
        ],
    );
    let requested = &rows[0].1;
    assert_eq!(requested["change_id"], change_id.to_string());
    assert_eq!(requested["branch_name"], branch);
    assert_eq!(requested["repo_root"], repo_root);

    let _ = sqlx::query("DELETE FROM events WHERE aggregate_id = $1::text")
        .bind(thread_id)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM changes WHERE id = $1")
        .bind(change_id)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .execute(&pool)
        .await;

    pool.close().await;
}

#[tokio::test]
async fn apply_unplanned_change_is_blocked() {
    let client = user_client().await;
    let ws = workspace_path();
    let repo_root = ws.to_str().unwrap();

    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");

    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let branch = format!("e2e-test/unplanned-{}", suffix);
    let thread_id = Uuid::new_v4();
    let change_id = Uuid::new_v4();

    seed_cc_thread_summary(&pool, thread_id, "idle").await;

    let seed_url = format!("{}/api/v1/internal/seed-change-for-test", base_url());
    let seed = client
        .post(&seed_url)
        .json(&json!({
            "change_id": change_id.to_string(),
            "thread_id": thread_id.to_string(),
            "branch_name": branch,
            "repo_root": repo_root,
            "description": "E2E unplanned change",
            "files": ["e2e-unplanned.txt"],
            "requires_restart": false,
            "hardened": true,
            "planned": false,
        }))
        .send()
        .await
        .expect("seed request failed");
    assert!(seed.status().is_success(), "seed failed: {}", seed.status());

    let url = format!("{}/api/v1/changes/{}/apply", base_url(), change_id);
    let resp = client
        .post(&url)
        .send()
        .await
        .expect("Apply request failed");
    let status = resp.status().as_u16();
    let body: serde_json::Value = resp.json().await.expect("Invalid JSON from apply");

    assert_eq!(
        status, 400,
        "Apply of an unplanned change must be refused (400), got {}: {:?}",
        status, body
    );
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|s| s.contains("implementation-plan marker")),
        "Error must name the missing plan marker: {:?}",
        body
    );

    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE aggregate_id = $1::text AND event_type = 'ChangeApplyFailed'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .expect("count query failed");
    assert_eq!(n, 1, "a refused apply announces itself once, found {n}");

    let _ = sqlx::query("DELETE FROM events WHERE aggregate_id = $1::text")
        .bind(thread_id)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM changes WHERE id = $1")
        .bind(change_id)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .execute(&pool)
        .await;
    pool.close().await;
}

#[tokio::test]
async fn apply_now_announces_a_refused_apply_once() {
    let _tree = crate::support::workspace_tree_lock().write().await;
    let client = user_client().await;
    let ws = workspace_path();
    let repo_root = ws.to_str().unwrap();

    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");

    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let branch = format!("e2e-test/apply-now-once-{}", suffix);
    let thread_id = Uuid::new_v4();
    let change_id = Uuid::new_v4();

    seed_cc_thread_summary(&pool, thread_id, "idle").await;

    let seed_url = format!("{}/api/v1/internal/seed-change-for-test", base_url());
    let seed = client
        .post(&seed_url)
        .json(&json!({
            "change_id": change_id.to_string(),
            "thread_id": thread_id.to_string(),
            "branch_name": branch,
            "repo_root": repo_root,
            "description": "E2E apply-now single announcement",
            "files": ["e2e-apply-now-once.txt"],
            "requires_restart": false,
            "hardened": true,
            "planned": false,
        }))
        .send()
        .await
        .expect("seed request failed");
    assert!(seed.status().is_success(), "seed failed: {}", seed.status());

    let url = format!(
        "{}/api/v1/claude-code/apply-now?thread_id={}",
        base_url(),
        thread_id
    );
    let resp = client.post(&url).send().await.expect("apply-now failed");
    assert!(
        resp.status().is_success(),
        "apply-now returned {}: {}",
        resp.status(),
        resp.text().await.unwrap_or_default()
    );

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let ended: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM events WHERE aggregate_id = $1::text AND event_type = 'ApplyNowEnded'",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .expect("ApplyNowEnded count query failed");
        if ended > 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for ApplyNowEnded for {thread_id}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE aggregate_id = $1::text AND event_type = 'ChangeApplyFailed'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .expect("count query failed");
    assert_eq!(
        n, 1,
        "Apply Now must announce a refused apply once, found {n} ChangeApplyFailed events"
    );

    let _ = sqlx::query("DELETE FROM events WHERE aggregate_id = $1::text")
        .bind(thread_id)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM changes WHERE id = $1")
        .bind(change_id)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .execute(&pool)
        .await;
    pool.close().await;
}

#[tokio::test]
async fn plan_marker_proposed_then_approved_round_trip() {
    let client = local_process_client();
    let ws = workspace_path();
    let repo_root = ws.to_str().unwrap();

    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let branch = format!("e2e-test/plan-approve-{}", suffix);

    let state_url = format!("{}/api/v1/internal/planned-state", base_url());
    let read_state = |branch: String| {
        let client = client.clone();
        let state_url = state_url.clone();
        let repo_root = repo_root.to_string();
        async move {
            let resp = client
                .get(&state_url)
                .query(&[
                    ("repo_root", repo_root.as_str()),
                    ("branch_name", branch.as_str()),
                ])
                .send()
                .await
                .expect("planned-state GET failed");
            let body: serde_json::Value = resp.json().await.expect("planned-state non-JSON");
            body["state"].as_str().unwrap_or_default().to_string()
        }
    };

    assert_eq!(read_state(branch.clone()).await, "MISSING");

    let mark = client
        .post(format!("{}/api/v1/internal/mark-planned", base_url()))
        .json(&json!({
            "repo_root": repo_root,
            "branch_name": branch,
            "head_sha": "deadbeef",
            "state": "proposed",
            "plan_path": "docs/plans/2026-06-19-e2e.md",
        }))
        .send()
        .await
        .expect("mark-planned POST failed");
    assert_eq!(mark.status(), 204, "mark-planned must return 204");
    assert_eq!(read_state(branch.clone()).await, "PROPOSED");

    let approve = client
        .post(format!("{}/api/v1/internal/approve-plan", base_url()))
        .json(&json!({ "repo_root": repo_root, "branch_name": branch }))
        .send()
        .await
        .expect("approve-plan POST failed");
    assert!(approve.status().is_success());
    let approve_body: serde_json::Value = approve.json().await.expect("approve-plan non-JSON");
    assert_eq!(approve_body["approved"], json!(true));
    assert_eq!(
        approve_body["plan_path"],
        json!("docs/plans/2026-06-19-e2e.md")
    );
    assert_eq!(read_state(branch.clone()).await, "SATISFIED");

    let reapprove = client
        .post(format!("{}/api/v1/internal/approve-plan", base_url()))
        .json(&json!({ "repo_root": repo_root, "branch_name": branch }))
        .send()
        .await
        .expect("approve-plan POST failed");
    let reapprove_body: serde_json::Value = reapprove.json().await.expect("non-JSON");
    assert_eq!(reapprove_body["approved"], json!(false));

    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");
    let canonical = std::fs::canonicalize(repo_root)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| repo_root.to_string());
    let _ = sqlx::query("DELETE FROM planned_branches WHERE repo_root = $1 AND branch_name = $2")
        .bind(&canonical)
        .bind(&branch)
        .execute(&pool)
        .await;
    pool.close().await;
}

#[tokio::test]
async fn bounded_security_fix_satisfies_the_gate_and_refuses_an_unenforceable_bound() {
    let client = local_process_client();
    let ws = workspace_path();
    let repo_root = ws.to_str().unwrap();

    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let branch = format!("e2e-test/bounded-security-{}", suffix);
    let mark_url = format!("{}/api/v1/internal/mark-planned", base_url());
    let state_url = format!("{}/api/v1/internal/planned-state", base_url());

    let read_state = |branch: String| {
        let client = client.clone();
        let state_url = state_url.clone();
        let repo_root = repo_root.to_string();
        async move {
            let resp = client
                .get(&state_url)
                .query(&[
                    ("repo_root", repo_root.as_str()),
                    ("branch_name", branch.as_str()),
                ])
                .send()
                .await
                .expect("planned-state GET failed");
            let body: serde_json::Value = resp.json().await.expect("planned-state non-JSON");
            (
                body["state"].as_str().unwrap_or_default().to_string(),
                body["kind"].as_str().unwrap_or_default().to_string(),
            )
        }
    };

    let no_bound = client
        .post(&mark_url)
        .json(&json!({
            "repo_root": repo_root,
            "branch_name": branch,
            "head_sha": "deadbeef",
            "state": "bounded_security_fix",
            "reason": "no files named",
        }))
        .send()
        .await
        .expect("mark-planned POST failed");
    assert_eq!(
        no_bound.status(),
        400,
        "an unenforceable bound is the caller's mistake, not an engine fault",
    );
    let body = no_bound.text().await.unwrap_or_default();
    assert!(
        body.contains("--files"),
        "the 400 body must tell the agent how to fix the call: {body}",
    );
    assert_eq!(read_state(branch.clone()).await.0, "MISSING");

    let marked = client
        .post(&mark_url)
        .json(&json!({
            "repo_root": repo_root,
            "branch_name": branch,
            "head_sha": "deadbeef",
            "state": "bounded_security_fix",
            "reason": "unscoped proxy key; covered by proxy_tests::refuses_foreign_host",
            "files": ["crates/lucidos-api-proxy/src/api/proxy.rs"],
        }))
        .send()
        .await
        .expect("mark-planned POST failed");
    assert_eq!(marked.status(), 204, "mark-planned must return 204");
    assert_eq!(
        read_state(branch.clone()).await,
        ("SATISFIED".to_string(), "bounded_security_fix".to_string()),
        "the lane satisfies the gate, and reports its own kind so a reviewer \
         can tell it from an approved plan",
    );

    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");
    let canonical = std::fs::canonicalize(repo_root)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| repo_root.to_string());
    let _ = sqlx::query("DELETE FROM planned_branches WHERE repo_root = $1 AND branch_name = $2")
        .bind(&canonical)
        .bind(&branch)
        .execute(&pool)
        .await;
    pool.close().await;
}

#[tokio::test]
async fn a_plain_loopback_caller_cannot_write_a_marker() {
    let device_only = user_client().await;
    let local = local_process_client();
    let ws = workspace_path();
    let repo_root = ws.to_str().unwrap();
    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let branch = format!("e2e-test/marker-guard-{}", suffix);

    let writes = [
        (
            "mark-hardened",
            json!({ "repo_root": repo_root, "branch_name": branch, "head_sha": "deadbeef" }),
        ),
        (
            "mark-planned",
            json!({
                "repo_root": repo_root,
                "branch_name": branch,
                "head_sha": "deadbeef",
                "state": "acknowledged_simple",
                "reason": "forged from the loopback port",
            }),
        ),
        (
            "approve-plan",
            json!({ "repo_root": repo_root, "branch_name": branch }),
        ),
    ];
    for (route, body) in &writes {
        let url = format!("{}/api/v1/internal/{}", base_url(), route);
        let plain = device_only
            .post(&url)
            .json(body)
            .send()
            .await
            .unwrap_or_else(|e| panic!("{route} POST failed: {e}"));
        assert_eq!(
            plain.status(),
            403,
            "{route} must refuse a device-only caller"
        );
        let proxied = local
            .post(&url)
            .header("x-forwarded-prefix", "/e2e-test/")
            .json(body)
            .send()
            .await
            .unwrap_or_else(|e| panic!("{route} POST failed: {e}"));
        assert_eq!(
            proxied.status(),
            403,
            "{route} must refuse a request that came through the gateway proxy"
        );
    }

    assert_eq!(
        marker_state(&local, "planned-state", repo_root, &branch).await,
        "MISSING"
    );
    assert_eq!(
        marker_state(&local, "hardened-state", repo_root, &branch).await,
        "MISSING"
    );
}

#[tokio::test]
async fn sequential_apply_two_changes_succeeds() {
    let client = user_client().await;
    let ws = workspace_path();
    let repo_root = ws.to_str().unwrap();

    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");

    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let branch1 = format!("e2e-test/change1-{}", suffix);
    let branch2 = format!("e2e-test/change2-{}", suffix);
    let file1 = format!("e2e-test1-{}.txt", suffix);
    let file2 = format!("e2e-test2-{}.txt", suffix);
    let wt_tmp = tempfile::tempdir().unwrap();
    let wt_dir = wt_tmp.path();

    git(&[
        "worktree",
        "add",
        wt_dir.to_str().unwrap(),
        "-b",
        &branch1,
        "main",
    ]);
    std::fs::write(wt_dir.join(&file1), "change 1").unwrap();
    git_in(wt_dir, &["add", &file1]);
    git_in(wt_dir, &["commit", "-m", "e2e test change 1"]);

    git_in(wt_dir, &["checkout", "-b", &branch2]);
    std::fs::write(wt_dir.join(&file2), "change 2").unwrap();
    git_in(wt_dir, &["add", &file2]);
    git_in(wt_dir, &["commit", "-m", "e2e test change 2"]);

    let _ = std::process::Command::new("git")
        .args(["worktree", "remove", "--force", wt_dir.to_str().unwrap()])
        .current_dir(&ws)
        .output();

    let change1_id = Uuid::new_v4();
    let change2_id = Uuid::new_v4();
    let thread1_id = Uuid::new_v4();
    let thread2_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread1_id, "idle").await;
    seed_cc_thread_summary(&pool, thread2_id, "idle").await;

    seed_change_for_test(
        &client,
        change1_id,
        thread1_id,
        &branch1,
        repo_root,
        "E2E test change 1",
        &[&file1],
        false,
        true,
    )
    .await;
    seed_change_for_test(
        &client,
        change2_id,
        thread2_id,
        &branch2,
        repo_root,
        "E2E test change 2",
        &[&file2],
        false,
        true,
    )
    .await;

    let _tree = crate::support::workspace_tree_lock().write().await;
    certify_branch(&pool, thread1_id, repo_root, &branch1).await;
    certify_branch(&pool, thread2_id, repo_root, &branch2).await;

    let url1 = format!("{}/api/v1/changes/{}/apply", base_url(), change1_id);
    let resp1 = as_stamped_device(client.post(&url1), E2E_DEVICE_ID)
        .send()
        .await
        .expect("Apply change 1 request failed");
    let status1 = resp1.status().as_u16();
    let body1: serde_json::Value = resp1.json().await.expect("Invalid JSON from apply 1");

    assert_eq!(
        status1, 200,
        "First apply should succeed (200), got {}: {:?}",
        status1, body1
    );
    assert!(
        body1.get("error").is_none(),
        "First apply should not have error: {:?}",
        body1
    );
    assert_eq!(
        body1["status"], "applied",
        "first apply should report status=applied: {:?}",
        body1
    );
    assert_eq!(
        body1["change_id"],
        change1_id.to_string(),
        "change_id should echo back: {:?}",
        body1
    );
    assert!(
        body1["applied_commit"]
            .as_str()
            .is_some_and(|s| s.len() == 40),
        "applied_commit must be a 40-char SHA: {:?}",
        body1
    );
    assert!(
        body1["previous_commit"]
            .as_str()
            .is_some_and(|s| s.len() == 40),
        "previous_commit must be a 40-char SHA: {:?}",
        body1
    );
    assert!(
        body1["commits_applied"].as_u64().is_some_and(|n| n >= 1),
        "commits_applied should be >= 1: {:?}",
        body1
    );
    assert_eq!(
        body1["files_changed"], 1,
        "files_changed should be 1: {:?}",
        body1
    );

    let url2 = format!("{}/api/v1/changes/{}/apply", base_url(), change2_id);
    let resp2 = as_stamped_device(client.post(&url2), E2E_DEVICE_ID)
        .send()
        .await
        .expect("Apply change 2 request failed");
    let status2 = resp2.status().as_u16();
    let body2: serde_json::Value = resp2.json().await.expect("Invalid JSON from apply 2");

    assert_eq!(
        status2, 200,
        "Second apply should succeed (200), got {}: {:?}",
        status2, body2
    );
    assert!(
        body2.get("error").is_none(),
        "Second apply should not have error (was: 'uncommitted changes'): {:?}",
        body2
    );
    assert_eq!(
        body2["status"], "applied",
        "second apply should report status=applied: {:?}",
        body2
    );
    assert!(
        body2["applied_commit"]
            .as_str()
            .is_some_and(|s| s.len() == 40),
        "second apply must surface applied_commit: {:?}",
        body2
    );

    let resp_repeat = as_stamped_device(client.post(&url1), E2E_DEVICE_ID)
        .send()
        .await
        .expect("Re-apply change 1 request failed");
    assert_eq!(resp_repeat.status().as_u16(), 200);
    let body_repeat: serde_json::Value = resp_repeat
        .json()
        .await
        .expect("Invalid JSON from re-apply");
    assert_eq!(
        body_repeat["status"], "noop",
        "re-apply must explicitly report noop: {:?}",
        body_repeat
    );
    assert!(
        body_repeat["applied_commit"].as_str().is_some(),
        "re-apply must echo the original applied_commit so callers can still reference it: {:?}",
        body_repeat
    );

    let status_out = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&ws)
        .output()
        .unwrap();
    let status_text = String::from_utf8_lossy(&status_out.stdout);
    let dirty: Vec<&str> = status_text
        .lines()
        .filter(|l| !l.starts_with("??"))
        .collect();
    assert!(
        dirty.is_empty(),
        "Working tree should be clean after both applies, got: {:?}",
        dirty
    );

    assert!(ws.join(&file1).exists(), "file from change 1 should exist");
    assert!(ws.join(&file2).exists(), "file from change 2 should exist");

    std::fs::remove_file(ws.join(&file1)).unwrap();
    std::fs::remove_file(ws.join(&file2)).unwrap();
    git(&["add", &file1, &file2]);
    git(&[
        "commit",
        "-m",
        &format!("chore: clean up e2e test files ({})", suffix),
    ]);

    let _ = std::process::Command::new("git")
        .args(["branch", "-D", &branch1])
        .current_dir(&ws)
        .output();
    let _ = std::process::Command::new("git")
        .args(["branch", "-D", &branch2])
        .current_dir(&ws)
        .output();

    if let Err(e) = sqlx::query("DELETE FROM changes WHERE id = ANY($1)")
        .bind(&[change1_id, change2_id][..])
        .execute(&pool)
        .await
    {
        eprintln!("Failed to clean up changes: {}", e);
    }
    if let Err(e) = sqlx::query("DELETE FROM thread_summaries WHERE thread_id = ANY($1)")
        .bind(&[thread1_id, thread2_id][..])
        .execute(&pool)
        .await
    {
        eprintln!("Failed to clean up thread_summaries: {}", e);
    }

    pool.close().await;
}

async fn marker_state(
    client: &reqwest::Client,
    route: &str,
    repo_root: &str,
    branch: &str,
) -> String {
    let resp = client
        .get(format!("{}/api/v1/internal/{}", base_url(), route))
        .query(&[("repo_root", repo_root), ("branch_name", branch)])
        .send()
        .await
        .unwrap_or_else(|e| panic!("{route} GET failed: {e}"));
    let body: serde_json::Value = resp.json().await.expect("marker state non-JSON");
    body["state"].as_str().unwrap_or_default().to_string()
}

async fn apply_ok(client: &reqwest::Client, change_id: Uuid) -> serde_json::Value {
    let resp = as_stamped_device(
        client.post(format!("{}/api/v1/changes/{}/apply", base_url(), change_id)),
        E2E_DEVICE_ID,
    )
    .send()
    .await
    .expect("apply request failed");
    let status = resp.status().as_u16();
    let body: serde_json::Value = resp.json().await.expect("apply non-JSON");
    assert_eq!(
        status, 200,
        "apply of {change_id} returned {status}: {body:?}"
    );
    assert_eq!(body["status"], "applied", "apply of {change_id}: {body:?}");
    body
}

#[tokio::test]
async fn a_parents_commits_after_an_apply_come_back_as_a_new_change() {
    let client = user_client().await;
    let ws = workspace_path();
    let repo_root = ws.to_str().unwrap();
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");

    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let branch = format!("e2e-test/parent-{}", suffix);
    let file1 = format!("e2e-parent-first-{}.txt", suffix);
    let file2 = format!("e2e-parent-second-{}.txt", suffix);
    let wt_tmp = tempfile::tempdir().unwrap();
    let wt_dir = wt_tmp.path();
    let wt = wt_dir.to_str().unwrap();

    let _tree = crate::support::workspace_tree_lock().write().await;

    git(&["worktree", "add", wt, "-b", &branch, "main"]);
    std::fs::write(wt_dir.join(&file1), "first round").unwrap();
    git_in(wt_dir, &["add", &file1]);
    git_in(wt_dir, &["commit", "-m", "e2e parent: first round"]);

    let parent = Uuid::new_v4();
    seed_cc_thread_summary(&pool, parent, "idle").await;
    sqlx::query("UPDATE thread_summaries SET active_children_count = 1 WHERE thread_id = $1")
        .bind(parent)
        .execute(&pool)
        .await
        .expect("give the parent a running child");

    let first = Uuid::new_v4();
    seed_change_for_test(
        &client,
        first,
        parent,
        &branch,
        repo_root,
        "E2E parent first round",
        &[&file1],
        false,
        true,
    )
    .await;
    let head = certify_branch(&pool, parent, repo_root, &branch).await;
    assert_eq!(
        marker_state(&client, "planned-state", repo_root, &branch).await,
        "SATISFIED"
    );
    assert_ne!(
        marker_state(&client, "hardened-state", repo_root, &branch).await,
        "MISSING"
    );
    let hardened: serde_json::Value = client
        .get(format!("{}/api/v1/internal/hardened-state", base_url()))
        .query(&[("repo_root", repo_root), ("branch_name", branch.as_str())])
        .send()
        .await
        .expect("hardened-state GET failed")
        .json()
        .await
        .expect("hardened-state non-JSON");
    assert_eq!(hardened["head_sha"].as_str(), Some(head.as_str()));

    apply_ok(&client, first).await;

    assert_eq!(
        marker_state(&client, "planned-state", repo_root, &branch).await,
        "MISSING",
        "an apply must clear the branch's plan marker"
    );
    assert_eq!(
        marker_state(&client, "hardened-state", repo_root, &branch).await,
        "MISSING",
        "an apply must clear the branch's harden marker"
    );

    std::fs::write(wt_dir.join(&file2), "second round").unwrap();
    git_in(wt_dir, &["add", &file2]);
    git_in(wt_dir, &["commit", "-m", "e2e parent: second round"]);

    let second = Uuid::new_v4();
    seed_change_for_test(
        &client,
        second,
        parent,
        &branch,
        repo_root,
        "E2E parent second round",
        &[&file2],
        false,
        true,
    )
    .await;

    certify_branch(&pool, parent, repo_root, &branch).await;
    let body2 = apply_ok(&client, second).await;
    assert_eq!(body2["files_changed"], 1, "second apply: {body2:?}");
    let range = format!(
        "{}..{}",
        body2["previous_commit"].as_str().expect("previous_commit"),
        body2["applied_commit"].as_str().expect("applied_commit"),
    );
    let landed = String::from_utf8(git(&["log", "--format=%s", &range]).stdout).unwrap();
    assert!(
        landed.contains("e2e parent: second round"),
        "the second apply lands the new commit: {landed}"
    );
    assert!(
        !landed.contains("e2e parent: first round"),
        "the second apply must not re-land the applied commit: {landed}"
    );
    assert!(ws.join(&file1).exists() && ws.join(&file2).exists());

    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, status FROM changes WHERE id = ANY($1) ORDER BY created_at")
            .bind(&[first, second][..])
            .fetch_all(&pool)
            .await
            .expect("read the change rows");
    assert_eq!(
        rows,
        vec![
            (first, "applied".to_string()),
            (second, "applied".to_string())
        ],
        "two changes, each applied on its own"
    );

    std::fs::remove_file(ws.join(&file1)).unwrap();
    std::fs::remove_file(ws.join(&file2)).unwrap();
    git(&["add", &file1, &file2]);
    git(&[
        "commit",
        "-m",
        &format!("chore: clean up e2e parent files ({})", suffix),
    ]);
    let _ = std::process::Command::new("git")
        .args(["worktree", "remove", "--force", wt])
        .current_dir(&ws)
        .output();
    let _ = std::process::Command::new("git")
        .args(["branch", "-D", &branch])
        .current_dir(&ws)
        .output();
    let _ = sqlx::query("DELETE FROM changes WHERE id = ANY($1)")
        .bind(&[first, second][..])
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM thread_summaries WHERE thread_id = $1")
        .bind(parent)
        .execute(&pool)
        .await;
    for table in ["planned_branches", "hardened_branches"] {
        let _ = sqlx::query(&format!("DELETE FROM {table} WHERE branch_name = $1"))
            .bind(&branch)
            .execute(&pool)
            .await;
    }
    pool.close().await;
}

#[tokio::test]
async fn archive_with_pending_change_is_rejected_409() {
    let client = user_client().await;
    let ws = workspace_path();
    let repo_root = ws.to_str().unwrap();

    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");

    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let branch = format!("e2e-test/archive-pending-{}", suffix);
    let thread_id = Uuid::new_v4();
    let change_id = Uuid::new_v4();

    seed_cc_thread_summary(&pool, thread_id, "waiting").await;

    seed_change_for_test(
        &client,
        change_id,
        thread_id,
        &branch,
        repo_root,
        "E2E test archive-with-pending",
        &["e2e-archive-pending.txt"],
        false,
        true,
    )
    .await;

    let url = format!("{}/api/v1/threads/archive", base_url());
    let body = json!({ "thread_id": thread_id.to_string() });
    let resp = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .expect("archive request failed");
    assert_eq!(
        resp.status().as_u16(),
        409,
        "archive must reject when there is a pending change"
    );
    let body: serde_json::Value = resp.json().await.expect("response body");
    assert_eq!(
        body["reason"], "parent_has_pending_changes",
        "rejection reason must be parent_has_pending_changes: {body:?}"
    );

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let archived: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE thread_id = $1 AND event_type = 'ThreadArchived'",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .unwrap_or(99);
    assert_eq!(
        archived, 0,
        "ThreadArchived must NOT fire when archive is rejected"
    );

    let status: Option<String> = sqlx::query_scalar("SELECT status FROM changes WHERE id = $1")
        .bind(change_id)
        .fetch_optional(&pool)
        .await
        .expect("changes lookup");
    assert_eq!(
        status.as_deref(),
        Some("pending"),
        "pending change row must remain pending after the rejected archive"
    );

    let _ = sqlx::query("DELETE FROM changes WHERE id = $1")
        .bind(change_id)
        .execute(&pool)
        .await;

    pool.close().await;
}

#[tokio::test]
async fn cancel_apply_all_with_no_batch_returns_bad_request() {
    let client = user_client().await;
    let url = format!("{}/api/v1/changes/apply-all/cancel", base_url());
    let resp = client
        .post(&url)
        .send()
        .await
        .expect("cancel apply-all request failed");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::BAD_REQUEST,
        "cancel with no running batch must be 400"
    );
    let body: serde_json::Value = resp.json().await.expect("response body");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("No Apply All batch"),
        "error must explain nothing is running: {body:?}"
    );
}

#[tokio::test]
async fn apply_change_with_no_files_is_rejected_409() {
    let client = user_client().await;
    let ws = workspace_path();
    let repo_root = ws.to_str().unwrap();

    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");

    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let branch = format!("e2e-test/empty-change-{}", suffix);
    let thread_id = Uuid::new_v4();
    let change_id = Uuid::new_v4();

    seed_cc_thread_summary(&pool, thread_id, "idle").await;
    seed_change_for_test(
        &client,
        change_id,
        thread_id,
        &branch,
        repo_root,
        "E2E reconciled-to-empty change",
        &[],
        false,
        true,
    )
    .await;

    let url = format!("{}/api/v1/changes/{}/apply", base_url(), change_id);
    let resp = client
        .post(&url)
        .send()
        .await
        .expect("apply request failed");
    assert_eq!(
        resp.status().as_u16(),
        409,
        "applying a change with no file changes must be refused"
    );
    let body: serde_json::Value = resp.json().await.expect("response body");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("no file changes"),
        "the 409 must say why and point at Discard: {body:?}"
    );

    let row: Option<(String, i32)> =
        sqlx::query_as("SELECT status, file_count FROM changes WHERE id = $1")
            .bind(change_id)
            .fetch_optional(&pool)
            .await
            .expect("changes lookup");
    assert_eq!(
        row,
        Some(("pending".to_string(), 0)),
        "the refused change must stay pending for the user to discard"
    );

    let discard_url = format!("{}/api/v1/changes/{}/discard", base_url(), change_id);
    let discard = client
        .post(&discard_url)
        .send()
        .await
        .expect("discard request failed");
    assert!(
        discard.status().is_success(),
        "discard must stay available on an empty change, got {}",
        discard.status()
    );

    let _ = sqlx::query("DELETE FROM changes WHERE id = $1")
        .bind(change_id)
        .execute(&pool)
        .await;
    pool.close().await;
}

async fn await_change_status_for_branch(
    pool: &sqlx::PgPool,
    branch: &str,
    want: &str,
) -> (Uuid, bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let row: Option<(Uuid, String, bool)> =
            sqlx::query_as("SELECT id, status, incomplete FROM changes WHERE branch_name = $1")
                .bind(branch)
                .fetch_optional(pool)
                .await
                .expect("changes lookup");
        if let Some((id, status, incomplete)) = &row {
            if status == want {
                return (*id, *incomplete);
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "branch {branch} never reached {want}: {row:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
}

async fn post_change_verb(
    client: &reqwest::Client,
    change_id: Uuid,
    verb: &str,
) -> reqwest::Response {
    client
        .post(format!(
            "{}/api/v1/changes/{}/{}",
            base_url(),
            change_id,
            verb
        ))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{verb} request failed: {e}"))
}

async fn listed_change_ids(client: &reqwest::Client, list: &str) -> Vec<String> {
    let body: serde_json::Value = client
        .get(format!("{}/api/v1/changes", base_url()))
        .send()
        .await
        .expect("list changes")
        .json()
        .await
        .expect("changes JSON");
    body[list]
        .as_array()
        .unwrap_or_else(|| panic!("no {list} list in {body}"))
        .iter()
        .filter_map(|c| c["id"].as_str().map(String::from))
        .collect()
}

#[tokio::test]
async fn a_set_aside_change_waits_out_of_the_way_until_brought_back() {
    let client = user_client().await;
    let ws = workspace_path();
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");

    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let branch = format!("e2e-test/set-aside-{suffix}");
    let file = format!("e2e-set-aside-{suffix}.txt");
    commit_on_new_branch(&branch, &file, "kept for later");
    let thread_id = Uuid::new_v4();
    let change_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "idle").await;
    seed_change_for_test(
        &client,
        change_id,
        thread_id,
        &branch,
        ws.to_str().unwrap(),
        "E2E set aside",
        &[&file],
        false,
        true,
    )
    .await;

    let anon = post_change_verb(&http_client(), change_id, "set-aside").await;
    assert_eq!(anon.status().as_u16(), 401, "no credential, no move");

    let resp = post_change_verb(&client, change_id, "set-aside").await;
    assert_eq!(
        resp.status().as_u16(),
        200,
        "set aside: {:?}",
        resp.text().await
    );
    assert!(listed_change_ids(&client, "set_aside")
        .await
        .contains(&change_id.to_string()));
    assert!(!listed_change_ids(&client, "pending")
        .await
        .contains(&change_id.to_string()));
    let proposed: bool = sqlx::query_scalar(
        "SELECT coding_agent_change_state = 'proposed' FROM thread_summaries WHERE thread_id = $1",
    )
    .bind(thread_id)
    .fetch_one(&pool)
    .await
    .expect("thread row");
    assert!(!proposed, "a set-aside change leaves Review and attention");

    let refused = post_change_verb(&client, change_id, "apply").await;
    assert_eq!(refused.status().as_u16(), 409);
    let body: serde_json::Value = refused.json().await.expect("refusal JSON");
    assert_eq!(body["reason"], "change_set_aside", "{body}");

    let archived = client
        .post(format!("{}/api/v1/threads/archive", base_url()))
        .json(&json!({ "thread_id": thread_id.to_string() }))
        .send()
        .await
        .expect("archive request");
    assert_eq!(
        archived.status().as_u16(),
        200,
        "a set-aside change never blocks Archive"
    );

    let resp = post_change_verb(&client, change_id, "bring-back").await;
    assert_eq!(
        resp.status().as_u16(),
        200,
        "bring back: {:?}",
        resp.text().await
    );
    assert!(listed_change_ids(&client, "pending")
        .await
        .contains(&change_id.to_string()));

    let _tree = crate::support::workspace_tree_lock().write().await;
    certify_branch(&pool, thread_id, ws.to_str().unwrap(), &branch).await;
    let applied = apply_ok(&client, change_id).await;
    assert_eq!(applied["status"], "applied", "{applied}");
    assert!(ws.join(&file).exists(), "the set-aside work merged intact");

    std::fs::remove_file(ws.join(&file)).unwrap();
    git(&["add", &file]);
    git(&[
        "commit",
        "-m",
        &format!("chore: clean up e2e set-aside file ({suffix})"),
    ]);
    let _ = std::process::Command::new("git")
        .args(["branch", "-D", &branch])
        .current_dir(&ws)
        .output();
    let _ = sqlx::query("DELETE FROM changes WHERE id = $1")
        .bind(change_id)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .execute(&pool)
        .await;
    pool.close().await;
}

#[tokio::test]
async fn archive_sets_aside_unproposed_branch_work_but_never_a_decided_one() {
    let _tree = crate::support::workspace_tree_lock().write().await;
    let client = user_client().await;
    let ws = workspace_path();
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");

    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let orphan_branch = format!("e2e-test/orphan-{suffix}");
    let decided_branch = format!("e2e-test/decided-{suffix}");
    commit_on_new_branch(
        &orphan_branch,
        &format!("e2e-orphan-{suffix}.txt"),
        "unproposed",
    );
    commit_on_new_branch(
        &decided_branch,
        &format!("e2e-decided-{suffix}.txt"),
        "discarded",
    );

    let orphan_thread = Uuid::new_v4();
    let decided_thread = Uuid::new_v4();
    for (thread_id, branch) in [
        (orphan_thread, &orphan_branch),
        (decided_thread, &decided_branch),
    ] {
        seed_cc_thread_summary(&pool, thread_id, "idle").await;
        insert_session_started(&pool, thread_id, branch).await;
    }
    sqlx::query(
        "INSERT INTO changes (request_id, branch_name, repo_root, thread_id, status)          VALUES ($1, $2, $3, $4, 'discarded')",
    )
    .bind(Uuid::new_v4())
    .bind(&decided_branch)
    .bind(ws.to_str().unwrap())
    .bind(decided_thread)
    .execute(&pool)
    .await
    .expect("seed the discarded change");

    for thread_id in [decided_thread, orphan_thread] {
        let resp = client
            .post(format!("{}/api/v1/threads/archive", base_url()))
            .json(&json!({ "thread_id": thread_id.to_string() }))
            .send()
            .await
            .expect("archive request");
        assert_eq!(resp.status().as_u16(), 200, "archive {thread_id}");
    }

    let (_, incomplete) = await_change_status_for_branch(&pool, &orphan_branch, "set_aside").await;
    assert!(
        incomplete,
        "work nobody finished reviewing is marked incomplete"
    );
    let section: String =
        sqlx::query_scalar("SELECT archive_state FROM thread_summaries WHERE thread_id = $1")
            .bind(orphan_thread)
            .fetch_one(&pool)
            .await
            .expect("thread row");
    assert_eq!(
        section, "archived",
        "setting work aside leaves the thread archived"
    );

    let decided_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM changes WHERE branch_name = $1")
            .bind(&decided_branch)
            .fetch_one(&pool)
            .await
            .expect("count rows");
    assert_eq!(decided_rows, 1, "a discarded change is never resurrected");

    for branch in [&orphan_branch, &decided_branch] {
        let _ = std::process::Command::new("git")
            .args(["branch", "-D", branch])
            .current_dir(&ws)
            .output();
        let _ = sqlx::query("DELETE FROM changes WHERE branch_name = $1")
            .bind(branch)
            .execute(&pool)
            .await;
    }
    for thread_id in [orphan_thread, decided_thread] {
        let _ = sqlx::query("DELETE FROM events WHERE thread_id = $1")
            .bind(thread_id)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .execute(&pool)
            .await;
    }
    pool.close().await;
}

#[tokio::test]
async fn a_plan_only_change_applies_only_once_its_plan_is_approved() {
    let _tree = crate::support::workspace_tree_lock().write().await;
    let client = user_client().await;
    let ws = workspace_path();
    let repo_root = ws.to_str().unwrap();
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");

    for state in ["proposed", "planned", "plan_only"] {
        let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
        let branch = format!("e2e-test/plan-only-{state}-{suffix}");
        let plan = format!("docs/plans/e2e-plan-only-{suffix}.md");
        commit_on_new_branch(&branch, &plan, "## Implementation Plan\n");

        let thread_id = Uuid::new_v4();
        let change_id = Uuid::new_v4();
        seed_cc_thread_summary(&pool, thread_id, "idle").await;
        seed_change_for_test(
            &client,
            change_id,
            thread_id,
            &branch,
            repo_root,
            "E2E plan only",
            &[&plan],
            false,
            false,
        )
        .await;
        let mark = local_process_client()
            .post(format!("{}/api/v1/internal/mark-planned", base_url()))
            .json(&json!({
                "repo_root": repo_root,
                "branch_name": branch,
                "head_sha": "deadbeef",
                "state": state,
                "plan_path": plan,
            }))
            .send()
            .await
            .expect("mark-planned POST failed");
        assert!(
            mark.status().is_success(),
            "mark-planned: {}",
            mark.status()
        );

        if state == "proposed" {
            let resp = client
                .post(format!("{}/api/v1/changes/{}/apply", base_url(), change_id))
                .send()
                .await
                .expect("apply request failed");
            let status = resp.status().as_u16();
            let body: serde_json::Value = resp.json().await.expect("apply non-JSON");
            assert_eq!(status, 400, "an unapproved plan must be refused: {body:?}");
            assert!(
                body["error"]
                    .as_str()
                    .is_some_and(|s| s.contains("awaiting approval")),
                "the refusal must name the pending approval: {body:?}"
            );
            continue;
        }
        apply_ok(&client, change_id).await;
        let hardening: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM events \
             WHERE aggregate_id = $1::text AND event_type = 'MissingHardeningDetected'",
        )
        .bind(thread_id)
        .fetch_one(&pool)
        .await
        .expect("count hardening events");
        assert_eq!(
            hardening, 0,
            "a plan alone must never start a hardening ({state})"
        );
    }

    pool.close().await;
}

#[tokio::test]
async fn harden_refuses_a_thread_with_no_work_held_for_hardening() {
    let client = user_client().await;
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");
    let thread_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "idle").await;

    let resp = client
        .post(format!(
            "{}/api/v1/threads/{}/harden",
            base_url(),
            thread_id
        ))
        .send()
        .await
        .expect("harden request failed");
    assert_eq!(resp.status().as_u16(), 409, "{:?}", resp.text().await);

    pool.close().await;
}

#[tokio::test]
async fn design_plan_approval_never_opens_the_source_edit_gate() {
    let client = local_process_client();
    let repo = workspace_path();
    let branch = format!("e2e-test/design-plan-{}", Uuid::new_v4());
    let body = json!({
        "repo_root": repo.to_str().unwrap(), "branch_name": branch,
        "head_sha": "test-head", "state": "proposed", "kind": "design",
        "plan_path": "docs/plans/example-design.md",
    });
    let mark = client
        .post(format!("{}/api/v1/internal/mark-planned", base_url()))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(mark.status().as_u16(), 204);
    let approval: serde_json::Value = client
        .post(format!("{}/api/v1/internal/approve-plan", base_url()))
        .json(&body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(approval["approved"], true);
    assert_eq!(approval["plan_only"], true);
    let marker: serde_json::Value = client
        .get(format!("{}/api/v1/internal/planned-state", base_url()))
        .query(&[
            ("repo_root", repo.to_str().unwrap()),
            ("branch_name", branch.as_str()),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(marker["state"], "SATISFIED");
    assert_eq!(marker["kind"], "plan_only");
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    sqlx::query("DELETE FROM planned_branches WHERE branch_name = $1")
        .bind(&branch)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
}

#[tokio::test]
async fn planning_start_requires_process_authority_and_a_calling_thread() {
    let url = format!("{}/api/v1/internal/start-plan", base_url());
    let device = user_client().await;
    let refused = device
        .post(&url)
        .json(&json!({ "kind": "design" }))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);

    let shell = local_process_client();
    let threadless = shell
        .post(&url)
        .json(&json!({ "kind": "implementation" }))
        .send()
        .await
        .unwrap();
    assert_eq!(threadless.status(), 400);
    assert!(threadless.text().await.unwrap().contains("calling thread"));
}

fn init_temp_git_repo() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("temp git repo");
    let root = std::fs::canonicalize(dir.path()).expect("canonicalize temp repo");
    let out = git_in(&root, &["init", "-b", "main"]);
    assert!(out.status.success(), "git init failed");
    git_in(&root, &["config", "user.name", "E2E"]);
    git_in(&root, &["config", "user.email", "e2e@example.com"]);
    std::fs::write(root.join("README.md"), "base\n").unwrap();
    git_in(&root, &["add", "README.md"]);
    let commit = git_in(&root, &["commit", "-m", "init"]);
    assert!(commit.status.success(), "git init commit failed");
    (dir, root)
}

fn make_branch_commit(repo: &std::path::Path, branch: &str, file: &str, body: &str) -> String {
    let co = git_in(repo, &["checkout", "-b", branch, "main"]);
    assert!(co.status.success(), "checkout -b {branch} failed");
    std::fs::write(repo.join(file), body).unwrap();
    git_in(repo, &["add", file]);
    let ci = git_in(repo, &["commit", "-m", &format!("add {file}")]);
    assert!(ci.status.success(), "commit on {branch} failed");
    let sha = String::from_utf8(git_in(repo, &["rev-parse", branch]).stdout)
        .unwrap()
        .trim()
        .to_string();
    let back = git_in(repo, &["checkout", "main"]);
    assert!(back.status.success(), "checkout main failed");
    sha
}

async fn mark_planned_simple(repo_root: &str, branch: &str, head_sha: &str) {
    let resp = local_process_client()
        .post(format!("{}/api/v1/internal/mark-planned", base_url()))
        .json(&json!({
            "repo_root": repo_root,
            "branch_name": branch,
            "head_sha": head_sha,
            "state": "acknowledged_simple",
            "reason": "e2e apply test",
        }))
        .send()
        .await
        .expect("mark-planned POST failed");
    assert!(
        resp.status().is_success(),
        "mark-planned returned {}: {}",
        resp.status(),
        resp.text().await.unwrap_or_default()
    );
}

#[tokio::test]
async fn client_disconnect_mid_apply_completes_and_records_outcome() {
    let client = user_client().await;
    let pool = sqlx::PgPool::connect(&db_url())
        .await
        .expect("Failed to connect to E2E workspace database");

    let (_repo_tmp, repo_root) = init_temp_git_repo();
    let repo_str = repo_root.to_str().unwrap();
    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let branch = format!("e2e-test/disconnect-apply-{suffix}");
    let file = format!("disconnect-{suffix}.txt");
    let head_sha = make_branch_commit(&repo_root, &branch, &file, "branch content\n");

    std::fs::write(repo_root.join("main-advance.txt"), "main moved\n").unwrap();
    git_in(&repo_root, &["add", "main-advance.txt"]);
    let ci = git_in(&repo_root, &["commit", "-m", "advance main"]);
    assert!(ci.status.success(), "advance main failed");

    let thread_id = Uuid::new_v4();
    let change_id = Uuid::new_v4();
    seed_cc_thread_summary(&pool, thread_id, "idle").await;
    seed_change_for_test(
        &client,
        change_id,
        thread_id,
        &branch,
        repo_str,
        "E2E client disconnect apply",
        &[&file],
        false,
        true,
    )
    .await;
    mark_planned_simple(repo_str, &branch, &head_sha).await;
    certify_branch(&pool, thread_id, repo_str, &branch).await;

    let apply_url = format!("{}/api/v1/changes/{}/apply", base_url(), change_id);
    let client_for_req = client.clone();
    let req_task = tokio::spawn(async move {
        let _ = client_for_req.post(&apply_url).send().await;
    });

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let seen: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM events \
             WHERE thread_id = $1 AND event_type = 'ChangeApplyRequested' \
               AND payload->>'change_id' = $2",
        )
        .bind(thread_id)
        .bind(change_id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        if seen > 0 {
            req_task.abort();
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "ChangeApplyRequested never appeared"
        );
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }

    let answer_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let answer: serde_json::Value = loop {
        let row: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM events \
             WHERE thread_id = $1 AND event_type = 'ChangeApplyAnswered' \
               AND payload->>'change_id' = $2 \
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(thread_id)
        .bind(change_id.to_string())
        .fetch_optional(&pool)
        .await
        .unwrap();
        if let Some(payload) = row {
            break payload;
        }
        assert!(
            tokio::time::Instant::now() < answer_deadline,
            "ChangeApplyAnswered never appeared after client disconnect"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };

    assert_eq!(answer["status"], "applied", "answer payload: {answer:?}");
    let status: String = sqlx::query_scalar("SELECT status FROM changes WHERE id = $1")
        .bind(change_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "applied");
    assert!(
        repo_root.join(&file).exists(),
        "branch commit must have landed on main despite client disconnect"
    );

    let _ = sqlx::query("DELETE FROM events WHERE aggregate_id = $1::text")
        .bind(thread_id)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM changes WHERE id = $1")
        .bind(change_id)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM thread_summaries WHERE thread_id = $1")
        .bind(thread_id)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM planned_branches WHERE branch_name = $1")
        .bind(&branch)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM hardened_branches WHERE branch_name = $1")
        .bind(&branch)
        .execute(&pool)
        .await;
    pool.close().await;
}

struct DisposableEngine {
    child: std::process::Child,
    port: u16,
}

impl DisposableEngine {
    async fn start(
        engine_bin: &std::path::Path,
        workspace: &std::path::Path,
        database_url: &str,
        port: u16,
    ) -> Self {
        let log_path = workspace.join(".lucidos/engine-e2e.log");
        std::fs::create_dir_all(workspace.join(".lucidos")).unwrap();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .unwrap();
        let err_log = log.try_clone().unwrap();
        let mut cmd = std::process::Command::new(engine_bin);
        cmd.env("LUCIDOS_WORKSPACE", workspace)
            .env("DATABASE_URL", database_url)
            .env("LUCIDOS_API_PORT", port.to_string())
            .env("LUCIDOS_BIND_ADDR", "127.0.0.1")
            .env("LUCIDOS_ALLOW_WORKTREE_STACK", "1")
            .env_remove("LUCIDOS_TLS_CERT")
            .env_remove("LUCIDOS_TLS_KEY")
            .env_remove("LUCIDOS_GATEWAY_PORT")
            .env_remove("LUCIDOS_WORKSPACE_ID")
            .env_remove("LUCIDOS_STAMP_KEY_ON_STDIN")
            .stdout(std::process::Stdio::from(log))
            .stderr(std::process::Stdio::from(err_log));
        let child = cmd.spawn().expect("failed to spawn disposable engine");
        let mut engine = Self { child, port };
        engine.wait_healthy(&log_path).await;
        engine
    }

    async fn wait_healthy(&mut self, log_path: &std::path::Path) {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap();
        let url = format!("http://127.0.0.1:{}/api/v1/health", self.port);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(45);
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                let tail = std::fs::read_to_string(log_path).unwrap_or_default();
                panic!("disposable engine exited early ({status}):\n{tail}");
            }
            if let Ok(resp) = client.get(&url).send().await {
                if resp.status().is_success() {
                    return;
                }
            }
            if tokio::time::Instant::now() >= deadline {
                let tail = std::fs::read_to_string(log_path).unwrap_or_default();
                panic!("disposable engine never became healthy:\n{tail}");
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for DisposableEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn database_url_with_name(base_db_url: &str, db_name: &str) -> (String, String) {
    let (prefix, _) = base_db_url
        .rsplit_once('/')
        .expect("DATABASE_URL must contain /dbname");
    (format!("{prefix}/postgres"), format!("{prefix}/{db_name}"))
}

#[allow(clippy::too_many_arguments)]
async fn insert_disposable_pending_change(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    change_id: Uuid,
    branch: &str,
    repo_root: &str,
    file: &str,
    head_sha: &str,
    attempt: u32,
    request_sha: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO thread_summaries (thread_id, title, source, status, state, archive_state) \
         VALUES ($1, 'E2E recover', 'coding_agent', 'idle', 'active', 'active') \
         ON CONFLICT (thread_id) DO NOTHING",
    )
    .bind(thread_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, thread_id, event_type, payload) \
         VALUES ($1, 'thread', $2, $3, 'ChangeProposed', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(thread_id.to_string())
    .bind(thread_id)
    .bind(json!({
        "type": "ChangeProposed",
        "change_id": change_id.to_string(),
        "description": "E2E recovery change",
        "files": [file],
        "requires_restart": false,
        "commit_sha": head_sha,
        "branch_name": branch,
        "repo_root": repo_root,
        "hardened": true,
        "incomplete": false,
        "set_aside": false,
        "path": "",
        "diff": "",
    }))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO changes \
         (id, request_id, thread_id, branch_name, repo_root, description, file_count, files, requires_restart, status, hardened) \
         VALUES ($1, $2, $3, $4, $5, 'E2E recovery change', 1, $6, false, 'pending', true)",
    )
    .bind(change_id)
    .bind(Uuid::new_v4())
    .bind(thread_id)
    .bind(branch)
    .bind(repo_root)
    .bind(&[file][..])
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO planned_branches (repo_root, branch_name, head_sha, state, kind, reason) \
         VALUES ($1, $2, $3, 'acknowledged_simple', 'implementation', 'e2e recovery')",
    )
    .bind(repo_root)
    .bind(branch)
    .bind(head_sha)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO hardened_branches (repo_root, branch_name, head_sha, tier) \
         VALUES ($1, $2, $3, 'full')",
    )
    .bind(repo_root)
    .bind(branch)
    .bind(head_sha)
    .execute(pool)
    .await
    .unwrap();

    let mut req_payload = json!({
        "type": "ChangeApplyRequested",
        "change_id": change_id.to_string(),
        "branch_name": branch,
        "repo_root": repo_root,
        "attempt": attempt,
        "actor": { "kind": "device", "device_id": E2E_DEVICE_ID },
    });
    if let Some(sha) = request_sha {
        req_payload["commit_sha"] = json!(sha);
    }
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, thread_id, event_type, payload) \
         VALUES ($1, 'thread', $2, $3, 'ChangeApplyRequested', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(thread_id.to_string())
    .bind(thread_id)
    .bind(&req_payload)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn restart_recovers_open_apply_request_and_surfaces_failed_copies() {
    use lucidos_engine::engine::restore_boot_settlement::{
        APPLY_INTERRUPTED_BRANCH_CHANGED, APPLY_INTERRUPTED_SNAPSHOT_RESTORED,
        APPLY_INTERRUPTED_THREAD_WORKING, APPLY_INTERRUPTED_TWICE,
    };

    let engine_bin = std::path::PathBuf::from(
        std::env::var_os("E2E_SNAPSHOT_ENGINE_BIN")
            .expect("E2E_SNAPSHOT_ENGINE_BIN must be set by e2e-api.sh"),
    );
    let ws_tmp = temp_workspace();
    let (_repo_tmp, repo_root) = init_temp_git_repo();
    let repo_str = repo_root.to_str().unwrap();

    let suffix = Uuid::new_v4().as_simple().to_string()[..8].to_string();
    let db_name = format!("lucidos_e2e_recover_{suffix}");
    let (admin_url, test_db_url) = database_url_with_name(&db_url(), &db_name);
    let admin_pool = sqlx::PgPool::connect(&admin_url).await.unwrap();
    sqlx::query(&format!("CREATE DATABASE {db_name}"))
        .execute(&admin_pool)
        .await
        .unwrap();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    // Boot 1: initialize schema on the disposable database, then stop cleanly.
    let mut engine = DisposableEngine::start(&engine_bin, ws_tmp.path(), &test_db_url, port).await;
    engine.stop();

    let pool = sqlx::PgPool::connect(&test_db_url).await.unwrap();

    let b_ok = format!("e2e-recover/ok-{suffix}");
    let f_ok = format!("ok-{suffix}.txt");
    let sha_ok = make_branch_commit(&repo_root, &b_ok, &f_ok, "recovered\n");
    let t_ok = Uuid::new_v4();
    let c_ok = Uuid::new_v4();
    insert_disposable_pending_change(
        &pool,
        t_ok,
        c_ok,
        &b_ok,
        repo_str,
        &f_ok,
        &sha_ok,
        1,
        Some(&sha_ok),
    )
    .await;

    let b_moved = format!("e2e-recover/moved-{suffix}");
    let f_moved = format!("moved-{suffix}.txt");
    let sha_moved_old = make_branch_commit(&repo_root, &b_moved, &f_moved, "v1\n");
    let _ = git_in(&repo_root, &["checkout", &b_moved]);
    std::fs::write(repo_root.join(&f_moved), "v2\n").unwrap();
    git_in(&repo_root, &["add", &f_moved]);
    let ci = git_in(&repo_root, &["commit", "-m", "move branch"]);
    assert!(ci.status.success());
    let _ = git_in(&repo_root, &["checkout", "main"]);
    let t_moved = Uuid::new_v4();
    let c_moved = Uuid::new_v4();
    insert_disposable_pending_change(
        &pool,
        t_moved,
        c_moved,
        &b_moved,
        repo_str,
        &f_moved,
        &sha_moved_old,
        1,
        Some(&sha_moved_old),
    )
    .await;

    let b_twice = format!("e2e-recover/twice-{suffix}");
    let f_twice = format!("twice-{suffix}.txt");
    let sha_twice = make_branch_commit(&repo_root, &b_twice, &f_twice, "twice\n");
    let t_twice = Uuid::new_v4();
    let c_twice = Uuid::new_v4();
    insert_disposable_pending_change(
        &pool,
        t_twice,
        c_twice,
        &b_twice,
        repo_str,
        &f_twice,
        &sha_twice,
        2,
        Some(&sha_twice),
    )
    .await;

    let b_work = format!("e2e-recover/working-{suffix}");
    let f_work = format!("working-{suffix}.txt");
    let sha_work = make_branch_commit(&repo_root, &b_work, &f_work, "working\n");
    let t_work = Uuid::new_v4();
    let c_work = Uuid::new_v4();
    insert_disposable_pending_change(
        &pool,
        t_work,
        c_work,
        &b_work,
        repo_str,
        &f_work,
        &sha_work,
        1,
        Some(&sha_work),
    )
    .await;
    sqlx::query(
        "INSERT INTO events (id, aggregate, aggregate_id, thread_id, event_type, payload) \
         VALUES ($1, 'thread', $2, $3, 'ResponseAborted', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(t_work.to_string())
    .bind(t_work)
    .bind(json!({
        "type": "ResponseAborted",
        "cause": "engine_shutdown",
        "text": "interrupted",
        "images": [],
        "actor": { "kind": "device", "device_id": E2E_DEVICE_ID },
    }))
    .execute(&pool)
    .await
    .unwrap();
    // The raw insert skips the projection, which pauses a thread on a user switch's abort.
    // Switch-resume recovery reads that status.
    sqlx::query("UPDATE thread_summaries SET status = 'paused' WHERE thread_id = $1")
        .bind(t_work)
        .execute(&pool)
        .await
        .unwrap();

    // Boot 2: restart the disposable engine and verify recovery outcomes.
    let mut engine = DisposableEngine::start(&engine_bin, ws_tmp.path(), &test_db_url, port).await;

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let ok_status: String = sqlx::query_scalar("SELECT status FROM changes WHERE id = $1")
            .bind(c_ok)
            .fetch_one(&pool)
            .await
            .unwrap();
        let failed_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM events WHERE event_type = 'ChangeApplyFailed' \
             AND payload->>'change_id' = ANY($1)",
        )
        .bind(&[c_moved.to_string(), c_twice.to_string(), c_work.to_string()][..])
        .fetch_one(&pool)
        .await
        .unwrap();
        if ok_status == "applied" && failed_count == 3 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "recovery did not settle in time (ok={ok_status}, failed={failed_count})"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    assert!(repo_root.join(&f_ok).exists());
    let ok_attempts: Vec<i64> = sqlx::query_scalar(
        "SELECT (payload->>'attempt')::bigint FROM events \
         WHERE thread_id = $1 AND event_type = 'ChangeApplyRequested' ORDER BY sequence",
    )
    .bind(t_ok)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(ok_attempts, vec![1, 2]);

    for (cid, expected_copy) in [
        (c_moved, APPLY_INTERRUPTED_BRANCH_CHANGED),
        (c_twice, APPLY_INTERRUPTED_TWICE),
        (c_work, APPLY_INTERRUPTED_THREAD_WORKING),
    ] {
        let err: String = sqlx::query_scalar(
            "SELECT payload->>'error' FROM events \
             WHERE event_type = 'ChangeApplyFailed' AND payload->>'change_id' = $1",
        )
        .bind(cid.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(err, expected_copy);
        let st: String = sqlx::query_scalar("SELECT status FROM changes WHERE id = $1")
            .bind(cid)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(st, "pending");
    }

    engine.stop();

    // Boot 3: restored snapshot settles an archived open request without queuing.
    let b_snap = format!("e2e-recover/snap-{suffix}");
    let f_snap = format!("snap-{suffix}.txt");
    let sha_snap = make_branch_commit(&repo_root, &b_snap, &f_snap, "snap\n");
    let t_snap = Uuid::new_v4();
    let c_snap = Uuid::new_v4();
    insert_disposable_pending_change(
        &pool,
        t_snap,
        c_snap,
        &b_snap,
        repo_str,
        &f_snap,
        &sha_snap,
        1,
        Some(&sha_snap),
    )
    .await;
    sqlx::query(
        "INSERT INTO snapshot_restore_boundary (restore_id, snapshot, restored_at, event_sequence) \
         SELECT $1, 'e2e-snap', now(), MAX(sequence) FROM events",
    )
    .bind(Uuid::new_v4())
    .execute(&pool)
    .await
    .unwrap();

    let mut engine = DisposableEngine::start(&engine_bin, ws_tmp.path(), &test_db_url, port).await;
    let snap_err: String = sqlx::query_scalar(
        "SELECT payload->>'error' FROM events \
         WHERE event_type = 'ChangeApplyFailed' AND payload->>'change_id' = $1",
    )
    .bind(c_snap.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(snap_err, APPLY_INTERRUPTED_SNAPSHOT_RESTORED);
    let snap_queued: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events \
         WHERE event_type IN ('ChangeQueued', 'ChangeApplied') AND payload->>'change_id' = $1",
    )
    .bind(c_snap.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(snap_queued, 0);

    engine.stop();
    pool.close().await;
    let _ = sqlx::query(&format!(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{db_name}'"
    ))
    .execute(&admin_pool)
    .await;
    let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS {db_name}"))
        .execute(&admin_pool)
        .await;
    admin_pool.close().await;
}
