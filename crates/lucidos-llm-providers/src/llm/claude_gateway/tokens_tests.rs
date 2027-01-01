use super::*;
use crate::core::secret_store::SEALED_PREFIX;
use crate::llm::claude_gateway::account::ClaudeGatewaySignOutReason;
use crate::llm::claude_gateway::mock_gateway::{ManualClock, MockGateway, ScriptedResolver};
use crate::llm::renewal::{open_transaction, RowState, WriteOutcome};
use crate::test_support::{setup_test_db, teardown_test_db};
use axum::http::StatusCode;
use chrono::{Duration, Utc};

fn granted(access: &str, refresh: Option<&str>, expires_in: i64) -> GrantedTokens {
    GrantedTokens {
        access_token: access.into(),
        refresh_token: refresh.map(str::to_string),
        token_expiry: Some(Utc::now() + Duration::seconds(expires_in)),
        email: Some("user@example.com".into()),
    }
}

struct Fixture {
    pool: PgPool,
    db_name: String,
    bus: EventBus,
    gateway: MockGateway,
    refresh_lock: Arc<RefreshLock>,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_gateway(MockGateway::start().await).await
    }

    async fn expired_with_dns() -> Self {
        let f = Self::with_gateway(MockGateway::start_with_dns().await).await;
        f.sign_in(
            &f.gateway.origin,
            granted("stale-access", Some("stale-refresh"), -10),
        )
        .await;
        f
    }

    async fn with_gateway(gateway: MockGateway) -> Self {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _callback_rx) = EventBus::new(pool.clone());
        Self {
            pool,
            db_name,
            bus,
            gateway,
            refresh_lock: Arc::default(),
        }
    }

    async fn sign_in(&self, issuer: &GatewayOrigin, tokens: GrantedTokens) {
        ClaudeGatewayAccountStore::sign_in(&self.pool, &self.bus, issuer, &tokens, None)
            .await
            .unwrap();
    }

    fn source(&self) -> StoredGatewayAccess {
        StoredGatewayAccess::new(
            self.pool.clone(),
            self.bus.clone(),
            self.gateway.origin.clone(),
            self.refresh_lock.clone(),
        )
    }

    async fn emitted(&self, event_type: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = $1")
            .bind(event_type)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn stored(&self) -> Option<ClaudeGatewayAccount> {
        ClaudeGatewayAccountStore::get(&self.pool).await.unwrap()
    }

    fn revoked(&self) -> Vec<String> {
        self.gateway
            .seen()
            .into_iter()
            .filter(|s| s.path == "/oauth/revoke")
            .map(|s| s.form["token"].clone())
            .collect()
    }

    async fn signed_out(&self, reason: ClaudeGatewaySignOutReason) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE event_type = 'ClaudeGatewaySignedOut'
               AND payload->'data'->>'reason' = $1",
        )
        .bind(reason.as_str())
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// Renews on a spawned task, as a turn would, so the test can abort it.
    fn spawn_bearer(&self) -> tokio::task::JoinHandle<Result<String, BoxError>> {
        let source = self.source();
        tokio::spawn(async move { source.bearer().await })
    }

    /// A transaction holding the account row's lock until it ends.
    async fn lock_row(&self) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM claude_gateway_accounts FOR UPDATE")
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
             CREATE TRIGGER refuse_write BEFORE UPDATE ON claude_gateway_accounts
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

fn rotate_to(f: &Fixture, access: &str, refresh: &str) {
    f.gateway.reply_to_token(
        StatusCode::OK,
        serde_json::json!({"access_token": access, "refresh_token": refresh, "expires_in": 3600}),
    );
}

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
async fn renewal_recovers_after_one_or_two_failed_lookups() {
    let mut observations = Vec::new();
    for failures in [1, 2] {
        let f = Fixture::expired_with_dns().await;
        let resolver = ScriptedResolver::new(failures);
        f.gateway.reply_to_token(
            StatusCode::OK,
            serde_json::json!({
                "access_token": "renewed", "refresh_token": "rotated", "expires_in": 3600
            }),
        );
        let result = f
            .source()
            .with_discovery_resolver(resolver.clone(), ManualClock::new(true))
            .bearer()
            .await;
        observations.push((
            result.map_err(|e| e.to_string()),
            resolver.lookups(),
            f.gateway.discovery_gets(),
            f.gateway.token_forms().len(),
        ));
        f.done().await;
    }
    assert_eq!(
        observations,
        [
            (Ok("renewed".into()), 2, 1, 1),
            (Ok("renewed".into()), 3, 1, 1)
        ]
    );
}

#[tokio::test]
async fn discovery_exhaustion_is_diagnostic_and_keeps_the_sign_in() {
    let f = Fixture::expired_with_dns().await;
    let resolver = ScriptedResolver::new(usize::MAX);
    let clock = ManualClock::new(true);
    let text = f
        .source()
        .with_discovery_resolver(resolver.clone(), clock.clone())
        .bearer()
        .await
        .unwrap_err()
        .to_string();
    let account = ClaudeGatewayAccountStore::get(&f.pool)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(account.issuer, f.gateway.origin.as_str());
    assert_eq!(account.access_token, "stale-access");
    assert_eq!(account.refresh_token.as_deref(), Some("stale-refresh"));
    assert_eq!(f.emitted("ClaudeGatewaySignedOut").await, 0);
    assert_eq!(f.gateway.discovery_gets(), 0);
    assert!(f.gateway.token_forms().is_empty());
    assert!(text.contains(f.gateway.origin.as_str()));
    assert!(text.contains("3 tries over 3.0 s"));
    assert!(crate::engine::model_reachability::model_is_unreachable(
        &format!("API Error: 502 {text}"),
        None
    ));
    assert!(!text.contains("stale-access") && !text.contains("stale-refresh"));
    assert_eq!(
        clock.pauses(),
        [
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(2)
        ]
    );
    f.done().await;
    assert_eq!(
        (
            resolver.lookups(),
            text.contains("DNS lookup failed; 3 tries over")
        ),
        (3, true),
        "{text}"
    );
}

