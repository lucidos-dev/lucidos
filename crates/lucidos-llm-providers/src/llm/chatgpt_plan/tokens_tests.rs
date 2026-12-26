use axum::http::StatusCode;
use chrono::{Duration, Utc};

use super::*;
use crate::core::secret_store::SEALED_PREFIX;
use crate::engine::thread_events::MessageOrigin;
use crate::llm::chatgpt_plan::account::{
    ChatGptPlanAccountInfo, ChatGptPlanSignOutReason, CompletedSignIn,
};
use crate::llm::chatgpt_plan::id_token::Identity;
use crate::llm::chatgpt_plan::mock_auth::MockAuth;
use crate::llm::chatgpt_plan::token_endpoint::GrantedTokens;
use crate::llm::renewal::{
    open_transaction, Bounded, Persisted, RenewalBudget, RowState, WriteOutcome,
};
use crate::test_support::{setup_test_db, teardown_test_db};

fn granted(access: &str, refresh: &str, due_in: i64) -> GrantedTokens {
    GrantedTokens {
        access_token: access.into(),
        refresh_token: Some(refresh.into()),
        id_token: Some("id-token".into()),
        token_expiry: Some(Utc::now() + Duration::seconds(due_in + 360)),
        refresh_due_at: Some(Utc::now() + Duration::seconds(due_in)),
    }
}

fn renewed_reply(access: &str, refresh: &str) -> serde_json::Value {
    serde_json::json!({
        "access_token": access,
        "refresh_token": refresh,
        "id_token": "id-token-2",
        "expires_in": 3600,
        "earliest_refresh_at": Utc::now().timestamp() + 3240,
    })
}

struct Fixture {
    pool: PgPool,
    db_name: String,
    bus: EventBus,
    mock: MockAuth,
    refresh_lock: Arc<RefreshLock>,
}

impl Fixture {
    async fn new() -> Self {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        Self {
            pool,
            db_name,
            bus,
            mock: MockAuth::start().await,
            refresh_lock: Arc::default(),
        }
    }

    async fn sign_in(&self, tokens: GrantedTokens) {
        ChatGptPlanAccountStore::registration(&self.pool)
            .await
            .unwrap();
        let signed_in = CompletedSignIn {
            client_id: "oaiapp_1".into(),
            identity: Identity {
                issuer: self.mock.auth.origin().into(),
                subject: "user-123".into(),
                email: Some("user@example.com".into()),
            },
            id_token: "id-token".into(),
            tokens,
        };
        ChatGptPlanAccountStore::sign_in(&self.pool, &self.bus, &signed_in, None)
            .await
            .unwrap();
    }

    fn source(&self) -> StoredChatGptPlanTokens {
        self.source_at(self.mock.auth.clone())
    }

    fn source_at(&self, auth: AuthServer) -> StoredChatGptPlanTokens {
        StoredChatGptPlanTokens::new(
            self.pool.clone(),
            self.bus.clone(),
            auth,
            self.refresh_lock.clone(),
        )
    }

    async fn account(&self) -> Option<ChatGptPlanAccount> {
        ChatGptPlanAccountStore::get(&self.pool).await.unwrap()
    }

    async fn emitted(&self, event_type: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = $1")
            .bind(event_type)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    fn revoked(&self) -> Vec<String> {
        self.mock
            .revoke_forms()
            .iter()
            .map(|form| form["token"].clone())
            .collect()
    }

    async fn signed_out(&self, reason: ChatGptPlanSignOutReason) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type = 'ChatGptPlanSignedOut'
               AND payload->'data'->>'reason' = $1",
        )
        .bind(reason.as_str())
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// Renews on a spawned task, as a turn would, so the test can abort it.
    fn spawn_access_token(&self) -> tokio::task::JoinHandle<Result<String, BoxError>> {
        let source = self.source();
        tokio::spawn(async move { source.access_token().await })
    }

