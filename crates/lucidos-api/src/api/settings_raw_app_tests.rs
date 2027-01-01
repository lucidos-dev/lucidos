use super::*;
use crate::core::raw_credential_grants::{GrantSubject, GrantTarget, RawCredentialGrantStore};

#[test]
fn raw_oauth_app_door_checks_the_app_and_the_owner() {
    crate::test_support::run_on_engine_runtime(
        "api::settings::raw_app_tests::raw_oauth_app_door_checks_the_app_and_the_owner",
        app_door_case,
    );
}

#[test]
fn a_new_app_under_a_deleted_apps_id_is_refused_the_token() {
    crate::test_support::run_on_engine_runtime(
        "api::settings::raw_app_tests::a_new_app_under_a_deleted_apps_id_is_refused_the_token",
        reused_id_case,
    );
}

async fn reused_id_case() {
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let pool = engine.pool().clone();
    seed_spotify(&pool).await;
    write_app(&engine, "music-player");
    let state = super::super::permission_requests::tests::permission_test_state(
        engine.clone(),
        engine.workspace_path().to_path_buf(),
    )
    .await;
    let mut headers = crate::api::gateway_stamp::test_support::stamped_device_headers("phone");
    headers.insert(
        crate::api::app_reach::APP_ID_HEADER,
        "music-player".parse().unwrap(),
    );
    let call = || {
        get_oauth_access_token(
            State(state.clone()),
            Path("spotify".into()),
            headers.clone(),
        )
    };
    RawCredentialGrantStore::grant(
        &pool,
        &engine.event_bus,
        &GrantTarget::Oauth {
            provider: "spotify".into(),
        },
        &GrantSubject::App {
            app_id: "music-player".into(),
        },
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(call().await.unwrap().0.access_token, "test-access-token");

    state
        .app_manager
        .delete_app(&engine.event_bus, "music-player", None)
        .await
        .unwrap();
    write_app(&engine, "music-player");
    let refused = call().await.err().expect("the new app was never allowed");
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.reason, Some("raw_credential_not_granted"));
    let cards: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'UserQuestionAsked'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(cards, 1, "the owner is asked about the new app");
}

async fn seed_spotify(pool: &sqlx::PgPool) {
    crate::test_support::seed_oauth_account(
        pool,
        "spotify",
        None,
        None,
        "test-access-token",
        None,
        Some(chrono::Utc::now() + chrono::Duration::hours(1)),
        "streaming",
    )
    .await
    .unwrap();
}

fn write_app(engine: &crate::engine::LucidosEngine, id: &str) {
    let dir = engine.workspace_path().join("data/apps").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("manifest.json"), r#"{"name":"Music Player"}"#).unwrap();
}

async fn app_door_case() {
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let pool = engine.pool().clone();
    seed_spotify(&pool).await;
    for id in ["music-player", "another-app"] {
        write_app(&engine, id);
    }
    let state = super::super::permission_requests::tests::permission_test_state(
        engine.clone(),
        engine.workspace_path().to_path_buf(),
    )
    .await;
    let owner = crate::api::gateway_stamp::test_support::stamped_device_headers("phone");
    let mut app_headers = owner.clone();
    app_headers.insert(
        crate::api::app_reach::APP_ID_HEADER,
        "music-player".parse().unwrap(),
    );
    let call =
        |headers| get_oauth_access_token(State(state.clone()), Path("spotify".into()), headers);
    for _ in 0..2 {
        let refused = call(app_headers.clone())
            .await
            .err()
            .expect("an app needs a grant");
        assert_eq!(refused.status, StatusCode::FORBIDDEN);
        assert_eq!(refused.reason, Some("raw_credential_not_granted"));
        assert!(refused.message.contains("lucidos.proxy"));
    }
    let cards: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = 'UserQuestionAsked'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(cards, 1);
    assert_eq!(
        call(owner).await.unwrap().0.access_token,
        "test-access-token"
    );
    let grant = RawCredentialGrantStore::grant(
        &pool,
        &engine.event_bus,
        &GrantTarget::Oauth {
            provider: "spotify".into(),
        },
        &GrantSubject::App {
            app_id: "music-player".into(),
        },
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        call(app_headers.clone()).await.unwrap().0.access_token,
        "test-access-token"
    );
    let mut other = app_headers.clone();
    other.insert(
        crate::api::app_reach::APP_ID_HEADER,
        "another-app".parse().unwrap(),
    );
    assert_eq!(
        call(other).await.err().unwrap().status,
        StatusCode::FORBIDDEN
    );
    RawCredentialGrantStore::revoke(&pool, &engine.event_bus, grant.id, None)
        .await
        .unwrap();
    assert_eq!(
        call(app_headers).await.err().unwrap().reason,
        Some("raw_credential_not_granted")
    );
}