#[tokio::test]
async fn queued_renewals_share_discovery_exhaustion() {
    let f = Fixture::expired_with_dns().await;
    let resolver = ScriptedResolver::new(usize::MAX);
    let source = f
        .source()
        .with_discovery_resolver(resolver.clone(), ManualClock::new(true));
    let held = f.refresh_lock.0.lock().await;
    let queued = async {
        let errors =
            futures::future::join_all((0..4).map(|_| source.renew_rejected("stale-access"))).await;
        errors
            .into_iter()
            .map(|err| err.unwrap_err().to_string())
            .collect::<Vec<_>>()
    };
    let mut queued = std::pin::pin!(queued);
    assert!(futures::poll!(&mut queued).is_pending());
    drop(held);
    let errors = queued.await;
    f.done().await;
    assert!(
        errors.windows(2).all(|pair| pair[0] == pair[1]),
        "{errors:?}"
    );
    assert_eq!(resolver.lookups(), 3, "only one recovery for all waiters");
}

#[tokio::test]
async fn discovery_exhaustion_does_not_cross_origins_or_stop_fresh_waiters() {
    let f = Fixture::expired_with_dns().await;
    let other = MockGateway::start_with_dns().await;
    let resolver = ScriptedResolver::new(3);
    let other_resolver = ScriptedResolver::new(usize::MAX);
    let clock = ManualClock::new(true);
    let source = f
        .source()
        .with_discovery_resolver(resolver.clone(), clock.clone());
    let foreign = StoredGatewayAccess::new(
        f.pool.clone(),
        f.bus.clone(),
        other.origin.clone(),
        f.refresh_lock.clone(),
    )
    .with_discovery_resolver(other_resolver.clone(), clock);
    f.gateway.reply_to_token(
        StatusCode::OK,
        serde_json::json!({"access_token": "renewed", "expires_in": 3600}),
    );

    let held = f.refresh_lock.0.lock().await;
    let mut first = std::pin::pin!(source.renew_rejected("stale-access"));
    let mut second = std::pin::pin!(foreign.renew_rejected("other-access"));
    let mut third = std::pin::pin!(source.renew_rejected("stale-access"));
    assert!(futures::poll!(&mut first).is_pending());
    assert!(futures::poll!(&mut second).is_pending());
    assert!(futures::poll!(&mut third).is_pending());
    drop(held);
    let original = first.await.unwrap_err().to_string();
    let mut fresh = std::pin::pin!(source.renew_rejected("stale-access"));
    assert!(futures::poll!(&mut fresh).is_pending());

    f.sign_in(
        &other.origin,
        granted("other-access", Some("other-refresh"), -10),
    )
    .await;
    let other_error = second.await.unwrap_err().to_string();
    assert!(other_error.contains(other.origin.as_str()), "{other_error}");
    assert_eq!(other_resolver.lookups(), 3);
    assert!(other.token_forms().is_empty());

    f.sign_in(
        &f.gateway.origin,
        granted("stale-access", Some("stale-refresh"), -10),
    )
    .await;
    assert_eq!(third.await.unwrap_err().to_string(), original);
    assert_eq!(resolver.lookups(), 3);
    assert_eq!(fresh.await.unwrap(), "renewed");
    assert_eq!(resolver.lookups(), 4);
    assert_eq!(f.gateway.discovery_gets(), 1);
    assert_eq!(f.gateway.token_forms().len(), 1);
    f.done().await;
}

#[tokio::test]
async fn discovery_does_not_retry_inside_a_metered_deadline() {
    use crate::llm::metered::{self, CallCost, CostSink};

    struct Bounded;
    #[async_trait::async_trait]
    impl CostSink for Bounded {
        async fn record(&self, _: CallCost<'_>) {
            panic!("the model should not be reached");
        }

        fn deadline(&self) -> Option<Instant> {
            Some(Instant::now() + std::time::Duration::from_secs(10))
        }
    }

    let f = Fixture::expired_with_dns().await;
    let clock = ManualClock::new(true);
    let resolver = ScriptedResolver::new(usize::MAX);
    let source = f
        .source()
        .with_discovery_resolver(resolver.clone(), clock.clone());
    let provider = crate::llm::AnthropicProvider::claude_gateway(
        f.gateway.origin.clone(),
        Arc::new(source),
        "claude-sonnet-5-5".into(),
    )
    .unwrap();
    let error = metered::chat(
        &Bounded,
        &provider,
        0,
        Vec::new(),
        Vec::new(),
        Default::default(),
        None,
        None,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("could not reach") && !error.contains("tries over"),
        "{error}"
    );
    assert!(clock.pauses().is_empty());
    assert_eq!(resolver.lookups(), 1);
    assert!(f.gateway.paths().is_empty());
    f.done().await;
}