    /// A transaction holding the account row's lock until it ends.
    async fn lock_row(&self) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM chatgpt_plan_accounts FOR UPDATE")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    /// Makes every UPDATE of the account row fail, as a broken write would.
    async fn refuse_writes(&self) {
        sqlx::raw_sql(
            "CREATE FUNCTION refuse_write() RETURNS trigger LANGUAGE plpgsql AS
                 $$ BEGIN RAISE EXCEPTION 'writes refused'; END $$;
             CREATE TRIGGER refuse_write BEFORE UPDATE ON chatgpt_plan_accounts
                 FOR EACH ROW EXECUTE FUNCTION refuse_write();",
        )
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn done(self) {
        self.pool.close().await;
        teardown_test_db(&self.db_name).await;
    }
}

#[tokio::test]
async fn a_token_not_yet_due_is_handed_out_without_a_refresh() {
    let f = Fixture::new().await;
    f.sign_in(granted("fresh", "r1", 600)).await;
    assert_eq!(f.source().access_token().await.unwrap(), "fresh");
    assert!(f.mock.token_forms().is_empty());
    f.done().await;
}

#[tokio::test]
async fn no_sign_in_says_where_to_sign_in() {
    let f = Fixture::new().await;
    let err = f.source().access_token().await.unwrap_err().to_string();
    assert!(
        err.contains("not signed in") && err.contains(SIGN_IN_LOCATION),
        "{err}"
    );
    f.done().await;
}

#[tokio::test]
async fn a_due_token_refreshes_and_stores_the_rotated_refresh_token() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    f.mock
        .reply_to_token(StatusCode::OK, renewed_reply("renewed", "r2"));

    assert_eq!(f.source().access_token().await.unwrap(), "renewed");
    let forms = f.mock.token_forms();
    assert_eq!(forms.len(), 1);
    assert_eq!(forms[0]["grant_type"], "refresh_token");
    assert_eq!(forms[0]["client_id"], "oaiapp_1");
    assert_eq!(forms[0]["refresh_token"], "r1");
    let account = f.account().await.unwrap();
    assert_eq!(account.access_token, "renewed");
    assert_eq!(account.refresh_token, "r2");
    assert!(!account.refresh_due(Utc::now()));
    assert_eq!(
        f.emitted("ChatGptPlanSignedIn").await,
        1,
        "a refresh is silent"
    );
    f.done().await;
}

#[tokio::test]
async fn concurrent_calls_refresh_exactly_once() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    f.mock
        .reply_to_token(StatusCode::OK, renewed_reply("renewed", "r2"));
    let (first, second) = (f.source(), f.source());
    let calls = (0..8).map(|i| {
        let source = if i % 2 == 0 { &first } else { &second };
        source.access_token()
    });
    for token in futures::future::join_all(calls).await {
        assert_eq!(token.unwrap(), "renewed");
    }
    assert_eq!(f.mock.token_forms().len(), 1);
    assert_eq!(f.emitted("ChatGptPlanSignedOut").await, 0);
    f.done().await;
}

#[tokio::test]
async fn a_rejected_token_renews_once() {
    let f = Fixture::new().await;
    f.sign_in(granted("ended", "r1", 600)).await;
    f.mock
        .reply_to_token(StatusCode::OK, renewed_reply("renewed", "r2"));
    let source = f.source();
    assert_eq!(source.after_rejection("ended").await.unwrap(), "renewed");
    assert_eq!(source.after_rejection("ended").await.unwrap(), "renewed");
    assert_eq!(f.mock.token_forms().len(), 1);
    f.done().await;
}

#[tokio::test]
async fn a_terminal_refresh_error_clears_the_tokens_and_keeps_the_registration() {
    for code in [
        "invalid_grant",
        "invalid_refresh_token",
        "token_expired",
        "refresh_token_expired",
        "refresh_token_invalidated",
        "refresh_token_reused",
    ] {
        let f = Fixture::new().await;
        f.sign_in(granted("stale", "r1", -10)).await;
        let host_id = ChatGptPlanAccountStore::registration(&f.pool)
            .await
            .unwrap()
            .host_id;
        f.mock.reply_to_token(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error": {"code": code, "message": "no"}}),
        );
        let err = f.source().access_token().await.unwrap_err().to_string();
        assert!(err.contains("Sign in with ChatGPT again"), "{code}: {err}");
        assert!(f.account().await.is_none(), "{code}");
        let registration = ChatGptPlanAccountStore::registration(&f.pool)
            .await
            .unwrap();
        assert_eq!(registration.host_id, host_id, "{code}");
        assert_eq!(
            registration.client_id.as_deref(),
            Some("oaiapp_1"),
            "{code}"
        );
        assert_eq!(f.emitted("ChatGptPlanSignedOut").await, 1, "{code}");
        assert!(
            ChatGptPlanAccountStore::rejected_last(&f.pool)
                .await
                .unwrap(),
            "{code}"
        );
        f.done().await;
    }
}

