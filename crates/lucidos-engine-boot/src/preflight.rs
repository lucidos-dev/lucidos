use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use sqlx::postgres::{PgConnectOptions, PgConnection, PgPoolOptions};
use sqlx::PgPool;

use lucidos_core::core::secret_store::boot::{self, Boot};
use lucidos_core::core::secret_store::key_store::KeyStore;
use lucidos_core::core::secret_store::SecretKey;
use lucidos_core::core::store::MIGRATOR;
use lucidos_core::log_legacy;
use lucidos_engine::core::backup::{pg_tool_command, pg_tool_sees_files};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const MAX_DATABASE_NAME_BYTES: usize = 63;

const COPY_JOBS: &str = "4";
const MIGRATION_TABLE: &str = "_sqlx_migrations";

#[derive(Debug, PartialEq, Eq)]
enum CopyMode {
    Full,
    BootTablesOnly,
}

impl CopyMode {
    fn label(&self) -> &'static str {
        match self {
            Self::Full => "full database, pending migration",
            Self::BootTablesOnly => "boot tables only, no pending migration",
        }
    }
}

struct ScratchKeys<'a> {
    real: &'a dyn KeyStore,
    changes: Mutex<HashMap<String, Option<SecretKey>>>,
}

impl<'a> ScratchKeys<'a> {
    fn new(real: &'a dyn KeyStore) -> Self {
        Self {
            real,
            changes: Mutex::default(),
        }
    }

    fn record(&self, name: &str, key: Option<SecretKey>) {
        let mut changes = self.changes.lock().unwrap_or_else(PoisonError::into_inner);
        changes.insert(name.to_string(), key);
    }
}

impl KeyStore for ScratchKeys<'_> {
    fn describe(&self, name: &str) -> String {
        self.real.describe(name)
    }

    fn get(&self, name: &str) -> Result<Option<SecretKey>, BoxError> {
        let changes = self.changes.lock().unwrap_or_else(PoisonError::into_inner);
        match changes.get(name) {
            Some(change) => Ok(change.clone()),
            None => self.real.get(name),
        }
    }

    fn put(&self, name: &str, key: &SecretKey) -> Result<(), BoxError> {
        self.record(name, Some(key.clone()));
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), BoxError> {
        self.record(name, None);
        Ok(())
    }
}

fn copy_prefix(source: &str) -> String {
    const MARKER: &str = "_preflight_";
    const PID_DIGITS: usize = 10;
    let room = MAX_DATABASE_NAME_BYTES - MARKER.len() - PID_DIGITS;
    format!("{}{MARKER}", &source[..source.floor_char_boundary(room)])
}

fn copy_name(source: &str, pid: u32) -> String {
    format!("{}{pid}", copy_prefix(source))
}

fn like_escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub async fn run(
    database_url: &str,
    scratch_dir: &Path,
    store: &dyn KeyStore,
) -> Result<(), BoxError> {
    copy_and_boot(database_url, scratch_dir, store)
        .await
        .map_err(readable)
}

fn readable(e: BoxError) -> BoxError {
    e.to_string().into()
}

async fn copy_and_boot(
    database_url: &str,
    scratch_dir: &Path,
    store: &dyn KeyStore,
) -> Result<(), BoxError> {
    let source = boot::database_name(database_url)?;
    let copy = copy_name(&source, std::process::id());
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(database_url)
        .await?;
    drop_leftover_copies(&admin, &source).await?;
    sqlx::query(&format!("CREATE DATABASE {}", quote_identifier(&copy)))
        .execute(&admin)
        .await?;
    log_legacy!("[Preflight] Copying {source} to {copy}");
    let outcome = boot_copy(&admin, database_url, &source, &copy, scratch_dir, store).await;
    if let Err(e) = drop_database(&admin, &copy).await {
        log_legacy!("[Preflight] Could not drop {copy}: {e}");
    }
    admin.close().await;
    outcome
}