#[tokio::test]
async fn dropping_a_paused_discovery_unlocks_renewal() {
    let f = Fixture::expired_with_dns().await;
    let resolver = ScriptedResolver::new(1);
    let clock = ManualClock::new(false);
    let source = f
        .source()
        .with_discovery_resolver(resolver.clone(), clock.clone());
    f.gateway.reply_to_token(
        StatusCode::OK,
        serde_json::json!({"access_token": "renewed", "expires_in": 3600}),
    );
    let mut pending = Box::pin(source.renew_rejected("stale-access"));
    let early = tokio::select! {
        _ = clock.next_pause() => None,
        result = &mut pending => Some(result),
        _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => panic!("no discovery pause"),
    };
    drop(pending);
    assert_eq!(resolver.lookups(), 1);
    assert!(f.refresh_lock.0.try_lock().is_ok());
    assert!(f
        .refresh_lock
        .discovery_exhaustion(&f.gateway.origin)
        .await
        .is_none());
    clock.advance(std::time::Duration::from_secs(6));
    let result = source.renew_rejected("stale-access").await;
    assert_eq!(result.unwrap(), "renewed");
    assert_eq!(resolver.lookups(), 2);
    assert_eq!(f.gateway.discovery_gets(), 1);
    assert_eq!(f.gateway.token_forms().len(), 1);
    f.done().await;
    assert!(
        early.is_none(),
        "renewal completed before it could be cancelled: {early:?}"
    );
}

#[tokio::test]
async fn a_disconnected_token_post_is_never_replayed() {
    let f = Fixture::expired_with_dns().await;
    f.gateway.disconnect_after_token_post();
    assert!(f.source().bearer().await.is_err());
    assert_eq!(f.gateway.discovery_gets(), 1);
    assert_eq!(f.gateway.token_forms().len(), 1);
    f.done().await;
}

#[tokio::test]
async fn a_fresh_token_is_presented_without_a_refresh() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("fresh", Some("r"), 3600))
        .await;
    assert_eq!(f.source().bearer().await.unwrap(), "fresh");
    assert!(f.gateway.paths().is_empty(), "no refresh, no request");
    f.done().await;
}

#[tokio::test]
async fn no_sign_in_says_where_to_sign_in() {
    let f = Fixture::new().await;
    let err = f.source().bearer().await.unwrap_err().to_string();
    assert!(
        err.contains("not signed in") && err.contains(SIGN_IN_LOCATION),
        "{err}"
    );
    f.done().await;
}

#[tokio::test]
async fn a_sign_in_to_another_gateway_is_refused() {
    let f = Fixture::new().await;
    let other = GatewayOrigin::parse("https://gateway.example").unwrap();
    f.sign_in(&other, granted("theirs", Some("r"), 3600)).await;
    let err = f.source().bearer().await.unwrap_err().to_string();
    assert!(
        err.contains("https://gateway.example") && err.contains("Sign in again"),
        "{err}"
    );
    assert!(f.gateway.paths().is_empty());
    f.done().await;
}

#[tokio::test]
async fn an_expired_token_refreshes_before_the_call() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    f.gateway.reply_to_token(
        StatusCode::OK,
        serde_json::json!({"access_token": "renewed", "refresh_token": "r2", "expires_in": 3600}),
    );

    assert_eq!(f.source().bearer().await.unwrap(), "renewed");
    let forms = f.gateway.token_forms();
    assert_eq!(forms.len(), 1);
    assert_eq!(forms[0]["grant_type"], "refresh_token");
    assert_eq!(forms[0]["refresh_token"], "r1");
    assert!(
        !forms[0].contains_key("client_id"),
        "a public client sends none"
    );

    let stored = ClaudeGatewayAccountStore::get(&f.pool)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.access_token, "renewed");
    assert_eq!(stored.refresh_token.as_deref(), Some("r2"));
    assert_eq!(
        f.emitted("ClaudeGatewaySignedIn").await,
        1,
        "a refresh is silent"
    );
    f.done().await;
}

#[tokio::test]
async fn the_stored_tokens_are_sealed() {
    let f = Fixture::new().await;
    let raw = || async {
        sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT access_token, refresh_token FROM claude_gateway_accounts",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap()
    };
    let sealed = |(access, refresh): (String, Option<String>)| {
        access.starts_with(SEALED_PREFIX)
            && refresh.is_some_and(|refresh| refresh.starts_with(SEALED_PREFIX))
    };
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    assert!(sealed(raw().await), "after the sign-in");
    f.gateway.reply_to_token(
        StatusCode::OK,
        serde_json::json!({"access_token": "renewed", "refresh_token": "r2", "expires_in": 3600}),
    );
    assert_eq!(f.source().bearer().await.unwrap(), "renewed");
    assert!(sealed(raw().await), "after the refresh");
    f.done().await;
}

#[tokio::test]
async fn concurrent_calls_refresh_once() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), 30))
        .await;
    f.gateway.reply_to_token(
        StatusCode::OK,
        serde_json::json!({"access_token": "renewed", "expires_in": 3600}),
    );
    let (first, second) = (f.source(), f.source());
    let (a, b) = tokio::join!(first.bearer(), second.bearer());
    assert_eq!(
        (a.unwrap(), b.unwrap()),
        ("renewed".into(), "renewed".into())
    );
    assert_eq!(f.gateway.token_forms().len(), 1);
    let stored = ClaudeGatewayAccountStore::get(&f.pool)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.refresh_token.as_deref(),
        Some("r1"),
        "kept when none is rotated in"
    );
    f.done().await;
}

