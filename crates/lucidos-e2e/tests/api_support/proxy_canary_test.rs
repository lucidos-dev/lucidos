use crate::support::{
    base_url, db_url, unique_marker, user_client, with_owner_approval_stamp, workspace_path,
    E2E_DEVICE_ID,
};
use base64::Engine as _;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

fn leak_forms(canary: &str) -> Vec<String> {
    vec![
        canary.to_string(),
        base64::engine::general_purpose::STANDARD.encode(canary),
        canary.replace('-', "%2D"),
    ]
}

fn find_leak(text: &str, canary: &str) -> Option<String> {
    leak_forms(canary)
        .into_iter()
        .find(|form| text.contains(form))
}

async fn spawn_echo_upstream() -> (String, Arc<Mutex<Vec<String>>>) {
    use axum::{routing::any, Router};
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen_by_handler = seen.clone();
    let app = Router::new().fallback(any(move |headers: axum::http::HeaderMap| {
        let seen = seen_by_handler.clone();
        async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            seen.lock().unwrap().push(auth.clone());
            format!("you sent: {auth}")
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

async fn store_credential(name: &str, secret: &str, base: &str) {
    let created: Value = user_client()
        .await
        .post(format!("{}/api/v1/credentials", base_url()))
        .json(&json!({
            "service_name": name,
            "auth_type": "bearer",
            "auth_value": secret,
            "base_urls": [base],
        }))
        .send()
        .await
        .expect("create failed")
        .json()
        .await
        .expect("create is JSON");
    assert_eq!(created["success"], true, "{created}");
}

async fn run_turn(pool: &sqlx::PgPool, marker: &str, message: String) -> (uuid::Uuid, String) {
    let resp = user_client()
        .await
        .post(format!("{}/api/v1/chat/stream", base_url()))
        .json(&json!({ "message": message, "mode": "human" }))
        .send()
        .await
        .expect("chat request failed");
    assert_eq!(resp.status(), 200);
    let thread_id = crate::support::poll_thread_summary_by_marker(pool, marker, 25)
        .await
        .thread_id;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let done: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE aggregate = 'thread' AND aggregate_id = $1 \
               AND event_type IN ('ResponseGenerated', 'ResponseFailed', 'ResponseAborted')",
        )
        .bind(thread_id.to_string())
        .fetch_one(pool)
        .await
        .expect("DB query failed");
        if done > 0 {
            break;
        }
        allow_open_cards(pool, thread_id).await;
        assert!(std::time::Instant::now() < deadline, "the turn never ended");
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    let payloads: Vec<String> = sqlx::query_scalar(
        "SELECT payload::text FROM events WHERE aggregate = 'thread' AND aggregate_id = $1",
    )
    .bind(thread_id.to_string())
    .fetch_all(pool)
    .await
    .expect("DB query failed");
    (thread_id, payloads.join("\n"))
}

async fn allow_open_cards(pool: &sqlx::PgPool, thread_id: uuid::Uuid) {
    let open: Vec<String> = sqlx::query_scalar(
        "SELECT payload->>'request_id' FROM events WHERE aggregate = 'thread' \
           AND aggregate_id = $1 AND event_type = 'CommandPermissionRequested' \
           AND payload->>'request_id' NOT IN (SELECT payload->>'request_id' FROM events \
             WHERE aggregate = 'thread' AND aggregate_id = $1 \
               AND event_type = 'CommandPermissionResolved')",
    )
    .bind(thread_id.to_string())
    .fetch_all(pool)
    .await
    .expect("DB query failed");
    let thread_str = thread_id.to_string();
    for request_id in open {
        let binding = lucidos_gateway_stamp::owner_approval::OwnerApprovalBinding {
            card_kind:
                lucidos_gateway_stamp::owner_approval::OwnerApprovalCardKind::CommandPermission,
            thread_id: &thread_str,
            card_or_request_id: &request_id,
            decision: "allow",
            persist_scope: "",
            always_deny: false,
        };
        let _ = with_owner_approval_stamp(
            user_client()
                .await
                .post(format!("{}/api/v1/command-permission/consent", base_url())),
            E2E_DEVICE_ID,
            &binding,
        )
        .json(&json!({ "request_id": request_id, "allowed": true }))
        .send()
        .await;
    }
}

fn exhaust_since(since: std::time::SystemTime) -> String {
    let mut out = String::new();
    let mut stack = vec![workspace_path().join(".lucidos/exhaust")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|m| m >= since)
            {
                out.push_str(&String::from_utf8_lossy(
                    &std::fs::read(&path).unwrap_or_default(),
                ));
            }
        }
    }
    out
}

async fn assert_no_leak(
    pool: &sqlx::PgPool,
    canary: &str,
    raw_stdout_rel: &str,
    marker: &str,
    tool_call: String,
    seen: &Arc<Mutex<Vec<String>>>,
) {
    let since = std::time::SystemTime::now();
    let (thread_id, events) = run_turn(pool, marker, format!("{marker} {tool_call}")).await;

    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|auth| auth == &format!("Bearer {canary}")),
        "the upstream never got the credential, so nothing was proven"
    );
    let raw_path = workspace_path().join(raw_stdout_rel);
    let raw = std::fs::read_to_string(&raw_path)
        .unwrap_or_else(|e| panic!("the child wrote no raw stdout at {raw_stdout_rel}: {e}"));
    assert!(raw.contains("you sent: "), "the call never answered: {raw}");
    assert_eq!(find_leak(&raw, canary), None, "raw stdout leaked: {raw}");
    assert_eq!(
        find_leak(&events, canary),
        None,
        "an event of thread {thread_id} leaked the secret"
    );
    assert_eq!(
        find_leak(&exhaust_since(since), canary),
        None,
        "exhaust leaked"
    );
    let _ = std::fs::remove_file(raw_path);
}

