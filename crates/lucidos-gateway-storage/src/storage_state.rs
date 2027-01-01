//! The gateway state that only workspace storage reads: Postgres, Trash,
//! cleanup review and workspace moves. The binary holds one inside its
//! gateway state and passes shared fields in per call.

use crate::engine_control::EngineControl;
use crate::postgres::PgBackend;
use lucidos_gateway_base::registry::Registry;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tokio::sync::Mutex as AsyncMutex;

pub struct StorageState {
    pub pg_backend: PgBackend,
    /// Shared-cluster provisioning is serialized across workspaces. Docker
    /// container creation and embedded `pg_ctl` startup are cluster-level, so
    /// concurrent per-workspace starts queue here, then create their own
    /// databases.
    pub pg_lock: AsyncMutex<()>,
    pub registry_path: PathBuf,
    pub workspaces_root: PathBuf,
    pub snapshot_home: PathBuf,
    /// `LUCIDOS_PRIVATE_DIR`, read once. When set, the engines keep their
    /// snapshots there rather than under `snapshot_home`.
    pub relocated_private: Option<PathBuf>,
    pub cleanup_review: Mutex<crate::cleanup::ReviewCache>,
    /// Why each workspace's last move attempt was skipped. A cache: every
    /// attempt rewrites it and a finished move clears it.
    pub relocation_skips: Mutex<HashMap<String, String>>,
    #[cfg(any(test, feature = "test-support"))]
    pub relocation_query: Mutex<Option<crate::workspace_native_resume::TestQuery>>,
}

impl StorageState {
    pub fn new(
        pg_backend: PgBackend,
        registry_path: PathBuf,
        workspaces_root: PathBuf,
        snapshot_home: PathBuf,
        relocated_private: Option<PathBuf>,
    ) -> Self {
        Self {
            pg_backend,
            pg_lock: AsyncMutex::new(()),
            registry_path,
            workspaces_root,
            snapshot_home,
            relocated_private,
            cleanup_review: Mutex::default(),
            relocation_skips: Mutex::default(),
            #[cfg(any(test, feature = "test-support"))]
            relocation_query: Mutex::new(None),
        }
    }
}

/// The shared gateway state a storage operation reads, passed in per call.
pub struct StorageContext<'a> {
    pub app_data: &'a Path,
    pub gateway_id: &'a str,
    pub registry: &'a Mutex<Registry>,
    pub engines: &'a dyn EngineControl,
}

/// A storage slice with its own registry and no engines, for tests.
#[cfg(test)]
pub struct StorageFixture {
    pub storage: StorageState,
    pub app_data: PathBuf,
    pub registry: Mutex<Registry>,
    pub engines: crate::engine_control::FakeEngineControl,
}

#[cfg(test)]
impl StorageFixture {
    pub fn new(root: &Path) -> Self {
        let app_data = root.join("state");
        let storage = StorageState::new(
            PgBackend::unreachable_for_tests(),
            app_data.join("workspaces.json"),
            lucidos_home::workspaces_dir_in(root),
            app_data.join("snapshot-home"),
            None,
        );
        *storage.relocation_query.lock().unwrap() =
            Some(std::sync::Arc::new(|_, _| Ok("[]".into())));
        Self {
            storage,
            app_data,
            registry: Mutex::default(),
            engines: Default::default(),
        }
    }

    pub fn context(&self) -> StorageContext<'_> {
        StorageContext {
            app_data: &self.app_data,
            gateway_id: "test-gateway",
            registry: &self.registry,
            engines: &self.engines,
        }
    }
}
