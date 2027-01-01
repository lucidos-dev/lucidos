//! The migration marker: which database a workspace's data is in. The engine
//! writes it after migrating, the gateway after a restore or an import.

use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "database-migrated";

pub fn path(workspace: &Path) -> PathBuf {
    workspace.join(".lucidos").join(FILE_NAME)
}

/// `None` when there is no marker or it is empty. An unreadable marker is an
/// error, because it can still name a database.
pub fn read(workspace: &Path) -> Result<Option<String>> {
    let path = path(workspace);
    let text = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        text => text.map_err(|e| Error::new(e.kind(), format!("{}: {e}", path.display())))?,
    };
    let identity = text.trim();
    Ok((!identity.is_empty()).then(|| identity.to_string()))
}

pub fn write(workspace: &Path, identity: &str) -> Result<()> {
    let marker = path(workspace);
    if let Some(dir) = marker.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(marker, format!("{identity}\n"))
}

pub fn forget(workspace: &Path) -> Result<()> {
    match std::fs::remove_file(path(workspace)) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The full entry, `<cluster system_identifier>/<database>`.
pub fn entry(cluster: &str, database: &str) -> String {
    format!("{cluster}/{database}")
}

/// The cluster `identity` records for `database`. `None` for a bare name or
/// another database.
pub fn cluster_of<'a>(identity: &'a str, database: &str) -> Option<&'a str> {
    let (cluster, name) = identity.split_once('/')?;
    (name == database && !cluster.is_empty()).then_some(cluster)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_full_entry_for_this_database_names_a_cluster() {
        assert_eq!(cluster_of("7695/lucidos_dev", "lucidos_dev"), Some("7695"));
        for other in ["lucidos_dev", "/lucidos_dev", "7695/lucidos_other", "7695"] {
            assert_eq!(cluster_of(other, "lucidos_dev"), None, "{other}");
        }
    }
}