#[tokio::test]
async fn a_temporary_refresh_failure_keeps_the_tokens() {
    let replies = [
        (
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "invalid_client"}),
        ),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({"error": "temporarily_unavailable"}),
        ),
        (
            StatusCode::BAD_GATEWAY,
            serde_json::json!({"detail": "upstream"}),
        ),
    ];
    for (status, body) in replies {
        let f = Fixture::new().await;
        f.sign_in(granted("stale", "r1", -10)).await;
        f.mock.reply_to_token(status, body.clone());
        assert!(f.source().access_token().await.is_err(), "{body}");
        assert_eq!(f.account().await.unwrap().refresh_token, "r1", "{body}");
        assert_eq!(f.emitted("ChatGptPlanSignedOut").await, 0, "{body}");
        f.done().await;
    }

    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    let unreachable = AuthServer::parse("http://127.0.0.1:1").unwrap();
    let err = f.source_at(unreachable).access_token().await.unwrap_err();
    assert!(err.to_string().contains("Try again"), "{err}");
    assert!(f.account().await.is_some());
    f.done().await;
}

#[tokio::test]
async fn forgetting_a_rejected_token_keeps_a_newer_sign_in() {
    let f = Fixture::new().await;
    f.sign_in(granted("new", "r-new", 600)).await;
    let probe = crate::llm::renewal::CommitProbe::default();
    assert!(
        !ChatGptPlanAccountStore::clear_rejected(&f.pool, "r-old", &probe)
            .await
            .unwrap()
    );
    assert!(f.account().await.is_some());
    assert_eq!(f.emitted("ChatGptPlanSignedOut").await, 0);
    f.done().await;
}

#[tokio::test]
async fn a_refresh_never_overwrites_a_newer_sign_in() {
    let f = Fixture::new().await;
    f.sign_in(granted("new", "r-new", 600)).await;
    let stored = ChatGptPlanAccountStore::update_tokens(
        &f.pool,
        "r-old",
        &granted("from-old", "r-old-2", 600),
    )
    .await
    .unwrap();
    assert_eq!(stored, WriteOutcome::Superseded);
    assert_eq!(f.account().await.unwrap().access_token, "new");
    f.done().await;
}

#[tokio::test]
async fn a_refresh_that_loses_to_a_sign_out_revokes_its_rotated_token() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    let account = f.account().await.unwrap();
    ChatGptPlanAccountStore::sign_out(&f.pool, &f.bus, &f.mock.auth, None)
        .await
        .unwrap();
    f.mock
        .reply_to_token(StatusCode::OK, renewed_reply("renewed", "r2"));
    let guard = f.refresh_lock.clone().lock_owned().await;
    let err = f.source().refresh(account, guard).await.unwrap_err();
    assert!(err.to_string().contains("not signed in"), "{err}");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while f.mock.revoke_forms().len() < 2 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let mut revoked: Vec<String> = f
        .mock
        .revoke_forms()
        .iter()
        .map(|form| form["token"].clone())
        .collect();
    revoked.sort();
    assert_eq!(revoked, ["r1", "r2"]);
    f.done().await;
}

#[tokio::test]
async fn the_stored_tokens_are_sealed() {
    let f = Fixture::new().await;
    let sealed = || async {
        let (id, access, refresh): (String, String, String) = sqlx::query_as(
            "SELECT id_token, access_token, refresh_token FROM chatgpt_plan_accounts",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
        [id, access, refresh]
            .iter()
            .all(|token| token.starts_with(SEALED_PREFIX))
    };
    f.sign_in(granted("stale", "r1", -10)).await;
    assert!(sealed().await, "after the sign-in");
    f.mock
        .reply_to_token(StatusCode::OK, renewed_reply("renewed", "r2"));
    f.source().access_token().await.unwrap();
    assert!(sealed().await, "after the refresh");
    f.done().await;
}

#[tokio::test]
async fn a_sign_out_announces_without_tokens_and_revokes() {
    let f = Fixture::new().await;
    f.sign_in(granted("secret-access", "secret-refresh", 600))
        .await;
    let actor = Some(MessageOrigin::Device {
        device_id: "laptop".into(),
    });
    assert!(
        ChatGptPlanAccountStore::sign_out(&f.pool, &f.bus, &f.mock.auth, actor.clone())
            .await
            .unwrap()
    );
    assert!(
        !ChatGptPlanAccountStore::sign_out(&f.pool, &f.bus, &f.mock.auth, actor)
            .await
            .unwrap()
    );
    assert!(f.account().await.is_none());
    assert_eq!(f.emitted("ChatGptPlanSignedOut").await, 1);
    assert!(!ChatGptPlanAccountStore::rejected_last(&f.pool)
        .await
        .unwrap());
    let payloads: Vec<String> =
        sqlx::query_scalar("SELECT payload::text FROM events WHERE event_type LIKE 'ChatGptPlan%'")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert!(
        payloads.iter().all(|p| !p.contains("secret")),
        "{payloads:?}"
    );
    assert!(
        payloads.iter().any(|p| p.contains("laptop")),
        "{payloads:?}"
    );

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while f.mock.revoke_forms().is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let revoked = f.mock.revoke_forms();
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0]["token"], "secret-refresh");
    assert_eq!(revoked[0]["client_id"], "oaiapp_1");
    f.done().await;
}

