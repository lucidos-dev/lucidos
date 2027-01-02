//! Shared DB test fixtures and `MockEventEmitter` usable both from
//! `lucidos-store`'s unit tests (`src/test_support.rs`) and its integration
//! tests (`tests/common/mod.rs`) without requiring a separate crate build.

#![cfg(any(test, feature = "test-support"))]

use lucidos_events::engine::event_bus::{
    BusEvent, EmitResult, EventBusEmitter, EventEmitter, HistoricalReplay, SystemEvent,
};
use sqlx::postgres::{PgPool, PgPoolOptions};
use sqlx::Connection;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

pub(crate) fn admin_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://lucidos:lucidos@localhost:5432/postgres".into())
}

/// INVARIANT: Connection URL for a throwaway database created by `setup_test_db`.
pub fn test_db_url(db_name: &str) -> String {
    let base = admin_url();
    let (before_query, query) = match base.split_once('?') {
        Some((head, q)) => (head, Some(q)),
        None => (base.as_str(), None),
    };
    let authority_start = before_query.find("//").map(|i| i + 2).unwrap_or(0);
    let swapped = match before_query[authority_start..].find('/') {
        Some(i) => format!("{}/{}", &before_query[..authority_start + i], db_name),
        None => format!("{}/{}", before_query, db_name),
    };
    match query {
        Some(q) => format!("{}?{}", swapped, q),
        None => swapped,
    }
}

pub const AGENT_DATABASE_URL: &str =
    "postgresql://lucidos_test_agent:pw@localhost:5432/lucidos_test?options=-c%20default_transaction_read_only%3Don";

pub fn install_agent_database_url() {
    super::set_agent_database_url(AGENT_DATABASE_URL.to_string());
}

pub async fn setup_test_db() -> (PgPool, String) {
    let db_name = format!(
        "lucidos_test_{}",
        Uuid::new_v4().to_string().replace('-', "")
    );
    clone_template_db(&template_db_name(super::migrator()), &db_name).await;
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&test_db_url(&db_name))
        .await
        .expect("connect test db");
    (pool, db_name)
}

/// INVARIANT: The template a migration set clones from. The hash covers every migration's
/// version and checksum, so an edited or added migration names a new template.
/// The prefix stays outside `lucidos_test_%`, which `test-engine.sh` sweeps.
pub(crate) fn template_db_name(migrator: &sqlx::migrate::Migrator) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for migration in migrator.iter() {
        hasher.update(migration.version.to_le_bytes());
        hasher.update(&migration.checksum);
    }
    let digest = format!("{:x}", hasher.finalize());
    format!("lucidos_template_{}", &digest[..16])
}

pub(crate) const STALE_TEMPLATE_SECS: i64 = 7 * 24 * 3600;

/// INVARIANT: Clone `template` into `db_name`, building the template first if needed.
pub(crate) async fn clone_template_db(template: &str, db_name: &str) {
    let mut admin = sqlx::PgConnection::connect(&admin_url())
        .await
        .expect("admin connect");
    loop {
        sqlx::query("SELECT pg_advisory_lock_shared(hashtext($1))")
            .bind(template)
            .execute(&mut admin)
            .await
            .expect("take template lock");
        let ready = template_is_ready(&mut admin, template).await;
        if ready {
            create_from_template(&mut admin, template, db_name).await;
        }
        sqlx::query("SELECT pg_advisory_unlock_shared(hashtext($1))")
            .bind(template)
            .execute(&mut admin)
            .await
            .expect("release template lock");
        if ready {
            break;
        }
        build_template_db(&mut admin, template).await;
    }
    admin.close().await.ok();
}

pub(crate) async fn template_is_ready(admin: &mut sqlx::PgConnection, template: &str) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT datistemplate FROM pg_database WHERE datname = $1")
        .bind(template)
        .fetch_optional(admin)
        .await
        .expect("read template state")
        .unwrap_or(false)
}

async fn create_from_template(admin: &mut sqlx::PgConnection, template: &str, db_name: &str) {
    let server_version: i32 =
        sqlx::query_scalar("SELECT current_setting('server_version_num')::int")
            .fetch_one(&mut *admin)
            .await
            .expect("read server version");
    let strategy = if server_version >= 150_000 {
        " STRATEGY FILE_COPY"
    } else {
        ""
    };
    let sql = format!("CREATE DATABASE \"{db_name}\" TEMPLATE \"{template}\"{strategy}");
    for attempt in 1.. {
        match sqlx::query(&sql).execute(&mut *admin).await {
            Ok(_) => return,
            Err(sqlx::Error::Database(e))
                if e.code().as_deref() == Some("55006") && attempt < 20 =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Err(e) => panic!("clone {template} into {db_name}: {e}"),
        }
    }
}

