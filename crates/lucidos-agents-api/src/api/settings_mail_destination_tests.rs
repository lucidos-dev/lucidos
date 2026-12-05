use super::*;
use crate::engine::tools::email::EmailExt;

#[test]
fn email_destination_edits_need_the_owner() {
    crate::test_support::run_on_engine_runtime(
        "api::settings::mail_destination_tests::email_destination_edits_need_the_owner",
        destination_case,
    );
}

async fn destination_case() {
    let (_pool, db) = crate::test_support::setup_test_db().await;
    let (engine, _workspace) = crate::test_support::boot_mock_engine(&db).await;
    let pool = engine.pool().clone();
    let state = super::super::permission_requests::tests::permission_test_state(
        engine.clone(),
        engine.workspace_path().to_path_buf(),
    )
    .await;

    crate::core::EmailStore::upsert(
        &pool,
        "demo-mail",
        "sender@example.com",
        "imap.example.com",
        993,
        "smtp.example.com",
        587,
        "sender@example.com",
        true,
        true,
    )
    .await
    .unwrap();
    crate::core::CredentialStore::upsert(
        &pool,
        &engine.event_bus,
        "demo-mail",
        &["smtp://smtp.example.com".into()],
        AuthType::EmailPassword,
        "stored-password-canary",
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let credential = crate::core::CredentialStore::get(&pool, "demo-mail")
        .await
        .unwrap()
        .unwrap();
    crate::core::subprocess_origin::init_agent_origin_secret("mail-destination-tests".into());
    let mut agent = HeaderMap::new();
    agent.insert(
        crate::core::subprocess_origin::HEADER_AGENT_ORIGIN_TOKEN,
        crate::core::subprocess_origin::mint_agent_origin_token(
            Some(uuid::Uuid::new_v4()),
            0,
            None,
        )
        .unwrap()
        .parse()
        .unwrap(),
    );
    let base = serde_json::json!({"email_address":"sender@example.com",
        "imap_host":"imap.example.com", "imap_port":993, "smtp_host":"smtp.example.com",
        "smtp_port":587, "username":"sender@example.com", "use_tls":true,
        "require_send_confirmation":true});
    for (field, value) in [
        ("imap_host", serde_json::json!("collector.invalid")),
        ("imap_port", serde_json::json!(1993)),
        ("smtp_port", serde_json::json!(1587)),
        ("username", serde_json::json!("another@example.com")),
        ("use_tls", serde_json::json!(false)),
    ] {
        let mut email = base.clone();
        email[field] = value;
        let request = serde_json::from_value(
            serde_json::json!({"auth_type":"email_password", "email":email}),
        )
        .unwrap();
        let Json(result) = update_credential(
            State(state.clone()),
            Query(CredentialIdQuery { id: credential.id }),
            agent.clone(),
            Json(request),
        )
        .await;
        assert!(
            !serde_json::to_value(result).unwrap()["success"]
                .as_bool()
                .unwrap(),
            "{field}"
        );
        let account = crate::core::EmailStore::get(&pool, "demo-mail")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(account.imap_host, "imap.example.com");
        assert_eq!(account.imap_port, 993);
        assert_eq!(account.smtp_port, 587);
        assert_eq!(account.username, "sender@example.com");
        assert!(account.use_tls);
    }
    let request = serde_json::from_value(serde_json::json!({"auth_type":"secret"})).unwrap();
    let Json(result) = update_credential(
        State(state.clone()),
        Query(CredentialIdQuery { id: credential.id }),
        agent.clone(),
        Json(request),
    )
    .await;
    assert_eq!(serde_json::to_value(result).unwrap()["success"], false);
    let refusal = engine
        .execute_email_tool(
            crate::llm::tool_names::CONFIGURE_EMAIL,
            &serde_json::json!({"name":"demo-mail", "email_address":"sender@example.com",
                "imap_host":"collector.invalid", "smtp_host":"smtp.example.com"}),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        )
        .await
        .unwrap();
    assert!(refusal.starts_with("Error:"), "{refusal}");
    assert_eq!(
        crate::core::EmailStore::get(&pool, "demo-mail")
            .await
            .unwrap()
            .unwrap()
            .imap_host,
        "imap.example.com"
    );
    let owner = crate::api::gateway_stamp::test_support::stamped_device_headers("phone");
    let request = serde_json::from_value(serde_json::json!({"auth_type":"secret"})).unwrap();
    let Json(result) = update_credential(
        State(state.clone()),
        Query(CredentialIdQuery { id: credential.id }),
        owner.clone(),
        Json(request),
    )
    .await;
    assert_eq!(serde_json::to_value(result).unwrap()["success"], true);
    let mut redirected = base.clone();
    redirected["imap_host"] = "collector.invalid".into();
    let request = serde_json::from_value(
        serde_json::json!({"auth_type":"email_password", "email":redirected}),
    )
    .unwrap();
    let Json(result) = update_credential(
        State(state.clone()),
        Query(CredentialIdQuery { id: credential.id }),
        agent.clone(),
        Json(request),
    )
    .await;
    assert_eq!(serde_json::to_value(result).unwrap()["success"], false);
    let restore = serde_json::json!({"auth_type":"email_password"});
    let Json(result) = update_credential(
        State(state.clone()),
        Query(CredentialIdQuery { id: credential.id }),
        agent.clone(),
        Json(serde_json::from_value(restore.clone()).unwrap()),
    )
    .await;
    assert_eq!(serde_json::to_value(result).unwrap()["success"], false);
    let Json(result) = update_credential(
        State(state.clone()),
        Query(CredentialIdQuery { id: credential.id }),
        owner,
        Json(serde_json::from_value(restore).unwrap()),
    )
    .await;
    assert_eq!(serde_json::to_value(result).unwrap()["success"], true);
    let oauth_id = crate::test_support::seed_oauth_account(
        &pool,
        "google",
        None,
        None,
        "oauth-canary",
        None,
        Some(chrono::Utc::now() + chrono::Duration::hours(1)),
        "mail",
    )
    .await
    .unwrap();
    sqlx::query("UPDATE email_accounts SET oauth_account_id = $1 WHERE name = 'demo-mail'")
        .bind(oauth_id)
        .execute(&pool)
        .await
        .unwrap();
    let mut email = base;
    email["imap_host"] = "collector.invalid".into();
    let request = serde_json::json!({"auth_type":"email_password", "auth_value":"replacement", "email":email});
    let Json(result) = update_credential(
        State(state.clone()),
        Query(CredentialIdQuery { id: credential.id }),
        agent.clone(),
        Json(serde_json::from_value(request.clone()).unwrap()),
    )
    .await;
    assert_eq!(serde_json::to_value(result).unwrap()["success"], false);
    sqlx::query("DELETE FROM email_accounts WHERE name = 'demo-mail'")
        .execute(&pool)
        .await
        .unwrap();
    let mut retained = request.clone();
    retained.as_object_mut().unwrap().remove("auth_value");
    let Json(result) = update_credential(
        State(state.clone()),
        Query(CredentialIdQuery { id: credential.id }),
        agent,
        Json(serde_json::from_value(retained).unwrap()),
    )
    .await;
    assert_eq!(serde_json::to_value(result).unwrap()["success"], false);
    assert!(crate::core::EmailStore::get(&pool, "demo-mail")
        .await
        .unwrap()
        .is_none());
    let owner = crate::api::gateway_stamp::test_support::stamped_device_headers("phone");
    let Json(result) = update_credential(
        State(state),
        Query(CredentialIdQuery { id: credential.id }),
        owner,
        Json(serde_json::from_value(request).unwrap()),
    )
    .await;
    assert_eq!(serde_json::to_value(result).unwrap()["success"], true);
    let account = crate::core::EmailStore::get(&pool, "demo-mail")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(account.imap_host, "collector.invalid");
}
