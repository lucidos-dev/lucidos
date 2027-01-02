use crate::support::{unique_marker, workspace_path};
use std::process::Command;

pub(crate) fn lucidos_bin() -> std::path::PathBuf {
    let test_exe = std::env::current_exe().expect("current_exe");
    let target_profile_dir = test_exe
        .parent()
        .and_then(|p| p.parent())
        .expect("test exe must live under target/<profile>/deps/");
    let bin = target_profile_dir.join("lucidos");
    assert!(
        bin.exists(),
        "lucidos CLI binary not found at {}. Run `cargo build -p lucidos-cli` first.",
        bin.display()
    );
    bin
}

pub(crate) fn lucidos_cmd() -> Command {
    let mut cmd = Command::new(lucidos_bin());
    cmd.env("LUCIDOS_WORKSPACE", workspace_path())
        .env_remove("LUCIDOS_API_BASE_URL")
        .env_remove("LUCIDOS_AGENT_ORIGIN_TOKEN");
    cmd
}

#[test]
fn emit_then_query_round_trip_against_running_workspace() {
    let event_type = "LucidosCliE2eEmitted";
    let summary = unique_marker("cli-e2e");

    let payload = serde_json::json!({ "marker": summary }).to_string();

    let emit = lucidos_cmd()
        .args([
            "events",
            "emit",
            event_type,
            "--summary",
            &summary,
            "--payload",
        ])
        .arg(&payload)
        .output()
        .expect("lucidos events emit should run");
    assert!(
        emit.status.success(),
        "emit failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&emit.stdout),
        String::from_utf8_lossy(&emit.stderr)
    );

    let query = lucidos_cmd()
        .args(["events", "query", "--type", event_type, "--limit", "10"])
        .output()
        .expect("lucidos events query should run");
    assert!(
        query.status.success(),
        "query failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&query.stdout),
        String::from_utf8_lossy(&query.stderr)
    );

    let body: serde_json::Value =
        serde_json::from_slice(&query.stdout).expect("query stdout must be JSON");
    let arr = body.as_array().expect("query response must be an array");

    let found = arr.iter().any(|ev| {
        ev["payload"]["summary"].as_str() == Some(summary.as_str())
            && ev["payload"]["marker"].as_str() == Some(summary.as_str())
    });
    assert!(
        found,
        "Did not find emitted event with marker {summary} in query response: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );
}

#[test]
fn emit_rejects_missing_summary() {
    let out = lucidos_cmd()
        .args([
            "events",
            "emit",
            "LucidosCliE2eRejected",
            "--payload",
            "{\"foo\": 1}",
        ])
        .output()
        .expect("lucidos should run");
    assert!(!out.status.success(), "emit without summary must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("summary"),
        "stderr should mention summary: {stderr}"
    );
}

#[tokio::test]
async fn hardened_query_round_trip() {
    use crate::support::{db_url, insert_session_started, seed_cc_thread_summary, seed_review};
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path();
    let branch = format!("cli-test-{}", unique_marker("hardened"));

    run_git(repo, &["init", "-q", "-b", "main"]);
    run_git(repo, &["config", "user.email", "test@example.com"]);
    run_git(repo, &["config", "user.name", "test"]);
    std::fs::write(repo.join("guide.md"), "section\n".repeat(69)).unwrap();
    run_git(repo, &["add", "."]);
    run_git(repo, &["commit", "-q", "-m", "first"]);
    run_git(repo, &["checkout", "-q", "-b", &branch]);

    let out = lucidos_cmd()
        .args(["hardened", "query"])
        .current_dir(repo)
        .output()
        .expect("lucidos hardened query should run");
    assert!(
        out.status.success(),
        "query failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "MISSING",
        "fresh branch must report MISSING"
    );

    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let owner = uuid::Uuid::new_v4();
    seed_cc_thread_summary(&pool, owner, "idle").await;
    insert_session_started(&pool, owner, &branch).await;
    for contents in ["fn work() {}", "pub fn work() {}"] {
        std::fs::write(repo.join("lib.rs"), contents).unwrap();
        run_git(repo, &["add", "lib.rs"]);
        run_git(repo, &["commit", "-qm", "implementation"]);
    }
    let a = seed_review(repo, owner, "main", "HEAD^", "harden").await;
    let b = seed_review(repo, owner, &a, "HEAD", "harden").await;
    run_git(repo, &["mv", "guide.md", "manual.md"]);
    run_git(repo, &["commit", "-qm", "move documentation"]);
    let coverage = |args: &[&str]| {
        let out = lucidos_cmd()
            .args(["hardened", "coverage"])
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let uncovered = coverage(&[]);
    assert_eq!(uncovered["state"], "uncovered");
    assert_eq!(uncovered["covered_head"], b);
    let refused = lucidos_cmd()
        .args(["hardened", "mark"])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(
        error.contains("review-coverage-missing") && error.contains(&b),
        "{error}"
    );
    seed_review(repo, owner, "main", "HEAD", "plan").await;
    assert_eq!(coverage(&["--review-cycle", "plan"])["state"], "uncovered");
    seed_review(repo, owner, "main", "HEAD", "quality").await;
    assert_eq!(coverage(&["--review-cycle", "quality"])["state"], "covered");
    assert_eq!(coverage(&[])["state"], "uncovered");
    let c = seed_review(repo, owner, &b, "HEAD", "harden").await;
    let covered = coverage(&[]);
    assert_eq!(covered["state"], "covered");
    assert_eq!(covered["covered_head"], c);
    assert_eq!(
        covered["links"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|link| link["event_id"].is_string())
            .count(),
        3
    );

    let mark = lucidos_cmd()
        .args(["hardened", "mark"])
        .current_dir(repo)
        .output()
        .expect("lucidos hardened mark should run");
    assert!(
        mark.status.success(),
        "mark failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&mark.stdout),
        String::from_utf8_lossy(&mark.stderr)
    );

    let out = lucidos_cmd()
        .args(["hardened", "query"])
        .current_dir(repo)
        .output()
        .expect("lucidos hardened query should run");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "FRESH",
        "after mark, query must report FRESH"
    );

    std::fs::write(repo.join("b.txt"), "b").unwrap();
    run_git(repo, &["add", "."]);
    run_git(repo, &["commit", "-q", "-m", "second"]);

    let out = lucidos_cmd()
        .args(["hardened", "query"])
        .current_dir(repo)
        .output()
        .expect("lucidos hardened query should run");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "STALE",
        "after new commit, query must report STALE"
    );
}