#[tokio::test]
async fn no_generic_oauth_reader_sees_the_plan_token() {
    let f = Fixture::new().await;
    f.sign_in(granted("secret-access", "secret-refresh", 600))
        .await;
    assert!(crate::core::OAuthStore::list_all_with_tokens(&f.pool)
        .await
        .unwrap()
        .is_empty());
    f.done().await;
}

#[tokio::test]
async fn debug_and_the_reported_account_never_show_a_token() {
    let f = Fixture::new().await;
    f.sign_in(granted("secret-access", "secret-refresh", 600))
        .await;
    let account = f.account().await.unwrap();
    let registration = ChatGptPlanAccountStore::registration(&f.pool)
        .await
        .unwrap();
    let info = serde_json::to_string(&ChatGptPlanAccountInfo::from(&account)).unwrap();
    for shown in [format!("{account:?}"), format!("{registration:?}"), info] {
        assert!(!shown.contains("secret"), "{shown}");
        assert!(!shown.contains("id-token"), "{shown}");
    }
    f.done().await;
}

// Cancellation-safe renewal: docs/plans/2026-12-24-cancellation-safe-token-renewal.md

fn short_budget() -> RenewalBudget {
    RenewalBudget {
        write: std::time::Duration::from_millis(500),
        check: std::time::Duration::from_millis(500),
    }
}

/// Waits up to 10 s for `check`, so a broken renewal fails rather than hangs.
async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while !check().await {
        assert!(tokio::time::Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

async fn within<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("timed out: {what}"))
}

#[tokio::test]
async fn a_renewal_cancelled_after_the_send_keeps_the_rotated_sign_in() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    f.mock
        .reply_to_token(StatusCode::OK, renewed_reply("renewed", "r2"));
    let hold = f.mock.hold_token_replies();

    let caller = f.spawn_access_token();
    hold.arrived().await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    let waiter = f.spawn_access_token();
    hold.release();

    assert_eq!(
        within("the waiter", waiter).await.unwrap().unwrap(),
        "renewed"
    );
    assert_eq!(f.mock.token_forms().len(), 1, "the waiter sent nothing");
    assert_eq!(f.account().await.unwrap().refresh_token, "r2");
    assert_eq!(f.emitted("ChatGptPlanSignedOut").await, 0);
    f.done().await;
}

#[tokio::test]
async fn a_renewal_cancelled_while_the_row_is_locked_still_stores() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    f.mock
        .reply_to_token(StatusCode::OK, renewed_reply("renewed", "r2"));
    let row = f.lock_row().await;

    let caller = f.spawn_access_token();
    eventually("the send", || async { f.mock.token_forms().len() == 1 }).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    caller.abort();
    row.commit().await.unwrap();

    eventually("the rotated token stored", || async {
        f.account().await.unwrap().refresh_token == "r2"
    })
    .await;
    f.done().await;
}

#[tokio::test]
async fn a_refusal_cancelled_mid_reply_still_clears_and_keeps_the_registration() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    f.mock.reply_to_token(
        StatusCode::BAD_REQUEST,
        serde_json::json!({"error": "refresh_token_reused"}),
    );
    let hold = f.mock.hold_token_replies();

    let caller = f.spawn_access_token();
    hold.arrived().await;
    caller.abort();
    hold.release();

    eventually("the refused sign-in cleared", || async {
        f.signed_out(ChatGptPlanSignOutReason::Rejected).await == 1
    })
    .await;
    assert!(f.account().await.is_none());
    let registration = ChatGptPlanAccountStore::registration(&f.pool)
        .await
        .unwrap();
    assert_eq!(registration.client_id.as_deref(), Some("oaiapp_1"));
    f.done().await;
}

