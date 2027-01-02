use super::*;
use crate::core::secret_store::{PushAuth, Secret};
use crate::test_support::{setup_test_db, teardown_test_db, MockEventEmitter};
use serde_json::{json, Value};

#[tokio::test]
async fn devices_directory_joins_without_guessing_ids_or_gateway_activity() {
    let (pool, db) = setup_test_db().await;
    sqlx::query("INSERT INTO devices (id, user_agent, last_seen_at, created_at) VALUES
            ('pair:phone', 'Lucidos-Desktop (Macintosh)', '2026-12-21T12:00:00Z', '2026-12-20T12:00:00Z'),
            ('local', NULL, now() - interval '31 days', now() - interval '35 days'),
            ('imported', NULL, now() - interval '31 days', now() - interval '35 days')")
        .execute(&pool).await.unwrap();
    let directory = gateway_devices::directory_for_test(json!({
        "version": "\"opaque\"", "tombstones": [], "devices": [
            {"id":"pair:phone", "name":"Work phone", "label":"iPhone", "approval":"passkey",
             "home_gateway_id":"home", "access":{"kind":"relayed", "pairing_id":"pair",
             "pairing_label":"Other gateway", "native_id":"phone", "last_seen_at":"2026-12-21T12:00:00Z", "stale":false}},
            {"id":"local", "access":{"kind":"paired-here", "paired_at":"2026-12-20T12:00:00Z", "last_seen_at":"2026-12-21T12:00:00Z", "stale":false}},
            {"id":"unseen", "access":{"kind":"paired-here", "paired_at":"2026-12-20T12:00:00Z", "last_seen_at":"2026-12-21T12:00:00Z", "stale":false}},
            {"id":"older:peer", "access":{"kind":"relayed", "pairing_id":"older", "pairing_label":"Older gateway", "native_id":"peer", "last_seen_at":"2026-12-21T12:00:00Z", "stale":false}},
            {"id":"imported", "name":"Saved name"}
        ]
    }));
    let rows = async |caller| {
        let rows = DeviceStore::list_joined(&pool, &directory, caller)
            .await
            .unwrap();
        let wire = serde_json::to_value(rows).unwrap();
        wire.as_array()
            .unwrap()
            .iter()
            .map(|r| (r["id"].as_str().unwrap().to_owned(), r.clone()))
            .collect::<std::collections::HashMap<_, _>>()
    };
    let relay = rows(Some("pair:phone")).await;
    assert_eq!(relay.len(), 5);
    let fixture = include_str!("../../../lucidos-app/src/contract-tests/device-info.test.ts")
        .split_once("const joined = ")
        .unwrap()
        .1
        .split_once(" satisfies DeviceInfo;")
        .unwrap()
        .0;
    assert_eq!(
        relay["pair:phone"],
        serde_json::from_str::<Value>(fixture).unwrap()
    );
    assert_eq!(
        relay["local"]["standing"], "active",
        "a newer gateway stamp wins over 31 days of workspace inactivity"
    );
    assert_eq!(
        relay["unseen"]["revoke_via"],
        json!({"route":"this-gateway", "device_id":"unseen"})
    );
    assert_eq!(relay["local"]["opened_in_workspace"], true);
    assert_eq!(relay["unseen"]["opened_in_workspace"], false);
    assert_eq!(relay["imported"]["name"], "Saved name");
    assert!(relay["imported"].get("access").is_none());
    assert!(relay["imported"].get("revoke_via").is_none());
    assert!(relay["older:peer"].get("approval").is_none());
    assert!(relay["older:peer"].get("revoke_via").is_none());
    let local = rows(Some("local")).await;
    assert_eq!(
        local["pair:phone"]["revoke_via"],
        json!({"route":"remote", "home_gateway_id":"home", "device_id":"phone"})
    );
    assert!(rows(None)
        .await
        .values()
        .all(|r| r.get("revoke_via").is_none()));
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn devices_tombstones_purge_all_push_once_and_never_purge_by_absence() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    for id in [
        "local",
        "pair:one",
        "gone:one",
        "gone:two",
        "gone-other:one",
        "unknown",
    ] {
        sqlx::query("INSERT INTO devices (id, push_enabled) VALUES ($1, true)")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        for n in [1, 2] {
            sqlx::query("INSERT INTO push_subscriptions (endpoint, p256dh, auth, device_id) VALUES ($1, 'key', $2, $3)")
                .bind(format!("https://example.test/{id}/{n}")).bind(Secret::<PushAuth>::new("auth"))
                .bind(id).execute(&pool).await.unwrap();
        }
    }
    let directory = gateway_devices::directory_for_test(json!({
        "version":"\"opaque\"", "devices":[], "tombstones":[
            {"kind":"paired-here", "id":"local"}, {"kind":"relayed", "id":"pair:one"},
            {"kind":"pairing-forgotten", "pairing_id":"gone"}
        ]
    }));
    for _ in 0..2 {
        DeviceStore::purge_revoked_push(&pool, &bus, &directory)
            .await
            .unwrap();
    }
    let survivors: Vec<String> =
        sqlx::query_scalar("SELECT device_id FROM push_subscriptions ORDER BY device_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        survivors,
        ["gone-other:one", "gone-other:one", "unknown", "unknown"]
    );
    let changed: Vec<String> = sqlx::query_scalar("SELECT payload->'data'->>'device_id' FROM events WHERE event_type = 'DevicePushChanged' ORDER BY 1")
        .fetch_all(&pool).await.unwrap();
    assert_eq!(changed, ["gone:one", "gone:two", "local", "pair:one"]);
    let devices: i64 = sqlx::query_scalar("SELECT count(*) FROM devices")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(devices, 6, "revocation does not forget workspace records");
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn devices_forget_rechecks_old_records_and_never_deletes_caller_or_recent_rows() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    let ids = [
        "old",
        "current",
        "recent",
        "active",
        "push",
        "revoked-returned",
        "revoked",
        "unselected",
    ]
    .map(str::to_owned);
    sqlx::query("INSERT INTO devices (id, last_seen_at) SELECT unnest($1::text[]), now() - interval '31 days'")
        .bind(&ids[..]).execute(&pool).await.unwrap();
    let directory = gateway_devices::directory_for_test(json!({
        "version":"\"opaque\"", "tombstones":[{"kind":"paired-here", "id":"revoked-returned"}, {"kind":"paired-here", "id":"revoked"}], "devices":[
            {"id":"active", "access":{"kind":"paired-here", "paired_at":"2026-12-20T12:00:00Z", "last_seen_at":"2026-12-21T12:00:00Z", "stale":false}}
        ]
    }));
    assert!(DeviceStore::forget_old_records(
        &pool,
        &bus,
        &Default::default(),
        Some("current"),
        &ids,
        None,
        None
    )
    .await
    .is_err());
    let before_list: DateTime<Utc> = sqlx::query_scalar("UPDATE devices SET last_seen_at = now() - interval '1 minute' WHERE id = 'revoked' RETURNING last_seen_at")
        .fetch_one(&pool).await.unwrap();
    DeviceStore::mark_seen(&pool, "recent").await.unwrap();
    DeviceStore::mark_seen(&pool, "revoked-returned")
        .await
        .unwrap();
    sqlx::query("UPDATE devices SET push_enabled = true WHERE id = 'push'")
        .execute(&pool)
        .await
        .unwrap();
    let removed = DeviceStore::forget_old_records(
        &pool,
        &bus,
        &directory,
        Some("current"),
        &ids[..7],
        Some(before_list),
        None,
    )
    .await
    .unwrap();
    assert_eq!(removed, ["old", "revoked"]);
    let deleted: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'DeviceDeleted'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(deleted, 2);
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn devices_presence_and_forget_lock_the_same_record() {
    let (pool, db) = setup_test_db().await;
    sqlx::query("INSERT INTO devices (id) VALUES ('locked')")
        .execute(&pool)
        .await
        .unwrap();
    let mut delete = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM devices WHERE id = 'locked' FOR UPDATE")
        .execute(&mut *delete)
        .await
        .unwrap();
    let presence = DevicePresenceStore::record_visible(&pool, "locked");
    tokio::pin!(presence);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(250), &mut presence)
            .await
            .is_err()
    );
    delete.rollback().await.unwrap();
    assert!(presence.await.unwrap());
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
async fn devices_rename_a_pairing_before_it_ever_registers_in_the_workspace() {
    let (pool, db) = setup_test_db().await;
    let bus = MockEventEmitter::with_pool(pool.clone());
    gateway_devices::install_test_directory(gateway_devices::directory_for_test(json!({
        "version":"\"opaque\"", "tombstones":[], "devices":[
            {"id":"not-registered", "label":"Desktop", "access":{"kind":"paired-here",
             "paired_at":"2026-12-20T12:00:00Z", "last_seen_at":"2026-12-21T12:00:00Z", "stale":false}},
            {"id":"local", "access":{"kind":"paired-here",
             "paired_at":"2026-12-20T12:00:00Z", "last_seen_at":"2026-12-21T12:00:00Z", "stale":false}}
        ]
    })));
    assert!(!DeviceStore::rename(
        &pool,
        &bus,
        "not-registered",
        Some("Refused"),
        None,
        Some("relay:phone")
    )
    .await
    .unwrap());
    assert!(DeviceStore::rename(
        &pool,
        &bus,
        "not-registered",
        Some("Studio"),
        None,
        Some("local")
    )
    .await
    .unwrap());
    assert_eq!(
        gateway_devices::current().name_of("not-registered"),
        Some("Studio")
    );
    assert!(!DeviceStore::is_registered(&pool, "not-registered")
        .await
        .unwrap());
    pool.close().await;
    teardown_test_db(&db).await;
}