#[test]
fn hardened_query_needs_nothing_for_a_plan_only_branch() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path();
    let branch = format!("cli-test-{}", unique_marker("plan-only"));

    run_git(repo, &["init", "-q", "-b", "main"]);
    run_git(repo, &["config", "user.email", "test@example.com"]);
    run_git(repo, &["config", "user.name", "test"]);
    std::fs::write(repo.join("a.txt"), "a").unwrap();
    run_git(repo, &["add", "."]);
    run_git(repo, &["commit", "-q", "-m", "first"]);
    run_git(repo, &["checkout", "-q", "-b", &branch]);

    let query = || {
        let out = lucidos_cmd()
            .args(["hardened", "query"])
            .current_dir(repo)
            .output()
            .expect("lucidos hardened query should run");
        assert!(
            out.status.success(),
            "query failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    std::fs::create_dir_all(repo.join("docs/plans")).unwrap();
    std::fs::write(repo.join("docs/plans/a-plan.md"), "plan").unwrap();
    run_git(repo, &["add", "."]);
    run_git(repo, &["commit", "-q", "-m", "plan"]);
    assert_eq!(query(), "NOT_NEEDED", "a plan-only branch needs no /harden");

    std::fs::write(repo.join("b.rs"), "fn main() {}").unwrap();
    run_git(repo, &["add", "."]);
    run_git(repo, &["commit", "-q", "-m", "code"]);
    assert_eq!(query(), "MISSING", "code beside the plan needs /harden");
}

#[test]
fn changes_list_returns_expected_shape() {
    let out = lucidos_cmd()
        .args(["changes", "list"])
        .output()
        .expect("lucidos changes list should run");
    assert!(
        out.status.success(),
        "changes list failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let body: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("changes list stdout must be JSON");
    assert!(
        body["pending"].is_array(),
        "response must carry a `pending` array (the id source for `apply`): {}",
        serde_json::to_string_pretty(&body).unwrap()
    );
    assert!(
        body["applied"].is_array(),
        "response must carry an `applied` array: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );
    assert!(
        body["total_pending"].is_u64(),
        "response must carry a numeric `total_pending`: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );
}

fn run_git(dir: &std::path::Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("git {} failed: {}", args.join(" "), e));
    assert!(
        out.status.success(),
        "git {} in {} failed: {}",
        args.join(" "),
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn notify_creates_inbox_notification_against_running_workspace() {
    let title = unique_marker("cli-notify-title");
    let message = unique_marker("cli-notify-message");

    let out = lucidos_cmd()
        .args(["notify", "--title", &title, "--message", &message])
        .output()
        .expect("lucidos notify should run");
    assert!(
        out.status.success(),
        "notify failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let body: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("notify stdout must be JSON");
    assert_eq!(body["success"], serde_json::json!(true));
    let returned_id = body["notification_id"]
        .as_str()
        .expect("notification_id must be a string");
    let returned_id = uuid::Uuid::parse_str(returned_id).expect("notification_id must be a UUID");

    let client = crate::support::http_client();
    let url = format!(
        "{}/api/v1/notifications?limit=100",
        crate::support::base_url()
    );
    let resp: serde_json::Value = client
        .get(&url)
        .send()
        .await
        .expect("GET /api/v1/notifications failed")
        .json()
        .await
        .expect("notifications response must be JSON");

    let items = resp["notifications"]
        .as_array()
        .expect("notifications must be an array");
    let found = items
        .iter()
        .find(|n| n["id"].as_str() == Some(returned_id.to_string().as_str()))
        .unwrap_or_else(|| {
            panic!(
                "notification {returned_id} not found in inbox; got: {}",
                serde_json::to_string_pretty(&resp).unwrap()
            )
        });
    assert_eq!(found["title"].as_str(), Some(title.as_str()));
    assert_eq!(found["message"].as_str(), Some(message.as_str()));
}

#[test]
fn notify_rejects_missing_title() {
    let out = lucidos_cmd()
        .args(["notify", "--message", "no title here"])
        .output()
        .expect("lucidos should run");
    assert!(!out.status.success(), "notify without --title must fail");
}

#[test]
fn notify_rejects_missing_message() {
    let out = lucidos_cmd()
        .args(["notify", "--title", "no body here"])
        .output()
        .expect("lucidos should run");
    assert!(!out.status.success(), "notify without --message must fail");
}

#[test]
fn notify_rejects_empty_title_at_engine() {
    let out = lucidos_cmd()
        .args(["notify", "--title", "", "--message", "msg"])
        .output()
        .expect("lucidos should run");
    assert!(
        !out.status.success(),
        "notify with empty --title must fail; stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn notify_endpoint_rejects_whitespace_only_title() {
    let client = crate::support::user_client().await;
    let url = format!("{}/api/v1/notifications", crate::support::base_url());
    let resp = client
        .post(&url)
        .json(&serde_json::json!({
            "title": "   ",
            "message": "ok",
        }))
        .send()
        .await
        .expect("POST /api/v1/notifications failed");
    assert_eq!(
        resp.status().as_u16(),
        400,
        "whitespace-only title must be rejected with 400; body={}",
        resp.text().await.unwrap_or_default()
    );
}

#[test]
fn data_write_announces_the_artifact_against_a_running_workspace() {
    let ws = workspace_path();
    let marker = unique_marker("cli-data-write");
    let rel = format!("artifacts/cli-e2e/{marker}.md");

    let src_dir = tempfile::tempdir().expect("create source dir");
    let src = src_dir.path().join(format!("{marker}.md"));
    std::fs::write(&src, b"# announced\n").expect("write source file");

    let _tree = crate::support::workspace_tree_lock().blocking_read();
    let out = lucidos_cmd()
        .args(["data", "write", &rel, "--from"])
        .arg(&src)
        .output()
        .expect("lucidos data write should run");
    assert!(
        out.status.success(),
        "data write failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("[{marker}.md]({rel})")
    );

    let landed = ws.join("data").join(&rel);
    assert!(
        landed.exists(),
        "expected the file at {}, but it does not exist",
        landed.display()
    );

    let artifact_rel = rel.strip_prefix("artifacts/").expect("artifacts-rooted");
    assert!(
        query_system_event_mentions("ArtifactCreated", "artifact_path", artifact_rel),
        "no ArtifactCreated carrying {artifact_rel}"
    );

    assert!(
        query_system_event_mentions("DataFileWritten", "path", &rel),
        "no DataFileWritten carrying {rel}"
    );
}

fn query_system_event_mentions(event_type: &str, field: &str, value: &str) -> bool {
    let out = lucidos_cmd()
        .args(["events", "query", "--type", event_type, "--limit", "50"])
        .output()
        .expect("lucidos events query should run");
    assert!(
        out.status.success(),
        "query {event_type} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("query stdout must be JSON");
    body.as_array()
        .expect("query response must be an array")
        .iter()
        .any(|ev| ev["payload"]["data"][field].as_str() == Some(value))
}

fn spawn_capturing_server(body: &'static [u8]) -> (u16, std::sync::mpsc::Receiver<String>) {
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
    let port = listener.local_addr().expect("local_addr").port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept the CLI's connection");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .expect("set a read timeout");
        let mut raw: Vec<u8> = Vec::new();
        let mut buf = [0u8; 4096];
        while !request_is_complete(&raw) {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&raw).into_owned());
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
    });
    (port, rx)
}

fn request_is_complete(raw: &[u8]) -> bool {
    let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&raw[..end]).to_lowercase();
    let announced = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    raw.len() >= end + 4 + announced
}

fn captured_headers(request: &str) -> axum::http::HeaderMap {
    let mut headers = axum::http::HeaderMap::new();
    for line in request.lines().skip(1) {
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if let (Ok(name), Ok(value)) = (
            axum::http::HeaderName::from_bytes(name.trim().as_bytes()),
            axum::http::HeaderValue::from_str(value.trim()),
        ) {
            headers.insert(name, value);
        }
    }
    headers
}

#[test]
fn the_cli_carries_the_origin_token_the_engine_minted() {
    use lucidos_engine::api_shared::actor::build_message_origin;
    use lucidos_engine::core::subprocess_origin::{
        init_agent_origin_secret, mint_agent_origin_token, ENV_AGENT_ORIGIN_TOKEN,
        HEADER_AGENT_ORIGIN_TOKEN,
    };
    use lucidos_engine::engine::thread_events::{ActorMode, MessageOrigin};

    let source_thread = uuid::Uuid::new_v4();
    init_agent_origin_secret("lucidos-cli-origin-mirror".to_string());
    let token = mint_agent_origin_token(Some(source_thread), 0, None)
        .expect("a secret is installed, so a token mints");

    let (port, captured) = spawn_capturing_server(br#"{"success":true}"#);
    let summary = unique_marker("cli-origin");
    let out = Command::new(lucidos_bin())
        .env("LUCIDOS_WORKSPACE", workspace_path())
        .env("LUCIDOS_API_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env(ENV_AGENT_ORIGIN_TOKEN, &token)
        .args([
            "events",
            "emit",
            "LucidosCliOriginProbed",
            "--payload",
            "{}",
            "--summary",
            &summary,
        ])
        .output()
        .expect("lucidos events emit should run");
    assert!(
        out.status.success(),
        "emit against the capturing server failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let request = captured
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the CLI must reach the capturing server");
    assert!(
        request.to_lowercase().contains(HEADER_AGENT_ORIGIN_TOKEN),
        "the CLI sent no {HEADER_AGENT_ORIGIN_TOKEN} header, so the engine would \
         stamp its mutations as somebody else. Request was:\n{request}"
    );

    let origin = build_message_origin(
        &captured_headers(&request),
        ActorMode::Human,
        None,
        None,
        None,
        None,
        None,
    );
    match origin {
        Some(MessageOrigin::Api {
            mode,
            source_thread_id,
            ..
        }) => {
            assert_eq!(
                mode,
                ActorMode::Agent,
                "a token-bearing CLI call must stamp as the agent, never as the user"
            );
            assert_eq!(
                source_thread_id,
                Some(source_thread),
                "the spawning thread must survive the hop through the CLI"
            );
        }
        other => panic!("expected Api {{ mode: Agent }}, got {other:?}; request was:\n{request}"),
    }
}

#[test]
fn codex_command_hook_sends_the_signed_origin_and_honors_the_engine_refusal() {
    use lucidos_engine::core::subprocess_origin::{
        init_agent_origin_secret, mint_agent_origin_token, subprocess_origin, SubprocessOrigin,
        ENV_AGENT_ORIGIN_TOKEN,
    };
    use std::io::Write as _;
    use std::process::Stdio;

    let source_thread = uuid::Uuid::new_v4();
    init_agent_origin_secret("lucidos-cli-origin-hook-test".to_string());
    let token = mint_agent_origin_token(Some(source_thread), 0, None).unwrap();
    let (port, captured) = spawn_capturing_server(br#""Review command refused by engine""#);
    let mut child = lucidos_cmd()
        .env("LUCIDOS_API_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env(ENV_AGENT_ORIGIN_TOKEN, token)
        .arg("command-deny-hook")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let command = "touch unexpected.txt";
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            serde_json::json!({"tool_name": "Bash", "tool_input": {"command": command}})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        "Review command refused by engine"
    );
    let request = captured
        .recv_timeout(std::time::Duration::from_secs(20))
        .unwrap();
    assert!(request.starts_with("POST /api/v1/internal/command-deny-check HTTP/1.1\r\n"));
    assert!(matches!(
        subprocess_origin(&captured_headers(&request)),
        SubprocessOrigin::Subprocess { source_thread_id: Some(id), .. } if id == source_thread
    ));
    let (_, body) = request.split_once("\r\n\r\n").unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body).unwrap(),
        serde_json::json!({"command": command, "require_origin": true, "tool_name": "Bash"})
    );
}

fn forged_device_actor() -> serde_json::Value {
    serde_json::json!({"kind": "device", "device_id": "forged-device"})
}

async fn stored_actor(summary: &str) -> serde_json::Value {
    let pool = sqlx::PgPool::connect(&crate::support::db_url())
        .await
        .expect("connect to the e2e workspace database");
    let actor: serde_json::Value =
        sqlx::query_scalar("SELECT payload->'actor' FROM events WHERE payload->>'summary' = $1")
            .bind(summary)
            .fetch_one(&pool)
            .await
            .expect("the emitted event is stored");
    pool.close().await;
    actor
}

async fn emit_as_device(
    summary: &str,
    payload_actor: Option<serde_json::Value>,
    app: Option<&str>,
) {
    let mut payload = serde_json::json!({ "summary": summary });
    if let Some(actor) = payload_actor {
        payload["actor"] = actor;
    }
    let mut request = crate::support::user_client()
        .await
        .post(format!("{}/api/v1/events/emit", crate::support::base_url()))
        .json(&serde_json::json!({ "event_type": "E2eActorProbed", "payload": payload }));
    if let Some(app_id) = app {
        request = request.header("x-lucidos-app-id", app_id);
    }
    let resp = request.send().await.expect("emit request failed");
    assert_eq!(resp.status(), 200, "events/emit should accept the event");
}

#[tokio::test]
async fn a_cli_emit_cannot_forge_its_actor() {
    let summary = unique_marker("cli-forged-actor");
    let payload = serde_json::json!({ "actor": forged_device_actor() }).to_string();
    let out = lucidos_cmd()
        .args([
            "events",
            "emit",
            "E2eActorProbed",
            "--summary",
            &summary,
            "--payload",
        ])
        .arg(&payload)
        .output()
        .expect("lucidos events emit should run");
    assert!(
        out.status.success(),
        "emit failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    let actor = stored_actor(&summary).await;
    assert_eq!(
        actor["kind"], "unattested_caller",
        "the CLI's own identity, not the payload's: {actor}"
    );
    assert_eq!(
        actor["claimed_local_token"], true,
        "the CLI claims the machine-local token and no device: {actor}"
    );
}

#[tokio::test]
async fn an_http_emit_cannot_forge_its_actor() {
    let summary = unique_marker("http-forged-actor");
    emit_as_device(&summary, Some(forged_device_actor()), None).await;

    let actor = stored_actor(&summary).await;
    assert_eq!(actor["kind"], "device");
    assert_eq!(
        actor["device_id"],
        crate::support::E2E_DEVICE_ID,
        "the calling device, not the one the payload named: {actor}"
    );
}

#[tokio::test]
async fn an_app_frame_emit_reads_as_its_device() {
    let summary = unique_marker("app-frame-actor");
    emit_as_device(&summary, None, Some("habit-tracker")).await;

    let actor = stored_actor(&summary).await;
    assert_eq!(actor["kind"], "device", "{actor}");
    assert_eq!(actor["device_id"], crate::support::E2E_DEVICE_ID);
}