#[tokio::test]
async fn invalid_grant_signs_out_and_says_sign_in_again() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    f.gateway.refuse_token("invalid_grant");

    let err = f.source().bearer().await.unwrap_err().to_string();
    assert!(err.contains("Sign in to the Claude gateway again"), "{err}");
    assert!(ClaudeGatewayAccountStore::get(&f.pool)
        .await
        .unwrap()
        .is_none());
    assert_eq!(f.emitted("ClaudeGatewaySignedOut").await, 1);
    assert!(ClaudeGatewayAccountStore::rejected_last(&f.pool)
        .await
        .unwrap());
    f.done().await;
}

#[tokio::test]
async fn another_refusal_keeps_the_sign_in() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    f.gateway.refuse_token("temporarily_unavailable");
    let err = f.source().bearer().await.unwrap_err().to_string();
    assert!(err.contains("temporarily_unavailable"), "{err}");
    assert!(ClaudeGatewayAccountStore::get(&f.pool)
        .await
        .unwrap()
        .is_some());
    f.done().await;
}

#[tokio::test]
async fn an_expired_token_with_no_refresh_token_says_sign_in_again() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", None, -10))
        .await;
    let err = f.source().bearer().await.unwrap_err().to_string();
    assert!(err.contains("again"), "{err}");
    assert!(f.gateway.paths().is_empty());
    f.done().await;
}

#[tokio::test]
async fn forgetting_a_rejected_token_keeps_a_newer_sign_in() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("new", Some("r-new"), 3600))
        .await;
    let forgot = ClaudeGatewayAccountStore::forget_rejected(
        &f.pool,
        &f.bus,
        RejectedToken::Refresh("r-old"),
    )
    .await
    .unwrap();
    assert!(!forgot);
    assert!(ClaudeGatewayAccountStore::get(&f.pool)
        .await
        .unwrap()
        .is_some());
    assert_eq!(f.emitted("ClaudeGatewaySignedOut").await, 0);
    f.done().await;
}

#[tokio::test]
async fn a_rejected_token_renews() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("ended", Some("r1"), 3600))
        .await;
    f.gateway.reply_to_token(
        StatusCode::OK,
        serde_json::json!({"access_token": "renewed", "expires_in": 3600}),
    );
    let source = f.source();
    assert_eq!(source.renew_rejected("ended").await.unwrap(), "renewed");
    assert_eq!(
        source.renew_rejected("ended").await.unwrap(),
        "renewed",
        "a second turn takes the renewed token"
    );
    assert_eq!(f.gateway.token_forms().len(), 1);
    f.done().await;
}

#[tokio::test]
async fn a_rejected_token_with_no_refresh_token_signs_out() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("ended", None, 3600))
        .await;
    let err = f.source().renew_rejected("ended").await.unwrap_err();
    assert!(err.to_string().contains("again"), "{err}");
    assert!(ClaudeGatewayAccountStore::get(&f.pool)
        .await
        .unwrap()
        .is_none());
    assert!(ClaudeGatewayAccountStore::rejected_last(&f.pool)
        .await
        .unwrap());
    f.done().await;
}

#[tokio::test]
async fn a_refresh_never_overwrites_a_newer_sign_in() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("new", Some("r-new"), 3600))
        .await;
    let stored = ClaudeGatewayAccountStore::update_tokens(
        &f.pool,
        f.gateway.origin.as_str(),
        "r-old",
        &granted("from-old", Some("r-old-2"), 3600),
    )
    .await
    .unwrap();
    assert_eq!(stored, WriteOutcome::Superseded);
    let account = ClaudeGatewayAccountStore::get(&f.pool)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(account.access_token, "new");
    assert_eq!(account.refresh_token.as_deref(), Some("r-new"));
    f.done().await;
}

#[tokio::test]
async fn sign_in_and_sign_out_announce_without_tokens() {
    let f = Fixture::new().await;
    f.sign_in(
        &f.gateway.origin,
        granted("secret-access", Some("secret-refresh"), 3600),
    )
    .await;
    assert!(ClaudeGatewayAccountStore::sign_out(
        &f.pool,
        &f.bus,
        ClaudeGatewaySignOutReason::SignedOut,
        None,
    )
    .await
    .unwrap());
    assert!(!ClaudeGatewayAccountStore::sign_out(
        &f.pool,
        &f.bus,
        ClaudeGatewaySignOutReason::SignedOut,
        None,
    )
    .await
    .unwrap());
    assert_eq!(f.emitted("ClaudeGatewaySignedIn").await, 1);
    assert_eq!(f.emitted("ClaudeGatewaySignedOut").await, 1);
    assert!(!ClaudeGatewayAccountStore::rejected_last(&f.pool)
        .await
        .unwrap());
    let payloads: Vec<String> = sqlx::query_scalar(
        "SELECT payload::text FROM events WHERE event_type LIKE 'ClaudeGateway%'",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert!(
        payloads.iter().all(|p| !p.contains("secret")),
        "{payloads:?}"
    );
    assert!(
        payloads
            .iter()
            .all(|p| p.contains(f.gateway.origin.as_str())),
        "{payloads:?}"
    );
    f.done().await;
}

#[tokio::test]
async fn a_sign_out_revokes_and_a_rejection_does_not() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("access", Some("refresh"), 3600))
        .await;
    ClaudeGatewayAccountStore::sign_out(
        &f.pool,
        &f.bus,
        ClaudeGatewaySignOutReason::SignedOut,
        None,
    )
    .await
    .unwrap();
    let revoked = || {
        f.gateway
            .seen()
            .into_iter()
            .filter(|s| s.path == "/oauth/revoke")
            .map(|s| s.form["token"].clone())
            .collect::<Vec<_>>()
    };
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while revoked().len() < 2 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(revoked(), vec!["access", "refresh"]);

    f.sign_in(&f.gateway.origin, granted("ended", Some("r2"), 3600))
        .await;
    ClaudeGatewayAccountStore::forget_rejected(&f.pool, &f.bus, RejectedToken::Refresh("r2"))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(revoked().len(), 2, "a rejected sign-in is not revoked");
    f.done().await;
}