#[tokio::test]
async fn a_cancelled_caller_returns_at_its_own_deadline() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    f.mock
        .reply_to_token(StatusCode::OK, renewed_reply("renewed", "r2"));
    let hold = f.mock.hold_token_replies();

    let started = tokio::time::Instant::now();
    let source = f.source();
    let late =
        tokio::time::timeout(std::time::Duration::from_millis(100), source.access_token()).await;
    assert!(late.is_err(), "the caller's own deadline wins");
    assert!(started.elapsed() < std::time::Duration::from_secs(1));

    hold.release();
    eventually("the renewal stored", || async {
        f.account().await.unwrap().access_token == "renewed"
    })
    .await;
    f.done().await;
}

#[tokio::test]
async fn a_held_row_cannot_hold_the_lock_past_the_budget() {
    for refused in [false, true] {
        let f = Fixture::new().await;
        f.sign_in(granted("stale", "r1", -10)).await;
        if refused {
            f.mock.reply_to_token(
                StatusCode::BAD_REQUEST,
                serde_json::json!({"error": "invalid_grant"}),
            );
        } else {
            f.mock
                .reply_to_token(StatusCode::OK, renewed_reply("renewed", "r2"));
        }
        let row = f.lock_row().await;

        let started = tokio::time::Instant::now();
        let err = f
            .source()
            .with_budget(short_budget())
            .access_token()
            .await
            .unwrap_err()
            .to_string();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "{refused}: {:?}",
            started.elapsed()
        );
        assert!(!err.contains("r2"), "no token: {err}");
        assert!(
            f.refresh_lock.try_lock().is_ok(),
            "{refused}: the lock is free"
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(
            f.revoked().is_empty(),
            "{refused}: an unsure outcome is not revoked"
        );
        row.rollback().await.unwrap();
        assert!(
            f.account().await.is_some(),
            "{refused}: nothing was cleared"
        );
        assert_eq!(f.emitted("ChatGptPlanSignedOut").await, 0);
        f.done().await;
    }
}

#[tokio::test]
async fn a_stalled_announcement_does_not_hold_the_lock_and_still_lands() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    f.mock.reply_to_token(
        StatusCode::BAD_REQUEST,
        serde_json::json!({"error": "refresh_token_reused"}),
    );
    let mut events = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE events IN EXCLUSIVE MODE")
        .execute(&mut *events)
        .await
        .unwrap();

    let caller = f.spawn_access_token();
    eventually("the sign-in cleared", || async {
        f.account().await.is_none()
    })
    .await;
    eventually("the lock freed while the event write stalls", || async {
        f.refresh_lock.try_lock().is_ok()
    })
    .await;
    events.commit().await.unwrap();

    assert!(within("the caller", caller).await.unwrap().is_err());
    assert_eq!(f.signed_out(ChatGptPlanSignOutReason::Rejected).await, 1);
    f.done().await;
}

#[tokio::test]
async fn a_sign_out_during_the_send_revokes_the_rotated_grant() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    f.mock
        .reply_to_token(StatusCode::OK, renewed_reply("renewed", "r2"));
    let hold = f.mock.hold_token_replies();

    let caller = f.spawn_access_token();
    hold.arrived().await;
    ChatGptPlanAccountStore::sign_out(&f.pool, &f.bus, &f.mock.auth, None)
        .await
        .unwrap();
    caller.abort();
    hold.release();

    eventually("the rotated grant revoked", || async {
        f.revoked().contains(&"r2".to_string())
    })
    .await;
    assert!(f.account().await.is_none(), "the sign-out holds");
    f.done().await;
}

#[tokio::test]
async fn a_failed_write_never_revokes_the_refresh_token_the_sign_in_holds() {
    for (granted_refresh, expected) in [("r1", vec![]), ("r2", vec!["r2"])] {
        let f = Fixture::new().await;
        f.sign_in(granted("stale", "r1", -10)).await;
        f.mock
            .reply_to_token(StatusCode::OK, renewed_reply("renewed", granted_refresh));
        f.refuse_writes().await;

        let err = f.source().access_token().await.unwrap_err().to_string();
        assert!(err.contains("writes refused"), "{err}");
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(f.revoked(), expected, "{granted_refresh}");
        f.done().await;
    }
}

