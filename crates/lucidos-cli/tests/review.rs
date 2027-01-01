use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::extract::Query;
use axum::http::StatusCode;
use axum::Json;

fn cli(bin: &str) -> std::process::Command {
    let mut command = std::process::Command::new(bin);
    for inherited in [
        "LUCIDOS_AGENT_ORIGIN_TOKEN",
        "LUCIDOS_API_BASE_URL",
        "LUCIDOS_THREAD_ID",
        "LUCIDOS_EVENT_ID",
        "LUCIDOS_WORKSPACE",
    ] {
        command.env_remove(inherited);
    }
    command
}

fn write_workspace(dir: &Path, port: u16) {
    std::fs::create_dir_all(dir.join(".lucidos")).unwrap();
    std::fs::write(
        dir.join(".lucidos/ports"),
        format!("API_PORT={port}\nVITE_PORT={port}\nPROTO=http\n"),
    )
    .unwrap();
}

fn init_temp_repo() -> (tempfile::TempDir, String, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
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
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    run(&["add", "a.txt"]);
    run(&["commit", "-m", "base"]);
    let base = run(&["rev-parse", "HEAD"]);
    std::fs::write(dir.path().join("a.txt"), "two\n").unwrap();
    run(&["add", "a.txt"]);
    run(&["commit", "-m", "head"]);
    let head = run(&["rev-parse", "HEAD"]);
    (dir, base, head)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_capabilities_queries_endpoint_with_optional_thread_id() {
    let captured: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let cap = captured.clone();
    let app = axum::Router::new().route(
        "/api/v1/review/capabilities",
        axum::routing::get(move |Query(params): Query<HashMap<String, String>>| {
            let cap = cap.clone();
            async move {
                cap.lock()
                    .unwrap()
                    .push(params.get("parent_thread_id").cloned());
                Json(serde_json::json!({
                    "author": {
                        "coding_agent": "pi",
                        "model": "gemini-4-neon",
                        "model_family": "google"
                    },
                    "harnesses": []
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let ws = tempfile::tempdir().unwrap();
    write_workspace(ws.path(), port);
    let bin = env!("CARGO_BIN_EXE_lucidos");

    // Uses $LUCIDOS_THREAD_ID when set.
    let tid = uuid::Uuid::new_v4().to_string();
    let out = cli(bin)
        .args(["review", "capabilities"])
        .env("LUCIDOS_WORKSPACE", ws.path())
        .env("LUCIDOS_API_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env("LUCIDOS_THREAD_ID", &tid)
        .output()
        .expect("run cli");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["author"]["coding_agent"], "pi");

    // Omits parent_thread_id when neither --thread-id nor $LUCIDOS_THREAD_ID is set.
    let out2 = cli(bin)
        .args(["review", "capabilities"])
        .env("LUCIDOS_WORKSPACE", ws.path())
        .env("LUCIDOS_API_BASE_URL", format!("http://127.0.0.1:{port}"))
        .output()
        .expect("run cli");
    assert!(
        out2.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out2.stderr)
    );

    // Explicit --thread-id overrides $LUCIDOS_THREAD_ID.
    let explicit_tid = uuid::Uuid::new_v4().to_string();
    let out3 = cli(bin)
        .args(["review", "capabilities", "--thread-id", &explicit_tid])
        .env("LUCIDOS_WORKSPACE", ws.path())
        .env("LUCIDOS_API_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env("LUCIDOS_THREAD_ID", &tid)
        .output()
        .expect("run cli");
    assert!(
        out3.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out3.stderr)
    );

    let seen = captured.lock().unwrap().clone();
    assert_eq!(seen, vec![Some(tid), None, Some(explicit_tid)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_capabilities_surfaces_http_404_for_older_server_fallback() {
    let app = axum::Router::new().route(
        "/api/v1/review/capabilities",
        axum::routing::get(|| async { StatusCode::NOT_FOUND }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let ws = tempfile::tempdir().unwrap();
    write_workspace(ws.path(), port);
    let out = cli(env!("CARGO_BIN_EXE_lucidos"))
        .args(["review", "capabilities"])
        .env("LUCIDOS_WORKSPACE", ws.path())
        .env("LUCIDOS_API_BASE_URL", format!("http://127.0.0.1:{port}"))
        .output()
        .expect("run cli");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("404"), "{stderr}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_spawn_posts_repeatable_slots_and_rejects_conflicts() {
    let captured: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));
    let cap = captured.clone();
    let app = axum::Router::new().route(
        "/api/v1/review/spawn",
        axum::routing::post(move |Json(body): Json<serde_json::Value>| {
            let cap = cap.clone();
            async move {
                *cap.lock().unwrap() = Some(body);
                Json(serde_json::json!({
                    "parent_thread_id": "00000000-0000-0000-0000-000000000000",
                    "base_sha": "a",
                    "head_sha": "b",
                    "tier": "standard",
                    "tier_reason": "test",
                    "round": 1,
                    "spawned": [],
                    "unavailable": []
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let ws = tempfile::tempdir().unwrap();
    write_workspace(ws.path(), port);
    let (repo, base, head) = init_temp_repo();
    let tid = uuid::Uuid::new_v4().to_string();
    let bin = env!("CARGO_BIN_EXE_lucidos");

    let out = cli(bin)
        .current_dir(repo.path())
        .args([
            "review",
            "spawn",
            "--base",
            &base,
            "--head",
            &head,
            "--slot",
            "pi:gpt-6.3-astra:high",
            "--slot",
            "claude-code:claude-opus-5-5:high",
        ])
        .env("LUCIDOS_WORKSPACE", ws.path())
        .env("LUCIDOS_API_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env("LUCIDOS_THREAD_ID", &tid)
        .output()
        .expect("run cli");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let posted = captured.lock().unwrap().clone().expect("captured body");
    assert_eq!(
        posted["slots"],
        serde_json::json!([
            { "coding_agent": "pi", "model": "gpt-6.3-astra", "effort": "high" },
            { "coding_agent": "claude-code", "model": "claude-opus-5-5", "effort": "high" }
        ])
    );

    // Rejects --slot combined with --reviewers or --families.
    for extra in [["--reviewers", "1"], ["--families", "pi"]] {
        let conflict = cli(bin)
            .current_dir(repo.path())
            .args([
                "review",
                "spawn",
                "--base",
                &base,
                "--head",
                &head,
                "--slot",
                "pi:gemini-4-neon:medium",
            ])
            .args(extra)
            .env("LUCIDOS_WORKSPACE", ws.path())
            .env("LUCIDOS_API_BASE_URL", format!("http://127.0.0.1:{port}"))
            .env("LUCIDOS_THREAD_ID", &tid)
            .output()
            .expect("run cli");
        assert!(!conflict.status.success(), "extra={extra:?}");
    }
}