#[tokio::test]
async fn no_generic_oauth_reader_sees_the_gateway_token() {
    let f = Fixture::new().await;
    f.sign_in(
        &f.gateway.origin,
        granted("secret-access", Some("secret-refresh"), 3600),
    )
    .await;
    assert!(crate::core::OAuthStore::list_all_with_tokens(&f.pool)
        .await
        .unwrap()
        .is_empty());
    assert!(crate::core::OAuthStore::list(&f.pool)
        .await
        .unwrap()
        .is_empty());
    f.done().await;
}

#[test]
fn debug_never_shows_a_token() {
    let account = ClaudeGatewayAccount {
        issuer: "https://gateway.example".into(),
        email: None,
        access_token: "secret-access".into(),
        refresh_token: Some("secret-refresh".into()),
        token_expiry: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        managed_settings: None,
        managed_settings_etag: None,
        managed_settings_fetched_at: None,
        managed_telemetry_since: None,
    };
    let shown = format!("{account:?}");
    assert!(!shown.contains("secret"), "{shown}");
}

#[test]
fn the_reported_account_falls_back_to_the_access_token_email() {
    use crate::llm::claude_gateway::account::ClaudeGatewayAccountInfo;
    use crate::llm::claude_gateway::token_endpoint::tests::id_token;
    let mut account = ClaudeGatewayAccount {
        issuer: "https://gateway.example".into(),
        email: None,
        access_token: id_token(serde_json::json!({"email": "access@example.com"})),
        refresh_token: None,
        token_expiry: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        managed_settings: None,
        managed_settings_etag: None,
        managed_settings_fetched_at: None,
        managed_telemetry_since: None,
    };
    let info = ClaudeGatewayAccountInfo::from(&account);
    assert_eq!(info.email.as_deref(), Some("access@example.com"));
    account.email = Some("stored@example.com".into());
    let info = ClaudeGatewayAccountInfo::from(&account);
    assert_eq!(info.email.as_deref(), Some("stored@example.com"));
}

// Cancellation-safe renewal: docs/plans/2026-12-24-cancellation-safe-token-renewal.md

#[tokio::test]
async fn a_renewal_cancelled_after_the_send_keeps_the_rotated_sign_in() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    rotate_to(&f, "renewed", "r2");
    let hold = f.gateway.hold_token_replies();

    let caller = f.spawn_bearer();
    hold.arrived().await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    let waiter = f.spawn_bearer();
    hold.release();

    assert_eq!(
        within("the waiter", waiter).await.unwrap().unwrap(),
        "renewed"
    );
    assert_eq!(f.gateway.token_forms().len(), 1, "the waiter sent nothing");
    let stored = f.stored().await.unwrap();
    assert_eq!(stored.access_token, "renewed");
    assert_eq!(stored.refresh_token.as_deref(), Some("r2"));
    assert_eq!(f.emitted("ClaudeGatewaySignedOut").await, 0);
    f.done().await;
}

#[tokio::test]
async fn a_renewal_cancelled_while_the_row_is_locked_still_stores() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    rotate_to(&f, "renewed", "r2");
    let row = f.lock_row().await;

    let caller = f.spawn_bearer();
    eventually("the send", || async { f.gateway.token_forms().len() == 1 }).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    caller.abort();
    row.commit().await.unwrap();

    eventually("the rotated token stored", || async {
        f.stored().await.unwrap().refresh_token.as_deref() == Some("r2")
    })
    .await;
    f.done().await;
}

#[tokio::test]
async fn a_refusal_cancelled_mid_reply_still_signs_out() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    f.gateway.refuse_token("invalid_grant");
    let hold = f.gateway.hold_token_replies();

    let caller = f.spawn_bearer();
    hold.arrived().await;
    caller.abort();
    hold.release();

    eventually("the rejected sign-in forgotten", || async {
        f.signed_out(ClaudeGatewaySignOutReason::Rejected).await == 1
    })
    .await;
    assert!(f.stored().await.is_none());
    assert!(ClaudeGatewayAccountStore::rejected_last(&f.pool)
        .await
        .unwrap());
    assert_eq!(f.gateway.token_forms().len(), 1);
    f.done().await;
}

