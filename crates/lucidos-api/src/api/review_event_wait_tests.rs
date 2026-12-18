#![cfg(any(test, feature = "test-support"))]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use tower::ServiceExt;
use uuid::Uuid;

use super::{router, ReviewSpawnResponse, DEFAULT_MAX_REVIEW_ROUNDS};
use crate::api::permission_requests::test_fixtures::permission_test_state;
use crate::core::repositories::RepositoryStore;
use crate::engine::LucidosEngine;
use crate::runtime::review_roster::ReviewTier;
use crate::runtime::CodingAgent;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_temp_repo() -> (tempfile::TempDir, String, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-b", "main"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    git(dir.path(), &["config", "user.name", "Test"]);
    std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    git(dir.path(), &["add", "a.txt"]);
    git(dir.path(), &["commit", "-m", "base"]);
    let base = git(dir.path(), &["rev-parse", "HEAD"]);
    std::fs::write(dir.path().join("a.txt"), "two\n").unwrap();
    git(dir.path(), &["add", "a.txt"]);
    git(dir.path(), &["commit", "-m", "head"]);
    let head = git(dir.path(), &["rev-parse", "HEAD"]);
    (dir, base, head)
}

pub async fn review_spawn_returns_409_at_round_cap_unless_max_rounds_raises_it(
    engine: Arc<LucidosEngine>,
    workspace_path: PathBuf,
) {
    let state = permission_test_state(engine.clone(), workspace_path).await;
    let app = router().with_state(state);

    let (repo_dir, base, head) = init_temp_repo();
    let repo = RepositoryStore::register(
        engine.pool(),
        &engine.event_bus,
        "review-cap-repo",
        repo_dir.path().to_str().unwrap(),
        None,
        None,
        None,
    )
    .await
    .unwrap();

    let parent = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO thread_summaries \
         (thread_id, title, state, source, cc_repo_id, coding_agent) \
         VALUES ($1, 'Parent', 'completed', 'coding_agent', $2, 'claude-code')",
    )
    .bind(parent)
    .bind(repo.id.to_string())
    .execute(engine.pool())
    .await
    .unwrap();

    for round in 1..=DEFAULT_MAX_REVIEW_ROUNDS {
        let title = format!("Review #{round} (Claude)");
        sqlx::query(
            "INSERT INTO thread_summaries \
             (thread_id, parent_thread_id, title, coding_agent_review, review_base_sha, \
              review_head_sha, coding_agent) \
             VALUES ($1, $2, $3, TRUE, $4, $5, 'claude-code')",
        )
        .bind(Uuid::new_v4())
        .bind(parent)
        .bind(&title)
        .bind(&base)
        .bind(&head)
        .execute(engine.pool())
        .await
        .unwrap();
    }

    async fn post_spawn(app: &Router, payload: serde_json::Value) -> StatusCode {
        Box::pin(
            app.clone().oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/review/spawn")
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            ),
        )
        .await
        .unwrap()
        .status()
    }

    let status = post_spawn(
        &app,
        serde_json::json!({
            "parent_thread_id": parent.to_string(),
            "base": base,
            "head": head,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let status = post_spawn(
        &app,
        serde_json::json!({
            "parent_thread_id": parent.to_string(),
            "base": base,
            "head": head,
            "scope": "delta",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let status = post_spawn(
        &app,
        serde_json::json!({
            "parent_thread_id": parent.to_string(),
            "base": base,
            "head": head,
            "cycle": "anything",
            "reviewers": 1,
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "named cycle must not inherit the default cap"
    );

    let status = post_spawn(
        &app,
        serde_json::json!({
            "parent_thread_id": parent.to_string(),
            "base": base,
            "head": head,
            "max_rounds": 0,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let status = post_spawn(
        &app,
        serde_json::json!({
            "parent_thread_id": parent.to_string(),
            "base": base,
            "head": head,
            "scope": "delta",
            "max_rounds": DEFAULT_MAX_REVIEW_ROUNDS + 1,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

pub async fn review_spawn_resolves_external_repo_commits_and_reports_roster(
    engine: Arc<LucidosEngine>,
    workspace_path: PathBuf,
) {
    let (ext_repo, base, head) = init_temp_repo();
    let repo = RepositoryStore::register(
        engine.pool(),
        &engine.event_bus,
        "ext-review-fixture",
        ext_repo.path().to_str().unwrap(),
        None,
        None,
        None,
    )
    .await
    .expect("register external repo");

    let parent_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO thread_summaries \
         (thread_id, title, state, source, cc_repo_id, coding_agent_kind) \
         VALUES ($1, 'External repo thread', 'completed', 'coding_agent', $2, 'external')",
    )
    .bind(parent_id)
    .bind(repo.id.to_string())
    .execute(engine.pool())
    .await
    .unwrap();

    let state = permission_test_state(engine.clone(), workspace_path).await;
    let app = router().with_state(state);

    let body = serde_json::json!({
        "parent_thread_id": parent_id.to_string(),
        "base": base,
        "head": head,
        "tier": "deep",
    });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/review/spawn")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let parsed: ReviewSpawnResponse = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed.parent_thread_id, parent_id);
    assert_eq!(parsed.base_sha, base);
    assert_eq!(parsed.head_sha, head);
    assert_eq!(parsed.tier, ReviewTier::Deep);
    assert!(!parsed.skipped);
    assert_eq!(
        parsed.repo_id.as_deref(),
        Some(repo.id.to_string().as_str())
    );
    // Permanently disabled review families (Codex) are omitted from the default
    // roster instead of being called or reported as unavailable on every run.
    assert_eq!(
        parsed.spawned.len() + parsed.unavailable.len(),
        CodingAgent::ALL.len() - 1
    );
    assert!(
        !parsed
            .spawned
            .iter()
            .any(|reviewer| reviewer.coding_agent == CodingAgent::Codex)
            && !parsed
                .unavailable
                .iter()
                .any(|reviewer| reviewer.coding_agent == CodingAgent::Codex),
        "default review roster must omit disabled Codex family"
    );
    for item in &parsed.spawned {
        assert!(
            item.title.starts_with("Review #1 ("),
            "expected round 1 title, got {}",
            item.title
        );
    }

    // Explicitly requesting Codex still reports it unavailable with guidance
    // to use an OpenAI model with Pi instead.
    let explicit_body = serde_json::json!({
        "parent_thread_id": parent_id.to_string(),
        "base": base,
        "head": head,
        "families": ["codex"],
    });
    let explicit_resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/review/spawn")
                .header("content-type", "application/json")
                .body(Body::from(explicit_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(explicit_resp.status(), StatusCode::OK);
    let explicit_bytes = axum::body::to_bytes(explicit_resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let explicit_parsed: ReviewSpawnResponse = serde_json::from_slice(&explicit_bytes).unwrap();
    assert!(explicit_parsed.spawned.is_empty());
    assert_eq!(
        explicit_parsed
            .unavailable
            .iter()
            .find(|reviewer| reviewer.coding_agent == CodingAgent::Codex)
            .map(|reviewer| reviewer.reason.as_str()),
        Some(crate::runtime::review_roster::CODEX_REVIEW_UNAVAILABLE)
    );
}

pub async fn review_spawn_enforces_tier_floor_upward_override_and_clean_delta_skip(
    engine: Arc<LucidosEngine>,
    workspace_path: PathBuf,
) {
    let (ext_repo, base, head_doc) = init_temp_repo();

    std::fs::create_dir_all(ext_repo.path().join("migrations")).unwrap();
    std::fs::write(
        ext_repo.path().join("migrations/0001_init.sql"),
        "CREATE TABLE demo (id INT);\n",
    )
    .unwrap();
    git(ext_repo.path(), &["add", "migrations/0001_init.sql"]);
    git(ext_repo.path(), &["commit", "-m", "add migration"]);
    let head_migration = git(ext_repo.path(), &["rev-parse", "HEAD"]);

    let repo = RepositoryStore::register(
        engine.pool(),
        &engine.event_bus,
        "tier-policy-fixture",
        ext_repo.path().to_str().unwrap(),
        None,
        None,
        None,
    )
    .await
    .expect("register repo");

    let state = permission_test_state(engine.clone(), workspace_path).await;
    let app = router().with_state(state);

    let post = |payload: serde_json::Value| {
        let app = app.clone();
        async move {
            let resp = app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/review/spawn")
                        .header("content-type", "application/json")
                        .body(Body::from(payload.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice::<ReviewSpawnResponse>(&bytes).unwrap()
        }
    };

    let p_doc = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO thread_summaries \
         (thread_id, title, state, source, cc_repo_id, coding_agent) \
         VALUES ($1, 'Doc thread', 'completed', 'coding_agent', $2, 'claude-code')",
    )
    .bind(p_doc)
    .bind(repo.id.to_string())
    .execute(engine.pool())
    .await
    .unwrap();
    let doc_resp = post(serde_json::json!({
        "parent_thread_id": p_doc.to_string(),
        "base": base,
        "head": head_doc,
    }))
    .await;
    assert_eq!(doc_resp.tier, ReviewTier::Light);
    assert!(doc_resp.spawned.len() <= 1);
    assert!(!doc_resp.skipped);

    let p_mig = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO thread_summaries \
         (thread_id, title, state, source, cc_repo_id, coding_agent) \
         VALUES ($1, 'Migration thread', 'completed', 'coding_agent', $2, 'claude-code')",
    )
    .bind(p_mig)
    .bind(repo.id.to_string())
    .execute(engine.pool())
    .await
    .unwrap();
    let mig_resp = post(serde_json::json!({
        "parent_thread_id": p_mig.to_string(),
        "base": base,
        "head": head_migration,
        "tier": "light",
    }))
    .await;
    assert_eq!(mig_resp.tier, ReviewTier::Deep);
    let narrow = post(serde_json::json!({
        "parent_thread_id": p_mig.to_string(),
        "base": base,
        "head": head_migration,
        "cycle": "anything",
        "reviewers": 1,
    }))
    .await;
    assert!(narrow.spawned.len() <= 1);
    for reviewer in narrow.spawned {
        assert!(reviewer.title.starts_with("Anything review #1 "));
    }

    let p_skip = Uuid::new_v4();
    let child_clean = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO thread_summaries \
         (thread_id, title, state, source, cc_repo_id, coding_agent) \
         VALUES ($1, 'Skip thread', 'completed', 'coding_agent', $2, 'claude-code')",
    )
    .bind(p_skip)
    .bind(repo.id.to_string())
    .execute(engine.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO thread_summaries \
         (thread_id, parent_thread_id, title, state, status, coding_agent_review, \
          review_base_sha, review_head_sha, coding_agent) \
         VALUES ($1, $2, 'Review #1 (Codex)', 'active', 'idle', TRUE, $3, $4, 'codex')",
    )
    .bind(child_clean)
    .bind(p_skip)
    .bind(&base)
    .bind(&base)
    .execute(engine.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO events (id, event_type, thread_id, payload) \
         VALUES ($1, 'ResponseGenerated', $2, $3)",
    )
    .bind(Uuid::new_v4())
    .bind(child_clean)
    .bind(serde_json::json!({
        "text": "Codex review: verdict returned (1 changed files, 0 findings)\nSummary: clean.\nNo findings."
    }))
    .execute(engine.pool())
    .await
    .unwrap();

    let skip_resp = post(serde_json::json!({
        "parent_thread_id": p_skip.to_string(),
        "base": base,
        "head": head_doc,
        "scope": "delta",
    }))
    .await;
    assert!(skip_resp.skipped);
    assert!(skip_resp.spawned.is_empty());
    assert!(skip_resp.skip_reason.is_some());
}