async fn build_template_db(admin: &mut sqlx::PgConnection, template: &str) {
    sqlx::query("SELECT pg_advisory_lock(hashtext($1))")
        .bind(template)
        .execute(&mut *admin)
        .await
        .expect("take template build lock");
    if !template_is_ready(admin, template).await {
        sqlx::query(&format!("DROP DATABASE IF EXISTS \"{template}\""))
            .execute(&mut *admin)
            .await
            .expect("drop half-built template");
        sqlx::query(&format!("CREATE DATABASE \"{template}\""))
            .execute(&mut *admin)
            .await
            .expect("create template");
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&test_db_url(template))
            .await
            .expect("connect template");
        super::migrator().run(&pool).await.expect("migrations");
        pool.close().await;
        sqlx::query(&format!(
            "COMMENT ON DATABASE \"{template}\" IS '{}'",
            chrono::Utc::now().timestamp()
        ))
        .execute(&mut *admin)
        .await
        .expect("stamp template");
        sqlx::query(&format!(
            "ALTER DATABASE \"{template}\" WITH IS_TEMPLATE true ALLOW_CONNECTIONS false"
        ))
        .execute(&mut *admin)
        .await
        .expect("mark template ready");
        drop_stale_templates(admin, template).await;
    }
    sqlx::query("SELECT pg_advisory_unlock(hashtext($1))")
        .bind(template)
        .execute(&mut *admin)
        .await
        .expect("release template build lock");
}

pub(crate) async fn drop_stale_templates(admin: &mut sqlx::PgConnection, keep: &str) {
    for name in stale_templates(admin, keep, None).await {
        drop_if_still_stale(admin, keep, &name).await;
    }
}

async fn stale_templates(
    admin: &mut sqlx::PgConnection,
    keep: &str,
    only: Option<&str>,
) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT datname FROM (
           SELECT d.datname, shobj_description(d.oid, 'pg_database') AS built
           FROM pg_database d
           WHERE d.datname LIKE 'lucidos\\_template\\_%' AND d.datname <> $1
             AND ($3::text IS NULL OR d.datname = $3)
         ) t
         WHERE CASE WHEN built ~ '^[0-9]+$' THEN built::bigint ELSE 0 END
               < extract(epoch FROM now())::bigint - $2",
    )
    .bind(keep)
    .bind(STALE_TEMPLATE_SECS)
    .bind(only)
    .fetch_all(&mut *admin)
    .await
    .expect("list stale templates")
}

pub(crate) async fn drop_if_still_stale(admin: &mut sqlx::PgConnection, keep: &str, name: &str) {
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtext($1))")
        .bind(name)
        .fetch_one(&mut *admin)
        .await
        .expect("try stale template lock");
    if !locked {
        return;
    }
    if !stale_templates(admin, keep, Some(name)).await.is_empty() {
        let _ = sqlx::query(&format!("ALTER DATABASE \"{name}\" WITH IS_TEMPLATE false"))
            .execute(&mut *admin)
            .await;
        let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS \"{name}\""))
            .execute(&mut *admin)
            .await;
    }
    sqlx::query("SELECT pg_advisory_unlock(hashtext($1))")
        .bind(name)
        .execute(&mut *admin)
        .await
        .expect("release stale template lock");
}

pub fn offline_pool() -> PgPool {
    PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(50))
        .connect_lazy("postgres://lucidos:lucidos@127.0.0.1:1/offline")
        .expect("lazy pool")
}

pub async fn teardown_test_db(db_name: &str) {
    let base_url = admin_url();
    let admin_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&base_url)
        .await
        .expect("admin connect");
    let _ = sqlx::query(&format!(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{}'",
        db_name
    ))
    .execute(&admin_pool)
    .await;
    let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS \"{}\"", db_name))
        .execute(&admin_pool)
        .await;
    admin_pool.close().await;
}

/// Test `EventEmitter` that records emitted events in memory.
/// With [`MockEventEmitter::with_pool`], it also persists rows to `events` so
/// foundation crates (`store`, `content`, `snapshot`, `llm`) can test emission
/// without `EventBus` or `lucidos-core`.
#[derive(Clone, Default)]
pub struct MockEventEmitter {
    pool: Option<PgPool>,
    events: Arc<Mutex<Vec<BusEvent>>>,
    transient: Arc<Mutex<Vec<SystemEvent>>>,
    next_seq: Arc<AtomicI64>,
}