#[tokio::test]
async fn a_cancelled_caller_returns_at_its_own_deadline() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    rotate_to(&f, "renewed", "r2");
    let hold = f.gateway.hold_token_replies();

    let started = tokio::time::Instant::now();
    let source = f.source();
    let late = tokio::time::timeout(std::time::Duration::from_millis(100), source.bearer()).await;
    assert!(late.is_err(), "the caller's own deadline wins");
    assert!(started.elapsed() < std::time::Duration::from_secs(1));

    hold.release();
    eventually("the renewal stored", || async {
        f.stored().await.unwrap().access_token == "renewed"
    })
    .await;
    f.done().await;
}

#[tokio::test]
async fn a_held_row_cannot_hold_the_lock_past_the_budget() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    rotate_to(&f, "renewed", "r2");
    let row = f.lock_row().await;

    let started = tokio::time::Instant::now();
    let err = f
        .source()
        .with_budget(short_budget())
        .bearer()
        .await
        .unwrap_err()
        .to_string();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(err.contains("Could not store the renewed"), "{err}");
    assert!(!err.contains("r2"), "no token: {err}");
    assert!(f.refresh_lock.0.try_lock().is_ok(), "the lock is free");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(f.revoked().is_empty(), "an unsure outcome is not revoked");
    row.rollback().await.unwrap();
    f.done().await;
}

#[tokio::test]
async fn a_held_row_cannot_hold_the_lock_past_the_budget_on_a_refusal() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    f.gateway.refuse_token("invalid_grant");
    let row = f.lock_row().await;

    let started = tokio::time::Instant::now();
    let err = f
        .source()
        .with_budget(short_budget())
        .bearer()
        .await
        .unwrap_err()
        .to_string();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(err.contains("again"), "{err}");
    assert!(f.refresh_lock.0.try_lock().is_ok(), "the lock is free");
    row.rollback().await.unwrap();
    assert!(f.stored().await.is_some(), "nothing was forgotten");
    assert_eq!(f.emitted("ClaudeGatewaySignedOut").await, 0);
    f.done().await;
}

#[tokio::test]
async fn a_stalled_announcement_does_not_hold_the_lock_and_still_lands() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    f.gateway.refuse_token("invalid_grant");
    let mut events = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE events IN EXCLUSIVE MODE")
        .execute(&mut *events)
        .await
        .unwrap();

    let caller = f.spawn_bearer();
    eventually("the sign-in removed", || async {
        f.stored().await.is_none()
    })
    .await;
    eventually("the lock freed while the event write stalls", || async {
        f.refresh_lock.0.try_lock().is_ok()
    })
    .await;
    events.commit().await.unwrap();

    assert!(within("the caller", caller).await.unwrap().is_err());
    assert_eq!(f.signed_out(ClaudeGatewaySignOutReason::Rejected).await, 1);
    f.done().await;
}

#[tokio::test]
async fn a_sign_out_during_the_send_revokes_the_rotated_grant() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    rotate_to(&f, "renewed", "r2");
    let hold = f.gateway.hold_token_replies();

    let caller = f.spawn_bearer();
    hold.arrived().await;
    ClaudeGatewayAccountStore::sign_out(
        &f.pool,
        &f.bus,
        ClaudeGatewaySignOutReason::SignedOut,
        None,
    )
    .await
    .unwrap();
    caller.abort();
    hold.release();

    eventually("the rotated grant revoked", || async {
        let revoked = f.revoked();
        revoked.contains(&"renewed".to_string()) && revoked.contains(&"r2".to_string())
    })
    .await;
    assert!(f.stored().await.is_none(), "the sign-out holds");
    f.done().await;
}

#[tokio::test]
async fn a_newer_sign_in_during_the_send_is_kept_and_its_echoed_token_is_not_revoked() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    rotate_to(&f, "renewed", "r2");
    let hold = f.gateway.hold_token_replies();

    let caller = f.spawn_bearer();
    hold.arrived().await;
    f.sign_in(&f.gateway.origin, granted("other", Some("r2"), 3600))
        .await;
    hold.release();

    let err = within("the caller", caller).await.unwrap().unwrap_err();
    assert!(err.to_string().contains("not signed in"), "{err}");
    eventually("the unheld bearer revoked", || async {
        f.revoked().contains(&"renewed".to_string())
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(f.revoked(), vec!["renewed"], "r2 is the newer sign-in's");
    let stored = f.stored().await.unwrap();
    assert_eq!(stored.access_token, "other");
    assert_eq!(stored.refresh_token.as_deref(), Some("r2"));
    f.done().await;
}

#[tokio::test]
async fn a_failed_write_revokes_only_tokens_the_sign_in_does_not_hold() {
    for (grant_access, grant_refresh, expected) in [
        ("stale", "r2", vec!["r2"]),
        ("renewed", "r1", vec!["renewed"]),
        ("renewed", "r2", vec!["renewed", "r2"]),
    ] {
        let f = Fixture::new().await;
        f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
            .await;
        rotate_to(&f, grant_access, grant_refresh);
        f.refuse_writes().await;

        let err = f.source().bearer().await.unwrap_err().to_string();
        assert!(err.contains("writes refused"), "{err}");
        eventually("the unheld tokens revoked", || async {
            f.revoked().len() == expected.len()
        })
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(f.revoked(), expected, "{grant_access} / {grant_refresh}");
        f.done().await;
    }
}

#[tokio::test]
async fn two_non_rotating_renewals_present_the_kept_refresh_token() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    f.gateway.reply_to_token(
        StatusCode::OK,
        serde_json::json!({"access_token": "a1", "expires_in": 30}),
    );
    f.gateway.reply_to_token(
        StatusCode::OK,
        serde_json::json!({"access_token": "a2", "expires_in": 3600}),
    );
    assert_eq!(f.source().bearer().await.unwrap(), "a1");
    assert_eq!(f.source().bearer().await.unwrap(), "a2");
    let forms = f.gateway.token_forms();
    assert_eq!(forms.len(), 2);
    assert!(forms.iter().all(|form| form["refresh_token"] == "r1"));
    f.done().await;
}

