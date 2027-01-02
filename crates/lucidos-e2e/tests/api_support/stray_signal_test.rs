use crate::support::{base_url, db_url, http_client, workspace_path};
use std::time::{Duration, Instant};

const OPAQUE: &str = "opaque-positional-e2e-51d0";

#[tokio::test]
async fn a_stray_sigterm_is_ignored_and_names_its_sender() {
    let pid_file = workspace_path().join(".lucidos/engine.pid");
    let engine_pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap_or_else(|err| panic!("read {}: {err}", pid_file.display()))
        .trim()
        .parse()
        .expect("the engine pid file holds a pid");
    let mut sender = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("kill -TERM {engine_pid}; sleep 1"))
        .arg(OPAQUE)
        .spawn()
        .expect("spawn the sender");
    let sender_pid = sender.id() as i64;

    let pool = sqlx::PgPool::connect(&db_url()).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let data: serde_json::Value = loop {
        let found: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload->'data' FROM events WHERE event_type = 'StraySignalReceived' \
             AND (payload->'data'->>'sender_pid')::bigint = $1 \
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(sender_pid)
        .fetch_optional(&pool)
        .await
        .unwrap();
        if let Some(data) = found {
            break data;
        }
        assert!(
            Instant::now() < deadline,
            "no StraySignalReceived for the sender"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert!(sender.wait().unwrap().success());

    assert_eq!(data["signal"], "SIGTERM");
    assert_eq!(data["chain"]["outcome"], "resolved", "{data}");
    let hops = data["chain"]["hops"].as_array().unwrap();
    assert_eq!(hops[0]["pid"], sender_pid);
    assert_eq!(hops[0]["parent_pid"], std::process::id() as i64);
    assert_eq!(hops[1]["pid"], std::process::id() as i64);
    assert!(
        !data.to_string().contains(OPAQUE),
        "argv never reaches the event"
    );

    http_client()
        .get(format!("{}/api/v1/health", base_url()))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .expect("the engine still serves after a SIGTERM");
}