async fn drop_leftover_copies(admin: &PgPool, source: &str) -> Result<(), BoxError> {
    let leftovers: Vec<String> =
        sqlx::query_scalar("SELECT datname::text FROM pg_database WHERE datname LIKE $1")
            .bind(format!("{}%", like_escape(&copy_prefix(source))))
            .fetch_all(admin)
            .await?;
    for name in leftovers {
        log_legacy!("[Preflight] Dropping {name}, left by an earlier run");
        drop_database(admin, &name).await?;
    }
    Ok(())
}

async fn drop_database(admin: &PgPool, name: &str) -> Result<(), BoxError> {
    sqlx::query(&format!(
        "DROP DATABASE IF EXISTS {} WITH (FORCE)",
        quote_identifier(name)
    ))
    .execute(admin)
    .await?;
    Ok(())
}

fn is_missing_relation(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .and_then(|db| db.code())
        .is_some_and(|code| matches!(code.as_ref(), "42P01" | "3F000"))
}

async fn begin_read_only_snapshot(
    admin: &PgPool,
) -> Result<sqlx::Transaction<'_, sqlx::Postgres>, BoxError> {
    let mut tx = admin.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn pending_migrations(conn: &mut PgConnection) -> Result<Option<bool>, BoxError> {
    let ledger = format!("public.{MIGRATION_TABLE}");
    // INVARIANT: Lock before the first query so the REPEATABLE READ snapshot forms after any TRUNCATE.
    if let Err(err) = sqlx::query(&format!("LOCK TABLE {ledger} IN ACCESS SHARE MODE"))
        .execute(&mut *conn)
        .await
    {
        if is_missing_relation(&err) {
            return Ok(None);
        }
        return Err(err.into());
    }
    let applied: HashSet<i64> = sqlx::query_scalar(&format!("SELECT version FROM {ledger}"))
        .fetch_all(conn)
        .await?
        .into_iter()
        .collect();
    Ok(Some(MIGRATOR.iter().any(|m| !applied.contains(&m.version))))
}

async fn excluded_table_data(conn: &mut PgConnection) -> Result<Vec<String>, BoxError> {
    let mut roots = boot::boot_tables();
    roots.push(MIGRATION_TABLE);
    let excluded: Vec<(String, String)> = sqlx::query_as(
        "WITH RECURSIVE dependencies (source, target) AS (
            SELECT conrelid, confrelid FROM pg_constraint WHERE contype = 'f'
            UNION ALL
            SELECT inhparent, inhrelid FROM pg_inherits
         ), kept (oid) AS (
            SELECT oid FROM pg_class
            WHERE relnamespace = 'public'::regnamespace AND relname::text = ANY($1)
            UNION
            SELECT d.target FROM kept k JOIN dependencies d ON d.source = k.oid
         )
         SELECT n.nspname::text, c.relname::text FROM pg_class c
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE c.relkind = 'r' AND c.relpersistence <> 't'
           AND n.nspname NOT IN ('pg_catalog', 'information_schema')
           AND NOT EXISTS (SELECT 1 FROM kept WHERE kept.oid = c.oid)",
    )
    .bind(&roots)
    .fetch_all(conn)
    .await?;
    Ok(excluded
        .into_iter()
        .map(|(schema, table)| {
            format!("{}.{}", quote_identifier(&schema), quote_identifier(&table))
        })
        .collect())
}