#[tokio::test]
async fn a_reply_lost_in_transit_keeps_the_sign_in_and_is_not_resent() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    f.gateway.disconnect_after_token_post();

    let err = f.source().bearer().await.unwrap_err().to_string();
    assert!(
        err.contains("Could not renew the Claude gateway sign-in"),
        "{err}"
    );
    assert!(
        !crate::engine::model_reachability::model_is_unreachable(
            &format!("API Error: 502 {err}"),
            None
        ),
        "{err}"
    );
    assert_eq!(f.gateway.token_forms().len(), 1);
    let stored = f.stored().await.unwrap();
    assert_eq!(stored.access_token, "stale");
    assert_eq!(stored.refresh_token.as_deref(), Some("r1"));
    assert_eq!(f.emitted("ClaudeGatewaySignedOut").await, 0);
    f.done().await;
}

#[tokio::test]
async fn a_cancel_before_the_handoff_spends_nothing() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    rotate_to(&f, "renewed", "r2");
    let hold = f.gateway.hold_discovery();

    let caller = f.spawn_bearer();
    hold.arrived().await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    drop(within("the lock", f.refresh_lock.0.lock()).await);
    hold.release();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(f.gateway.token_forms().is_empty());
    f.done().await;
}

#[tokio::test]
async fn a_sign_out_that_wins_against_a_refusal_is_the_only_one_announced() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    f.gateway.refuse_token("invalid_grant");
    let hold = f.gateway.hold_token_replies();

    let caller = f.spawn_bearer();
    hold.arrived().await;
    ClaudeGatewayAccountStore::sign_out(
        &f.pool,
        &f.bus,
        ClaudeGatewaySignOutReason::SignedOut,
        None,
    )
    .await
    .unwrap();
    hold.release();

    assert!(within("the caller", caller).await.unwrap().is_err());
    assert_eq!(f.emitted("ClaudeGatewaySignedOut").await, 1);
    assert!(!ClaudeGatewayAccountStore::rejected_last(&f.pool)
        .await
        .unwrap());
    f.done().await;
}

fn renewal(f: &Fixture, budget: RenewalBudget) -> Renewal {
    Renewal {
        pool: f.pool.clone(),
        event_bus: f.bus.clone(),
        origin: f.gateway.origin.clone(),
        account: ClaudeGatewayAccount {
            issuer: f.gateway.origin.to_string(),
            email: None,
            access_token: "stale".into(),
            refresh_token: Some("r1".into()),
            token_expiry: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            managed_settings: None,
            managed_settings_etag: None,
            managed_settings_fetched_at: None,
            managed_telemetry_since: None,
        },
        refresh_token: "r1".into(),
        token_url: String::new(),
        budget,
    }
}

#[tokio::test]
async fn an_ambiguous_removal_is_announced_only_when_its_own_transaction_committed() {
    let f = Fixture::new().await;
    let issuer = f.gateway.origin.to_string();
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    let r = renewal(&f, RenewalBudget::default());
    let ambiguous = |id| Bounded::Ambiguous("connection reset".into(), id);

    let (tx, rolled_back) = open_transaction(&f.pool).await;
    tx.rollback().await.unwrap();
    sqlx::query("DELETE FROM claude_gateway_accounts")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        r.settle_removal(ambiguous(rolled_back)).await,
        None,
        "a concurrent sign-out removed the row, not this renewal"
    );

    let (tx, in_flight) = open_transaction(&f.pool).await;
    let (settled, ()) = tokio::join!(r.settle_removal(ambiguous(in_flight)), async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        tx.commit().await.unwrap();
    });
    assert_eq!(settled, Some(issuer), "it waits for the commit in flight");

    let (tx, never_ends) = open_transaction(&f.pool).await;
    assert_eq!(
        renewal(&f, short_budget())
            .settle_removal(ambiguous(never_ends))
            .await,
        None,
        "unsure within the budget"
    );
    tx.rollback().await.unwrap();
    assert_eq!(
        r.settle_removal(Bounded::Unchanged("lock timeout".into()))
            .await,
        None,
        "a failure before COMMIT removed nothing"
    );
    assert_eq!(r.settle_removal(Bounded::Done(None)).await, None);
    f.done().await;
}

#[tokio::test]
async fn a_stalled_read_of_the_held_tokens_revokes_nothing_within_the_check_budget() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    let mut stall = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE claude_gateway_accounts IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *stall)
        .await
        .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        renewal(&f, short_budget()).revoke_unkept(&granted("renewed", Some("r2"), 3600)),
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
        let issuer = f.gateway.origin.to_string();
        f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
            .await;
        let grant = granted("renewed", rotated, 3600);
        let write = || ClaudeGatewayAccountStore::update_tokens(&f.pool, &issuer, "r1", &grant);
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
async fn a_rotation_that_keeps_the_access_token_is_written() {
    let f = Fixture::new().await;
    let issuer = f.gateway.origin.to_string();
    f.sign_in(&f.gateway.origin, granted("same", Some("r1"), 3600))
        .await;
    let grant = granted("same", Some("r2"), 7200);
    assert_eq!(
        ClaudeGatewayAccountStore::update_tokens(&f.pool, &issuer, "r1", &grant)
            .await
            .unwrap(),
        WriteOutcome::Stored
    );
    assert_eq!(
        f.stored().await.unwrap().refresh_token.as_deref(),
        Some("r2")
    );
    f.done().await;
}