impl MockEventEmitter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_pool(pool: PgPool) -> Self {
        Self {
            pool: Some(pool),
            ..Self::default()
        }
    }

    pub fn pool(&self) -> Option<&PgPool> {
        self.pool.as_ref()
    }

    #[allow(dead_code)]
    pub(crate) fn record(&self, event: BusEvent) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(event);
    }

    pub fn emitted(&self) -> Vec<BusEvent> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn transient_system_events(&self) -> Vec<SystemEvent> {
        self.transient
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    async fn persist_event(
        &self,
        event_id: Uuid,
        event: &BusEvent,
        emitting_trigger_id: Option<&str>,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        let Some(pool) = &self.pool else {
            let persisted = match event {
                BusEvent::System(se) => se.is_persisted(),
                BusEvent::Thread { event, .. } => event.is_persisted(),
            };
            if !persisted {
                return Ok(None);
            }
            let seq = self.next_seq.fetch_add(1, Ordering::SeqCst) + 1;
            return Ok(Some(EmitResult {
                event_id,
                seq,
                summary_version: None,
            }));
        };

        match event {
            BusEvent::System(se) if se.is_persisted() => {
                let mut conn = pool.acquire().await?;
                let seq = insert_system_event(&mut conn, event_id, se, emitting_trigger_id).await?;
                Ok(Some(EmitResult {
                    event_id,
                    seq,
                    summary_version: None,
                }))
            }
            BusEvent::Thread {
                thread_id,
                event: te,
                meta,
            } if te.is_persisted() => {
                let id = meta.event_id.unwrap_or(event_id);
                let mut payload = serde_json::to_value(te)?;
                if let Some(obj) = payload.as_object_mut() {
                    meta.apply(obj);
                }
                let seq: i64 = sqlx::query_scalar(
                    r#"INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, created, thread_id,
                                           trigger_chain_depth, emitting_trigger_id)
                       VALUES ($1, 'thread', $2, $3, $4, clock_timestamp(), $5, NULL, $6)
                       RETURNING sequence"#,
                )
                .bind(id)
                .bind(thread_id.to_string())
                .bind(te.event_type())
                .bind(payload)
                .bind(thread_id)
                .bind(emitting_trigger_id)
                .fetch_one(pool)
                .await?;
                Ok(Some(EmitResult {
                    event_id: id,
                    seq,
                    summary_version: None,
                }))
            }
            _ => Ok(None),
        }
    }
}

pub(crate) async fn insert_system_event(
    conn: &mut sqlx::PgConnection,
    event_id: Uuid,
    event: &SystemEvent,
    emitting_trigger_id: Option<&str>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        r#"INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, created, thread_id,
                               trigger_chain_depth, emitting_trigger_id)
           VALUES ($1, $2, $3, $4, $5, clock_timestamp(), NULL, NULL, $6)
           RETURNING sequence"#,
    )
    .bind(event_id)
    .bind(event.aggregate())
    .bind(event.aggregate_id())
    .bind(event.stored_event_type())
    .bind(event.to_payload())
    .bind(emitting_trigger_id)
    .fetch_one(conn)
    .await
}

#[async_trait::async_trait]
impl EventBusEmitter for MockEventEmitter {
    async fn emit(
        &self,
        event: BusEvent,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(event.clone());
        self.persist_event(Uuid::new_v4(), &event, None).await
    }

