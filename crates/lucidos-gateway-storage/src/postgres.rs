use lucidos_gateway_base::cleanup_process::CleanupCommand;
use std::net::ToSocketAddrs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use lucidos_gateway_constants::database_marker;
use lucidos_home::database_container::{postgres_tool, Server};
use lucidos_home::programs::docker;
use lucidos_local_token::SHARED_PG_PASSWORD_FILE;
use lucidos_pg_url::{redact, Host, PgUrl, PG_MAX_IDENTIFIER_BYTES};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub const PG_USER: &str = "lucidos";
const PG_ADMIN_DATABASE: &str = "postgres";
const PG_BULK_OPTIONS: &str = "-c statement_timeout=0 -c lock_timeout=10000";
const PG_QUERY_OPTIONS: &str = "-c statement_timeout=60000 -c lock_timeout=10000";
pub const PG_IMAGE: &str = "pgvector/pgvector:pg18";
pub const SHARED_DOCKER_CONTAINER: &str = "lucidos-pg-shared";
pub const SHARED_DOCKER_VOLUME: &str = "lucidos-pg-data-shared";

pub const PG_SHM_SIZE: &str = "1g";

pub const PG_MAX_CONNECTIONS: u32 = 500;

#[derive(Clone, Debug)]
pub enum PgBackend {
    Docker { container: String },
    Embedded { bin: PathBuf, lib: PathBuf },
}

impl PgBackend {
    pub fn from_env() -> Result<Self, BoxError> {
        match std::env::var("LUCIDOS_GATEWAY_PG_BACKEND")
            .unwrap_or_else(|_| "docker".to_string())
            .to_ascii_lowercase()
            .as_str()
        {
            "docker" => Ok(PgBackend::Docker {
                container: docker_container_name(),
            }),
            "embedded" => {
                let bin = std::env::var_os("LUCIDOS_PG_BIN_DIR")
                    .map(PathBuf::from)
                    .ok_or("LUCIDOS_PG_BIN_DIR required for embedded Postgres backend")?;
                let lib = std::env::var_os("LUCIDOS_PG_LIB_DIR")
                    .map(PathBuf::from)
                    .ok_or("LUCIDOS_PG_LIB_DIR required for embedded Postgres backend")?;
                validate_embedded_pg_dirs(&bin, &lib)?;
                Ok(PgBackend::Embedded { bin, lib })
            }
            other => Err(format!("unknown LUCIDOS_GATEWAY_PG_BACKEND '{other}'").into()),
        }
    }