#[tokio::test]
async fn the_row_state_tells_a_stored_grant_from_a_spent_or_superseded_row() {
    let f = Fixture::new().await;
    let issuer = f.gateway.origin.to_string();
    let state = |grant: GrantedTokens| {
        let (pool, issuer) = (f.pool.clone(), issuer.clone());
        async move {
            ClaudeGatewayAccountStore::row_state(&pool, &issuer, "r1", &grant)
                .await
                .unwrap()
        }
    };
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    let grant = granted("renewed", Some("r2"), 3600);
    assert_eq!(state(grant.clone()).await, RowState::Spent, "unchanged");

    ClaudeGatewayAccountStore::update_tokens(&f.pool, &issuer, "r1", &grant)
        .await
        .unwrap();
    assert_eq!(
        state(grant.clone()).await,
        RowState::AlreadyStored,
        "rotated"
    );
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
            token_expiry: grant.token_expiry.map(|at| at + Duration::seconds(1)),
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

    f.sign_in(&f.gateway.origin, granted("newer", Some("r-newer"), 3600))
        .await;
    assert_eq!(
        state(grant.clone()).await,
        RowState::Superseded,
        "newer sign-in"
    );
    ClaudeGatewayAccountStore::sign_out(
        &f.pool,
        &f.bus,
        ClaudeGatewaySignOutReason::SignedOut,
        None,
    )
    .await
    .unwrap();
    assert_eq!(state(grant).await, RowState::Superseded, "signed out");
    f.done().await;
}

#[tokio::test]
async fn a_landed_non_rotating_write_is_stored_after_later_failures() {
    let f = Fixture::new().await;
    let issuer = f.gateway.origin.to_string();
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    let grant = granted("renewed", None, 3600);
    ClaudeGatewayAccountStore::update_tokens(&f.pool, &issuer, "r1", &grant)
        .await
        .unwrap();
    let persisted = crate::llm::renewal::persist_with_retry(
        short_budget(),
        || async { Err(sqlx::Error::Protocol("acknowledgement lost".into())) },
        || ClaudeGatewayAccountStore::row_state(&f.pool, &issuer, "r1", &grant),
    )
    .await;
    assert_eq!(persisted, Persisted::Stored);
    f.done().await;
}

#[tokio::test]
async fn the_row_state_waits_for_a_commit_in_flight() {
    let f = Fixture::new().await;
    let issuer = f.gateway.origin.to_string();
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    let grant = granted("renewed", Some("r2"), 3600);
    let mut writer = f.lock_row().await;
    sqlx::query("UPDATE claude_gateway_accounts SET access_token = $1, refresh_token = $2, token_expiry = $3")
        .bind(crate::core::secret_store::Secret::<crate::core::secret_store::ClaudeGatewayAccessToken>::new("renewed"))
        .bind(crate::core::secret_store::Secret::<crate::core::secret_store::ClaudeGatewayRefreshToken>::new("r2"))
        .bind(grant.token_expiry)
        .execute(&mut *writer)
        .await
        .unwrap();
    let check = {
        let (pool, issuer, grant) = (f.pool.clone(), issuer.clone(), grant.clone());
        tokio::spawn(async move {
            ClaudeGatewayAccountStore::row_state(&pool, &issuer, "r1", &grant).await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    writer.commit().await.unwrap();
    assert_eq!(check.await.unwrap().unwrap(), RowState::AlreadyStored);

    let held = f.lock_row().await;
    assert!(
        ClaudeGatewayAccountStore::row_state(&f.pool, &issuer, "r1", &grant)
            .await
            .is_err(),
        "a lock held past the lock timeout is an error, never a guess"
    );
    held.rollback().await.unwrap();
    f.done().await;
}

#[tokio::test]
async fn a_write_and_check_that_both_fail_revoke_nothing() {
    let f = Fixture::new().await;
    f.sign_in(&f.gateway.origin, granted("stale", Some("r1"), -10))
        .await;
    rotate_to(&f, "renewed", "r2");
    let hold = f.gateway.hold_token_replies();
    let caller = {
        let source = f.source().with_budget(short_budget());
        tokio::spawn(async move { source.bearer().await })
    };
    hold.arrived().await;
    sqlx::query("ALTER TABLE claude_gateway_accounts RENAME TO claude_gateway_accounts_away")
        .execute(&f.pool)
        .await
        .unwrap();
    hold.release();

    let err = within("the caller", caller)
        .await
        .unwrap()
        .unwrap_err()
        .to_string();
    assert!(err.contains("Could not store the renewed"), "{err}");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(f.revoked().is_empty());
    sqlx::query("ALTER TABLE claude_gateway_accounts_away RENAME TO claude_gateway_accounts")
        .execute(&f.pool)
        .await
        .unwrap();
    f.done().await;
}