#[tokio::test]
async fn a_newer_sign_in_holding_the_echoed_token_keeps_it() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    f.mock
        .reply_to_token(StatusCode::OK, renewed_reply("renewed", "r2"));
    let hold = f.mock.hold_token_replies();

    let caller = f.spawn_access_token();
    hold.arrived().await;
    f.sign_in(granted("other", "r2", 600)).await;
    hold.release();

    let err = within("the caller", caller).await.unwrap().unwrap_err();
    assert!(err.to_string().contains("not signed in"), "{err}");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(f.revoked().is_empty(), "r2 is the newer sign-in's");
    assert_eq!(f.account().await.unwrap().access_token, "other");
    f.done().await;
}

#[tokio::test]
async fn two_non_rotating_renewals_present_the_kept_refresh_token() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    let past = Utc::now().timestamp() - 10;
    f.mock.reply_to_token(
        StatusCode::OK,
        serde_json::json!({"access_token": "a1", "expires_in": 3600, "earliest_refresh_at": past}),
    );
    f.mock.reply_to_token(
        StatusCode::OK,
        serde_json::json!({"access_token": "a2", "expires_in": 3600}),
    );
    assert_eq!(f.source().access_token().await.unwrap(), "a1");
    assert_eq!(f.source().access_token().await.unwrap(), "a2");
    let forms = f.mock.token_forms();
    assert_eq!(forms.len(), 2);
    assert!(forms.iter().all(|form| form["refresh_token"] == "r1"));
    f.done().await;
}

#[tokio::test]
async fn a_reply_lost_in_transit_keeps_the_sign_in_and_is_not_resent() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    f.mock.abort_token_reply();

    let err = f.source().access_token().await.unwrap_err().to_string();
    assert!(err.contains("Could not renew the ChatGPT sign-in"), "{err}");
    assert_eq!(f.mock.token_forms().len(), 1);
    let account = f.account().await.unwrap();
    assert_eq!(account.access_token, "stale");
    assert_eq!(account.refresh_token, "r1");
    assert_eq!(f.emitted("ChatGptPlanSignedOut").await, 0);
    f.done().await;
}

#[tokio::test]
async fn a_sign_out_that_wins_against_a_refusal_is_the_only_one_announced() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    f.mock.reply_to_token(
        StatusCode::BAD_REQUEST,
        serde_json::json!({"error": "refresh_token_reused"}),
    );
    let hold = f.mock.hold_token_replies();

    let caller = f.spawn_access_token();
    hold.arrived().await;
    ChatGptPlanAccountStore::sign_out(&f.pool, &f.bus, &f.mock.auth, None)
        .await
        .unwrap();
    hold.release();

    assert!(within("the caller", caller).await.unwrap().is_err());
    assert_eq!(f.emitted("ChatGptPlanSignedOut").await, 1);
    assert!(!ChatGptPlanAccountStore::rejected_last(&f.pool)
        .await
        .unwrap());
    f.done().await;
}

#[tokio::test]
async fn an_ambiguous_clearing_is_announced_only_when_its_own_transaction_committed() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    let account = f.account().await.unwrap();
    let renewal = |budget| Renewal {
        pool: f.pool.clone(),
        event_bus: f.bus.clone(),
        auth: f.mock.auth.clone(),
        account: account.clone(),
        budget,
    };
    let r = renewal(RenewalBudget::default());
    let ambiguous = |id| Bounded::Ambiguous("connection reset".into(), id);

    let (tx, rolled_back) = open_transaction(&f.pool).await;
    tx.rollback().await.unwrap();
    ChatGptPlanAccountStore::sign_out(&f.pool, &f.bus, &f.mock.auth, None)
        .await
        .unwrap();
    assert!(
        !r.settle_clearing(ambiguous(rolled_back)).await,
        "a concurrent sign-out cleared the tokens, not this renewal"
    );

    let (tx, in_flight) = open_transaction(&f.pool).await;
    let (settled, ()) = tokio::join!(r.settle_clearing(ambiguous(in_flight)), async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        tx.commit().await.unwrap();
    });
    assert!(settled, "it waits for the commit in flight");

    let (tx, never_ends) = open_transaction(&f.pool).await;
    assert!(
        !renewal(short_budget())
            .settle_clearing(ambiguous(never_ends))
            .await,
        "unsure within the budget"
    );
    tx.rollback().await.unwrap();
    assert!(
        !r.settle_clearing(Bounded::Unchanged("lock timeout".into()))
            .await,
        "a failure before COMMIT cleared nothing"
    );
    assert!(!r.settle_clearing(Bounded::Done(false)).await);
    f.done().await;
}