    /// A Docker backend whose container name Docker rejects, for test fixtures.
    /// Every call fails at once and can neither read nor create a real cluster.
    #[cfg(any(test, feature = "test-support"))]
    pub fn unreachable_for_tests() -> Self {
        PgBackend::Docker {
            container: UNREACHABLE_TEST_CONTAINER.into(),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
const UNREACHABLE_TEST_CONTAINER: &str = "lucidos-test-fixture/no-cluster";

fn validate_embedded_pg_dirs(bin: &Path, lib: &Path) -> Result<(), BoxError> {
    let postgres = bin.join("postgres");
    if !postgres.is_file() {
        return Err(format!(
            "bundled Postgres server binary not found at {} (LUCIDOS_PG_BIN_DIR)",
            postgres.display()
        )
        .into());
    }
    if !lib.is_dir() {
        return Err(format!(
            "bundled Postgres lib dir not found at {} (LUCIDOS_PG_LIB_DIR)",
            lib.display()
        )
        .into());
    }
    if let Some(share) = bin.parent().map(|p| p.join("share")) {
        if !share.is_dir() {
            return Err(format!(
                "bundled Postgres share dir not found at {} (relocatable PG needs bin/../share \
                 for initdb)",
                share.display()
            )
            .into());
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProvisionErrorKind {
    Transient,
    Terminal,
}

#[derive(Debug)]
pub struct ProvisionError {
    pub kind: ProvisionErrorKind,
    pub message: String,
}

impl ProvisionError {
    pub fn transient(message: impl Into<String>) -> Self {
        Self {
            kind: ProvisionErrorKind::Transient,
            message: message.into(),
        }
    }

    pub fn terminal(message: impl Into<String>) -> Self {
        Self {
            kind: ProvisionErrorKind::Terminal,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ProvisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProvisionError {}

impl From<BoxError> for ProvisionError {
    fn from(e: BoxError) -> Self {
        Self::transient(e.to_string())
    }
}

#[derive(Clone, Debug)]
pub enum PgHandle {
    External,
    Docker {
        container: String,
        database: String,
    },
    Embedded {
        bin: PathBuf,
        lib: PathBuf,
        socket_dir: PathBuf,
        database: String,
    },
}

impl PgHandle {
    pub fn teardown(&self) {
        match self {
            PgHandle::External => {}
            PgHandle::Docker {
                container,
                database,
            } => {
                let _ = drop_database_docker(container, database, None);
            }
            PgHandle::Embedded {
                bin,
                lib,
                socket_dir,
                database,
            } => {
                let _ = drop_database_embedded(bin, lib, socket_dir, database);
            }
        }
    }
}

pub struct Provisioned {
    pub database_url: String,
    pub handle: PgHandle,
}

impl Provisioned {
    pub fn is_managed(&self) -> bool {
        matches!(self.handle, PgHandle::Embedded { .. })
    }

    /// The container that Lucidos runs this database in.
    pub fn container(&self) -> Option<&str> {
        match &self.handle {
            PgHandle::Docker { container, .. } => Some(container),
            _ => None,
        }
    }
}

#[cfg(test)]
mod provenance_tests {
    use super::*;

    #[test]
    fn only_embedded_provisioning_grants_managed_provenance() {
        for (handle, expected) in [
            (PgHandle::External, false),
            (
                PgHandle::Docker {
                    container: "fixture".into(),
                    database: "fixture".into(),
                },
                false,
            ),
            (
                PgHandle::Embedded {
                    bin: "/bin".into(),
                    lib: "/lib".into(),
                    socket_dir: "/tmp/fixture".into(),
                    database: "fixture".into(),
                },
                true,
            ),
        ] {
            let provisioned = Provisioned {
                database_url: "postgres:///fixture?host=/tmp/fixture".into(),
                handle,
            };
            assert_eq!(provisioned.is_managed(), expected);
        }
    }
}

#[derive(Clone, Copy)]
pub enum DatabaseStartup<'a> {
    Open { legacy_url: Option<&'a str> },
    Restore,
}

impl DatabaseStartup<'_> {
    fn admit_existing(self, database: &str) -> Result<(), ProvisionError> {
        match self {
            Self::Open { .. } => Ok(()),
            Self::Restore => Err(ProvisionError::terminal(format!(
                "database '{database}' already exists; restore under a different name"
            ))),
        }
    }
}

/// Where the database a workspace's *migration marker* names is, seen from the
/// Docker cluster at hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordedDatabase {
    /// No marker, a bare name, or another database.
    Unrecorded,
    Here,
    /// This cluster, which no longer has the database.
    Missing,
    Elsewhere,
}

impl RecordedDatabase {
    /// Why the workspace must not open, or `None` when it may.
    pub fn refusal(self, workspace: &Path) -> Option<String> {
        let reason = match self {
            Self::Unrecorded | Self::Here => return None,
            Self::Missing => {
                "This workspace's database is missing from Docker, so Lucidos did not create an \
                 empty one. Use Restore from backup with a new name."
            }
            Self::Elsewhere => {
                "This workspace's data is in another Docker, so Lucidos did not open it here. \
                 Nothing was deleted. Switch back to the Docker you used before, then open the \
                 workspace again."
            }
        };
        Some(format!(
            "{reason} If you moved the data here yourself, or want to use what this Docker has, \
             delete {} and open the workspace again.",
            database_marker::path(workspace).display()
        ))
    }
}

/// Only the Docker backend is checked: a packaged install owns its cluster.
/// An unanswered query is an error, never a mismatch.
pub fn recorded_database(
    backend: &PgBackend,
    app_data: &Path,
    ws_id: &str,
    workspace: &Path,
) -> Result<RecordedDatabase, BoxError> {
    if !matches!(backend, PgBackend::Docker { .. }) {
        return Ok(RecordedDatabase::Unrecorded);
    }
    recorded_database_with(
        database_marker::read(workspace)?.as_deref(),
        &database_name(ws_id)?,
        |sql| cleanup_query(backend, app_data, sql),
    )
}

fn recorded_database_with(
    marker: Option<&str>,
    database: &str,
    query: impl FnOnce(&str) -> Result<String, BoxError>,
) -> Result<RecordedDatabase, BoxError> {
    let Some(recorded) = marker.and_then(|text| database_marker::cluster_of(text, database)) else {
        return Ok(RecordedDatabase::Unrecorded);
    };
    let answer = query(&format!(
        "SELECT system_identifier::text || '/' || \
         (SELECT count(*) FROM pg_database WHERE datname={}) FROM pg_control_system()",
        sql_string_literal(database)
    ))?;
    match answer.trim().split_once('/') {
        Some((cluster, "0" | "1")) if !cluster.is_empty() && cluster != recorded => {
            Ok(RecordedDatabase::Elsewhere)
        }
        Some((cluster, "0")) if cluster == recorded => Ok(RecordedDatabase::Missing),
        Some((cluster, "1")) if cluster == recorded => Ok(RecordedDatabase::Here),
        _ => Err("invalid database cluster observation".into()),
    }
}

/// INVARIANT: Runs before anything opens, creates, imports or reads the
/// workspace's database.
pub fn require_recorded_database(
    backend: &PgBackend,
    app_data: &Path,
    ws_id: &str,
    workspace: &Path,
) -> Result<(), ProvisionError> {
    match recorded_database(backend, app_data, ws_id, workspace)?.refusal(workspace) {
        Some(message) => Err(ProvisionError::terminal(message)),
        None => Ok(()),
    }
}

const REMOVE_ELSEWHERE: &str =
    "This workspace's data is in another Docker. Switch back to that Docker to remove it.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    New,
    /// An interrupted removal, which may have dropped the database already.
    Resumed,
}

/// INVARIANT: Runs before a removal copies, marks or drops the workspace's
/// database. `folder` is where the workspace is now, which may be Trash.
pub fn require_removable_database(
    backend: &PgBackend,
    app_data: &Path,
    ws_id: &str,
    folder: &Path,
    removal: Removal,
) -> Result<RecordedDatabase, BoxError> {
    let recorded = recorded_database(backend, app_data, ws_id, folder)?;
    match (recorded, removal) {
        (RecordedDatabase::Elsewhere, _) => Err(REMOVE_ELSEWHERE.into()),
        (RecordedDatabase::Missing, Removal::Resumed) => Ok(recorded),
        _ => recorded
            .refusal(folder)
            .map_or(Ok(recorded), |message| Err(message.into())),
    }
}

/// Whether an interrupted removal still has a database to copy and drop.
pub fn removal_database_exists(
    backend: &PgBackend,
    app_data: &Path,
    ws_id: &str,
    folder: &Path,
) -> Result<bool, BoxError> {
    match require_removable_database(backend, app_data, ws_id, folder, Removal::Resumed)? {
        RecordedDatabase::Here => Ok(true),
        RecordedDatabase::Missing => Ok(false),
        _ => cleanup_database_exists(backend, app_data, &database_name(ws_id)?),
    }
}

/// The cluster the marker in `folder` records, which every step of a removal
/// must reach. `None` when nothing is recorded or the backend is not checked.
fn removal_cluster(
    backend: &PgBackend,
    database: &str,
    folder: &Path,
) -> Result<Option<String>, BoxError> {
    if !matches!(backend, PgBackend::Docker { .. }) {
        return Ok(None);
    }
    Ok(database_marker::read(folder)?
        .as_deref()
        .and_then(|text| database_marker::cluster_of(text, database))
        .map(str::to_owned))
}

/// Drops a removed workspace's database. `folder` holds its *migration marker*.
pub async fn drop_removed_database(
    backend: &PgBackend,
    ws_id: &str,
    folder: &Path,
    app_data: &Path,
) -> Result<(), BoxError> {
    let database = database_name(ws_id)?;
    let PgBackend::Docker { container } = backend else {
        return teardown_named_database(backend, &database, app_data).await;
    };
    let cluster = removal_cluster(backend, &database, folder)?;
    teardown_docker_workspace(container, &database, cluster.as_deref()).await
}

/// Records that the workspace's data is in this Docker cluster, after a restore
/// or an import. A database no engine has migrated gets no marker: the engine
/// would take a marker without a migration table for a wiped database. A marker
/// that already names this database here stays, because it proves the wipe.
pub fn record_database(
    backend: &PgBackend,
    app_data: &Path,
    ws_id: &str,
    workspace: &Path,
) -> Result<(), BoxError> {
    if !matches!(backend, PgBackend::Docker { .. }) {
        return Ok(());
    }
    let database = database_name(ws_id)?;
    let answer = cleanup_query_database(
        backend,
        app_data,
        &database,
        "SELECT system_identifier::text || '/' || \
         (to_regclass('_sqlx_migrations') IS NOT NULL)::text FROM pg_control_system()",
    )?;
    let Some((cluster, migrated)) = answer.trim().split_once('/') else {
        return Err("invalid database cluster observation".into());
    };
    let entry = database_marker::entry(cluster, &database);
    if migrated == "true" {
        database_marker::write(workspace, &entry)?;
    } else if database_marker::read(workspace)?.as_deref() != Some(entry.as_str()) {
        database_marker::forget(workspace)?;
    }
    Ok(())
}

/// `workspace` is the workspace's folder, which holds its *migration marker*.
pub async fn ensure(
    backend: &PgBackend,
    ws_id: &str,
    workspace: &Path,
    app_data: &Path,
    startup: DatabaseStartup<'_>,
) -> Result<Provisioned, ProvisionError> {
    let database = database_name(ws_id).map_err(|e| ProvisionError::terminal(e.to_string()))?;
    match backend {
        PgBackend::Docker { container } => {
            ensure_docker(
                backend, container, ws_id, &database, workspace, app_data, startup,
            )
            .await
        }
        PgBackend::Embedded { bin, lib } => {
            ensure_embedded(bin, lib, app_data, &database, startup).await
        }
    }
}

/// Start the managed cluster without creating or opening any database.
/// Callers hold the gateway's Postgres lock, as for [`ensure`].
pub async fn ensure_cluster(backend: &PgBackend, app_data: &Path) -> Result<(), ProvisionError> {
    match backend {
        PgBackend::Docker { container } => ensure_docker_cluster(container, &shared_pg_password()?)
            .await
            .map(drop),
        PgBackend::Embedded { bin, lib } => start_embedded_cluster(bin, lib, app_data).map(drop),
    }
}

pub fn secure_running_cluster(backend: &PgBackend, app_data: &Path) -> Result<(), ProvisionError> {
    let PgBackend::Embedded { bin, lib } = backend else {
        return Ok(());
    };
    let data = embedded_data_dir(app_data);
    if !data.join("PG_VERSION").exists() || !pg_ctl_status(bin, lib, &data) {
        return Ok(());
    }
    let socket_dir = embedded_socket_dir(&data)?;
    converge_running_auth(bin, lib, &data, &socket_dir)
}

pub async fn teardown_workspace(
    backend: &PgBackend,
    ws_id: &str,
    app_data: &Path,
) -> Result<(), BoxError> {
    teardown_named_database(backend, &database_name(ws_id)?, app_data).await
}

pub async fn teardown_named_database(
    backend: &PgBackend,
    database: &str,
    app_data: &Path,
) -> Result<(), BoxError> {
    validate_cleanup_database(database)?;
    match backend {
        PgBackend::Docker { container } => {
            teardown_docker_workspace(container, database, None).await
        }
        PgBackend::Embedded { bin, lib } => {
            teardown_embedded_workspace(bin, lib, app_data, database).await
        }
    }
}

pub fn database_name(ws_id: &str) -> Result<String, BoxError> {
    lucidos_gateway_constants::workspace_database_name(ws_id)
}

pub fn validate_cleanup_database(database: &str) -> Result<(), BoxError> {
    if !database.starts_with("lucidos_")
        || database.len() <= "lucidos_".len()
        || database.len() > 63
        || database.contains('\0')
    {
        return Err("invalid cleanup database name".into());
    }
    Ok(())
}

/// Copies a workspace's database. `folder` holds its *migration marker*.
pub fn cleanup_dump(
    backend: &PgBackend,
    app_data: &Path,
    id: &str,
    folder: &Path,
    path: &Path,
) -> Result<(), BoxError> {
    let database = database_name(id)?;
    let cluster = removal_cluster(backend, &database, folder)?;
    dump_database(backend, app_data, &database, cluster.as_deref(), path)
}

pub fn cleanup_dump_named(
    backend: &PgBackend,
    app_data: &Path,
    database: &str,
    path: &Path,
) -> Result<(), BoxError> {
    dump_database(backend, app_data, database, None, path)
}

/// Checks the cluster, then copies. One `docker exec` runs both, so they reach
/// the same cluster.
const GUARDED_DUMP: &str = r#"psql -X -q -v ON_ERROR_STOP=1 -U "$0" -d "$1" -c "$2" >/dev/null \
    && shift 2 && exec pg_dump -U "$0" "$@""#;

fn dump_database(
    backend: &PgBackend,
    app_data: &Path,
    database: &str,
    recorded: Option<&str>,
    path: &Path,
) -> Result<(), BoxError> {
    validate_cleanup_database(database)?;
    let mut command = match backend {
        PgBackend::Docker { container } => {
            let mut command = docker()?;
            command.args([
                "exec",
                "-e",
                &format!("PGOPTIONS={PG_BULK_OPTIONS}"),
                container,
                "sh",
                "-c",
                GUARDED_DUMP,
                PG_USER,
                PG_ADMIN_DATABASE,
                &recorded.map_or_else(|| "SELECT 1".into(), require_cluster_sql),
            ]);
            command
        }
        PgBackend::Embedded { bin, lib } => {
            let socket_dir = embedded_socket_dir(&embedded_data_dir(app_data))?;
            let mut command = embedded_client(bin, lib, "pg_dump", &socket_dir)?;
            command.env("PGOPTIONS", PG_BULK_OPTIONS);
            command
        }
    };
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    command.args(["-Fc", "-d", database]);
    let output = command.cleanup_output_to(file.try_clone()?)?;
    if !output.status.success() || file.metadata()?.len() == 0 {
        return Err(format!(
            "Recovery dump failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    file.sync_all()?;
    Ok(())
}

fn cleanup_query(backend: &PgBackend, app_data: &Path, sql: &str) -> Result<String, BoxError> {
    cleanup_query_database(backend, app_data, PG_ADMIN_DATABASE, sql)
}

pub fn cleanup_database_exists(
    backend: &PgBackend,
    app_data: &Path,
    database: &str,
) -> Result<bool, BoxError> {
    cleanup_database_exists_with(database, |sql| cleanup_query(backend, app_data, sql))
}

fn cleanup_database_exists_with(
    database: &str,
    query: impl FnOnce(&str) -> Result<String, BoxError>,
) -> Result<bool, BoxError> {
    validate_cleanup_database(database)?;
    let result = query(&format!(
        "SELECT count(*) FROM pg_database WHERE datname={}",
        sql_string_literal(database)
    ))?;
    match result.trim() {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err("invalid database existence observation".into()),
    }
}

#[cfg(test)]
mod recorded_database_tests {
    use super::*;

    const DATABASE: &str = "lucidos_notes";

    #[test]
    fn the_marker_decides_where_the_database_is() {
        use RecordedDatabase::*;
        for (marker, answer, expected) in [
            (Some("7/lucidos_notes"), "7/1", Here),
            (Some("7/lucidos_notes"), "7/0", Missing),
            (Some("7/lucidos_notes"), "8/1", Elsewhere),
            (Some("7/lucidos_notes"), "8/0", Elsewhere),
        ] {
            let got = recorded_database_with(marker, DATABASE, |sql| {
                assert!(sql.contains("'lucidos_notes'"), "{sql}");
                Ok(answer.into())
            });
            assert_eq!(got.unwrap(), expected, "{marker:?} on {answer}");
        }
        for marker in [None, Some(DATABASE), Some("7/lucidos"), Some("7/lucidos_x")] {
            let got = recorded_database_with(marker, DATABASE, |_| panic!("no query is needed"));
            assert_eq!(got.unwrap(), Unrecorded, "{marker:?}");
        }
    }

    #[test]
    fn an_unanswered_query_is_never_a_mismatch() {
        let marker = Some("7/lucidos_notes");
        assert!(recorded_database_with(marker, DATABASE, |_| Err("starting up".into())).is_err());
        for answer in ["", "7", "/1", "/0", "7/", "7/2", "psql: notice"] {
            let got = recorded_database_with(marker, DATABASE, |_| Ok(answer.into()));
            assert!(got.is_err(), "{answer:?} gave {got:?}");
        }
        let error = ProvisionError::from(BoxError::from("starting up"));
        assert_eq!(error.kind, ProvisionErrorKind::Transient);
    }

    #[test]
    fn a_refusal_names_the_file_that_lifts_it() {
        let workspace = Path::new("/home/user/workspaces/myws");
        for state in [RecordedDatabase::Missing, RecordedDatabase::Elsewhere] {
            let message = state.refusal(workspace).unwrap();
            assert!(message.ends_with(
                "delete /home/user/workspaces/myws/.lucidos/database-migrated and open the \
                 workspace again."
            ));
        }
        for state in [RecordedDatabase::Unrecorded, RecordedDatabase::Here] {
            assert_eq!(state.refusal(workspace), None);
        }
    }

    #[test]
    fn a_packaged_install_is_never_checked() {
        let workspace = tempfile::tempdir().unwrap();
        database_marker::write(workspace.path(), "1/lucidos_notes").unwrap();
        let backend = PgBackend::Embedded {
            bin: "/missing/bin".into(),
            lib: "/missing/lib".into(),
        };
        let got = recorded_database(&backend, workspace.path(), "notes", workspace.path());
        assert_eq!(got.unwrap(), RecordedDatabase::Unrecorded);
        record_database(&backend, workspace.path(), "notes", workspace.path()).unwrap();
        assert_eq!(
            database_marker::read(workspace.path()).unwrap().as_deref(),
            Some("1/lucidos_notes")
        );
    }
}

#[cfg(test)]
mod cleanup_existence_tests {
    use super::*;

    #[test]
    fn only_successful_exact_catalog_answers_prove_absence() {
        for answer in ["0", " 0\n"] {
            assert!(!cleanup_database_exists_with("lucidos_odd'name", |sql| {
                assert_eq!(
                    sql,
                    "SELECT count(*) FROM pg_database WHERE datname='lucidos_odd''name'"
                );
                Ok(answer.into())
            })
            .unwrap());
        }
        assert!(cleanup_database_exists_with("lucidos_scratch", |_| Ok("1".into())).unwrap());
        for answer in ["", "2", "unknown"] {
            assert!(
                cleanup_database_exists_with("lucidos_scratch", |_| Ok(answer.into())).is_err()
            );
        }
        assert!(cleanup_database_exists_with("lucidos_scratch", |_| Err(
            "catalog unavailable".into()
        ))
        .is_err());
        assert!(cleanup_database_exists_with("postgres", |_| panic!(
            "invalid target must not query"
        ))
        .is_err());
    }
}

/// Marks a workspace's database as being removed. `folder` holds its
/// *migration marker*.
pub fn cleanup_mark_original(
    backend: &PgBackend,
    app_data: &Path,
    id: &str,
    folder: &Path,
    operation: &str,
) -> Result<(), BoxError> {
    let database = database_name(id)?;
    let (PgBackend::Docker { container }, Some(cluster)) =
        (backend, removal_cluster(backend, &database, folder)?)
    else {
        return cleanup_mark_named_original(backend, app_data, &database, operation);
    };
    cleanup_mark_original_with(&database, operation, |sql| {
        psql_guarded_docker(container, Some(&cluster), &[sql])
    })
}

pub fn cleanup_mark_named_original(
    backend: &PgBackend,
    app_data: &Path,
    database: &str,
    operation: &str,
) -> Result<(), BoxError> {
    cleanup_mark_original_with(database, operation, |sql| {
        cleanup_query(backend, app_data, sql)
    })
}

fn cleanup_mark_original_with(
    database: &str,
    operation: &str,
    mut query: impl FnMut(&str) -> Result<String, BoxError>,
) -> Result<(), BoxError> {
    validate_cleanup_database(database)?;
    validate_cleanup_operation(operation)?;
    if query(&format!(
        "SELECT 1 FROM pg_database WHERE datname={}",
        sql_string_literal(database)
    ))?
    .trim()
        != "1"
    {
        return Ok(());
    }
    query(&format!(
        "COMMENT ON DATABASE {} IS {}",
        quote_ident(database),
        sql_string_literal(&format!("lucidos-trash:{operation}:deleting"))
    ))?;
    Ok(())
}

fn validate_cleanup_operation(operation: &str) -> Result<(), BoxError> {
    if operation.len() != 32 || !operation.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid Trash operation".into());
    }
    Ok(())
}

fn cleanup_original_with(
    target: &str,
    operation: Option<&str>,
    mut query: impl FnMut(&str) -> Result<String, BoxError>,
) -> Result<bool, BoxError> {
    let Some(operation) = operation else {
        return Ok(false);
    };
    validate_cleanup_operation(operation)?;
    if query(&format!(
        "SELECT 1 FROM pg_database WHERE datname={}",
        sql_string_literal(target)
    ))?
    .trim()
        != "1"
    {
        return Ok(false);
    }
    let marker = query(&format!(
        "SELECT COALESCE(shobj_description(oid, 'pg_database'), '') FROM pg_database WHERE datname={}",
        sql_string_literal(target)
    ))?;
    Ok(marker.trim() == format!("lucidos-trash:{operation}:deleting"))
}

pub fn cleanup_restore(
    backend: &PgBackend,
    app_data: &Path,
    id: &str,
    operation: &str,
    dump: &Path,
    deletion_operation: Option<&str>,
) -> Result<(), BoxError> {
    cleanup_restore_named(
        backend,
        app_data,
        &database_name(id)?,
        operation,
        dump,
        deletion_operation,
    )
}

pub fn cleanup_restore_named(
    backend: &PgBackend,
    app_data: &Path,
    target: &str,
    operation: &str,
    dump: &Path,
    deletion_operation: Option<&str>,
) -> Result<(), BoxError> {
    validate_cleanup_database(target)?;
    if cleanup_original_with(target, deletion_operation, |sql| {
        cleanup_query(backend, app_data, sql)
    })? {
        return Ok(());
    }
    cleanup_restore_with(
        target,
        operation,
        |sql| cleanup_query(backend, app_data, sql),
        |database| {
            let mut command = match backend {
                PgBackend::Docker { container } => {
                    let mut command = docker()?;
                    command.args([
                        "exec",
                        "-i",
                        "-e",
                        &format!("PGOPTIONS={PG_BULK_OPTIONS}"),
                        container,
                        "pg_restore",
                        "-U",
                        PG_USER,
                    ]);
                    command
                }
                PgBackend::Embedded { bin, lib } => {
                    let socket_dir = embedded_socket_dir(&embedded_data_dir(app_data))?;
                    let mut command = embedded_client(bin, lib, "pg_restore", &socket_dir)?;
                    command.env("PGOPTIONS", PG_BULK_OPTIONS);
                    command
                }
            };
            command.args([
                "--no-owner",
                "--no-privileges",
                "--exit-on-error",
                "-d",
                database,
            ]);
            command.stdin(std::fs::File::open(dump)?);
            run_cleanup_bulk_command(command, "restore Trash recovery dump")
        },
    )
}

pub fn cleanup_rotate_restore(
    backend: &PgBackend,
    home: &Path,
    target: &str,
    operation: &str,
    replacement: &str,
) -> Result<(), BoxError> {
    cleanup_rotate_restore_with(target, operation, replacement, |sql| {
        cleanup_query(backend, home, sql)
    })
}

fn cleanup_rotate_restore_with(
    target: &str,
    operation: &str,
    replacement: &str,
    mut query: impl FnMut(&str) -> Result<String, BoxError>,
) -> Result<(), BoxError> {
    for identity in [operation, replacement] {
        if identity.len() != 32 || !identity.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid Trash restore operation".into());
        }
    }
    if operation == replacement {
        return Err("restore identity did not change".into());
    }
    if cleanup_database_exists_with(target, &mut query)? {
        return Err("restore target is occupied; retry ordinary restore".into());
    }
    let staging = format!("lucidos_restore_{operation}");
    if !cleanup_database_exists_with(&staging, &mut query)? {
        return Err("restore staging is absent; retry ordinary restore".into());
    }
    let marker = query(&format!("SELECT to_json(COALESCE(shobj_description(oid, 'pg_database'), '')) FROM pg_database WHERE datname={}", sql_string_literal(&staging)))?;
    if !serde_json::from_str::<String>(marker.trim())?.is_empty() {
        return Err("restore staging has an ownership marker; keep its recovery identity".into());
    }
    if cleanup_database_exists_with(&format!("lucidos_restore_{replacement}"), &mut query)? {
        return Err("replacement restore staging is occupied".into());
    }
    Ok(())
}

#[cfg(test)]
mod restore_rotation_tests {
    use super::*;
    #[test]
    fn rotation_only_observes_absent_target_and_unmarked_staging() {
        for answers in [
            vec!["0", "1", "\"\"", "0"],
            vec!["1"],
            vec!["0", "0"],
            vec!["0", "1", "\"lucidos-trash:owned:ready\""],
            vec!["0", "1", "\"\"", "1"],
            vec![""],
            vec!["0", "1", ""],
        ] {
            let expected = answers == vec!["0", "1", "\"\"", "0"];
            let mut answers = answers.into_iter();
            let result = cleanup_rotate_restore_with(
                "lucidos_scratch",
                &"a".repeat(32),
                &"b".repeat(32),
                |sql| {
                    assert!(sql.starts_with("SELECT "));
                    Ok(answers.next().unwrap().into())
                },
            );
            assert_eq!(result.is_ok(), expected);
        }
        assert!(cleanup_rotate_restore_with(
            "lucidos_scratch",
            &"a".repeat(32),
            &"b".repeat(32),
            |_| Err("offline".into())
        )
        .is_err());
    }
}

fn cleanup_restore_with(
    target: &str,
    operation: &str,
    mut query: impl FnMut(&str) -> Result<String, BoxError>,
    restore: impl FnOnce(&str) -> Result<(), BoxError>,
) -> Result<(), BoxError> {
    validate_cleanup_database(target)?;
    if operation.len() != 32 || !operation.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid Trash restore operation".into());
    }
    let staging = format!("lucidos_restore_{operation}");
    let preparing = format!("lucidos-trash:{operation}:preparing");
    let ready = format!("lucidos-trash:{operation}:ready");
    let inspect = |name: &str| {
        format!(
        "SELECT COALESCE(shobj_description(oid, 'pg_database'), '') FROM pg_database WHERE datname={}",
        sql_string_literal(name)
    )
    };
    let exists = |name: &str| {
        format!(
            "SELECT 1 FROM pg_database WHERE datname={}",
            sql_string_literal(name)
        )
    };
    if query(&exists(target))?.trim() == "1" {
        if query(&inspect(target))?.trim() == ready {
            return Ok(());
        }
        return Err("restore destination database is occupied".into());
    }
    let staged = query(&exists(&staging))?.trim() == "1";
    let mut staged_ready = false;
    if staged {
        let marker = query(&inspect(&staging))?;
        if marker.trim() == ready {
            staged_ready = true;
        } else if marker.trim() == preparing {
            query(&format!("DROP DATABASE {}", quote_ident(&staging)))?;
        } else {
            return Err("restore staging database is occupied".into());
        }
    }
    if !staged_ready {
        query(&format!(
            "CREATE DATABASE {} OWNER {PG_USER}",
            quote_ident(&staging)
        ))?;
        query(&format!(
            "COMMENT ON DATABASE {} IS {}",
            quote_ident(&staging),
            sql_string_literal(&preparing)
        ))?;
        restore(&staging)?;
        query(&format!(
            "COMMENT ON DATABASE {} IS {}",
            quote_ident(&staging),
            sql_string_literal(&ready)
        ))?;
    }
    query(&format!(
        "ALTER DATABASE {} RENAME TO {}",
        quote_ident(&staging),
        quote_ident(target)
    ))?;
    Ok(())
}

pub fn cleanup_observations(
    backend: &PgBackend,
    app_data: &Path,
) -> Result<Vec<crate::cleanup::DatabaseObservation>, BoxError> {
    cleanup_observations_with(None, |database, sql| {
        cleanup_query_database(backend, app_data, database, sql)
    })
}

pub fn cleanup_workspace_observation(
    backend: &PgBackend,
    app_data: &Path,
    workspace_id: &str,
) -> Result<crate::cleanup::DatabaseObservation, BoxError> {
    let name = database_name(workspace_id)?;
    let observation = cleanup_observations_with(Some(&name), |database, sql| {
        cleanup_query_database(backend, app_data, database, sql)
    })?
    .into_iter()
    .next()
    .ok_or("database unavailable")?;
    if observation.warning.is_some() {
        return Err("activity unavailable".into());
    }
    Ok(observation)
}

pub fn cleanup_query_database(
    backend: &PgBackend,
    app_data: &Path,
    database: &str,
    sql: &str,
) -> Result<String, BoxError> {
    match backend {
        PgBackend::Docker { container } => psql_query_docker(container, database, sql),
        PgBackend::Embedded { bin, lib } => {
            let socket = embedded_socket_dir(&embedded_data_dir(app_data))?;
            psql_query_embedded(bin, lib, &socket, database, sql)
        }
    }
}

fn cleanup_observations_with(
    database: Option<&str>,
    mut query: impl FnMut(&str, &str) -> Result<String, BoxError>,
) -> Result<Vec<crate::cleanup::DatabaseObservation>, BoxError> {
    let predicate = database.map_or_else(
        || "left(datname,8) = 'lucidos_'".into(),
        |name| format!("datname = {}", sql_string_literal(name)),
    );
    let json = query(PG_ADMIN_DATABASE, &format!("SELECT coalesce(json_agg(json_build_object('name',datname,'bytes',pg_database_size(oid),'last_event',null,'warning',null)), '[]'::json) FROM pg_database WHERE {predicate}"))?;
    let mut observations: Vec<crate::cleanup::DatabaseObservation> = serde_json::from_str(&json)?;
    for observation in &mut observations {
        match query(
            &observation.name,
            "SELECT coalesce(to_json(max(created)), 'null'::json) FROM events",
        ) {
            Ok(value) => match serde_json::from_str(&value) {
                Ok(last_event) => observation.last_event = last_event,
                Err(e) => observation.warning = Some(format!("Activity unreadable: {e}")),
            },
            Err(e) => observation.warning = Some(format!("Activity unavailable: {e}")),
        }
    }
    Ok(observations)
}

use lucidos_gateway_constants::WORKSPACE_DATABASE_PREFIX as DATABASE_PREFIX;

pub const MAX_NEW_WORKSPACE_ID_BYTES: usize = PG_MAX_IDENTIFIER_BYTES - DATABASE_PREFIX.len();

async fn ensure_docker(
    backend: &PgBackend,
    container: &str,
    ws_id: &str,
    database: &str,
    workspace: &Path,
    app_data: &Path,
    startup: DatabaseStartup<'_>,
) -> Result<Provisioned, ProvisionError> {
    let password = shared_pg_password()?;
    let host_port = ensure_docker_cluster(container, &password).await?;
    let url = docker_database_url(host_port, database, &password);
    require_recorded_database(backend, app_data, ws_id, workspace)?;

    if database_exists_docker(container, database)? {
        startup.admit_existing(database)?;
        verify_database_docker(container, database)?;
    } else if let DatabaseStartup::Open {
        legacy_url: Some(source),
    } = startup
    {
        migrate_legacy_url_to_target(
            source,
            &url,
            Toolchain::Host {
                container: container.to_string(),
            },
            || create_database_docker(container, database),
            || drop_database_docker(container, database, None),
            || {
                verify_database_docker(container, database)?;
                record_database(backend, app_data, ws_id, workspace)
            },
        )?;
    } else {
        create_database_docker(container, database)?;
        verify_database_docker(container, database)?;
    }

    wait_for_pg(&url, Duration::from_secs(30)).await?;
    Ok(Provisioned {
        database_url: url,
        handle: PgHandle::Docker {
            container: container.to_string(),
            database: database.to_string(),
        },
    })
}

/// `recorded` is the cluster the database must be in, when it is known.
async fn teardown_docker_workspace(
    container: &str,
    database: &str,
    recorded: Option<&str>,
) -> Result<(), BoxError> {
    let host_port = match docker_container_state(container)? {
        ContainerState::Running => docker_published_port(container)?,
        ContainerState::Stopped => {
            run_docker(&["start", container])?;
            docker_published_port(container)?
        }
        ContainerState::Absent if recorded.is_some() => {
            return Err(format!("the Docker container {container} is missing").into());
        }
        ContainerState::Absent => return Ok(()),
    };
    let admin_url = docker_database_url(host_port, PG_ADMIN_DATABASE, &shared_pg_password()?);
    wait_for_pg(&admin_url, Duration::from_secs(30)).await?;
    drop_database_docker(container, database, recorded)
}

fn docker_container_name() -> String {
    std::env::var("LUCIDOS_GATEWAY_PG_CONTAINER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| SHARED_DOCKER_CONTAINER.to_string())
}

#[derive(Debug, PartialEq, Eq)]
enum DaemonState {
    Ready,
    Unreachable(String),
    CliMissing,
}

const DOCKER_NOT_RUNNING: &str = "The Docker daemon is not running yet.";
const DOCKER_CLI_MISSING: &str =
    "Docker is not installed, or the docker command is not on the PATH this gateway was \
     launched with.";

/// Why Docker does not answer, as far as Lucidos can tell. Where the first start
/// could not save which Docker to use, this tries again.
fn docker_silent_reason() -> String {
    if let Err(error) = lucidos_installs::docker_setup::saved_or_first() {
        return error.to_string();
    }
    lucidos_installs::docker_setup::moved_advice()
        .or_else(|| lucidos_home::programs::renewal_advice("docker", None))
        .unwrap_or_else(|| DOCKER_NOT_RUNNING.to_string())
}

fn docker_daemon_state() -> DaemonState {
    classify_daemon_probe(docker().and_then(|mut docker| {
        docker
            .args(["version", "--format", "{{.Server.Version}}"])
            .output()
    }))
}

fn classify_daemon_probe(probe: std::io::Result<std::process::Output>) -> DaemonState {
    match probe {
        Ok(out) if out.status.success() => DaemonState::Ready,
        Ok(out) => {
            DaemonState::Unreachable(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DaemonState::CliMissing,
        Err(e) => DaemonState::Unreachable(e.to_string()),
    }
}

async fn ensure_docker_cluster(container: &str, password: &str) -> Result<u16, ProvisionError> {
    match docker_daemon_state() {
        DaemonState::Ready => {}
        DaemonState::Unreachable(detail) => {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] Docker daemon not reachable yet: {}",
                detail
            );
            return Err(ProvisionError::transient(docker_silent_reason()));
        }
        DaemonState::CliMissing => return Err(ProvisionError::terminal(DOCKER_CLI_MISSING)),
    }

    let host_port = match docker_container_state(container)? {
        ContainerState::Running => docker_published_port(container)?,
        ContainerState::Stopped => {
            run_docker(&["start", container])?;
            docker_published_port(container)?
        }
        ContainerState::Absent => {
            let port = std::env::var("LUCIDOS_GATEWAY_PG_PORT")
                .ok()
                .and_then(|p| p.parse::<u16>().ok())
                .unwrap_or(lucidos_gateway_base::registry::Registry::default().allocate_port()?);
            let mut run = docker().map_err(BoxError::from)?;
            run.args(docker_run_args(container, port))
                .env("POSTGRES_PASSWORD", password);
            run_command(run, "docker run shared Postgres")?;
            port
        }
    };

    let admin_url = docker_database_url(host_port, PG_ADMIN_DATABASE, password);
    wait_for_pg(&admin_url, Duration::from_secs(90)).await?;
    set_password_docker(container, password)?;
    if let Err(error) = lucidos_home::saved_docker::note_databases() {
        lucidos_gateway_base::log_legacy!(
            "[Gateway] Could not note that Docker holds the databases: {error}"
        );
    }
    Ok(host_port)
}

fn shared_pg_password() -> Result<String, BoxError> {
    Ok(lucidos_gateway_base::diagnostic_log::secret(
        lucidos_local_token::ensure_named(SHARED_PG_PASSWORD_FILE)?,
    ))
}

fn docker_run_args(container: &str, port: u16) -> Vec<String> {
    [
        "run",
        "-d",
        "--name",
        container,
        "--restart",
        "unless-stopped",
        &format!("--shm-size={PG_SHM_SIZE}"),
        "-p",
        &format!("127.0.0.1:{port}:5432"),
        "-e",
        &format!("POSTGRES_USER={PG_USER}"),
        "-e",
        "POSTGRES_PASSWORD",
        "-e",
        &format!("POSTGRES_DB={PG_ADMIN_DATABASE}"),
        "-v",
        &format!("{SHARED_DOCKER_VOLUME}:/var/lib/postgresql"),
        PG_IMAGE,
        "postgres",
        "-c",
        &format!("max_connections={PG_MAX_CONNECTIONS}"),
    ]
    .map(str::to_string)
    .to_vec()
}

fn set_password_docker(container: &str, password: &str) -> Result<(), BoxError> {
    use std::io::Write as _;
    use std::process::Stdio;
    let mut child = docker()?
        .args([
            "exec",
            "-i",
            container,
            "psql",
            "-U",
            PG_USER,
            "-d",
            PG_ADMIN_DATABASE,
        ])
        .args(["-X", "-q", "-v", "ON_ERROR_STOP=1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("docker exec psql has no stdin")?
        .write_all(alter_role_password_sql(password).as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(format!(
            "setting the shared Postgres password failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(())
}

fn alter_role_password_sql(password: &str) -> String {
    format!(
        "ALTER ROLE {} PASSWORD {};\n",
        quote_ident(PG_USER),
        sql_string_literal(password)
    )
}

fn docker_database_url(port: u16, database: &str, password: &str) -> String {
    let password = urlencoding::encode(password);
    format!("postgres://{PG_USER}:{password}@127.0.0.1:{port}/{database}")
}

#[derive(Debug, PartialEq, Eq)]
enum ContainerState {
    Running,
    Stopped,
    Absent,
}

fn docker_container_state(container: &str) -> Result<ContainerState, BoxError> {
    let out = docker()?
        .args([
            "container",
            "ls",
            "--all",
            "--format",
            "{{.Names}}\t{{.State}}",
            "--filter",
            &format!("name={container}"),
        ])
        .cleanup_output()?;
    classify_container_state(container, out)
}

fn classify_container_state(
    container: &str,
    out: std::process::Output,
) -> Result<ContainerState, BoxError> {
    if !out.status.success() {
        return Err(format!(
            "could not observe Docker containers: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    let text = std::str::from_utf8(&out.stdout)?;
    let mut result = ContainerState::Absent;
    let mut found = false;
    for line in text.lines() {
        let (name, state) = line
            .split_once('\t')
            .ok_or("invalid Docker container observation")?;
        if name != container {
            continue;
        }
        if found {
            return Err("duplicate Docker container observation".into());
        }
        found = true;
        result = match state {
            "running" => ContainerState::Running,
            "created" | "exited" => ContainerState::Stopped,
            _ => return Err(format!("Docker container is unavailable: {state}").into()),
        };
    }
    Ok(result)
}

fn docker_published_port(container: &str) -> Result<u16, BoxError> {
    let out = docker()?
        .args(["port", container, "5432/tcp"])
        .cleanup_output()?;
    if !out.status.success() {
        return Err(format!(
            "docker port {container} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .filter_map(|l| l.rsplit(':').next())
        .find_map(|p| p.trim().parse::<u16>().ok())
        .ok_or_else(|| format!("could not parse published port from: {text}").into())
}

fn run_docker(args: &[&str]) -> Result<(), BoxError> {
    let out = docker()?.args(args).output()?;
    if !out.status.success() {
        return Err(format!(
            "docker {} failed: {}",
            args.first().copied().unwrap_or(""),
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(())
}

fn psql_query_docker(container: &str, db: &str, sql: &str) -> Result<String, BoxError> {
    psql_session_docker(container, db, &[sql])
}

/// Runs `statements` in one session, so all of them reach the same cluster. A
/// failed statement stops the rest.
fn psql_session_docker(container: &str, db: &str, statements: &[&str]) -> Result<String, BoxError> {
    let out = docker()?
        .args([
            "exec",
            "-e",
            &format!("PGOPTIONS={PG_QUERY_OPTIONS}"),
            container,
            "psql",
            "-X",
            "-v",
            "ON_ERROR_STOP=1",
            "-U",
            PG_USER,
            "-d",
            db,
            "-qtAX",
        ])
        .args(statements.iter().flat_map(|sql| ["-c", sql]))
        .cleanup_output()?;
    if !out.status.success() {
        return Err(format!(
            "docker exec psql failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn database_exists_docker(container: &str, database: &str) -> Result<bool, BoxError> {
    let sql = format!(
        "SELECT 1 FROM pg_database WHERE datname={}",
        sql_string_literal(database)
    );
    Ok(!psql_query_docker(container, PG_ADMIN_DATABASE, &sql)?.is_empty())
}

fn create_database_docker(container: &str, database: &str) -> Result<(), BoxError> {
    let sql = format!("CREATE DATABASE {} OWNER {PG_USER}", quote_ident(database));
    psql_query_docker(container, PG_ADMIN_DATABASE, &sql).map(|_| ())
}

/// INVARIANT: The statements run in the session that checked `recorded`. The
/// active Docker can change between two commands, and the other one can have a
/// database of the same name.
fn psql_guarded_docker(
    container: &str,
    recorded: Option<&str>,
    statements: &[&str],
) -> Result<String, BoxError> {
    let guard = recorded.map(require_cluster_sql);
    let guarded: Vec<&str> = guard
        .as_deref()
        .into_iter()
        .chain(statements.iter().copied())
        .collect();
    psql_session_docker(container, PG_ADMIN_DATABASE, &guarded)
}

fn drop_database_docker(
    container: &str,
    database: &str,
    recorded: Option<&str>,
) -> Result<(), BoxError> {
    let terminate = format!(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname={} AND pid <> pg_backend_pid()",
        sql_string_literal(database)
    );
    let drop = format!("DROP DATABASE IF EXISTS {}", quote_ident(database));
    let _ = psql_guarded_docker(container, recorded, &[&terminate]);
    let role = drop_agent_role(database);
    psql_guarded_docker(container, recorded, &[&drop, &role]).map(|_| ())
}

fn require_cluster_sql(cluster: &str) -> String {
    let body = format!(
        "BEGIN IF (SELECT system_identifier::text FROM pg_control_system()) <> {} \
         THEN RAISE EXCEPTION USING MESSAGE = {}; END IF; END",
        sql_string_literal(cluster),
        sql_string_literal(REMOVE_ELSEWHERE)
    );
    format!("DO {}", sql_string_literal(&body))
}

fn drop_agent_role(database: &str) -> String {
    format!(
        "DROP ROLE IF EXISTS {}",
        quote_ident(&lucidos_pg_url::agent_role(database))
    )
}

fn verify_database_docker(container: &str, database: &str) -> Result<(), BoxError> {
    let got = psql_query_docker(container, database, "SELECT 1")?;
    if got.trim() == "1" {
        Ok(())
    } else {
        Err(format!("verification query for database '{database}' returned '{got}'").into())
    }
}

/// Start the embedded cluster under `app_data` and return its socket directory.
fn start_embedded_cluster(
    bin: &Path,
    lib: &Path,
    app_data: &Path,
) -> Result<PathBuf, ProvisionError> {
    let data = embedded_data_dir(app_data);
    std::fs::create_dir_all(&data)
        .map_err(|e| ProvisionError::transient(format!("cannot create {}: {e}", data.display())))?;
    let socket_dir = embedded_socket_dir(&data)?;
    ensure_embedded_cluster(bin, lib, app_data, &socket_dir)?;
    Ok(socket_dir)
}

async fn ensure_embedded(
    bin: &Path,
    lib: &Path,
    app_data: &Path,
    database: &str,
    startup: DatabaseStartup<'_>,
) -> Result<Provisioned, ProvisionError> {
    let socket_dir = start_embedded_cluster(bin, lib, app_data)?;
    let url = embedded_database_url(&socket_dir, database, &embedded_passfile(&socket_dir)?);

    if database_exists_embedded(bin, lib, &socket_dir, database)? {
        startup.admit_existing(database)?;
        verify_database_embedded(bin, lib, &socket_dir, database)?;
    } else if let DatabaseStartup::Open {
        legacy_url: Some(source),
    } = startup
    {
        migrate_legacy_url_to_target(
            source,
            &url,
            Toolchain::Bundled {
                bin: bin.to_path_buf(),
                lib: lib.to_path_buf(),
            },
            || create_database_embedded(bin, lib, &socket_dir, database),
            || drop_database_embedded(bin, lib, &socket_dir, database),
            || verify_database_embedded(bin, lib, &socket_dir, database),
        )?;
    } else {
        create_database_embedded(bin, lib, &socket_dir, database)?;
        verify_database_embedded(bin, lib, &socket_dir, database)?;
    }

    Ok(Provisioned {
        database_url: url,
        handle: PgHandle::Embedded {
            bin: bin.to_path_buf(),
            lib: lib.to_path_buf(),
            socket_dir,
            database: database.to_string(),
        },
    })
}

async fn teardown_embedded_workspace(
    bin: &Path,
    lib: &Path,
    app_data: &Path,
    database: &str,
) -> Result<(), BoxError> {
    teardown_embedded_workspace_with(bin, lib, app_data, database, embedded_socket_dir)
}

fn teardown_embedded_workspace_with(
    bin: &Path,
    lib: &Path,
    app_data: &Path,
    database: &str,
    socket: impl FnOnce(&Path) -> Result<PathBuf, ProvisionError>,
) -> Result<(), BoxError> {
    let data = embedded_data_dir(app_data);
    let socket_dir = socket(&data).map_err(|e| -> BoxError { Box::new(e) })?;
    drop_database_embedded(bin, lib, &socket_dir, database)
}

fn ensure_embedded_cluster(
    bin: &Path,
    lib: &Path,
    app_data: &Path,
    socket_dir: &Path,
) -> Result<(), ProvisionError> {
    let data = &embedded_data_dir(app_data);
    let bundled = bundled_major(bin, lib)?;

    if !data.join("PG_VERSION").exists() {
        initdb_cluster(bin, lib, data)?;
    }

    lucidos_gateway_base::file_backup::exclude(data, "Postgres data dir");

    if let Some(data_major) = read_data_dir_major(data).filter(|&m| m != bundled) {
        let refusal = foreign_major_refusal(data, data_major, bundled);
        lucidos_gateway_base::log_legacy!("[Gateway] {}", refusal.message);
        return Err(refusal);
    }

    if pg_ctl_status(bin, lib, data) {
        if should_adopt(probe_running_major(bin, lib, socket_dir), bundled) {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] adopting healthy embedded Postgres v{} on {}",
                bundled,
                socket_dir.display()
            );
            converge_running_auth(bin, lib, data, socket_dir)?;
            warn_on_low_connection_ceiling(bin, lib, socket_dir);
            return Ok(());
        }
        lucidos_gateway_base::log_legacy!(
            "[Gateway] embedded Postgres reports running but does not answer on {} with v{} — tearing down",
            socket_dir.display(),
            bundled
        );
        stop_cluster_robustly(bin, lib, data);
    } else if data.join("postmaster.pid").exists() {
        stop_cluster_robustly(bin, lib, data);
    }

    remove_lock_naming_another_program(&embedded_socket_lock(socket_dir));
    replace_password_if_idle(app_data, socket_dir);
    set_password_single_user(bin, lib, data, &embedded_password(socket_dir)?)?;
    write_auth_files(data)?;
    let log = data.join("server.log");
    let log_s = log.to_string_lossy().to_string();
    let opts = embedded_start_options(socket_dir);
    pg_ctl(bin, lib, data, &["-l", &log_s, "-o", &opts, "-w", "start"]).map_err(|e| {
        ProvisionError::transient(format!("{e}. The server log is {}", log.display()))
    })?;
    psql_query_embedded(bin, lib, socket_dir, PG_ADMIN_DATABASE, "SELECT 1")
        .map(|_| ())
        .map_err(|e| {
            ProvisionError::transient(format!(
                "embedded Postgres started but refused its superuser password: {e}"
            ))
        })
}

fn set_password_single_user(
    bin: &Path,
    lib: &Path,
    data: &Path,
    password: &str,
) -> Result<(), ProvisionError> {
    use std::io::Write as _;
    let failed = |e: &dyn std::fmt::Display| {
        ProvisionError::transient(format!(
            "setting the embedded Postgres password failed: {e}"
        ))
    };
    let mut cmd = Command::new(bin.join("postgres"));
    with_pg_libpath(&mut cmd, lib);
    cmd.arg("--single")
        .arg("-D")
        .arg(data)
        .arg(PG_ADMIN_DATABASE);
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| failed(&e))?;
    let mut stdin = child.stdin.take().ok_or_else(|| failed(&"no stdin"))?;
    let statement = format!("{}\n", alter_role_password_sql(password));
    stdin
        .write_all(statement.as_bytes())
        .map_err(|e| failed(&e))?;
    std::mem::drop(stdin);
    let out = child.wait_with_output().map_err(|e| failed(&e))?;
    if !out.status.success() {
        return Err(failed(&String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

fn warn_on_low_connection_ceiling(bin: &Path, lib: &Path, socket_dir: &Path) {
    match psql_query_embedded(bin, lib, socket_dir, PG_ADMIN_DATABASE, "SHOW max_connections")
        .map(|value| value.trim().parse::<u32>())
    {
        Ok(Ok(ceiling)) if ceiling >= PG_MAX_CONNECTIONS => {}
        Ok(Ok(ceiling)) => lucidos_gateway_base::log!(
            "[Gateway] The adopted embedded Postgres allows {} connections, below {}. Its next restart applies the higher limit.",
            ceiling,
            PG_MAX_CONNECTIONS
        ),
        Ok(Err(_)) | Err(_) => lucidos_gateway_base::log!(
            "[Gateway] Could not read the adopted embedded Postgres connection limit"
        ),
    }
}

fn converge_running_auth(
    bin: &Path,
    lib: &Path,
    data: &Path,
    socket_dir: &Path,
) -> Result<(), ProvisionError> {
    let sql = alter_role_password_sql(&embedded_password(socket_dir)?);
    psql_secret_statement_embedded(bin, lib, socket_dir, &sql).map_err(|e| {
        ProvisionError::transient(format!(
            "setting the embedded Postgres password failed: {e}"
        ))
    })?;
    write_auth_files(data)?;
    pg_ctl(bin, lib, data, &["reload"])
        .map_err(|e| ProvisionError::transient(format!("reloading embedded Postgres: {e}")))
}

const EMBEDDED_PORT: u16 = lucidos_pg_url::DEFAULT_PORT;

const EMBEDDED_SOCKET_PREFIX: &str = "pg";

const EMBEDDED_PASSWORD_FILE: &str = "superuser-password";

const EMBEDDED_PASSFILE: &str = "superuser.pgpass";

fn embedded_password(socket_dir: &Path) -> Result<String, ProvisionError> {
    lucidos_local_token::ensure_at(&socket_dir.join(EMBEDDED_PASSWORD_FILE))
        .map(lucidos_gateway_base::diagnostic_log::secret)
        .map_err(|e| {
            ProvisionError::transient(format!(
                "the embedded Postgres password in {} cannot be read: {e}",
                socket_dir.display()
            ))
        })
}

/// INVARIANT: Call this only while the cluster is stopped, and set the role's password
/// before starting it. A running engine keeps the password it read at boot and
/// reconnects with it, so any sign of one keeps the current password (ADR 0956).
fn replace_password_if_idle(app_data: &Path, socket_dir: &Path) {
    use lucidos_diagnostic_log::{private, ErrorKind as _};
    match crate::workspace_storage::any_engine_may_run(app_data) {
        Ok(true) => lucidos_gateway_base::log!(
            "[Gateway] A workspace engine is running, so the embedded Postgres keeps its password"
        ),
        Ok(false) => {
            let file = socket_dir.join(EMBEDDED_PASSWORD_FILE);
            if let Err(e) = lucidos_local_token::replace_at(&file) {
                lucidos_gateway_base::log!(
                    "[Gateway] The embedded Postgres keeps its password, because a new one could not be written: {:?}",
                    e.log_kind()
                );
            }
        }
        Err(e) => lucidos_gateway_base::log!(
            "[Gateway] The embedded Postgres keeps its password, because running engines could not be ruled out: {}",
            private(e)
        ),
    }
}

fn embedded_passfile(socket_dir: &Path) -> Result<PathBuf, ProvisionError> {
    let path = socket_dir.join(EMBEDDED_PASSFILE);
    let line = lucidos_pg_url::passfile_line(PG_USER, &embedded_password(socket_dir)?);
    if std::fs::read_to_string(&path).ok().as_deref() == Some(line.as_str()) {
        return Ok(path);
    }
    let write = || -> std::io::Result<()> {
        let mut staged = tempfile::NamedTempFile::new_in(socket_dir)?;
        std::io::Write::write_all(&mut staged, line.as_bytes())?;
        staged.persist(&path).map_err(|e| e.error)?;
        Ok(())
    };
    write()
        .map_err(|e| ProvisionError::transient(format!("cannot write {}: {e}", path.display())))?;
    Ok(path)
}

fn embedded_socket_name() -> String {
    format!(".s.PGSQL.{EMBEDDED_PORT}")
}

fn embedded_socket_lock(socket_dir: &Path) -> PathBuf {
    socket_dir.join(format!("{}.lock", embedded_socket_name()))
}

fn embedded_socket_dir(data: &Path) -> Result<PathBuf, ProvisionError> {
    lucidos_engine_socket::owner_only_subdir(EMBEDDED_SOCKET_PREFIX, data, &embedded_socket_name())
        .map_err(|e| {
            let message = format!("the Postgres socket directory cannot be used: {e}");
            match e.kind() {
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::InvalidInput => {
                    ProvisionError::terminal(message)
                }
                _ => ProvisionError::transient(message),
            }
        })
        .and_then(require_utf8_socket_dir)
}

fn require_utf8_socket_dir(dir: PathBuf) -> Result<PathBuf, ProvisionError> {
    if dir.to_str().is_some() {
        return Ok(dir);
    }
    Err(ProvisionError::terminal(format!(
        "the Postgres socket directory {} is not valid UTF-8. A UTF-8 HOME fixes it.",
        dir.display()
    )))
}

fn embedded_start_options(socket_dir: &Path) -> String {
    let dir = socket_dir.to_string_lossy().replace('"', "\"\"");
    [
        "-p".to_string(),
        EMBEDDED_PORT.to_string(),
        "-c".to_string(),
        "listen_addresses=".to_string(),
        "-c".to_string(),
        format!("unix_socket_directories=\"{dir}\""),
        "-c".to_string(),
        "unix_socket_permissions=0700".to_string(),
        "-c".to_string(),
        format!("max_connections={PG_MAX_CONNECTIONS}"),
    ]
    .iter()
    .map(|arg| shell_quote(arg))
    .collect::<Vec<_>>()
    .join(" ")
}

fn shell_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\\''"))
}

fn write_auth_files(data: &Path) -> Result<(), ProvisionError> {
    for (name, body) in [
        ("pg_hba.conf", pg_hba_conf()),
        ("pg_ident.conf", AUTH_FILE_HEADER.to_string()),
    ] {
        let path = data.join(name);
        std::fs::write(&path, body).map_err(|e| {
            ProvisionError::transient(format!("cannot write {}: {e}", path.display()))
        })?;
    }
    Ok(())
}

const AUTH_FILE_HEADER: &str =
    "# Written by the Lucidos gateway before every start. Edits here are lost.\n";

fn pg_hba_conf() -> String {
    let agents = lucidos_pg_url::AGENT_ROLE_GROUP;
    format!(
        "{AUTH_FILE_HEADER}local all +{agents} scram-sha-256\n\
         local all {PG_USER} scram-sha-256\n"
    )
}

fn initdb_cluster(bin: &Path, lib: &Path, data: &Path) -> Result<(), BoxError> {
    std::fs::create_dir_all(data)?;
    let mut cmd = Command::new(bin.join("initdb"));
    with_pg_libpath(&mut cmd, lib);
    cmd.arg("-D").arg(data);
    cmd.args([
        "-U",
        PG_USER,
        "--auth-local=reject",
        "--auth-host=reject",
        "--encoding=UTF8",
    ]);
    if !cmd.status()?.success() {
        return Err("initdb failed".into());
    }
    Ok(())
}

fn bundled_major(bin: &Path, lib: &Path) -> Result<u16, BoxError> {
    let mut cmd = Command::new(bin.join("postgres"));
    with_pg_libpath(&mut cmd, lib);
    cmd.arg("--version");
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(format!(
            "postgres --version failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_pg_major(&text).ok_or_else(|| {
        format!(
            "could not parse bundled Postgres version from '{}'",
            text.trim()
        )
        .into()
    })
}

fn read_data_dir_major(data: &Path) -> Option<u16> {
    parse_pg_major(&std::fs::read_to_string(data.join("PG_VERSION")).ok()?)
}

fn probe_running_major(bin: &Path, lib: &Path, socket_dir: &Path) -> Option<u16> {
    let version = psql_query_embedded(
        bin,
        lib,
        socket_dir,
        PG_ADMIN_DATABASE,
        "SHOW server_version_num",
    );
    parse_pg_major(&version.ok()?)
}

fn should_adopt(reachable_major: Option<u16>, bundled_major: u16) -> bool {
    reachable_major == Some(bundled_major)
}

fn foreign_major_refusal(data: &Path, data_major: u16, bundled_major: u16) -> ProvisionError {
    let way_back = if data_major > bundled_major {
        format!(
            "Install the Lucidos release that bundles Postgres {data_major} to open \
             your workspaces again."
        )
    } else {
        format!(
            "No Lucidos release bundles Postgres {data_major}. Restore your workspaces \
             from a backup, or dump this data with Postgres {data_major}'s own tools."
        )
    };
    ProvisionError::terminal(format!(
        "The Postgres data at {} is version {data_major}, but this Lucidos bundles \
         Postgres {bundled_major}. Lucidos cannot move data between Postgres major \
         versions yet, so it left the data untouched. {way_back}",
        data.display()
    ))
}

fn parse_pg_major(s: &str) -> Option<u16> {
    let digits: String = s
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let n: u32 = digits.parse().ok()?;
    let major = if n >= 10_000 { n / 10_000 } else { n };
    u16::try_from(major).ok()
}

pub fn stop_cluster_robustly(bin: &Path, lib: &Path, data: &Path) {
    let postmaster_pid = data.join("postmaster.pid");
    if remove_lock_naming_another_program(&postmaster_pid) {
        return;
    }
    if pg_ctl(bin, lib, data, &["-m", "fast", "-w", "stop"]).is_ok() {
        return;
    }
    if pg_ctl(bin, lib, data, &["-m", "immediate", "-w", "stop"]).is_ok() {
        return;
    }
    if let Some(pid) = read_postmaster_pid(data) {
        lucidos_gateway_base::log_legacy!(
            "[Gateway] pg_ctl stop failed for {} — killing recorded postmaster pid {}",
            data.display(),
            pid
        );
        kill_pid_graceful_then_force(pid);
    }
    remove_stale_lock(&postmaster_pid);
}

fn remove_lock_naming_another_program(lock: &Path) -> bool {
    let Some(exe) = lock_names_another_program(lock) else {
        return false;
    };
    lucidos_gateway_base::log_legacy!(
        "[Gateway] {} names a pid now running {}, so it is stale; removing it",
        lock.display(),
        exe.display()
    );
    remove_stale_lock(lock);
    true
}

fn remove_stale_lock(lock: &Path) {
    if lock.exists() {
        if let Err(e) = std::fs::remove_file(lock) {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] could not remove stale {}: {}",
                lock.display(),
                e
            );
        }
    }
}

#[cfg(unix)]
fn lock_names_another_program(lock: &Path) -> Option<PathBuf> {
    let pid = u32::try_from(read_lock_pid(lock)?).ok()?;
    lucidos_gateway_base::cleanup_process::other_program_at_pid(
        lucidos_gateway_base::cleanup_process::single_process_pid(pid)?,
        "postgres",
    )
}

#[cfg(not(unix))]
fn lock_names_another_program(_lock: &Path) -> Option<PathBuf> {
    None
}

pub fn embedded_data_dir(app_data: &Path) -> PathBuf {
    app_data.join("pgdata")
}

pub fn read_postmaster_pid(data: &Path) -> Option<i32> {
    read_lock_pid(&data.join("postmaster.pid"))
}

fn read_lock_pid(lock: &Path) -> Option<i32> {
    std::fs::read_to_string(lock)
        .ok()?
        .lines()
        .next()?
        .trim()
        .parse()
        .ok()
}

#[cfg(unix)]
fn kill_pid_graceful_then_force(pid: i32) {
    if pid <= 0 {
        return;
    }
    // SAFETY: kill with a valid signal; a dead/foreign pid just returns ESRCH/EPERM.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
    for _ in 0..20 {
        // SAFETY: signal 0 performs an existence check without delivering a signal.
        if unsafe { libc::kill(pid as libc::pid_t, 0) } != 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // SAFETY: still alive after the grace window — force-kill the single pid.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_pid_graceful_then_force(_pid: i32) {}

/// The URL an engine uses for `database` in the running embedded cluster under
/// `app_data`. It reads the cluster's passfile and never writes one.
pub fn running_embedded_database_url(app_data: &Path, database: &str) -> Result<String, BoxError> {
    let data = embedded_data_dir(app_data);
    if read_postmaster_pid(&data).is_none() {
        return Err(format!("no embedded Postgres is running in {}", data.display()).into());
    }
    let socket_dir = embedded_socket_dir(&data)?;
    let passfile = socket_dir.join(EMBEDDED_PASSFILE);
    if !passfile.is_file() {
        return Err(format!("the embedded Postgres has no {}", passfile.display()).into());
    }
    Ok(embedded_database_url(&socket_dir, database, &passfile))
}

fn embedded_database_url(socket_dir: &Path, database: &str, passfile: &Path) -> String {
    let enc = |path: &Path| urlencoding::encode(&path.to_string_lossy()).into_owned();
    format!(
        "postgres:///{database}?host={}&port={EMBEDDED_PORT}&user={PG_USER}&passfile={}",
        enc(socket_dir),
        enc(passfile)
    )
}

fn embedded_client(
    bin: &Path,
    lib: &Path,
    tool: &str,
    socket_dir: &Path,
) -> Result<Command, ProvisionError> {
    let mut cmd = Command::new(bin.join(tool));
    with_pg_libpath(&mut cmd, lib);
    cmd.env_remove("PGPASSWORD");
    cmd.env("PGPASSFILE", embedded_passfile(socket_dir)?);
    cmd.arg("-h").arg(socket_dir);
    cmd.args(["-p", &EMBEDDED_PORT.to_string(), "-U", PG_USER]);
    Ok(cmd)
}

fn pg_ctl(bin: &Path, lib: &Path, data: &Path, extra: &[&str]) -> Result<(), BoxError> {
    let mut cmd = Command::new(bin.join("pg_ctl"));
    with_pg_libpath(&mut cmd, lib);
    cmd.arg("-D").arg(data);
    cmd.args(extra);
    let status = cmd.status()?;
    if !status.success() {
        return Err(format!("pg_ctl {extra:?} exited with {status}").into());
    }
    Ok(())
}

fn pg_ctl_status(bin: &Path, lib: &Path, data: &Path) -> bool {
    let mut cmd = Command::new(bin.join("pg_ctl"));
    with_pg_libpath(&mut cmd, lib);
    cmd.arg("-D").arg(data).arg("status");
    matches!(cmd.output(), Ok(out) if out.status.success())
}

fn psql_query_embedded(
    bin: &Path,
    lib: &Path,
    socket_dir: &Path,
    db: &str,
    sql: &str,
) -> Result<String, BoxError> {
    let mut cmd = embedded_psql(bin, lib, socket_dir, db)?;
    cmd.args(["-c", sql]);
    psql_output(cmd)
}

/// INVARIANT: A statement that carries a secret reaches `psql` on standard input. Every
/// process of this OS user can read another's arguments, a sandboxed agent's
/// included. The pipe is filled before `psql` starts, so `sql` must fit its buffer.
fn psql_secret_statement_embedded(
    bin: &Path,
    lib: &Path,
    socket_dir: &Path,
    sql: &str,
) -> Result<(), BoxError> {
    use std::io::Write as _;
    let mut cmd = embedded_psql(bin, lib, socket_dir, PG_ADMIN_DATABASE)?;
    let (statement, mut writer) = std::io::pipe()?;
    writer.write_all(sql.as_bytes())?;
    drop(writer);
    cmd.stdin(statement);
    psql_output(cmd).map(drop)
}

fn embedded_psql(
    bin: &Path,
    lib: &Path,
    socket_dir: &Path,
    db: &str,
) -> Result<Command, ProvisionError> {
    let mut cmd = embedded_client(bin, lib, "psql", socket_dir)?;
    cmd.env("PGOPTIONS", PG_QUERY_OPTIONS);
    cmd.args(["-X", "-v", "ON_ERROR_STOP=1", "-d", db, "-tAX"]);
    Ok(cmd)
}

fn psql_output(mut cmd: Command) -> Result<String, BoxError> {
    let out = cmd.cleanup_output()?;
    if !out.status.success() {
        return Err(format!(
            "psql failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn database_exists_embedded(
    bin: &Path,
    lib: &Path,
    socket_dir: &Path,
    database: &str,
) -> Result<bool, BoxError> {
    let sql = format!(
        "SELECT 1 FROM pg_database WHERE datname={}",
        sql_string_literal(database)
    );
    Ok(!psql_query_embedded(bin, lib, socket_dir, PG_ADMIN_DATABASE, &sql)?.is_empty())
}

fn create_database_embedded(
    bin: &Path,
    lib: &Path,
    socket_dir: &Path,
    database: &str,
) -> Result<(), BoxError> {
    let sql = format!("CREATE DATABASE {} OWNER {PG_USER}", quote_ident(database));
    psql_query_embedded(bin, lib, socket_dir, PG_ADMIN_DATABASE, &sql).map(|_| ())
}

fn drop_database_embedded(
    bin: &Path,
    lib: &Path,
    socket_dir: &Path,
    database: &str,
) -> Result<(), BoxError> {
    let terminate = format!(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname={} AND pid <> pg_backend_pid()",
        sql_string_literal(database)
    );
    let drop = format!("DROP DATABASE IF EXISTS {}", quote_ident(database));
    let _ = psql_query_embedded(bin, lib, socket_dir, PG_ADMIN_DATABASE, &terminate);
    psql_query_embedded(bin, lib, socket_dir, PG_ADMIN_DATABASE, &drop)?;
    psql_query_embedded(
        bin,
        lib,
        socket_dir,
        PG_ADMIN_DATABASE,
        &drop_agent_role(database),
    )
    .map(|_| ())
}

fn verify_database_embedded(
    bin: &Path,
    lib: &Path,
    socket_dir: &Path,
    database: &str,
) -> Result<(), BoxError> {
    let got = psql_query_embedded(bin, lib, socket_dir, database, "SELECT 1")?;
    if got.trim() == "1" {
        Ok(())
    } else {
        Err(format!("verification query for database '{database}' returned '{got}'").into())
    }
}

fn with_pg_libpath(cmd: &mut Command, lib: &Path) {
    cmd.env("DYLD_LIBRARY_PATH", lib);
    cmd.env("LD_LIBRARY_PATH", lib);
}

#[derive(Clone)]
enum Toolchain {
    /// The target database is in `container`.
    Host {
        container: String,
    },
    Bundled {
        bin: PathBuf,
        lib: PathBuf,
    },
}

impl Toolchain {
    /// `name` for the target database at `url`.
    fn for_target(&self, name: &str, url: &PgUrl) -> std::io::Result<Command> {
        let server = match self {
            Toolchain::Host { container } => Server::Ours(container),
            Toolchain::Bundled { .. } => Server::Other,
        };
        self.command(name, url, server)
    }

    /// `name` for the legacy database at `url`.
    fn for_source(&self, name: &str, url: &PgUrl) -> std::io::Result<Command> {
        self.command(name, url, Server::Other)
    }

    /// Dumps go through the tool's standard input and output, since it may run
    /// in the database's container.
    fn command(&self, name: &str, url: &PgUrl, server: Server) -> std::io::Result<Command> {
        let mut cmd = match self {
            Toolchain::Host { .. } => postgres_tool(name, server)?,
            Toolchain::Bundled { bin, lib } => {
                let mut cmd = Command::new(bin.join(name));
                with_pg_libpath(&mut cmd, lib);
                cmd
            }
        };
        apply_pg_env(&mut cmd, url);
        Ok(cmd)
    }
}

fn migrate_legacy_url_to_target<C, D, V>(
    source_url: &str,
    target_url: &str,
    tools: Toolchain,
    create_target: C,
    drop_target: D,
    verify_target: V,
) -> Result<(), BoxError>
where
    C: FnOnce() -> Result<(), BoxError>,
    D: Fn() -> Result<(), BoxError>,
    V: Fn() -> Result<(), BoxError>,
{
    let source = PgUrl::parse(source_url)?;
    let target = PgUrl::parse(target_url)?;
    let dump_dir = tempfile::Builder::new()
        .prefix("lucidos-gateway-migrate-")
        .tempdir()?;
    let dump_path = dump_dir.path().join(format!("{}.dump", target.database));

    let mut dump = tools.for_source("pg_dump", &source)?;
    dump.arg("-Fc").stdout(std::fs::File::create(&dump_path)?);
    run_command(dump, "pg_dump legacy workspace database")?;

    let mut list = tools.for_target("pg_restore", &target)?;
    list.arg("-l").stdin(std::fs::File::open(&dump_path)?);
    let toc = command_output(list, "pg_restore -l legacy dump")?;
    if toc.trim().is_empty() {
        return Err("legacy database dump verification failed: empty TOC".into());
    }

    create_target()?;
    let mut restore = tools.for_target("pg_restore", &target)?;
    restore.args(["--no-owner", "--no-privileges", "--exit-on-error"]);
    restore.arg("-d").arg(&target.database);
    restore.stdin(std::fs::File::open(&dump_path)?);
    if let Err(e) = run_command(restore, "pg_restore legacy workspace database") {
        let _ = drop_target();
        return Err(e);
    }
    if let Err(e) = verify_target() {
        let _ = drop_target();
        return Err(e);
    }

    Ok(())
}

fn run_command(mut cmd: Command, label: &str) -> Result<(), BoxError> {
    check_command_output(cmd.output()?, label)
}

fn run_cleanup_bulk_command(mut cmd: Command, label: &str) -> Result<(), BoxError> {
    check_command_output(cmd.cleanup_bulk_output()?, label)
}

fn check_command_output(out: std::process::Output, label: &str) -> Result<(), BoxError> {
    if !out.status.success() {
        return Err(format!(
            "{label} failed with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(())
}

fn command_output(mut cmd: Command, label: &str) -> Result<String, BoxError> {
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(format!(
            "{label} failed with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn apply_pg_env(cmd: &mut Command, url: &PgUrl) {
    for (key, value) in url.env() {
        cmd.env(key, value);
    }
}

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn sql_string_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

async fn wait_for_pg(url: &str, timeout: Duration) -> Result<(), BoxError> {
    let parsed = PgUrl::parse(url)?;
    let Host::Tcp(host) = parsed.host else {
        return Err(format!("'{}' names a Unix socket, not a TCP server", redact(url)).into());
    };
    let port = parsed.port;
    let deadline = Instant::now() + timeout;
    loop {
        match tcp_connect(&host, port).await {
            Ok(()) => return Ok(()),
            Err(e) if Instant::now() >= deadline => {
                return Err(
                    format!("Postgres at {host}:{port} not reachable within timeout: {e}").into(),
                );
            }
            Err(_) => {}
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn tcp_connect(host: &str, port: u16) -> Result<(), String> {
    let host = host.to_string();
    tokio::task::spawn_blocking(move || {
        let addr = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|e| e.to_string())?
            .next()
            .ok_or_else(|| format!("no address for {host}:{port}"))?;
        std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(3))
            .map(|_| ())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use crate::executable_file::write_executable;

    #[test]
    fn cleanup_inventory_uses_configured_docker_cluster() {
        if std::env::var_os("CLEANUP_CONTAINER_TEST_CHILD").is_some() {
            // The first `docker` on `PATH` is the fake one, and it is not copied.
            lucidos_home::programs::set_agents_unsandboxed(true);
            let backend = super::PgBackend::from_env().unwrap();
            let rows = super::cleanup_observations(&backend, std::path::Path::new(".")).unwrap();
            assert!(rows.is_empty());
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let docker = temp.path().join("docker");
        let log = temp.path().join("arguments");
        write_executable(
            &docker,
            b"#!/bin/sh\nprintf '%s\n' \"$@\" > \"$CLEANUP_CONTAINER_TEST_LOG\"\nprintf '[]'\n",
        )
        .unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "postgres::tests::cleanup_inventory_uses_configured_docker_cluster",
            ])
            .env("CLEANUP_CONTAINER_TEST_CHILD", "1")
            .env("CLEANUP_CONTAINER_TEST_LOG", &log)
            .env("PATH", temp.path())
            .env("LUCIDOS_GATEWAY_PG_BACKEND", "docker")
            .env("LUCIDOS_GATEWAY_PG_CONTAINER", "configured-cleanup-cluster")
            .status()
            .unwrap();
        assert!(status.success());
        let arguments = std::fs::read_to_string(log).unwrap();
        assert!(arguments
            .lines()
            .any(|arg| arg == "configured-cleanup-cluster"));
        assert!(!arguments
            .lines()
            .any(|arg| arg == super::SHARED_DOCKER_CONTAINER));
    }

    #[test]
    fn the_test_fixture_container_is_a_name_docker_rejects() {
        let super::PgBackend::Docker { container } = super::PgBackend::unreachable_for_tests()
        else {
            panic!("the fixture backend is Docker");
        };
        let mut chars = container.chars();
        let valid_docker_name = chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
            && chars.all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
        assert!(!valid_docker_name, "{container}");
    }

    #[test]
    fn named_cleanup_accepts_exact_observed_names_without_slug_conversion() {
        for name in [
            "lucidos_sample",
            "lucidos_old_workspace",
            "lucidos_Mixed.Name",
        ] {
            assert!(super::validate_cleanup_database(name).is_ok(), "{name}");
        }
        for name in ["postgres", "template0", "lucidos_", "lucidos_bad\0name"] {
            assert!(super::validate_cleanup_database(name).is_err(), "{name:?}");
        }
        assert!(super::validate_cleanup_database(&format!("lucidos_{}", "x".repeat(56))).is_err());
    }

    #[test]
    fn named_cleanup_rejects_invalid_targets_before_querying() {
        let operation = "0123456789abcdef0123456789abcdef";
        assert!(
            super::cleanup_mark_original_with("postgres", operation, |_| {
                panic!("invalid database must never reach SQL")
            })
            .is_err()
        );
        assert!(super::cleanup_restore_with(
            "template1",
            operation,
            |_| { panic!("invalid database must never reach SQL") },
            |_| panic!("invalid database must never restore")
        )
        .is_err());
    }

    #[test]
    fn embedded_teardown_does_not_repair_or_start_foreign_major_cluster() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("pgdata");
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("PG_VERSION"), "1\n").unwrap();
        let psql = root.path().join("psql");
        write_executable(&psql, b"#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$0.calls\"\n").unwrap();
        super::teardown_embedded_workspace_with(
            root.path(),
            root.path(),
            root.path(),
            "lucidos_sample",
            |_| Ok(root.path().join("socket")),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(data.join("PG_VERSION")).unwrap(),
            "1\n"
        );
        let calls = std::fs::read_to_string(root.path().join("psql.calls")).unwrap();
        assert!(calls.contains("DROP DATABASE IF EXISTS \"lucidos_sample\""));
        assert!(calls.contains("DROP ROLE IF EXISTS"));
    }

    #[test]
    fn embedded_teardown_missing_cluster_is_not_successful_database_deletion() {
        let root = tempfile::tempdir().unwrap();
        let error = super::teardown_embedded_workspace_with(
            root.path(),
            root.path(),
            root.path(),
            "lucidos_sample",
            |_| Ok(root.path().join("socket")),
        )
        .expect_err("an unavailable cluster cannot establish database absence");
        assert!(!error.to_string().is_empty());
        assert!(!root.path().join("pgdata").exists());
    }

    #[test]
    fn trash_mark_original_handles_missing_database_without_creating_one() {
        let mut statements = Vec::new();
        super::cleanup_mark_original_with(
            "lucidos_sample",
            "0123456789abcdef0123456789abcdef",
            |sql| {
                statements.push(sql.to_owned());
                Ok(String::new())
            },
        )
        .unwrap();
        assert_eq!(statements.len(), 1);
        assert!(statements[0].starts_with("SELECT 1"));
    }

    #[test]
    fn trash_mark_original_requires_observation_and_valid_operation() {
        let mut statements = Vec::new();
        super::cleanup_mark_original_with(
            "lucidos_sample",
            "0123456789abcdef0123456789abcdef",
            |sql| {
                statements.push(sql.to_owned());
                Ok("1".into())
            },
        )
        .unwrap();
        assert_eq!(statements.len(), 2);
        assert!(statements[0].starts_with("SELECT 1"));
        assert!(statements[1].starts_with("COMMENT ON DATABASE"));
        assert!(
            super::cleanup_mark_original_with("lucidos_sample", "invalid", |_| panic!(
                "invalid operation must not query"
            ))
            .is_err()
        );
        assert!(super::cleanup_mark_original_with(
            "lucidos_sample",
            "0123456789abcdef0123456789abcdef",
            |_| Err("unavailable".into())
        )
        .is_err());
    }

    #[test]
    fn trash_moved_reuses_only_operation_marked_original() {
        let token = "0123456789abcdef0123456789abcdef";
        for (marker, expected) in [
            (format!("lucidos-trash:{token}:deleting"), true),
            ("unrelated".into(), false),
            (String::new(), false),
        ] {
            let result = super::cleanup_original_with("lucidos_sample", Some(token), |sql| {
                assert!(sql.starts_with("SELECT"));
                Ok(if sql.starts_with("SELECT 1") {
                    "1".into()
                } else {
                    marker.clone()
                })
            });
            assert_eq!(result.is_ok_and(|v| v), expected);
        }
        assert!(!super::cleanup_original_with(
            "lucidos_sample",
            Some(token),
            |_| Ok(String::new())
        )
        .unwrap());
        assert!(
            !super::cleanup_original_with("lucidos_sample", None, |_| panic!(
                "no marker must not authorize reuse"
            ))
            .unwrap()
        );
    }

    #[test]
    fn trash_restore_refuses_occupied_target_without_mutation() {
        for comment in ["unrelated", ""] {
            let mut sql = Vec::new();
            let result = super::cleanup_restore_with(
                "lucidos_sample",
                "0123456789abcdef0123456789abcdef",
                |query| {
                    sql.push(query.to_owned());
                    Ok(if query.contains("datname='lucidos_sample'")
                        && query.starts_with("SELECT 1")
                    {
                        "1"
                    } else if query.contains("datname='lucidos_sample'") {
                        comment
                    } else {
                        ""
                    }
                    .into())
                },
                |_| panic!("must not restore over an existing database"),
            );
            assert_eq!(
                result.unwrap_err().to_string(),
                "restore destination database is occupied"
            );
            assert!(sql.iter().all(|q| q.starts_with("SELECT")));
        }
    }

    #[test]
    fn trash_restore_recognizes_crash_after_publish() {
        let operation = "0123456789abcdef0123456789abcdef";
        super::cleanup_restore_with(
            "lucidos_sample",
            operation,
            |query| {
                assert!(query.starts_with("SELECT"));
                Ok(if query.starts_with("SELECT 1") {
                    "1".into()
                } else {
                    format!("lucidos-trash:{operation}:ready")
                })
            },
            |_| panic!("published restore must not run twice"),
        )
        .unwrap();
    }

    #[test]
    fn trash_restore_failure_never_publishes_or_drops_original() {
        let mut sql = Vec::new();
        let result = super::cleanup_restore_with(
            "lucidos_sample",
            "0123456789abcdef0123456789abcdef",
            |query| {
                sql.push(query.to_owned());
                Ok(String::new())
            },
            |database| {
                assert!(database.starts_with("lucidos_restore_"));
                Err("injected restore failure".into())
            },
        );
        assert!(result.is_err());
        assert!(!sql
            .iter()
            .any(|q| q.starts_with("ALTER") || q.starts_with("DROP")));
        assert!(!sql.iter().any(|q| q.contains(":ready")));
    }

    #[test]
    fn trash_restore_retry_rebuilds_only_its_marked_staging_database() {
        use std::cell::RefCell;
        let calls = RefCell::new(Vec::new());
        let operation = "0123456789abcdef0123456789abcdef";
        let mut responses = [
            String::new(),
            "1".into(),
            format!("lucidos-trash:{operation}:preparing"),
        ]
        .into_iter();
        super::cleanup_restore_with(
            "lucidos_sample",
            operation,
            |sql| {
                calls.borrow_mut().push(sql.to_owned());
                Ok(responses.next().unwrap_or_default())
            },
            |_| {
                calls.borrow_mut().push("RESTORE".into());
                Ok(())
            },
        )
        .unwrap();
        let calls = calls.into_inner();
        let staging = format!("lucidos_restore_{operation}");
        assert_eq!(calls[3], format!("DROP DATABASE \"{staging}\""));
        assert_eq!(
            calls[4],
            format!("CREATE DATABASE \"{staging}\" OWNER {PG_USER}")
        );
        assert!(calls[5].contains(":preparing"));
        assert_eq!(calls[6], "RESTORE");
        assert!(calls[7].contains(":ready"));
        assert!(calls[8].starts_with("ALTER DATABASE"));
        assert!(calls[8].ends_with("RENAME TO \"lucidos_sample\""));
    }

    #[test]
    fn trash_restore_ready_staging_is_published_without_reloading_dump() {
        let operation = "0123456789abcdef0123456789abcdef";
        let mut responses = [
            String::new(),
            "1".into(),
            format!("lucidos-trash:{operation}:ready"),
        ]
        .into_iter();
        let mut calls = Vec::new();
        super::cleanup_restore_with(
            "lucidos_sample",
            operation,
            |sql| {
                calls.push(sql.to_owned());
                Ok(responses.next().unwrap_or_default())
            },
            |_| panic!("already restored into staging"),
        )
        .unwrap();
        assert_eq!(calls.len(), 4);
        assert!(calls[3].starts_with("ALTER DATABASE"));
    }

    #[test]
    fn trash_restore_unmarked_staging_is_never_dropped() {
        let mut responses = ["", "1", ""].into_iter();
        let mut calls = Vec::new();
        assert!(super::cleanup_restore_with(
            "lucidos_sample",
            "0123456789abcdef0123456789abcdef",
            |sql| {
                calls.push(sql.to_owned());
                Ok(responses.next().unwrap_or_default().into())
            },
            |_| panic!("unmarked staging is not ours")
        )
        .is_err());
        assert!(calls.iter().all(|sql| sql.starts_with("SELECT")));
    }

    #[test]
    fn cleanup_workspace_observation_queries_only_the_named_database() {
        let mut calls = vec![];
        let observations = super::cleanup_observations_with(Some("lucidos_sample"), |database, sql| {
            calls.push(database.to_owned());
            match database {
                "postgres" => {
                    assert!(sql.ends_with("WHERE datname = 'lucidos_sample'"));
                    Ok(r#"[{"name":"lucidos_sample","bytes":4096,"last_event":null,"warning":null}]"#.into())
                }
                "lucidos_sample" => {
                    assert_eq!(
                        sql,
                        "SELECT coalesce(to_json(max(created)), 'null'::json) FROM events"
                    );
                    Ok("null".into())
                }
                _ => panic!("queried an unrelated database"),
            }
        }).unwrap();
        assert_eq!(calls, ["postgres", "lucidos_sample"]);
        assert_eq!(observations.len(), 1);
        assert!(observations[0].last_event.is_none());
        assert!(observations[0].warning.is_none());
    }

    #[test]
    fn cleanup_observation_queries_are_read_only_and_preserve_unknown_activity() {
        let observations = super::cleanup_observations_with(None, |database, sql| {
            assert!(sql.starts_with("SELECT "));
            if database == "postgres" {
                Ok(
                    r#"[{"name":"lucidos_sample","bytes":4096,"last_event":null,"warning":null}]"#
                        .into(),
                )
            } else {
                Err("activity unavailable".into())
            }
        })
        .unwrap();
        assert_eq!(observations[0].bytes, 4096);
        assert!(observations[0].last_event.is_none());
        assert!(observations[0].warning.is_some());
    }
    use super::*;

    fn fake_pg_tree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        let lib = root.path().join("lib");
        let share = root.path().join("share");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::create_dir_all(&share).unwrap();
        std::fs::write(bin.join("postgres"), b"").unwrap();
        (root, bin, lib)
    }

    #[test]
    fn validate_embedded_pg_dirs_accepts_a_complete_tree() {
        let (_root, bin, lib) = fake_pg_tree();
        assert!(validate_embedded_pg_dirs(&bin, &lib).is_ok());
    }

    #[test]
    fn validate_embedded_pg_dirs_rejects_missing_server_binary() {
        let (_root, bin, lib) = fake_pg_tree();
        std::fs::remove_file(bin.join("postgres")).unwrap();
        let err = validate_embedded_pg_dirs(&bin, &lib).expect_err("missing postgres must error");
        assert!(err.to_string().contains("postgres"), "{err}");
    }

    #[test]
    fn validate_embedded_pg_dirs_rejects_missing_lib() {
        let (_root, bin, lib) = fake_pg_tree();
        std::fs::remove_dir_all(&lib).unwrap();
        let err = validate_embedded_pg_dirs(&bin, &lib).expect_err("missing lib must error");
        assert!(err.to_string().contains("lib"), "{err}");
    }

    #[test]
    fn validate_embedded_pg_dirs_rejects_missing_share() {
        let (root, bin, lib) = fake_pg_tree();
        std::fs::remove_dir_all(root.path().join("share")).unwrap();
        let err = validate_embedded_pg_dirs(&bin, &lib).expect_err("missing share must error");
        assert!(err.to_string().contains("share"), "{err}");
    }

    fn probe_exit(code: i32, stderr: &str) -> std::io::Result<std::process::Output> {
        use std::os::unix::process::ExitStatusExt;
        Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        })
    }

    #[test]
    fn container_observation_never_turns_failure_into_absence() {
        assert!(classify_container_state("sample", probe_exit(1, "unreachable").unwrap()).is_err());
        let classify = |stdout: &str| {
            let mut output = probe_exit(0, "").unwrap();
            output.stdout = stdout.as_bytes().to_vec();
            classify_container_state("sample", output)
        };
        assert_eq!(classify("").unwrap(), ContainerState::Absent);
        assert_eq!(
            classify("peer\trunning\nsample\trunning\n").unwrap(),
            ContainerState::Running
        );
        assert_eq!(
            classify("sample\texited\n").unwrap(),
            ContainerState::Stopped
        );
        assert_eq!(
            classify("sample-other\trunning\n").unwrap(),
            ContainerState::Absent
        );
        assert!(classify("sample\tunexpected\n").is_err());
        assert!(classify("malformed").is_err());
        assert!(classify("sample\trunning\nsample\texited\n").is_err());
    }

    #[test]
    fn daemon_probe_reads_the_exit_status_not_the_message() {
        assert_eq!(classify_daemon_probe(probe_exit(0, "")), DaemonState::Ready);
        assert_eq!(
            classify_daemon_probe(probe_exit(1, "failed to connect to the docker API")),
            DaemonState::Unreachable("failed to connect to the docker API".to_string())
        );
        assert_eq!(
            classify_daemon_probe(probe_exit(1, "some future wording nobody predicted")),
            DaemonState::Unreachable("some future wording nobody predicted".to_string())
        );
    }

    #[test]
    fn missing_docker_binary_is_distinct_from_a_down_daemon() {
        assert_eq!(
            classify_daemon_probe(Err(std::io::Error::from(std::io::ErrorKind::NotFound))),
            DaemonState::CliMissing
        );
        assert_eq!(
            classify_daemon_probe(Err(std::io::Error::from(
                std::io::ErrorKind::PermissionDenied
            ))),
            DaemonState::Unreachable(
                std::io::Error::from(std::io::ErrorKind::PermissionDenied).to_string()
            )
        );
    }

    #[test]
    fn unclassified_provisioning_failures_default_to_transient() {
        let e: ProvisionError = (Box::from("psql failed: connection reset") as BoxError).into();
        assert_eq!(e.kind, ProvisionErrorKind::Transient);
        assert_eq!(e.to_string(), "psql failed: connection reset");
        assert_eq!(
            ProvisionError::terminal("no docker").kind,
            ProvisionErrorKind::Terminal
        );
    }

    #[test]
    fn archive_restore_never_reuses_a_database() {
        let db = "lucidos_example";
        assert!(DatabaseStartup::Open { legacy_url: None }
            .admit_existing(db)
            .is_ok());
        let refusal = DatabaseStartup::Restore.admit_existing(db).unwrap_err();
        assert_eq!(refusal.kind, ProvisionErrorKind::Terminal);
        assert!(refusal.to_string().contains(db));
    }

    #[tokio::test]
    async fn invalid_workspace_id_is_terminal() {
        let Err(err) = ensure(
            &PgBackend::unreachable_for_tests(),
            "../bad",
            Path::new("/tmp"),
            Path::new("/tmp"),
            DatabaseStartup::Restore,
        )
        .await
        else {
            panic!("an invalid workspace id must fail");
        };
        assert_eq!(err.kind, ProvisionErrorKind::Terminal);
        assert!(err.to_string().contains("../bad"), "{err}");
    }

    #[test]
    fn gated_real_docker_cli_with_no_daemon_is_unreachable() {
        let probe = Command::new("docker")
            .env("DOCKER_HOST", "unix:///tmp/lucidos-no-such-docker.sock")
            .args(["version", "--format", "{{.Server.Version}}"])
            .output();
        if matches!(&probe, Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            lucidos_gateway_base::diagnostic_log::test_notice(format_args!(
                "SKIP gated_real_docker_cli_with_no_daemon_is_unreachable: no docker CLI"
            ));
            return;
        }
        assert!(
            matches!(classify_daemon_probe(probe), DaemonState::Unreachable(_)),
            "an absent daemon socket must classify as unreachable"
        );
    }

    #[test]
    fn docker_run_names_the_password_and_never_its_value() {
        let args = docker_run_args(SHARED_DOCKER_CONTAINER, 5435);
        let password_args: Vec<&String> = args
            .iter()
            .filter(|a| a.starts_with("POSTGRES_PASSWORD"))
            .collect();
        assert_eq!(password_args, ["POSTGRES_PASSWORD"]);
        assert!(args.contains(&"127.0.0.1:5435:5432".to_string()));
        assert!(args.contains(&format!("{SHARED_DOCKER_VOLUME}:/var/lib/postgresql")));
    }

    #[test]
    fn docker_run_reserves_shared_memory_for_parallel_index_builds() {
        let args = docker_run_args(SHARED_DOCKER_CONTAINER, 5435);
        let shm: Vec<_> = args
            .iter()
            .filter(|a| a.starts_with("--shm-size"))
            .collect();
        assert_eq!(shm, ["--shm-size=1g"]);
    }

    #[test]
    fn the_password_statement_quotes_its_secret() {
        assert_eq!(
            alter_role_password_sql("a'b"),
            "ALTER ROLE \"lucidos\" PASSWORD 'a''b';\n"
        );
    }

    #[test]
    fn the_dev_url_carries_the_secret_percent_encoded() {
        let url = docker_database_url(5435, "lucidos_dev", "p@ss/w");
        assert_eq!(
            url,
            "postgres://lucidos:p%40ss%2Fw@127.0.0.1:5435/lucidos_dev"
        );
        assert_eq!(
            PgUrl::parse(&url).unwrap().password.as_deref(),
            Some("p@ss/w")
        );
    }

    #[test]
    fn database_name_preserves_slug_shape_under_lucidos_prefix() {
        assert_eq!(database_name("default").unwrap(), "lucidos_default");
        assert_eq!(database_name("e2e-test").unwrap(), "lucidos_e2e-test");
        assert!(database_name("../bad").is_err());
        assert!(database_name("Upper").is_err());
    }

    #[test]
    fn a_new_workspace_id_at_the_limit_keeps_its_whole_database_name() {
        let longest = "a".repeat(MAX_NEW_WORKSPACE_ID_BYTES);
        assert_eq!(
            database_name(&longest).unwrap().len(),
            PG_MAX_IDENTIFIER_BYTES
        );
    }

    #[test]
    fn sql_quoting_handles_workspace_database_names() {
        assert_eq!(quote_ident("lucidos_e2e-test"), "\"lucidos_e2e-test\"");
        assert_eq!(sql_string_literal("lucidos_e2e-test"), "'lucidos_e2e-test'");
    }

    #[test]
    fn parse_pg_major_handles_every_shape_we_read() {
        assert_eq!(parse_pg_major("postgres (PostgreSQL) 18.4"), Some(18));
        assert_eq!(parse_pg_major("postgres (PostgreSQL) 17.2\n"), Some(17));
        assert_eq!(parse_pg_major("18\n"), Some(18));
        assert_eq!(parse_pg_major("17"), Some(17));
        assert_eq!(parse_pg_major("180004"), Some(18));
        assert_eq!(parse_pg_major("170002"), Some(17));
        assert_eq!(parse_pg_major(""), None);
        assert_eq!(parse_pg_major("not a version"), None);
    }

    #[test]
    fn should_adopt_only_when_reachable_and_version_matched() {
        assert!(should_adopt(Some(18), 18));
        assert!(!should_adopt(Some(17), 18));
        assert!(!should_adopt(None, 18));
    }

    fn logging_pg_bin(dir: &Path) -> PathBuf {
        let bin = dir.join("bin");
        std::fs::create_dir(&bin).unwrap();
        for tool in ["postgres", "initdb", "pg_ctl", "psql"] {
            let path = bin.join(tool);
            write_executable(&path, format!(
                    "#!/bin/sh\necho \"{tool} $*\" >> \"$(dirname \"$0\")/calls\"\n\
                     [ \"{tool} $1\" = \"postgres --version\" ] && echo 'postgres (PostgreSQL) 18.4'\n\
                     exit 0\n"
                ).as_bytes()).unwrap();
        }
        bin
    }

    /// Stub tools that record their arguments, environment and, for `psql`,
    /// standard input. `psql` exits with `psql_exit`.
    fn recording_pg_bin(dir: &Path, psql_exit: i32) -> PathBuf {
        let bin = dir.join("recording-bin");
        std::fs::create_dir(&bin).unwrap();
        for (tool, tail) in [
            ("pg_ctl", "exit 0".to_string()),
            ("psql", format!("cat >> \"$here/stdin\"\nexit {psql_exit}")),
        ] {
            let path = bin.join(tool);
            write_executable(
                &path,
                format!(
                    "#!/bin/sh\nhere=\"$(dirname \"$0\")\"\n\
                     echo \"{tool} $*\" >> \"$here/calls\"\nenv >> \"$here/env\"\n{tail}\n"
                )
                .as_bytes(),
            )
            .unwrap();
        }
        bin
    }

    #[test]
    fn converging_a_running_cluster_keeps_the_password_out_of_arguments_and_environment() {
        let root = tempfile::tempdir().unwrap();
        let bin = recording_pg_bin(root.path(), 0);
        let password = embedded_password(root.path()).unwrap();

        converge_running_auth(&bin, &bin, root.path(), root.path()).unwrap();

        let recorded = |name: &str| std::fs::read_to_string(bin.join(name)).unwrap();
        let calls = recorded("calls");
        assert!(calls.contains("psql ") && calls.contains("reload"));
        for place in ["calls", "env"] {
            assert!(
                !recorded(place).contains(&password),
                "the password reached a child's {place}"
            );
        }
        assert_eq!(recorded("stdin"), alter_role_password_sql(&password));
    }

    #[test]
    fn a_refused_password_statement_is_an_error_and_leaves_the_auth_files_alone() {
        let root = tempfile::tempdir().unwrap();
        let bin = recording_pg_bin(root.path(), 3);
        let err = converge_running_auth(&bin, &bin, root.path(), root.path())
            .expect_err("psql refused the statement");
        assert_eq!(err.kind, ProvisionErrorKind::Transient);
        assert!(!root.path().join("pg_hba.conf").exists());
    }

    #[test]
    fn ensure_embedded_cluster_refuses_a_foreign_major_data_dir_and_touches_nothing() {
        for (data_major, way_back) in [(17, "from a backup"), (19, "bundles Postgres 19")] {
            let root = tempfile::tempdir().unwrap();
            let bin = logging_pg_bin(root.path());
            let data = root.path().join("pgdata");
            std::fs::create_dir(&data).unwrap();
            std::fs::write(data.join("PG_VERSION"), format!("{data_major}\n")).unwrap();
            std::fs::write(data.join("postmaster.pid"), "4242\n").unwrap();

            let err = ensure_embedded_cluster(&bin, &bin, root.path(), &root.path().join("socket"))
                .expect_err("a foreign-major data dir must be refused");

            assert_eq!(err.kind, ProvisionErrorKind::Terminal, "{data_major}");
            for needle in [
                format!("version {data_major}"),
                "Postgres 18".to_string(),
                data.display().to_string(),
                "untouched".to_string(),
                way_back.to_string(),
            ] {
                assert!(
                    err.message.contains(&needle),
                    "{needle:?} missing: {}",
                    err.message
                );
            }
            assert_eq!(
                std::fs::read_to_string(data.join("PG_VERSION")).unwrap(),
                format!("{data_major}\n")
            );
            assert!(data.join("postmaster.pid").exists(), "no teardown ran");
            assert!(
                !sibling_foreign_dir_exists(root.path()),
                "nothing moved aside"
            );
            assert_eq!(
                std::fs::read_to_string(bin.join("calls")).unwrap(),
                "postgres --version\n",
                "only the version probe may run"
            );
        }
    }

    #[test]
    fn read_data_dir_major_and_postmaster_pid_parse_real_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();

        assert_eq!(read_data_dir_major(dir), None);
        assert_eq!(read_postmaster_pid(dir), None);

        std::fs::write(dir.join("PG_VERSION"), "18\n").unwrap();
        assert_eq!(read_data_dir_major(dir), Some(18));

        std::fs::write(
            dir.join("postmaster.pid"),
            "4242\n/some/data\n1700000000\n5599\n127.0.0.1\n",
        )
        .unwrap();
        assert_eq!(read_postmaster_pid(dir), Some(4242));
    }

    #[test]
    fn the_embedded_url_names_the_socket_directory_and_its_passfile() {
        let dir = Path::new("/Users/me.x@example.com/.lucidos/run/pg x");
        let passfile = dir.join("pass&file=x");
        let url = embedded_database_url(dir, "lucidos_myws", &passfile);
        let parsed = PgUrl::parse(&url).unwrap();
        assert_eq!(parsed.host, Host::Socket(dir.to_path_buf()));
        assert_eq!(parsed.port, EMBEDDED_PORT);
        assert_eq!(parsed.user.as_deref(), Some(PG_USER));
        assert_eq!(parsed.password, None);
        assert_eq!(parsed.passfile(), Some(passfile));
        assert_eq!(parsed.database, "lucidos_myws");
    }

    #[test]
    fn the_passfile_signs_in_with_the_cluster_password() {
        let dir = tempfile::tempdir().unwrap();
        let passfile = embedded_passfile(dir.path()).unwrap();
        let url = embedded_database_url(dir.path(), "lucidos_myws", &passfile);
        let (inlined, _) = lucidos_pg_url::inline_passfile(&url).unwrap();
        assert_eq!(
            PgUrl::parse(&inlined).unwrap().password,
            Some(embedded_password(dir.path()).unwrap())
        );
        let mode = std::fs::metadata(&passfile).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(embedded_passfile(dir.path()).unwrap(), passfile);
    }

    #[test]
    fn the_start_options_survive_the_shell_with_any_directory() {
        let dir = Path::new("/home/u'x \"y\"/.lucidos/run/pg-0123");
        let script = format!("printf '%s\\n' {}", embedded_start_options(dir));
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg(&script)
            .output()
            .unwrap();
        assert!(out.status.success(), "{script}");
        let words: Vec<String> = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(
            words,
            [
                "-p",
                &EMBEDDED_PORT.to_string(),
                "-c",
                "listen_addresses=",
                "-c",
                "unix_socket_directories=\"/home/u'x \"\"y\"\"/.lucidos/run/pg-0123\"",
                "-c",
                "unix_socket_permissions=0700",
                "-c",
                &format!("max_connections={PG_MAX_CONNECTIONS}"),
            ]
        );
    }

    fn rules(text: &str) -> Vec<&str> {
        text.lines().filter(|l| !l.starts_with('#')).collect()
    }

    #[test]
    fn the_auth_files_admit_password_holders_over_the_socket_alone() {
        assert_eq!(
            rules(&pg_hba_conf()),
            [
                "local all +lucidos_agents scram-sha-256",
                "local all lucidos scram-sha-256"
            ]
        );
    }

    #[test]
    fn the_password_is_minted_once_beside_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        let first = embedded_password(dir.path()).unwrap();
        assert_eq!(embedded_password(dir.path()).unwrap(), first);
        let file = dir.path().join(EMBEDDED_PASSWORD_FILE);
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let other = tempfile::tempdir().unwrap();
        assert_ne!(embedded_password(other.path()).unwrap(), first);
    }

    #[test]
    fn a_socket_directory_that_is_not_utf8_is_refused() {
        use std::os::unix::ffi::OsStrExt as _;
        let bad = PathBuf::from(std::ffi::OsStr::from_bytes(b"/home/u/\xff/run/pg-0123"));
        let err = require_utf8_socket_dir(bad).expect_err("not UTF-8");
        assert_eq!(err.kind, ProvisionErrorKind::Terminal);
        assert!(err.to_string().contains("UTF-8"), "{err}");
        let good = PathBuf::from("/home/u/.lucidos/run/pg-0123");
        assert_eq!(require_utf8_socket_dir(good.clone()).unwrap(), good);
    }

    #[test]
    fn a_socket_lock_naming_another_program_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let lock = embedded_socket_lock(dir.path());
        std::fs::write(&lock, format!("{}\n/data\n", std::process::id())).unwrap();
        assert!(remove_lock_naming_another_program(&lock));
        assert!(!lock.exists());
    }

    #[test]
    fn a_socket_lock_naming_no_live_program_is_left_to_postgres() {
        let dir = tempfile::tempdir().unwrap();
        let lock = embedded_socket_lock(dir.path());
        std::fs::write(&lock, "999999999\n/data\n").unwrap();
        assert!(!remove_lock_naming_another_program(&lock));
        assert!(lock.exists());
    }

    fn gated_pg_dirs() -> Option<(PathBuf, PathBuf)> {
        let bin = std::env::var_os("LUCIDOS_PG_BIN_DIR")?;
        let lib = std::env::var_os("LUCIDOS_PG_LIB_DIR")?;
        Some((PathBuf::from(bin), PathBuf::from(lib)))
    }

    struct GatedCluster {
        parent: tempfile::TempDir,
        _run: tempfile::TempDir,
        data: PathBuf,
        socket_dir: PathBuf,
    }

    impl Drop for GatedCluster {
        fn drop(&mut self) {
            if self.data.join("postmaster.pid").exists() {
                let (bin, lib) = gated_pg_dirs().expect("cluster test toolchain");
                stop_cluster_robustly(&bin, &lib, &self.data);
            }
        }
    }

    fn gated_cluster() -> GatedCluster {
        let parent = tempfile::tempdir().unwrap();
        let data = parent.path().join("pgdata");
        std::fs::create_dir_all(&data).unwrap();
        let run = tempfile::Builder::new()
            .prefix("lpg o'x ")
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::set_permissions(run.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket_dir = lucidos_engine_socket::test_support::owner_only_subdir_in(
            run.path(),
            EMBEDDED_SOCKET_PREFIX,
            &data,
            &embedded_socket_name(),
        )
        .unwrap();
        GatedCluster {
            parent,
            _run: run,
            data,
            socket_dir,
        }
    }

    use std::os::unix::fs::PermissionsExt as _;

    fn postmaster_pid_line(data: &Path, n: usize) -> String {
        let text = std::fs::read_to_string(data.join("postmaster.pid")).unwrap();
        text.lines().nth(n - 1).unwrap_or("").trim().to_string()
    }

    fn process_has_tcp_socket(pid: i32) -> Option<bool> {
        let out = Command::new("lsof")
            .args(["-nP", "-a", "-p", &pid.to_string(), "-iTCP"])
            .output()
            .ok()?;
        Some(!String::from_utf8_lossy(&out.stdout).trim().is_empty())
    }

    #[test]
    fn gated_the_cluster_listens_on_its_owner_only_socket_alone() {
        let Some((bin, lib)) = gated_pg_dirs() else {
            lucidos_gateway_base::diagnostic_log::test_notice(format_args!("SKIP gated_the_cluster_listens_on_its_owner_only_socket_alone: no LUCIDOS_PG_BIN_DIR/LIB"));
            return;
        };
        let c = gated_cluster();
        ensure_embedded_cluster(&bin, &lib, c.parent.path(), &c.socket_dir).unwrap();

        let show = |setting: &str| {
            psql_query_embedded(
                &bin,
                &lib,
                &c.socket_dir,
                PG_ADMIN_DATABASE,
                &format!("SHOW {setting}"),
            )
            .unwrap()
        };
        assert_eq!(show("listen_addresses"), "");
        assert_eq!(show("max_connections"), PG_MAX_CONNECTIONS.to_string());
        assert_eq!(postmaster_pid_line(&c.data, 6), "", "no TCP listen address");
        let pid = read_postmaster_pid(&c.data).unwrap();
        if let Some(has_tcp) = process_has_tcp_socket(pid) {
            assert!(!has_tcp, "the postmaster holds a TCP socket");
        }

        assert_eq!(
            PathBuf::from(postmaster_pid_line(&c.data, 5)),
            c.socket_dir,
            "the one socket directory is the cluster socket directory, not /tmp"
        );
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&c.socket_dir), 0o700);
        assert_eq!(mode(&c.socket_dir.join(embedded_socket_name())), 0o700);

        let hba = std::fs::read_to_string(c.data.join("pg_hba.conf")).unwrap();
        assert_eq!(hba, pg_hba_conf());
        let ident = std::fs::read_to_string(c.data.join("pg_ident.conf")).unwrap();
        assert_eq!(ident, AUTH_FILE_HEADER);
        assert_refuses_the_passwordless(&bin, &lib, &c.socket_dir);

        stop_cluster_robustly(&bin, &lib, &c.data);
    }

    fn assert_refuses_the_passwordless(bin: &Path, lib: &Path, socket_dir: &Path) {
        let out = passwordless_sign_in(bin, lib, socket_dir);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "a passwordless session was granted");
        assert!(stderr.contains("password"), "{stderr}");
    }

    fn admits_the_passwordless(bin: &Path, lib: &Path, socket_dir: &Path) -> bool {
        passwordless_sign_in(bin, lib, socket_dir).status.success()
    }

    fn passwordless_sign_in(bin: &Path, lib: &Path, socket_dir: &Path) -> std::process::Output {
        let mut psql = Command::new(bin.join("psql"));
        with_pg_libpath(&mut psql, lib);
        psql.env_remove("PGPASSWORD")
            .env("PGPASSFILE", "/dev/null")
            .stdin(std::process::Stdio::null())
            .arg("-h")
            .arg(socket_dir)
            .args(["-p", &EMBEDDED_PORT.to_string(), "-U", PG_USER])
            .args(["-w", "-d", PG_ADMIN_DATABASE, "-tAXc", "SELECT 1"]);
        psql.output().unwrap()
    }

    #[test]
    fn gated_a_running_peer_cluster_converges_in_place() {
        let Some((bin, lib)) = gated_pg_dirs() else {
            lucidos_gateway_base::diagnostic_log::test_notice(format_args!(
                "SKIP gated_a_running_peer_cluster_converges_in_place: no LUCIDOS_PG_BIN_DIR/LIB"
            ));
            return;
        };
        let c = gated_cluster();
        let mut initdb = Command::new(bin.join("initdb"));
        with_pg_libpath(&mut initdb, &lib);
        initdb.arg("-D").arg(&c.data);
        initdb.args(["-U", PG_USER, "--auth-local=peer", "--encoding=UTF8"]);
        assert!(
            initdb.output().unwrap().status.success(),
            "old-style initdb"
        );
        let os_user = Command::new("id").arg("-un").output().unwrap();
        assert!(os_user.status.success());
        let os_user = String::from_utf8(os_user.stdout).unwrap();
        std::fs::write(
            c.data.join("pg_hba.conf"),
            "local all lucidos peer map=owner\n",
        )
        .unwrap();
        std::fs::write(
            c.data.join("pg_ident.conf"),
            format!("owner \"{}\" lucidos\n", os_user.trim()),
        )
        .unwrap();
        let log = c.data.join("server.log").to_string_lossy().to_string();
        let opts = embedded_start_options(&c.socket_dir);
        pg_ctl(
            &bin,
            &lib,
            &c.data,
            &["-l", &log, "-o", &opts, "-w", "start"],
        )
        .unwrap();
        let pid_before = read_postmaster_pid(&c.data).unwrap();
        psql_query_embedded(
            &bin,
            &lib,
            &c.socket_dir,
            PG_ADMIN_DATABASE,
            "CREATE DATABASE lucidos_gated",
        )
        .unwrap();

        write_auth_files(&c.data).unwrap();
        assert!(admits_the_passwordless(&bin, &lib, &c.socket_dir));

        converge_running_auth(&bin, &lib, &c.data, &c.socket_dir).unwrap();

        assert_refuses_the_passwordless(&bin, &lib, &c.socket_dir);
        psql_query_embedded(&bin, &lib, &c.socket_dir, PG_ADMIN_DATABASE, "SELECT 1")
            .expect("the password in the file signs in");
        ensure_embedded_cluster(&bin, &lib, c.parent.path(), &c.socket_dir).unwrap();
        assert_eq!(
            read_postmaster_pid(&c.data),
            Some(pid_before),
            "adopted, not restarted"
        );
        assert_refuses_the_passwordless(&bin, &lib, &c.socket_dir);
        assert!(database_exists_embedded(&bin, &lib, &c.socket_dir, "lucidos_gated").unwrap());

        stop_cluster_robustly(&bin, &lib, &c.data);
    }

    #[test]
    fn gated_an_old_trust_cluster_converges_with_its_data() {
        let Some((bin, lib)) = gated_pg_dirs() else {
            lucidos_gateway_base::diagnostic_log::test_notice(format_args!("SKIP gated_an_old_trust_cluster_converges_with_its_data: no LUCIDOS_PG_BIN_DIR/LIB"));
            return;
        };
        let c = gated_cluster();
        let mut initdb = Command::new(bin.join("initdb"));
        with_pg_libpath(&mut initdb, &lib);
        initdb.arg("-D").arg(&c.data);
        initdb.args(["-U", PG_USER, "-A", "trust", "--encoding=UTF8"]);
        assert!(
            initdb.output().unwrap().status.success(),
            "old-style initdb"
        );

        let old_port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let old_sockets = tempfile::Builder::new()
            .prefix("lpg-old")
            .tempdir_in("/tmp")
            .unwrap();
        let opts = format!(
            "-p {old_port} -c listen_addresses=127.0.0.1 -k {}",
            old_sockets.path().display()
        );
        let log = c.data.join("server.log").to_string_lossy().to_string();
        pg_ctl(
            &bin,
            &lib,
            &c.data,
            &["-l", &log, "-o", &opts, "-w", "start"],
        )
        .unwrap();
        let old_psql = |db: &str, sql: &str| {
            let mut cmd = Command::new(bin.join("psql"));
            with_pg_libpath(&mut cmd, &lib);
            cmd.args([
                "-h",
                "127.0.0.1",
                "-p",
                &old_port.to_string(),
                "-U",
                PG_USER,
            ]);
            cmd.args(["-d", db, "-tAX", "-c", sql]);
            assert!(cmd.output().unwrap().status.success(), "{sql}");
        };
        old_psql(PG_ADMIN_DATABASE, "CREATE DATABASE lucidos_gated");
        old_psql(
            "lucidos_gated",
            "CREATE TABLE t(x int); INSERT INTO t VALUES (7)",
        );

        ensure_embedded_cluster(&bin, &lib, c.parent.path(), &c.socket_dir).unwrap();

        let got = psql_query_embedded(
            &bin,
            &lib,
            &c.socket_dir,
            "lucidos_gated",
            "SELECT x FROM t",
        )
        .unwrap();
        assert_eq!(got, "7", "the old cluster's data survives");
        let hba = std::fs::read_to_string(c.data.join("pg_hba.conf")).unwrap();
        assert!(!hba.contains("trust"), "{hba}");
        assert_refuses_the_passwordless(&bin, &lib, &c.socket_dir);
        assert!(
            std::net::TcpStream::connect(("127.0.0.1", old_port)).is_err(),
            "the old TCP listener is gone"
        );
        assert!(
            !sibling_foreign_dir_exists(c.parent.path()),
            "the data dir stays put"
        );

        stop_cluster_robustly(&bin, &lib, &c.data);
    }

    #[test]
    fn gated_stale_lock_recovers_and_preserves_data() {
        let Some((bin, lib)) = gated_pg_dirs() else {
            lucidos_gateway_base::diagnostic_log::test_notice(format_args!(
                "SKIP gated_stale_lock_recovers_and_preserves_data: no LUCIDOS_PG_BIN_DIR/LIB"
            ));
            return;
        };
        let c = gated_cluster();
        let socket = &c.socket_dir;

        ensure_embedded_cluster(&bin, &lib, c.parent.path(), socket).unwrap();
        create_database_embedded(&bin, &lib, socket, "lucidos_gated").unwrap();
        psql_query_embedded(
            &bin,
            &lib,
            socket,
            "lucidos_gated",
            "CREATE TABLE t(x int); INSERT INTO t VALUES (7)",
        )
        .unwrap();

        let pid = read_postmaster_pid(&c.data).expect("postmaster.pid");
        // SAFETY: SIGKILL to this test cluster's own recorded postmaster pid.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
        std::thread::sleep(Duration::from_millis(300));

        ensure_embedded_cluster(&bin, &lib, c.parent.path(), socket).unwrap();
        let got =
            psql_query_embedded(&bin, &lib, socket, "lucidos_gated", "SELECT x FROM t").unwrap();
        assert_eq!(got.trim(), "7", "data must survive a stale-lock recovery");
        assert!(
            !sibling_foreign_dir_exists(c.parent.path()),
            "same-version recovery must not move the data dir aside"
        );

        stop_cluster_robustly(&bin, &lib, &c.data);
    }

    #[test]
    fn gated_locks_naming_a_reused_pid_do_not_block_the_next_start() {
        let Some((bin, lib)) = gated_pg_dirs() else {
            lucidos_gateway_base::diagnostic_log::test_notice(format_args!("SKIP gated_locks_naming_a_reused_pid_do_not_block_the_next_start: no LUCIDOS_PG_BIN_DIR/LIB"));
            return;
        };
        let c = gated_cluster();
        ensure_embedded_cluster(&bin, &lib, c.parent.path(), &c.socket_dir).unwrap();
        let pid = read_postmaster_pid(&c.data).expect("postmaster.pid");
        // SAFETY: SIGKILL to this test cluster's own recorded postmaster pid.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
        std::thread::sleep(Duration::from_millis(300));

        let mut app = Command::new("sleep").arg("60").spawn().unwrap();
        let reused = app.id().to_string();
        for lock in [
            c.data.join("postmaster.pid"),
            embedded_socket_lock(&c.socket_dir),
        ] {
            let text = std::fs::read_to_string(&lock).unwrap();
            let rest: Vec<&str> = text.lines().skip(1).collect();
            std::fs::write(&lock, format!("{reused}\n{}\n", rest.join("\n"))).unwrap();
        }

        ensure_embedded_cluster(&bin, &lib, c.parent.path(), &c.socket_dir).unwrap();
        let got = psql_query_embedded(&bin, &lib, &c.socket_dir, PG_ADMIN_DATABASE, "SELECT 1");
        let _ = app.kill();
        let _ = app.wait();
        assert_eq!(got.unwrap(), "1");

        stop_cluster_robustly(&bin, &lib, &c.data);
    }

    /// Stub tools for a stopped cluster. `postgres --single` records the statement it
    /// reads, and fails while the file `refuse` exists beside it.
    fn stopped_cluster_pg_bin(dir: &Path) -> PathBuf {
        let bin = dir.join("stopped-bin");
        std::fs::create_dir(&bin).unwrap();
        for (tool, body) in [
            (
                "postgres",
                "if [ \"$1\" = --version ]; then echo 'postgres (PostgreSQL) 18.4'; exit 0; fi\n\
                 cat > \"$here/statement\"\n[ ! -e \"$here/refuse\" ]",
            ),
            ("pg_ctl", "case \"$*\" in *status) exit 3;; esac"),
            ("psql", "exit 0"),
        ] {
            let path = bin.join(tool);
            write_executable(
                &path,
                format!("#!/bin/sh\nhere=\"$(dirname \"$0\")\"\n{body}\n").as_bytes(),
            )
            .unwrap();
        }
        bin
    }

    fn save_empty_registry(app_data: &Path) {
        use lucidos_gateway_base::registry::{registry_path, Registry};
        Registry::default().save(&registry_path(app_data)).unwrap();
    }

    #[test]
    fn a_cold_start_replaces_the_password_and_repairs_an_interrupted_one() {
        let root = tempfile::tempdir().unwrap();
        let bin = stopped_cluster_pg_bin(root.path());
        save_empty_registry(root.path());
        let socket = tempfile::tempdir().unwrap();
        let data = embedded_data_dir(root.path());
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("PG_VERSION"), "18\n").unwrap();
        let caught = embedded_password(socket.path()).unwrap();

        std::fs::write(bin.join("refuse"), "").unwrap();
        ensure_embedded_cluster(&bin, &bin, root.path(), socket.path())
            .expect_err("the role step failed");
        std::fs::remove_file(bin.join("refuse")).unwrap();
        ensure_embedded_cluster(&bin, &bin, root.path(), socket.path()).unwrap();

        let now = embedded_password(socket.path()).unwrap();
        assert_ne!(now, caught);
        let statement = std::fs::read_to_string(bin.join("statement")).unwrap();
        assert_eq!(statement.trim(), alter_role_password_sql(&now).trim());
        assert_eq!(
            lucidos_pg_url::password_from_passfile(&socket.path().join(EMBEDDED_PASSFILE), PG_USER)
                .unwrap(),
            Some(now),
            "the passfile follows"
        );
    }

    #[test]
    fn a_possibly_running_engine_keeps_the_password() {
        let root = tempfile::tempdir().unwrap();
        let socket = tempfile::tempdir().unwrap();
        let password = embedded_password(socket.path()).unwrap();
        let workspace = root.path().join("workspaces/myws");
        std::fs::create_dir_all(workspace.join(".lucidos")).unwrap();
        save_empty_registry(root.path());

        let engine = lucidos_owner_lock::OwnerLock::acquire(
            &lucidos_owner_lock::engine::lock_path(&workspace),
        )
        .unwrap();
        replace_password_if_idle(root.path(), socket.path());
        assert_eq!(embedded_password(socket.path()).unwrap(), password);

        drop(engine);
        let registry = lucidos_gateway_base::registry::registry_path(root.path());
        std::fs::write(&registry, "not json").unwrap();
        replace_password_if_idle(root.path(), socket.path());
        assert_eq!(embedded_password(socket.path()).unwrap(), password);

        std::fs::remove_file(&registry).unwrap();
        replace_password_if_idle(root.path(), socket.path());
        assert_eq!(embedded_password(socket.path()).unwrap(), password);

        save_empty_registry(root.path());
        replace_password_if_idle(root.path(), socket.path());
        assert_ne!(embedded_password(socket.path()).unwrap(), password);
    }

    #[test]
    fn gated_a_cold_start_cancels_the_old_password_and_keeps_data_and_roles() {
        let Some((bin, lib)) = gated_pg_dirs() else {
            lucidos_gateway_base::diagnostic_log::test_notice(format_args!("SKIP gated_a_cold_start_cancels_the_old_password_and_keeps_data_and_roles: no LUCIDOS_PG_BIN_DIR/LIB"));
            return;
        };
        let c = gated_cluster();
        save_empty_registry(c.parent.path());
        let sign_in = |user: &str, password: &str| {
            let mut psql = Command::new(bin.join("psql"));
            with_pg_libpath(&mut psql, &lib);
            psql.env("PGPASSWORD", password)
                .stdin(std::process::Stdio::null())
                .arg("-h")
                .arg(&c.socket_dir)
                .args(["-p", &EMBEDDED_PORT.to_string(), "-U", user])
                .args(["-w", "-d", PG_ADMIN_DATABASE, "-tAXc", "SELECT 1"]);
            psql.output().unwrap().status.success()
        };
        let query =
            |sql: &str| psql_query_embedded(&bin, &lib, &c.socket_dir, PG_ADMIN_DATABASE, sql);

        ensure_embedded_cluster(&bin, &lib, c.parent.path(), &c.socket_dir).unwrap();
        let old = embedded_password(&c.socket_dir).unwrap();
        assert!(sign_in(PG_USER, &old));
        let group = lucidos_pg_url::AGENT_ROLE_GROUP;
        query("CREATE TABLE kept AS SELECT 7 AS x").unwrap();
        query(&format!("CREATE ROLE {group}")).unwrap();
        query(&format!(
            "CREATE ROLE helper LOGIN PASSWORD 'helper-pw' IN ROLE {group}"
        ))
        .unwrap();
        assert!(sign_in("helper", "helper-pw"));

        ensure_embedded_cluster(&bin, &lib, c.parent.path(), &c.socket_dir).unwrap();
        assert_eq!(
            embedded_password(&c.socket_dir).unwrap(),
            old,
            "a running cluster keeps its password"
        );

        stop_cluster_robustly(&bin, &lib, &c.data);
        ensure_embedded_cluster(&bin, &lib, c.parent.path(), &c.socket_dir).unwrap();

        assert!(!sign_in(PG_USER, &old), "the old password still signs in");
        assert!(sign_in(PG_USER, &embedded_password(&c.socket_dir).unwrap()));
        assert_eq!(query("SELECT x FROM kept").unwrap(), "7");
        assert!(sign_in("helper", "helper-pw"));

        stop_cluster_robustly(&bin, &lib, &c.data);
    }

    #[test]
    fn gated_foreign_version_is_refused_and_left_in_place() {
        let Some((bin, lib)) = gated_pg_dirs() else {
            lucidos_gateway_base::diagnostic_log::test_notice(format_args!("SKIP gated_foreign_version_is_refused_and_left_in_place: no LUCIDOS_PG_BIN_DIR/LIB"));
            return;
        };
        let c = gated_cluster();

        ensure_embedded_cluster(&bin, &lib, c.parent.path(), &c.socket_dir).unwrap();
        psql_query_embedded(
            &bin,
            &lib,
            &c.socket_dir,
            PG_ADMIN_DATABASE,
            "CREATE DATABASE kept",
        )
        .unwrap();
        stop_cluster_robustly(&bin, &lib, &c.data);
        let bundled = bundled_major(&bin, &lib).unwrap();
        std::fs::write(c.data.join("PG_VERSION"), format!("{}\n", bundled - 1)).unwrap();

        let err = ensure_embedded_cluster(&bin, &lib, c.parent.path(), &c.socket_dir).unwrap_err();
        assert_eq!(err.kind, ProvisionErrorKind::Terminal);
        assert!(
            !sibling_foreign_dir_exists(c.parent.path()),
            "nothing moved aside"
        );
        assert!(!pg_ctl_status(&bin, &lib, &c.data), "nothing started");

        std::fs::write(c.data.join("PG_VERSION"), format!("{bundled}\n")).unwrap();
        ensure_embedded_cluster(&bin, &lib, c.parent.path(), &c.socket_dir).unwrap();
        let kept = psql_query_embedded(
            &bin,
            &lib,
            &c.socket_dir,
            PG_ADMIN_DATABASE,
            "SELECT count(*) FROM pg_database WHERE datname = 'kept'",
        );
        stop_cluster_robustly(&bin, &lib, &c.data);
        assert_eq!(kept.unwrap(), "1", "the original cluster's data survived");
    }

    fn sibling_foreign_dir_exists(parent: &Path) -> bool {
        std::fs::read_dir(parent)
            .map(|rd| {
                rd.flatten()
                    .any(|e| e.file_name().to_string_lossy().contains(".foreign-"))
            })
            .unwrap_or(false)
    }
}
