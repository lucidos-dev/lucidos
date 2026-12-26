use axum::http::HeaderMap;
use lucidos_gateway_stamp::workspace_operation::{
    NOT_OWNING_AGENT, PROTOCOL_HEADER, PROTOCOL_VERSION,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<(HeaderMap, Value)>>>;

async fn source() -> (u16, Seen) {
    source_with_status(axum::http::StatusCode::OK).await
}

async fn source_with_status(status: axum::http::StatusCode) -> (u16, Seen) {
    source_with_protocol(status, Some(PROTOCOL_VERSION)).await
}

async fn source_with_protocol(
    status: axum::http::StatusCode,
    protocol: Option<&'static str>,
) -> (u16, Seen) {
    let seen: Seen = Default::default();
    let record = seen.clone();
    let app = axum::Router::new().route(
        "/api/v1/workspace-operations",
        axum::routing::post(
            move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                let record = record.clone();
                async move {
                    record.lock().unwrap().push((headers, body.clone()));
                    let reply = if body["operation"]["kind"] == "spawn" {
                        json!({"thread_id":body["operation"]["body"]["thread_id"]})
                    } else if body["operation"]["request"]["kind"] == "thread-liveness" {
                        json!({"state":"working", "status":"running"})
                    } else if status == axum::http::StatusCode::FORBIDDEN {
                        json!({"reason": NOT_OWNING_AGENT})
                    } else {
                        json!({"from":"target", "kind":body["operation"]["request"]["kind"]})
                    };
                    use axum::response::IntoResponse;
                    let mut response = (status, axum::Json(reply)).into_response();
                    if let Some(protocol) = protocol {
                        response
                            .headers_mut()
                            .insert(PROTOCOL_HEADER, protocol.parse().unwrap());
                    }
                    response
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (port, seen)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_or_unsupported_source_protocol_requires_an_upgrade_without_fallback() {
    for protocol in [None, Some("999")] {
        let (port, seen) = source_with_protocol(axum::http::StatusCode::OK, protocol).await;
        let dir = tempfile::tempdir().unwrap();
        let output = cli(port, dir.path())
            .args([
                "threads",
                "messages",
                "--to",
                "target@cloud",
                "--thread",
                "thread-1",
            ])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains("Upgrade the caller's source workspace engine"));
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .filter(|(_, request)| request["operation"]["request"]["kind"] == "thread-messages")
                .count(),
            1
        );
    }
}

fn cli(port: u16, dir: &std::path::Path) -> std::process::Command {
    let workspace = dir.join("source");
    std::fs::create_dir_all(workspace.join(".lucidos")).unwrap();
    std::fs::write(
        workspace.join(".lucidos/ports"),
        format!("API_PORT={port}\nPROTO=http\n"),
    )
    .unwrap();
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_lucidos"));
    command
        .env_clear()
        .env("HOME", dir)
        .env("LUCIDOS_PRIVATE_DIR", dir.join("private"))
        .env("LUCIDOS_WORKSPACE", workspace)
        .env("LUCIDOS_WORKSPACES_ROOT", dir.join("no-target-directories"))
        .env("LUCIDOS_API_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env("LUCIDOS_AGENT_ORIGIN_TOKEN", "source-origin-token")
        .env("LUCIDOS_THREAD_ID", "00000000-0000-0000-0000-000000000001");
    command
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_and_discovery_use_the_source_engine_and_keep_stdout_json() {
    let (port, seen) = source().await;
    let dir = tempfile::tempdir().unwrap();
    for (args, kind) in [
        (
            vec!["workspaces", "targets", "--via", "routing-gateway"],
            "workspace-targets",
        ),
        (
            vec![
                "threads",
                "messages",
                "--via",
                "routing-gateway",
                "--to",
                "target@cloud",
                "--thread",
                "thread-1",
            ],
            "thread-messages",
        ),
        (
            vec![
                "events",
                "query",
                "--via",
                "routing-gateway",
                "--to",
                "target@cloud",
                "--thread-id",
                "thread-1",
                "--type",
                "MessageReceived",
                "--limit",
                "7",
            ],
            "events",
        ),
        (
            vec![
                "intelligence-ladder",
                "--via",
                "routing-gateway",
                "--to",
                "target@cloud",
                "--thread",
                "thread-1",
                "--json",
            ],
            "intelligence-ladder",
        ),
    ] {
        let output = cli(port, dir.path()).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["kind"], kind);
        if kind == "events" || kind == "thread-messages" {
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("# thread: working"));
            assert!(stderr.contains("# hint: For thread verdicts"), "{stderr}");
        }
    }
    let seen = seen.lock().unwrap();
    assert!(seen.len() >= 6);
    for (headers, request) in seen.iter() {
        assert_eq!(
            headers["x-lucidos-agent-origin-token"],
            "source-origin-token"
        );
        assert_eq!(request["via"], "routing-gateway");
        assert_eq!(request["operation"]["kind"], "read");
    }
    let event_request = seen
        .iter()
        .find(|(_, body)| body["operation"]["request"]["kind"] == "events")
        .unwrap();
    assert_eq!(
        event_request.1["operation"]["request"]["thread_id"],
        "thread-1"
    );
    assert_eq!(
        event_request.1["operation"]["request"]["query"]["limit"],
        "7"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routed_spawn_never_resolves_a_target_directory() {
    let (port, seen) = source().await;
    let dir = tempfile::tempdir().unwrap();
    let output = cli(port, dir.path())
        .args([
            "spawn-thread",
            "--via",
            "routing-gateway",
            "--to",
            "target@cloud",
            "--message",
            "- Start a task",
            "--title",
            "[draft] Routed task",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].1["operation"]["kind"], "spawn");
    assert_eq!(seen[0].1["to"], "target@cloud");
    assert_eq!(seen[0].1["operation"]["body"]["message"], "- Start a task");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["title"], "[draft] Routed task");
    assert_eq!(result["via"], "routing-gateway");
    assert_eq!(result["to"], "target@cloud");
    assert_eq!(
        result["thread_id"],
        seen[0].1["operation"]["body"]["thread_id"]
    );
    let thread_id = result["thread_id"].as_str().unwrap();
    assert_eq!(result["link"], format!("thread:target@cloud/{thread_id}"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routed_spawn_refusal_is_not_retried_or_posted_directly() {
    let (port, seen) = source_with_status(axum::http::StatusCode::FORBIDDEN).await;
    let dir = tempfile::tempdir().unwrap();
    let output = cli(port, dir.path())
        .args([
            "spawn-thread",
            "--to",
            "target@cloud",
            "--message",
            "Start a task",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("403"));
    assert!(output.stdout.is_empty());
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsupported_writes_and_ambient_remote_ladders_fail_before_any_request() {
    let (port, seen) = source().await;
    let dir = tempfile::tempdir().unwrap();
    for args in [
        vec![
            "events",
            "emit",
            "AnalysisCompleted",
            "--payload",
            "{}",
            "--summary",
            "test",
            "--via",
            "routing-gateway",
            "--to",
            "target@cloud",
        ],
        vec![
            "threads",
            "archive",
            "--thread",
            "thread-1",
            "--via",
            "routing-gateway",
            "--to",
            "target@cloud",
        ],
        vec![
            "intelligence-ladder",
            "--via",
            "routing-gateway",
            "--to",
            "target@cloud",
        ],
    ] {
        let output = cli(port, dir.path()).args(args).output().unwrap();
        assert!(!output.status.success());
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changes_apply_prints_the_deferred_build_outcome() {
    let reply = json!({
        "status": "applied",
        "version_build": "deferred",
        "deferred_coding_threads": 2,
        "message": "Applied. The new version waits for 2 coding threads to finish."
    });
    let served = reply.clone();
    let app = axum::Router::new().route(
        "/api/v1/changes/:id/apply",
        axum::routing::post(move || {
            let served = served.clone();
            async move { axum::Json(served) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let output = cli(port, dir.path())
        .args(["changes", "apply", "11111111-1111-1111-1111-111111111111"])
        .output()
        .unwrap();
    server.abort();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        reply
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mutating_verbs_with_a_workspace_travel_as_one_closed_act() {
    let (port, seen) = source().await;
    let dir = tempfile::tempdir().unwrap();
    let cases: Vec<(Vec<&str>, Value)> = vec![
        (
            vec!["threads", "archive", "--thread", "t-1"],
            json!({"action":"thread-archive","thread_id":"t-1"}),
        ),
        (
            vec!["threads", "cancel", "--thread", "t-1"],
            json!({"action":"thread-cancel","thread_id":"t-1"}),
        ),
        (
            vec![
                "threads",
                "answer",
                "--thread",
                "t-1",
                "--tool-use-id",
                "tu-1",
                "--option",
                "a",
            ],
            json!({"action":"card-answer","thread_id":"t-1","tool_use_id":"tu-1","option_id":"a"}),
        ),
        (
            vec!["db", "exec", "--sql", "DELETE FROM pinned_apps"],
            json!({"action":"db-exec","sql":"DELETE FROM pinned_apps"}),
        ),
        (
            vec!["db", "query", "--sql", "SELECT 1"],
            json!({"action":"db-query","sql":"SELECT 1"}),
        ),
        (
            vec!["changes", "discard", "c-1"],
            json!({"action":"change-discard","change_id":"c-1"}),
        ),
        (
            vec!["data", "delete", "artifacts/old.md"],
            json!({"action":"data-delete","path":"artifacts/old.md"}),
        ),
        (
            vec![
                "preferences",
                "set",
                "--key",
                "sample_key",
                "--value",
                "\"English\"",
            ],
            json!({"action":"preference-set","key":"sample_key","value":"\"English\""}),
        ),
    ];
    for (args, request) in cases {
        let output = cli(port, dir.path())
            .args(&args)
            .args(["--workspace", "made"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let (_, body) = seen.lock().unwrap().pop().unwrap();
        assert_eq!(body["to"], "made", "{args:?}");
        assert_eq!(body["operation"]["kind"], "act", "{args:?}");
        assert_eq!(body["operation"]["request"], request, "{args:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap()["from"],
            "target"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routed_act_the_target_declines_fails_the_command() {
    let app = axum::Router::new().route(
        "/api/v1/workspace-operations",
        axum::routing::post(|| async {
            use axum::response::IntoResponse;
            let mut response =
                axum::Json(json!({"success": false, "error": "Preference 'x' not found"}))
                    .into_response();
            response
                .headers_mut()
                .insert(PROTOCOL_HEADER, PROTOCOL_VERSION.parse().unwrap());
            response
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let output = cli(port, dir.path())
        .args(["preferences", "reset", "--key", "x", "--workspace", "made"])
        .output()
        .unwrap();
    server.abort();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("not found"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routed_data_write_carries_the_bytes_inside_the_act() {
    use std::io::Write as _;
    let (port, seen) = source().await;
    let dir = tempfile::tempdir().unwrap();
    let mut child = cli(port, dir.path())
        .args(["data", "write", "artifacts/note.md", "--workspace", "made"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"hello").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (_, body) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(
        body["operation"]["request"],
        json!({"action":"data-write","path":"artifacts/note.md","content_base64":"aGVsbG8="})
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acts_outside_the_closed_set_fail_before_any_request() {
    let (port, seen) = source().await;
    let dir = tempfile::tempdir().unwrap();
    for args in [
        vec!["data", "path", "artifacts/x.md", "--workspace", "made"],
        vec!["db", "query", "--sql", "SELECT 1"],
        vec!["db", "query", "--sql", "  ", "--workspace", "made"],
        vec![
            "preferences",
            "get",
            "--device-id",
            "d-1",
            "--workspace",
            "made",
        ],
        vec!["changes", "list", "--my-sub-threads", "--workspace", "made"],
        vec![
            "threads",
            "archive",
            "--thread",
            "current",
            "--workspace",
            "made",
        ],
        vec!["changes", "discard", "c-1", "--workspace", "made@cloud"],
        vec![
            "changes",
            "discard",
            "c-1",
            "--via",
            "other",
            "--workspace",
            "made",
        ],
    ] {
        let output = cli(port, dir.path()).args(&args).output().unwrap();
        assert!(!output.status.success(), "{args:?}");
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_snapshot_verb_naming_another_workspace_travels_as_an_act() {
    let (port, seen) = source().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspaces");
    std::fs::create_dir_all(root.join("made/.lucidos")).unwrap();
    std::fs::write(root.join("made/.lucidos/ports"), "API_PORT=1\nPROTO=http\n").unwrap();
    let output = cli(port, dir.path())
        .env("LUCIDOS_WORKSPACES_ROOT", &root)
        .args(["snapshot", "list", "--workspace", "made", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (headers, body) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(body["to"], "made");
    assert_eq!(
        body["operation"]["request"],
        json!({"action":"snapshot-list"})
    );
    assert_eq!(
        headers["x-lucidos-agent-origin-token"],
        "source-origin-token"
    );
    for args in [
        vec!["snapshot", "delete", "snap_00000000000000000000000000"],
        vec!["snapshot", "create", "--wait"],
    ] {
        let output = cli(port, dir.path())
            .env("LUCIDOS_WORKSPACES_ROOT", &root)
            .args(&args)
            .args(["--workspace", "made"])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_snapshot_verb_in_a_workspace_this_one_did_not_create_calls_it_directly() {
    let direct: Seen = Default::default();
    let record = direct.clone();
    let made = axum::Router::new().route(
        "/api/v1/snapshots",
        axum::routing::any(move |method: axum::http::Method, headers: HeaderMap| {
            let record = record.clone();
            async move {
                record
                    .lock()
                    .unwrap()
                    .push((headers, json!(method.as_str())));
                axum::Json(json!({"snapshots": []}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let made_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, made).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspaces");
    std::fs::create_dir_all(root.join("user-made/.lucidos")).unwrap();
    std::fs::write(
        root.join("user-made/.lucidos/ports"),
        format!("API_PORT={made_port}\nPROTO=http\n"),
    )
    .unwrap();
    let run = |port: u16, token: bool, verb: &[&str]| {
        let mut command = cli(port, dir.path());
        if !token {
            command.env_remove("LUCIDOS_AGENT_ORIGIN_TOKEN");
        }
        command
            .env_remove("LUCIDOS_API_BASE_URL")
            .env("LUCIDOS_WORKSPACES_ROOT", &root)
            .args(["snapshot"])
            .args(verb)
            .args(["--workspace", "user-made", "--json"])
            .output()
            .unwrap()
    };
    use axum::http::StatusCode;
    for (status, verb, falls_back) in [
        (StatusCode::FORBIDDEN, "list", true),
        (StatusCode::NOT_FOUND, "list", true),
        (StatusCode::CONFLICT, "list", true),
        (StatusCode::BAD_GATEWAY, "list", true),
        (StatusCode::CONFLICT, "create", true),
        (StatusCode::BAD_GATEWAY, "create", false),
    ] {
        let (port, seen) = source_with_status(status).await;
        direct.lock().unwrap().clear();
        let output = run(port, true, &[verb]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.success(),
            falls_back,
            "{status} {verb}: {stderr}"
        );
        let expected = if falls_back {
            vec![if verb == "list" { "GET" } else { "POST" }]
        } else {
            vec![]
        };
        let methods: Vec<_> = direct
            .lock()
            .unwrap()
            .iter()
            .map(|(_, m)| m.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(methods, expected, "{status} {verb}");
        assert_eq!(seen.lock().unwrap().len(), 1, "{status} {verb} asks once");
    }
    let (port, seen) = source_with_status(StatusCode::FORBIDDEN).await;
    direct.lock().unwrap().clear();
    assert!(run(port, false, &["list"]).status.success());
    assert_eq!(direct.lock().unwrap().len(), 1);
    assert!(
        seen.lock().unwrap().is_empty(),
        "only the token holder asks"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restoring_the_callers_own_workspace_is_refused_before_any_routing() {
    let seen: Seen = Default::default();
    let record = seen.clone();
    let app = axum::Router::new()
        .route(
            "/api/v1/snapshots/restore-caller",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "workspace_id": "own-ws",
                    "source_thread_id": "00000000-0000-0000-0000-000000000001",
                }))
            }),
        )
        .route(
            "/api/v1/workspace-operations",
            axum::routing::post(
                move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                    let record = record.clone();
                    async move {
                        record.lock().unwrap().push((headers, body));
                        axum::Json(json!({"success": true}))
                    }
                },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let output = cli(port, dir.path())
        .env("LUCIDOS_GATEWAY_PORT", port.to_string())
        .args([
            "snapshot",
            "restore",
            "snap_00000000000000000000000000",
            "--workspace",
            "own-ws",
            "--expected-workspace-id",
            "own-ws",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("snapshot_restore_own_workspace_refused")
    );
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ladder_edit_with_a_workspace_travels_as_one_act_and_never_edits_the_callers_ladder() {
    let (port, seen) = source().await;
    let dir = tempfile::tempdir().unwrap();
    let cases: Vec<(Vec<&str>, Value)> = vec![
        (
            vec!["set-default", "--surface", "pi", "gpt=medium"],
            json!({"kind":"set-default","model":"gpt","effort":"medium"}),
        ),
        (
            vec!["set-rungs", "--surface", "pi", "a=low", "b=high"],
            json!({"kind":"set-rungs","rungs":[
                {"model":"a","effort":"low"},{"model":"b","effort":"high"}]}),
        ),
        (
            vec!["remove-model", "--surface", "codex", "m"],
            json!({"kind":"remove-model","model":"m"}),
        ),
        (vec!["sort", "--surface", "chat"], json!({"kind":"sort"})),
    ];
    for (args, edit) in cases {
        let output = cli(port, dir.path())
            .arg("intelligence-ladder")
            .args(&args)
            .args(["--reason", "why", "--to", "desk"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let (_, body) = seen.lock().unwrap().pop().unwrap();
        assert_eq!(body["to"], "desk", "{args:?}");
        assert_eq!(body["via"], Value::Null, "{args:?}");
        assert_eq!(body["operation"]["kind"], "act", "{args:?}");
        let request = &body["operation"]["request"];
        assert_eq!(request["action"], "intelligence-ladder-edit", "{args:?}");
        assert_eq!(request["surface"], args[2], "{args:?}");
        assert_eq!(request["reason"], "why", "{args:?}");
        assert_eq!(request["edit"], edit, "{args:?}");
    }
}

/// Run a routed `sort` against a source engine that answers `reply`.
async fn routed_ladder_sort(
    status: axum::http::StatusCode,
    reply: &'static str,
    marked: bool,
) -> std::process::Output {
    let app = axum::Router::new().route(
        "/api/v1/workspace-operations",
        axum::routing::post(move || async move {
            use axum::response::IntoResponse;
            let mut response = (status, reply).into_response();
            if marked {
                response
                    .headers_mut()
                    .insert(PROTOCOL_HEADER, PROTOCOL_VERSION.parse().unwrap());
            }
            response
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let output = cli(port, dir.path())
        .args([
            "intelligence-ladder",
            "sort",
            "--surface",
            "pi",
            "--to",
            "desk",
        ])
        .output()
        .unwrap();
    server.abort();
    output
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routed_ladder_edit_without_a_grant_prints_the_request_id() {
    let output = routed_ladder_sort(
        axum::http::StatusCode::FORBIDDEN,
        r#"{"error":"Ask first.","reason":"permission_required","request_id":"permission-request:abc"}"#,
        true,
    )
    .await;
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("`permission-request:abc`"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routed_ladder_edit_succeeds_only_on_a_typed_reply() {
    let ok = axum::http::StatusCode::OK;
    for (reply, marked) in [("<html>hello</html>", true), (r#"{"rungs":[]}"#, false)] {
        let output = routed_ladder_sort(ok, reply, marked).await;
        assert!(!output.status.success(), "{reply}");
        assert!(output.stdout.is_empty(), "{reply}");
    }
    let output = routed_ladder_sort(ok, r#"{"rungs":[]}"#, true).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ladder_edit_through_another_gateway_fails_before_any_request() {
    let (port, seen) = source().await;
    let dir = tempfile::tempdir().unwrap();
    for route in [
        vec!["--to", "desk@cloud"],
        vec!["--via", "routing-gateway", "--to", "desk"],
        vec!["--via", "routing-gateway"],
    ] {
        let output = cli(port, dir.path())
            .args(["intelligence-ladder", "sort", "--surface", "pi"])
            .args(&route)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{route:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("An act reaches only"),
            "{route:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert!(seen.lock().unwrap().is_empty());
}