#[tokio::test]
async fn a_stalled_read_of_the_held_token_revokes_nothing_within_the_check_budget() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    let r = Renewal {
        pool: f.pool.clone(),
        event_bus: f.bus.clone(),
        auth: f.mock.auth.clone(),
        account: f.account().await.unwrap(),
        budget: short_budget(),
    };
    let mut stall = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE chatgpt_plan_accounts IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *stall)
        .await
        .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        r.revoke_unkept(Some("r2".into())),
    )
    .await
    .expect("the read gives up within the check budget");
    stall.rollback().await.unwrap();
    assert!(f.revoked().is_empty(), "unsure what the sign-in holds");
    f.done().await;
}

#[tokio::test]
async fn a_repeated_write_of_one_grant_is_already_stored() {
    for rotated in [Some("r2"), None] {
        let f = Fixture::new().await;
        f.sign_in(granted("stale", "r1", -10)).await;
        let grant = GrantedTokens {
            refresh_token: rotated.map(str::to_string),
            ..granted("renewed", "unused", 600)
        };
        let write = || ChatGptPlanAccountStore::update_tokens(&f.pool, "r1", &grant);
        assert_eq!(write().await.unwrap(), WriteOutcome::Stored, "{rotated:?}");
        assert_eq!(
            write().await.unwrap(),
            WriteOutcome::AlreadyStored,
            "{rotated:?}"
        );
        f.done().await;
    }
}

#[tokio::test]
async fn the_row_state_compares_every_written_field() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    let grant = granted("renewed", "r2", 600);
    let state = |grant: GrantedTokens| {
        let pool = f.pool.clone();
        async move {
            ChatGptPlanAccountStore::row_state(&pool, "r1", &grant)
                .await
                .unwrap()
        }
    };
    assert_eq!(state(grant.clone()).await, RowState::Spent, "unchanged");
    ChatGptPlanAccountStore::update_tokens(&f.pool, "r1", &grant)
        .await
        .unwrap();
    assert_eq!(state(grant.clone()).await, RowState::AlreadyStored);
    let later = |at: Option<chrono::DateTime<Utc>>| at.map(|at| at + Duration::seconds(1));
    let mismatched = [
        GrantedTokens {
            access_token: "other".into(),
            ..grant.clone()
        },
        GrantedTokens {
            refresh_token: Some("r3".into()),
            ..grant.clone()
        },
        GrantedTokens {
            id_token: Some("other-id".into()),
            ..grant.clone()
        },
        GrantedTokens {
            token_expiry: later(grant.token_expiry),
            ..grant.clone()
        },
        GrantedTokens {
            refresh_due_at: later(grant.refresh_due_at),
            ..grant.clone()
        },
    ];
    for other in mismatched {
        assert_ne!(
            state(other.clone()).await,
            RowState::AlreadyStored,
            "{other:?}"
        );
    }
    ChatGptPlanAccountStore::sign_out(&f.pool, &f.bus, &f.mock.auth, None)
        .await
        .unwrap();
    assert_eq!(state(grant).await, RowState::Superseded, "signed out");
    f.done().await;
}

#[tokio::test]
async fn a_landed_non_rotating_write_is_stored_after_later_failures() {
    let f = Fixture::new().await;
    f.sign_in(granted("stale", "r1", -10)).await;
    let grant = GrantedTokens {
        refresh_token: None,
        ..granted("renewed", "unused", 600)
    };
    ChatGptPlanAccountStore::update_tokens(&f.pool, "r1", &grant)
        .await
        .unwrap();
    let persisted = crate::llm::renewal::persist_with_retry(
        short_budget(),
        || async { Err(sqlx::Error::Protocol("acknowledgement lost".into())) },
        || ChatGptPlanAccountStore::row_state(&f.pool, "r1", &grant),
    )
    .await;
    assert_eq!(persisted, Persisted::Stored);
    f.done().await;
}