#[tokio::test]
async fn a_cli_child_reaches_a_credential_without_ever_holding_it() {
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let (upstream, seen) = spawn_echo_upstream().await;
    let canary = unique_marker("proxy-canary-cli");
    store_credential(&unique_marker("e2e-proxy-cli"), &canary, &upstream).await;

    let marker = unique_marker("api-proxy-canary-cli");
    let raw_rel = format!(".lucidos/tmp/{marker}.out");
    let raw_abs = workspace_path().join(&raw_rel);
    let command = format!(
        "mkdir -p '{dir}' && '{bin}' proxy --url {upstream}/whoami | tee '{raw}'",
        dir = raw_abs.parent().unwrap().display(),
        bin = crate::lucidos_cli_test::lucidos_bin().display(),
        raw = raw_abs.display()
    );
    let call = format!(
        "MOCK_TOOL_CALL: run_bash {}",
        json!({ "command": command, "description": "call the mock through the proxy" })
    );
    assert_no_leak(&pool, &canary, &raw_rel, &marker, call, &seen).await;
}

#[tokio::test]
async fn a_python_child_reaches_a_credential_without_ever_holding_it() {
    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let (upstream, seen) = spawn_echo_upstream().await;
    let canary = unique_marker("proxy-canary-py");
    store_credential(&unique_marker("e2e-proxy-py"), &canary, &upstream).await;

    let marker = unique_marker("api-proxy-canary-py");
    let raw_rel = format!(".lucidos/tmp/{marker}.out");
    let raw_abs = workspace_path().join(&raw_rel);
    let code = format!(
        "import os, ssl, urllib.parse, urllib.request\n\
         target = urllib.parse.quote('{upstream}/whoami', safe='')\n\
         ctx = ssl._create_unverified_context()\n\
         body = urllib.request.urlopen('{}/api/v1/proxy-url?url=' + target, context=ctx).read().decode()\n\
         os.makedirs(os.path.dirname('{raw}'), exist_ok=True)\n\
         open('{raw}', 'w').write(body)\n\
         print(body)\n",
        base_url(),
        raw = raw_abs.display()
    );
    let call = format!(
        "MOCK_TOOL_CALL: run_python {}",
        json!({ "code": code, "description": "call the mock through the proxy" })
    );
    assert_no_leak(&pool, &canary, &raw_rel, &marker, call, &seen).await;
}
