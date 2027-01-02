use std::sync::atomic::{AtomicUsize, Ordering};

use sqlx::PgPool;

use super::*;
use lucidos_core::core::secret_store::key_store::TestKeyStore;
use lucidos_core::core::secret_store::{
    OAuthAccessToken, SecretColumn as _, Shape, MOVED_SECRET_COLUMNS, SEALED_PREFIX, SECRET_COLUMNS,
};
use lucidos_core::test_support::{teardown_test_db, test_db_url};

async fn setup_test_db() -> (PgPool, String) {
    lucidos_core::core::secret_store::key_store::install_test_key_store();
    lucidos_core::test_support::setup_test_db().await
}

#[derive(Default)]
struct RecordingKeys {
    writes: AtomicUsize,
}

impl KeyStore for RecordingKeys {
    fn describe(&self, name: &str) -> String {
        TestKeyStore.describe(name)
    }

    fn get(&self, name: &str) -> Result<Option<SecretKey>, BoxError> {
        TestKeyStore.get(name)
    }

    fn put(&self, _name: &str, _key: &SecretKey) -> Result<(), BoxError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn delete(&self, _name: &str) -> Result<(), BoxError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct EmptyKeys;

impl KeyStore for EmptyKeys {
    fn describe(&self, name: &str) -> String {
        format!("the empty store ({name})")
    }

    fn get(&self, _name: &str) -> Result<Option<SecretKey>, BoxError> {
        Ok(None)
    }

    fn put(&self, _name: &str, _key: &SecretKey) -> Result<(), BoxError> {
        panic!("a preflight write reached the real key store");
    }