async fn copy_database(
    admin: &PgPool,
    database_url: &str,
    copy: &str,
    scratch_dir: &Path,
) -> Result<CopyMode, BoxError> {
    let dump_dir = tempfile::Builder::new()
        .prefix("lucidos-preflight-")
        .tempdir_in(scratch_dir)?;
    let archive = dump_dir.path().join("dump");

    // INVARIANT: The decision and the archive see the same ledger and catalog.
    let mut tx = begin_read_only_snapshot(admin).await?;
    let (mode, excluded) = match pending_migrations(&mut tx).await? {
        None => {
            tx.rollback().await?;
            tx = begin_read_only_snapshot(admin).await?;
            (CopyMode::Full, Vec::new())
        }
        Some(true) => (CopyMode::Full, Vec::new()),
        Some(false) => (
            CopyMode::BootTablesOnly,
            excluded_table_data(&mut tx).await?,
        ),
    };
    let snapshot: String = sqlx::query_scalar("SELECT pg_export_snapshot()")
        .fetch_one(&mut *tx)
        .await?;
    // Parallel jobs need a folder that both tools see. A tool in the database's
    // container reaches this machine through its input and output alone.
    let url = database_url.to_string();
    let by_folder = tokio::task::spawn_blocking(move || {
        Ok::<_, BoxError>(
            pg_tool_sees_files("pg_dump", &url)? && pg_tool_sees_files("pg_restore", &url)?,
        )
    })
    .await??;
    run_pg_tool("pg_dump", database_url, None, |cmd| {
        cmd.args(["--no-owner", "--no-acl", "--snapshot", &snapshot]);
        if by_folder {
            cmd.args(["--format=directory", "--jobs", COPY_JOBS, "--file"])
                .arg(&archive);
        } else {
            cmd.arg("--format=custom")
                .stdout(std::fs::File::create(&archive)?);
        }
        for pattern in excluded {
            cmd.arg("--exclude-table-data").arg(pattern);
        }
        Ok(())
    })
    .await?;
    tx.commit().await?;
    run_pg_tool("pg_restore", database_url, Some(copy), |cmd| {
        cmd.args(["--no-owner", "--no-acl", "--dbname", copy]);
        if by_folder {
            cmd.args(["--jobs", COPY_JOBS]).arg(&archive);
        } else {
            cmd.stdin(std::fs::File::open(&archive)?);
        }
        Ok(())
    })
    .await?;
    Ok(mode)
}

async fn boot_copy(
    admin: &PgPool,
    database_url: &str,
    source: &str,
    copy: &str,
    scratch_dir: &Path,
    store: &dyn KeyStore,
) -> Result<(), BoxError> {
    let start = Instant::now();
    let mode = copy_database(admin, database_url, copy, scratch_dir).await?;
    log_legacy!(
        "[Preflight] Copied {source} ({}) in {:.1}s",
        mode.label(),
        start.elapsed().as_secs_f64()
    );

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(PgConnectOptions::from_str(database_url)?.database(copy))
        .await?;
    let outcome = migrate_and_unseal(&pool, source, store).await;
    pool.close().await;
    outcome
}

async fn migrate_and_unseal(
    pool: &PgPool,
    source: &str,
    store: &dyn KeyStore,
) -> Result<(), BoxError> {
    MIGRATOR
        .run(pool)
        .await
        .map_err(|e| format!("migrations failed: {e}"))?;
    match boot::boot(pool, source, &ScratchKeys::new(store)).await? {
        Boot::Ready(_) => Ok(()),
        Boot::Refused(message) => Err(message.into()),
    }
}

async fn run_pg_tool(
    name: &str,
    database_url: &str,
    database: Option<&str>,
    configure: impl FnOnce(&mut std::process::Command) -> std::io::Result<()>,
) -> Result<(), BoxError> {
    let mut cmd = pg_tool_command(name, database_url)?;
    if let Some(database) = database {
        cmd.env("PGDATABASE", database);
    }
    configure(&mut cmd)?;
    // `output` of the async command would replace a standard output set above.
    let output = tokio::task::spawn_blocking(move || cmd.output())
        .await?
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "Could not start {name}: {error}. Install PostgreSQL client tools \
                     (postgresql-client-18 on Debian/Ubuntu, or brew install libpq on macOS) \
                     and put {name} on PATH. Use a client major version at least as new as \
                     the PostgreSQL server."
                )
            } else {
                format!("Could not start {name}: {error}")
            }
        })?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "{name} failed with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
            .lines()
            .next()
            .unwrap_or_default()
    )
    .into())
}

#[cfg(test)]
#[path = "preflight_tests.rs"]
mod tests;