    async fn emit_system_batch(
        &self,
        events: Vec<SystemEvent>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        for event in events {
            self.emit(BusEvent::System(event)).await?;
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl EventEmitter for MockEventEmitter {
    async fn emit_as_trigger(
        &self,
        event: BusEvent,
        emitting_trigger_id: Option<String>,
    ) -> Result<Option<EmitResult>, Box<dyn std::error::Error + Send + Sync>> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(event.clone());
        self.persist_event(Uuid::new_v4(), &event, emitting_trigger_id.as_deref())
            .await
    }

    async fn emit_system_once(
        &self,
        event_id: Uuid,
        event: SystemEvent,
    ) -> Result<EmitResult, Box<dyn std::error::Error + Send + Sync>> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(BusEvent::System(event.clone()));
        let Some(pool) = &self.pool else {
            let seq = self.next_seq.fetch_add(1, Ordering::SeqCst) + 1;
            return Ok(EmitResult {
                event_id,
                seq,
                summary_version: None,
            });
        };
        let seq: Option<i64> = sqlx::query_scalar(
            r#"INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, created, thread_id)
               VALUES ($1, $2, $3, $4, $5, clock_timestamp(), NULL)
               ON CONFLICT (id) DO NOTHING
               RETURNING sequence"#,
        )
        .bind(event_id)
        .bind(event.aggregate())
        .bind(event.aggregate_id())
        .bind(event.stored_event_type())
        .bind(event.to_payload())
        .fetch_optional(pool)
        .await?;
        let seq = match seq {
            Some(s) => s,
            None => {
                sqlx::query_scalar("SELECT sequence FROM events WHERE id = $1")
                    .bind(event_id)
                    .fetch_one(pool)
                    .await?
            }
        };
        Ok(EmitResult {
            event_id,
            seq,
            summary_version: None,
        })
    }

    fn broadcast_transient_system(&self, event: SystemEvent) {
        self.transient
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(event);
    }

    async fn replay_historical_event(
        &self,
        replay: HistoricalReplay<'_>,
    ) -> Result<Option<i64>, sqlx::Error> {
        let Some(pool) = &self.pool else {
            return Ok(Some(self.next_seq.fetch_add(1, Ordering::SeqCst) + 1));
        };
        sqlx::query_scalar(
            r#"INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, thread_id, created)
               VALUES ($1, $2, $3, $4, $5, $6, COALESCE($7, clock_timestamp()))
               ON CONFLICT (id) DO NOTHING
               RETURNING sequence"#,
        )
        .bind(replay.event_id)
        .bind(replay.aggregate)
        .bind(replay.aggregate_id)
        .bind(replay.event_type)
        .bind(replay.payload)
        .bind(replay.thread_id)
        .bind(replay.created)
        .fetch_optional(pool)
        .await
    }
}

#[async_trait::async_trait]
impl lucidos_events::llm::spend_cap::SpendCapPolicy for MockEventEmitter {
    async fn check(
        &self,
        _provider: Option<lucidos_events::llm::ProviderKind>,
        _interactive: bool,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(())
    }

    async fn failed(&self, _error: &(dyn std::error::Error + Send + Sync + 'static)) {}

    async fn succeeded(&self, _provider: Option<lucidos_events::llm::ProviderKind>) {}
}

#[async_trait::async_trait]
impl lucidos_events::engine::event_bus::ModelCallBus for MockEventEmitter {
    async fn ensure_home_thread(&self) -> Result<Uuid, Box<dyn std::error::Error + Send + Sync>> {
        let Some(pool) = &self.pool else {
            return Ok(Uuid::new_v4());
        };
        if let Some(id) =
            sqlx::query_scalar::<_, Uuid>("SELECT thread_id FROM thread_summaries WHERE is_home")
                .fetch_optional(pool)
                .await?
        {
            return Ok(id);
        }
        let thread_id = Uuid::new_v4();
        self.emit(BusEvent::Thread {
            thread_id,
            event: lucidos_events::engine::thread_events::ThreadEvent::HomeThreadCreated,
            meta: lucidos_events::engine::thread_events::EventMeta::NONE,
        })
        .await?;
        let inserted = sqlx::query(
            "INSERT INTO thread_summaries (thread_id, title, state, source, is_home, last_activity_at, created_at) \
             VALUES ($1, $2, 'active', 'chat', true, now(), now()) \
             ON CONFLICT DO NOTHING",
        )
        .bind(thread_id)
        .bind(lucidos_events::engine::thread_events::HOME_THREAD_TITLE)
        .execute(pool)
        .await?;
        if inserted.rows_affected() > 0 {
            return Ok(thread_id);
        }
        sqlx::query_scalar::<_, Uuid>("SELECT thread_id FROM thread_summaries WHERE is_home")
            .fetch_one(pool)
            .await
            .map_err(Into::into)
    }
}

pub async fn seed_change_state(
    pool: &PgPool,
    thread_id: Uuid,
    state: lucidos_events::engine::thread_lifecycle::CodingAgentChangeState,
) {
    use lucidos_events::engine::thread_lifecycle::CodingAgentChangeState as S;
    let (reason, requires_restart) = match state {
        S::None => (None, false),
        S::Unproposed { reason } => (reason.map(|r| r.as_str()), false),
        S::Proposed { requires_restart } => (None, requires_restart),
    };
    sqlx::query(
        "UPDATE thread_summaries SET coding_agent_change_state = $2, \
                coding_agent_unproposed_reason = $3, coding_agent_requires_restart = $4 \
         WHERE thread_id = $1",
    )
    .bind(thread_id)
    .bind(state.kind().as_str())
    .bind(reason)
    .bind(requires_restart)
    .execute(pool)
    .await
    .unwrap();
}
