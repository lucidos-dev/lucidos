use std::io;
use std::path::{Path, PathBuf};

use lucidos_home::workspace_relocation::WorkspaceRelocation;
use sqlx::{PgPool, Postgres, Transaction};

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// Check the exact Claude Code binding, regardless of whether it came from an
/// ordinary resume lookup or an explicit token carried by a waiting card.
pub fn native_session_starts_fresh(
    workspace: &Path,
    thread: uuid::Uuid,
    session: &str,
) -> io::Result<bool> {
    Ok(WorkspaceRelocation::load(workspace)?
        .is_some_and(|record| record.starts_fresh(&thread.to_string(), session)))
}

pub struct AppliedRelocation {
    relocation: WorkspaceRelocation,
    historical_sequence: i64,
}

impl AppliedRelocation {
    pub fn from_applied(relocation: WorkspaceRelocation, historical_sequence: i64) -> Self {
        Self {
            relocation,
            historical_sequence,
        }
    }

    pub async fn load(pool: &PgPool, workspace: &Path) -> Result<Option<Self>, Failure> {
        let Some(relocation) = WorkspaceRelocation::load(workspace)? else {
            return Ok(None);
        };
        let historical_sequence = applied_sequence(pool, &relocation)
            .await?
            .ok_or("workspace relocation has not been applied to this database")?;
        Ok(Some(Self {
            relocation,
            historical_sequence,
        }))
    }

    /// INVARIANT: A path written after the move may deliberately refer to the reused old location.
    pub fn resolve(&self, sequence: i64, path: &Path) -> io::Result<Option<PathBuf>> {
        if sequence > self.historical_sequence {
            return Ok(None);
        }
        self.relocation.rebase(path)
    }

    pub fn resolve_text(&self, sequence: i64, path: &str) -> io::Result<Option<String>> {
        self.resolve(sequence, Path::new(path))?
            .map(|resolved| path_text(&resolved).map(str::to_owned))
            .transpose()
    }
}

pub async fn applied_sequence(
    pool: &PgPool,
    relocation: &WorkspaceRelocation,
) -> Result<Option<i64>, Failure> {
    let state: Option<(String, i64)> = sqlx::query_as(
        "SELECT source, historical_sequence FROM workspace_path_relocations WHERE target = $1",
    )
    .bind(path_text(relocation.target())?)
    .fetch_optional(pool)
    .await?;
    match state {
        Some((source, sequence)) if source == path_text(relocation.source())? => Ok(Some(sequence)),
        Some(_) => Err("database workspace relocation does not match the workspace record".into()),
        None => Ok(None),
    }
}

pub async fn rebase_path_column(
    tx: &mut Transaction<'_, Postgres>,
    relocation: &WorkspaceRelocation,
    select: &'static str,
    update: &'static str,
) -> sqlx::Result<()> {
    let paths: Vec<String> = sqlx::query_scalar(select).fetch_all(&mut **tx).await?;
    for path in paths {
        if let Some(new_path) = relocation.rebase(Path::new(&path))? {
            sqlx::query(update)
                .bind(path_text(&new_path)?)
                .bind(path)
                .execute(&mut **tx)
                .await?;
        }
    }
    Ok(())
}

pub fn path_text(path: &Path) -> io::Result<&str> {
    path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("workspace relocation path is not UTF-8: {}", path.display()),
        )
    })
}