    fn delete(&self, _name: &str) -> Result<(), BoxError> {
        panic!("a preflight delete reached the real key store");
    }
}

#[test]
fn scratch_keys_keep_writes_in_memory() {
    lucidos_core::core::secret_store::key_store::install_test_key_store();
    let inner = RecordingKeys::default();
    let store = ScratchKeys::new(&inner);
    let key = SecretKey::generate();
    assert!(store.get("name").unwrap().is_some(), "reads fall through");
    store.put("name", &key).unwrap();
    assert!(store.get("name").unwrap() == Some(key));
    store.delete("name").unwrap();
    assert!(store.get("name").unwrap().is_none());
    assert_eq!(inner.writes.load(Ordering::SeqCst), 0);
}

#[test]
fn the_copy_name_fits_a_database_name_and_keeps_the_marker() {
    assert_eq!(copy_name("lucidos_dev", 42), "lucidos_dev_preflight_42");
    let long = copy_name(&"d".repeat(80), u32::MAX);
    assert!(long.len() <= MAX_DATABASE_NAME_BYTES);
    assert!(long.starts_with(&copy_prefix(&"d".repeat(80))));
    assert!(long.ends_with("_preflight_4294967295"));
}

#[test]
fn like_escape_matches_only_itself() {
    assert_eq!(like_escape("a_b%c\\d"), "a\\_b\\%c\\\\d");
}

async fn fingerprint(pool: &PgPool) -> String {
    sqlx::query_scalar(
        "SELECT md5(\
           (SELECT coalesce(string_agg(m::text, ',' ORDER BY m.version), '') FROM _sqlx_migrations m) \
           || (SELECT coalesce(string_agg(m::text, ',' ORDER BY m.id), '') FROM models m))",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn copies_of(pool: &PgPool, source: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT datname::text FROM pg_database WHERE datname LIKE $1")
        .bind(format!("{}%", like_escape(&copy_prefix(source))))
        .fetch_all(pool)
        .await
        .unwrap()
}

fn version_of(description: &str) -> i64 {
    lucidos_core::core::store::MIGRATOR
        .iter()
        .find(|m| m.description == description)
        .unwrap_or_else(|| panic!("no migration named {description}"))
        .version
}

#[tokio::test]
async fn preflight_fails_like_boot_and_leaves_the_source_alone() {
    let (pool, db_name) = setup_test_db().await;
    let url = test_db_url(&db_name);
    let scratch = tempfile::tempdir().unwrap();
    let keys = RecordingKeys::default();
    let seed = version_of("seed the successors the retirement migration needs");
    let retire = version_of("retire superseded models and seed their successors");

    sqlx::query("DELETE FROM models WHERE id = 'claude-fable-5-1'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = $1")
        .bind(retire)
        .execute(&pool)
        .await
        .unwrap();
    let before = fingerprint(&pool).await;
    let err = run(&url, scratch.path(), &keys)
        .await
        .expect_err("boot would fail on this data");
    assert!(
        err.to_string()
            .contains("successor claude-fable-5-1 has no models row"),
        "{err}"
    );
    assert_eq!(fingerprint(&pool).await, before);
    assert!(copies_of(&pool, &db_name).await.is_empty());

    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = $1")
        .bind(seed)
        .execute(&pool)
        .await
        .unwrap();
    let before = fingerprint(&pool).await;
    run(&url, scratch.path(), &keys)
        .await
        .expect("boot succeeds on this data");
    assert_eq!(fingerprint(&pool).await, before);
    assert!(copies_of(&pool, &db_name).await.is_empty());
    assert_eq!(keys.writes.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 0);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn preflight_fast_copy_checks_the_migration_ledger() {
    let (pool, db_name) = setup_test_db().await;
    let url = test_db_url(&db_name);
    let scratch = tempfile::tempdir().unwrap();
    let keys = RecordingKeys::default();

    for (change, expected) in [
        (
            "UPDATE _sqlx_migrations SET checksum = '' WHERE version = \
             (SELECT max(version) FROM _sqlx_migrations)",
            "has been modified",
        ),
        (
            "UPDATE _sqlx_migrations SET success = false WHERE version = \
             (SELECT max(version) FROM _sqlx_migrations)",
            "is partially applied",
        ),
        (
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
             VALUES (9223372036854775807, 'unknown', true, '', 0)",
            "is missing in the resolved migrations",
        ),
    ] {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("CREATE TABLE ledger_backup AS TABLE _sqlx_migrations")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(change).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();

        let before = fingerprint(&pool).await;
        let err = run(&url, scratch.path(), &keys).await.unwrap_err();
        assert!(err.to_string().starts_with("migrations failed:"), "{err}");
        assert!(err.to_string().contains(expected), "{err}");
        assert_eq!(fingerprint(&pool).await, before);
        assert!(copies_of(&pool, &db_name).await.is_empty());
        assert_eq!(keys.writes.load(Ordering::SeqCst), 0);
        assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 0);

        sqlx::raw_sql(
            "TRUNCATE _sqlx_migrations; INSERT INTO _sqlx_migrations TABLE ledger_backup; \
             DROP TABLE ledger_backup",
        )
        .execute(&pool)
        .await
        .unwrap();
    }
    run(&url, scratch.path(), &keys).await.unwrap();
    assert!(copies_of(&pool, &db_name).await.is_empty());
    pool.close().await;
    teardown_test_db(&db_name).await;
}

async fn allow_legacy_plain_rows(pool: &PgPool, seed: &str) {
    let mut tx = pool.begin().await.unwrap();
    let mut checks = Vec::new();
    for spec in SECRET_COLUMNS.iter().chain(MOVED_SECRET_COLUMNS) {
        let name = spec.constraint();
        let definition: String = sqlx::query_scalar(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint \
             WHERE conrelid = to_regclass($1) AND conname = $2",
        )
        .bind(spec.table)
        .bind(&name)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let table = spec.table;
        sqlx::query(&format!("ALTER TABLE {table} DROP CONSTRAINT {name}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        checks.push((table, name, definition));
    }
    sqlx::raw_sql(seed).execute(&mut *tx).await.unwrap();
    for (table, name, definition) in checks {
        let definition = definition.trim_end_matches(" NOT VALID");
        sqlx::query(&format!(
            "ALTER TABLE {table} ADD CONSTRAINT {name} {definition} NOT VALID"
        ))
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

async fn rows_of(pool: &PgPool, table: &str) -> Vec<String> {
    sqlx::query_scalar(&format!("SELECT r::text FROM {table} AS r ORDER BY 1"))
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn sealed_count(pool: &PgPool) -> usize {
    let mut count = 0;
    for spec in SECRET_COLUMNS.iter().chain(MOVED_SECRET_COLUMNS) {
        let (table, column) = (spec.table, spec.column);
        let values = match spec.shape {
            Shape::Text => format!("SELECT {column} AS value FROM {table}"),
            Shape::JsonValues => {
                format!("SELECT value FROM {table}, jsonb_each_text({column})")
            }
        };
        let n: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM ({values}) values_to_check WHERE value LIKE $1"
        ))
        .bind(format!("{SEALED_PREFIX}%"))
        .fetch_one(pool)
        .await
        .unwrap();
        count += usize::try_from(n).unwrap();
    }
    count
}

#[tokio::test]
async fn preflight_fast_copy_keeps_the_boot_rows_and_transitive_foreign_keys() {
    let (pool, db_name) = setup_test_db().await;
    let url = test_db_url(&db_name);
    let scratch = tempfile::tempdir().unwrap();
    let keys = RecordingKeys::default();
    let key = keys.get(&db_name).unwrap().unwrap();
    let sealed = key.seal(&OAuthAccessToken::SPEC, "sealed fixture").unwrap();
    allow_legacy_plain_rows(
        &pool,
        &r#"
        INSERT INTO credentials (service_name, base_urls, auth_type, auth_value)
            VALUES ('example', '{}', 'api_key', 'plain');
        INSERT INTO oauth_accounts (provider, access_token, refresh_token, scopes)
            VALUES ('example', 'SEALED_FIXTURE', 'plain', '');
        INSERT INTO email_accounts (name, email_address, imap_host, smtp_host, username, oauth_account_id)
            SELECT 'mail', 'u@example.test', 'imap.example.test', 'smtp.example.test', 'u', id
            FROM oauth_accounts WHERE provider = 'example';
        INSERT INTO devices (id) VALUES ('fixture');
        INSERT INTO push_subscriptions (endpoint, p256dh, auth, device_id)
            VALUES ('https://push.example.test', 'public', 'plain', 'fixture');
        INSERT INTO vapid_keys (public_key, private_key_pem) VALUES ('public', 'plain');
        INSERT INTO mcp_servers (id, name, command, env)
            VALUES ('fixture', 'Fixture', 'example', '{"TOKEN":"plain"}');
        INSERT INTO claude_gateway_accounts (issuer, access_token, refresh_token)
            VALUES ('https://gateway.example.test', 'plain', 'plain');
        INSERT INTO chatgpt_plan_accounts (host_id, id_token) VALUES ('urn:uuid:fixture', 'plain');
        INSERT INTO github_copilot_accounts (oauth_token) VALUES ('plain');

        CREATE SCHEMA "Probe.Schema";
        CREATE TABLE "Probe.Schema".devices (id text PRIMARY KEY) PARTITION BY LIST (id);
        CREATE TABLE "Probe.Schema".fixture_devices PARTITION OF "Probe.Schema".devices
            FOR VALUES IN ('fixture');
        INSERT INTO "Probe.Schema".devices VALUES ('fixture');
        ALTER TABLE public.devices ADD FOREIGN KEY (id) REFERENCES "Probe.Schema".devices (id);
        CREATE TABLE "Probe.Schema"."skip.*""me\path" (id int);
        INSERT INTO "Probe.Schema"."skip.*""me\path" VALUES (1);
        "#
        .replace("SEALED_FIXTURE", &sealed),
    )
    .await;
    let copy = copy_name(&db_name, std::process::id());
    sqlx::query(&format!("CREATE DATABASE {}", quote_identifier(&copy)))
        .execute(&pool)
        .await
        .unwrap();
    let mode = copy_database(&pool, &url, &copy, scratch.path())
        .await
        .unwrap();
    let copied = PgPool::connect(&test_db_url(&copy)).await.unwrap();

    assert_eq!(mode, CopyMode::BootTablesOnly);
    for table in boot::boot_tables() {
        let rows = rows_of(&pool, table).await;
        assert!(!rows.is_empty(), "fixture missing for {table}");
        assert_eq!(rows_of(&copied, table).await, rows, "{table}");
    }
    for table in ["devices", "\"Probe.Schema\".devices", "_sqlx_migrations"] {
        let rows = rows_of(&pool, table).await;
        assert!(!rows.is_empty(), "fixture missing for {table}");
        assert_eq!(rows_of(&copied, table).await, rows, "{table}");
    }
    assert!(rows_of(&copied, r#""Probe.Schema"."skip.*""me\path""#)
        .await
        .is_empty());
    assert!(!rows_of(&pool, "models").await.is_empty());
    assert!(rows_of(&copied, "models").await.is_empty());

    let before = sealed_count(&pool).await;
    assert_eq!(before, 1);
    assert_eq!(sealed_count(&copied).await, before);
    migrate_and_unseal(&copied, &db_name, &keys).await.unwrap();
    assert_eq!(sealed_count(&pool).await, before);
    assert!(matches!(
        boot::boot(&pool, &db_name, &keys).await.unwrap(),
        Boot::Ready(_)
    ));
    let after = sealed_count(&pool).await;
    assert!(after > before);
    assert_eq!(sealed_count(&copied).await, after);
    assert_eq!(keys.writes.load(Ordering::SeqCst), 0);

    copied.close().await;
    drop_database(&pool, &copy).await.unwrap();
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn preflight_fast_copy_refuses_when_sealing_breaks_a_foreign_key() {
    let (pool, db_name) = setup_test_db().await;
    let scratch = tempfile::tempdir().unwrap();
    allow_legacy_plain_rows(
        &pool,
        "CREATE TABLE auth_lookup (value text PRIMARY KEY);
         INSERT INTO auth_lookup VALUES ('plain');
         ALTER TABLE credentials ADD CONSTRAINT auth_lookup_fk
             FOREIGN KEY (auth_value) REFERENCES auth_lookup (value);
         INSERT INTO credentials (service_name, base_urls, auth_type, auth_value)
             VALUES ('example', '{}', 'api_key', 'plain');",
    )
    .await;
    let before = rows_of(&pool, "credentials").await;
    let err = run(&test_db_url(&db_name), scratch.path(), &EmptyKeys)
        .await
        .unwrap_err()
        .to_string();
    assert!(!err.starts_with("pg_restore"), "{err}");
    assert!(err.contains("auth_lookup_fk"), "{err}");
    assert_eq!(rows_of(&pool, "credentials").await, before);
    assert!(copies_of(&pool, &db_name).await.is_empty());
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn preflight_locks_the_ledger_before_taking_its_snapshot() {
    let (pool, db_name) = setup_test_db().await;
    let url = test_db_url(&db_name);
    let test_pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .unwrap();

    let mut blocker = test_pool.begin().await.unwrap();
    sqlx::raw_sql(
        "CREATE TEMP TABLE ledger_copy ON COMMIT DROP AS TABLE _sqlx_migrations; \
         TRUNCATE _sqlx_migrations; \
         INSERT INTO _sqlx_migrations TABLE ledger_copy;",
    )
    .execute(&mut *blocker)
    .await
    .unwrap();

    let probe_pool = test_pool.clone();
    let probe = tokio::spawn(async move {
        let mut tx = begin_read_only_snapshot(&probe_pool).await.unwrap();
        let pending = pending_migrations(&mut tx).await.unwrap();
        tx.commit().await.unwrap();
        pending
    });

    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS ( \
               SELECT 1 FROM pg_locks \
               WHERE relation = 'public._sqlx_migrations'::regclass \
                 AND mode = 'AccessShareLock' \
                 AND NOT granted \
             )",
        )
        .fetch_one(&test_pool)
        .await
        .unwrap();
        if waiting {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "preflight did not wait on the ledger lock"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    blocker.commit().await.unwrap();
    assert_eq!(probe.await.unwrap(), Some(false));

    test_pool.close().await;
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn preflight_falls_back_to_full_copy_when_the_ledger_is_missing() {
    let (pool, db_name) = setup_test_db().await;
    let url = test_db_url(&db_name);
    let scratch = tempfile::tempdir().unwrap();
    sqlx::query("DROP TABLE _sqlx_migrations")
        .execute(&pool)
        .await
        .unwrap();
    let copy = copy_name(&db_name, std::process::id());
    sqlx::query(&format!("CREATE DATABASE {}", quote_identifier(&copy)))
        .execute(&pool)
        .await
        .unwrap();

    let mode = copy_database(&pool, &url, &copy, scratch.path())
        .await
        .unwrap();
    let copied = PgPool::connect(&test_db_url(&copy)).await.unwrap();

    assert_eq!(mode, CopyMode::Full);
    assert_eq!(
        rows_of(&copied, "models").await,
        rows_of(&pool, "models").await
    );
    assert!(!rows_of(&copied, "models").await.is_empty());

    copied.close().await;
    drop_database(&pool, &copy).await.unwrap();
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn preflight_drops_the_copy_a_killed_run_left_behind() {
    let (pool, db_name) = setup_test_db().await;
    let url = test_db_url(&db_name);
    let scratch = tempfile::tempdir().unwrap();
    let leftover = format!("{}1", copy_prefix(&db_name));
    sqlx::query(&format!("CREATE DATABASE {}", quote_identifier(&leftover)))
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(copies_of(&pool, &db_name).await, [leftover]);

    run(&url, scratch.path(), &RecordingKeys::default())
        .await
        .expect("boot succeeds on this data");

    assert!(copies_of(&pool, &db_name).await.is_empty());
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn preflight_passes_where_boot_would_mint_a_key() {
    let (pool, db_name) = setup_test_db().await;
    let scratch = tempfile::tempdir().unwrap();
    run(&test_db_url(&db_name), scratch.path(), &EmptyKeys)
        .await
        .expect("boot mints a key here");
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn a_preflight_error_carries_no_row_data() {
    let (pool, db_name) = setup_test_db().await;
    sqlx::raw_sql(
        "CREATE TABLE preflight_probe (email text, token text, \
         CONSTRAINT probe_sealed CHECK (token LIKE 'sealed:%'))",
    )
    .execute(&pool)
    .await
    .unwrap();
    let violation = sqlx::query(
        "INSERT INTO preflight_probe VALUES ('person@example.test', 'plain-refresh-token')",
    )
    .execute(&pool)
    .await
    .expect_err("the CHECK refuses a plain token");

    let flattened = readable(Box::new(violation)).to_string();
    assert!(flattened.contains("probe_sealed"), "{flattened}");
    assert!(!flattened.contains("person@example.test"), "{flattened}");
    assert!(!flattened.contains("plain-refresh-token"), "{flattened}");

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[tokio::test]
async fn missing_pg_clients_name_the_tool_and_remedy_without_credentials() {
    let absent = tempfile::tempdir().unwrap();
    for name in ["pg_dump", "pg_restore"] {
        let error = run_pg_tool(
            name,
            "postgres://example:secret-value@localhost/example",
            None,
            |cmd| {
                *cmd = std::process::Command::new(absent.path().join(name));
                Ok(())
            },
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains(name), "{error}");
        assert!(error.contains("postgresql-client"), "{error}");
        assert!(error.contains("server"), "{error}");
        assert!(!error.contains("secret-value"), "{error}");
    }
}
