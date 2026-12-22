use super::*;
use crate::core::secret_store::{PushAuth, Secret};
use crate::test_support::{setup_test_db, teardown_test_db, MockEventEmitter};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

async fn gateway(
    replies: Vec<(&'static str, Option<&'static str>, &'static str, String)>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind((lucidos_local_token::client::LOOPBACK_HOST, 0))
        .await
        .unwrap();
    let origin =
        lucidos_local_token::client::engine_origin("http", listener.local_addr().unwrap().port());
    let task = tokio::spawn(async move {
        for (path, etag, status, body) in replies {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim(), format!("GET {path} HTTP/1.1"));
            let mut conditional = None;
            loop {
                line.clear();
                stream.read_line(&mut line).await.unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("if-none-match") {
                        conditional = Some(value.trim().to_owned());
                    }
                }
            }
            assert_eq!(
                conditional.as_deref(),
                etag,
                "the opaque validator is sent verbatim"
            );
            let content_type = if body.starts_with('<') {
                "text/html; charset=utf-8"
            } else {
                "application/json"
            };
            stream.get_mut().write_all(format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}", body.len(),
            ).as_bytes()).await.unwrap();
        }
    });
    (origin, task)
}

#[tokio::test]
async fn gateway_devices_first_answer_purges_then_signal_updates_approval_and_304_is_quiet() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    sqlx::query("INSERT INTO devices (id, push_enabled) VALUES ('revoked-phone', true)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO push_subscriptions (endpoint, p256dh, auth, device_id) VALUES ('https://example.test/phone', 'key', $1, 'revoked-phone')")
        .bind(Secret::<PushAuth>::new("auth")).execute(&pool).await.unwrap();
    let first = json!({
        "version": "\"4-0-opaque\"", "tombstones": [{"kind":"paired-here", "id":"revoked-phone"}],
        "devices": [{"id":"other", "approval":"none", "access": {"kind":"paired-here",
                     "paired_at":"2026-12-20T12:00:00Z", "last_seen_at":"2026-12-21T12:00:00Z", "stale":false}}]
    });
    let mut changed = first.clone();
    changed["version"] = json!("\"4-1-different\"");
    changed["devices"][0]["approval"] = json!("passkey");
    let (origin, gateway) = gateway(vec![
        (DIRECTORY_PATH, None, "200 OK", first.to_string()),
        (
            DIRECTORY_PATH,
            Some("\"4-0-opaque\""),
            "200 OK",
            changed.to_string(),
        ),
        (
            DIRECTORY_PATH,
            Some("\"4-1-different\""),
            "304 Not Modified",
            String::new(),
        ),
    ])
    .await;
    let cache = Cache::default();
    let client = client().unwrap();
    let boot = cache
        .refresh_at(&pool, &bus, &client, &origin)
        .await
        .unwrap();
    assert!(boot.revoked("revoked-phone"));
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM push_subscriptions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        remaining, 0,
        "revocation logged while the engine was down is reconciled on the first answer"
    );
    let signal = cache
        .refresh_at(&pool, &bus, &client, &origin)
        .await
        .unwrap();
    assert_eq!(
        signal.of("other").unwrap().approval,
        Some(Approval::Passkey)
    );
    let unchanged = cache
        .refresh_at(&pool, &bus, &client, &origin)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&signal, &unchanged));
    let events: Vec<String> = sqlx::query_scalar("SELECT event_type FROM events WHERE event_type IN ('DeviceAccessChanged', 'DevicePushChanged') ORDER BY sequence")
        .fetch_all(&pool).await.unwrap();
    assert_eq!(
        events,
        [
            "DevicePushChanged",
            "DeviceAccessChanged",
            "DeviceAccessChanged"
        ]
    );
    gateway.await.unwrap();
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn gateway_devices_legacy_names_are_not_an_authoritative_directory() {
    for (status, body) in [
        ("404 Not Found", ""),
        ("200 OK", "<!doctype html><title>Lucidos</title>"),
    ] {
        let (origin, gateway) = gateway(vec![
            (DIRECTORY_PATH, None, status, body.into()),
            (
                DEVICE_NAMES_PATH,
                None,
                "200 OK",
                json!({"devices":[{"id":"phone","name":"Hall phone"}]}).to_string(),
            ),
        ])
        .await;
        let answer = fetch_directory(&client().unwrap(), &origin, &DeviceDirectory::default())
            .await
            .unwrap()
            .unwrap();
        assert!(!answer.authoritative());
        assert!(answer.confirmed_legacy());
        assert!(!answer.names_only().confirmed_legacy());
        assert!(!DeviceDirectory::default().confirmed_legacy());
        assert_eq!(answer.name_of("phone"), Some("Hall phone"));
        assert!(!answer.revoked("phone"));
        gateway.await.unwrap();
    }
}

#[tokio::test]
async fn gateway_devices_does_not_treat_a_directory_on_the_alias_as_legacy() {
    let (origin, gateway) = gateway(vec![
        (DIRECTORY_PATH, None, "404 Not Found", String::new()),
        (
            DEVICE_NAMES_PATH,
            None,
            "200 OK",
            json!({"devices":[], "tombstones":[], "version":"\"1\""}).to_string(),
        ),
    ])
    .await;
    assert!(
        fetch_directory(&client().unwrap(), &origin, &DeviceDirectory::default())
            .await
            .is_err()
    );
    gateway.await.unwrap();
}

#[test]
fn only_a_typed_name_that_moved_reads_as_a_rename() {
    let read = |devices| DeviceDirectory::new(serde_json::from_value(devices).unwrap());
    let earlier = read(json!([
        {"id":"a", "name":"A"}, {"id":"b"}, {"id":"gone", "name":"G"}, {"id":"relabelled"}
    ]));
    let now = read(json!([
        {"id":"a", "name":"A", "label":"Safari"}, {"id":"b", "name":"B"},
        {"id":"new", "name":"N"}, {"id":"paired", "label":"Chrome"}, {"id":"relabelled", "label":"Firefox"}
    ]));
    assert_eq!(
        now.renamed_since(&earlier).collect::<Vec<_>>(),
        [("b", Some("B")), ("gone", None), ("new", Some("N"))]
    );
    assert_eq!(
        now.identified_ids(),
        ["a", "b", "new", "paired", "relabelled"]
    );
}
