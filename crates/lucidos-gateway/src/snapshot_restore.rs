use super::*;
use lucidos_gateway_base::operation_lock::{BatchGuard, BatchKey, OperationGuard, OperationKey};
use serde::{Deserialize, Serialize};

const RESTORE_FAILURE: &str =
    "Snapshot restore needs attention. The workspace remains blocked to protect its data.";
const RESTORE_ROLLED_BACK: &str =
    "Snapshot restore failed. The workspace was rolled back to its recovery snapshot.";
const ROLLBACK_NOTICE_WINDOW: Duration = Duration::from_secs(5 * 60);
pub(super) const CLEANUP_INTERRUPTED: &str = "Delete interrupted. Finish or restore it in Trash.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Phase {
    Requested,
    Refused,
    RecoveryCapture,
    Staging,
    DbRestore,
    FileSwap,
    FilesRestored,
    Completed,
    FailedUnchanged,
    RollingBack,
    RolledBack,
    NeedsAttention,
}

impl Phase {
    fn offline_child_owns(self) -> bool {
        matches!(
            self,
            Self::RecoveryCapture
                | Self::Staging
                | Self::DbRestore
                | Self::FileSwap
                | Self::RollingBack
        )
    }

    fn active(self) -> bool {
        !matches!(
            self,
            Self::Refused | Self::Completed | Self::FailedUnchanged | Self::RolledBack
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Status {
    restore_id: String,
    workspace_id: String,
    pub(super) phase: Phase,
    updated_at: chrono::DateTime<chrono::Utc>,
}

fn valid_restore_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_digit() || matches!(b, b'a'..=b'f')
            }
        })
}

fn records(root: &Path, workspace: &str) -> Result<Vec<Status>, BoxError> {
    match std::fs::symlink_metadata(root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Ok(m) if m.is_dir() => {}
        _ => return Err("snapshot journal unavailable".into()),
    }
    let journal = root.join("journal");
    if !std::fs::symlink_metadata(&journal)?.is_dir() {
        return Err("snapshot journal unavailable".into());
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(journal)? {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let meta = std::fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
            return Err("snapshot journal unavailable".into());
        }
        let status: Status = serde_json::from_reader(std::fs::File::open(&path)?)?;
        if !valid_restore_id(&status.restore_id)
            || status.workspace_id != workspace
            || path.file_stem().and_then(|s| s.to_str()) != Some(status.restore_id.as_str())
        {
            return Err("snapshot journal identity mismatch".into());
        }
        out.push(status);
    }
    out.sort_by_key(|s| s.updated_at);
    if out.iter().filter(|s| s.phase.active()).count() > 1 {
        return Err("multiple active snapshot restores".into());
    }
    Ok(out)
}

impl GatewayState {
    pub(crate) async fn workspace_operation(&self, id: &str) -> OperationGuard {
        self.operation(OperationKey::workspace(id)).await
    }

    pub(crate) async fn operation(&self, key: OperationKey) -> OperationGuard {
        self.inner.operation_locks.lock(key).await
    }

    pub(crate) fn try_workspace_operation(&self, id: &str) -> Option<OperationGuard> {
        self.inner
            .operation_locks
            .try_lock(OperationKey::workspace(id))
    }

    pub(crate) async fn batch_operation(&self, key: BatchKey) -> BatchGuard {
        self.inner.operation_locks.lock_batch(key).await
    }

    pub(super) fn snapshot_root(&self, id: &str) -> Result<PathBuf, BoxError> {
        let database = postgres::database_name(id)?;
        if database.len() > lucidos_pg_url::PG_MAX_IDENTIFIER_BYTES {
            return Err("snapshot database identity invalid".into());
        }
        let snapshots = match &self.inner.storage.relocated_private {
            Some(private) => private.join(lucidos_home::private::SNAPSHOTS_DIR),
            None => lucidos_home::private::entry_in(
                &self.inner.storage.snapshot_home,
                lucidos_home::private::SNAPSHOTS_DIR,
            ),
        };
        Ok(snapshots.join(database))
    }

    pub(crate) fn trash_snapshots(&self, id: &str, trash: &Path) -> Result<(), BoxError> {
        let root = self.snapshot_root(id)?;
        if root.try_exists()? {
            lucidos_gateway_storage::trash::rename_exclusive(&root, &trash.join("snapshots"))?;
            std::fs::File::open(trash)?.sync_all()?;
            std::fs::File::open(root.parent().ok_or("snapshot root unavailable")?)?.sync_all()?;
        }
        Ok(())
    }

    pub(crate) fn snapshot_restore_status(&self, id: &str) -> Result<Option<Status>, ApiError> {
        self.snapshot_restore_status_for(id, None)
    }

    pub(crate) fn snapshot_restore_status_for(
        &self,
        id: &str,
        restore_id: Option<&str>,
    ) -> Result<Option<Status>, ApiError> {
        if restore_id.is_some_and(|value| !valid_restore_id(value)) {
            return Err(ApiError::bad_request("snapshot_restore_id_invalid"));
        }
        if !self.inner.registry.lock().unwrap().contains(id) {
            return Err(ApiError::not_found("workspace not found"));
        }
        let held = self.snapshot_restore_held(id);
        self.snapshot_records(id)
            .map(|mut records| {
                let newest = records.last().map(|s| s.restore_id.clone());
                let mut selected = if let Some(restore_id) = restore_id {
                    records.into_iter().find(|s| s.restore_id == restore_id)
                } else {
                    let active = records.iter().position(|s| s.phase.active());
                    active.map(|i| records.remove(i)).or_else(|| records.pop())
                };
                if let Some(status) = selected.as_mut() {
                    if status.phase.active()
                        && self.boot_failure(id) == Some(BootFailure::terminal(RESTORE_FAILURE))
                    {
                        status.phase = Phase::NeedsAttention;
                    }
                    // INVARIANT: Completed waits until the gateway releases the workspace after bring-up.
                    if held
                        && status.phase == Phase::Completed
                        && newest.as_deref() == Some(status.restore_id.as_str())
                    {
                        status.phase = Phase::FilesRestored;
                    }
                }
                selected
            })
            .map_err(|_| ApiError::conflict("snapshot_restore_needs_attention"))
    }

    fn snapshot_records(&self, id: &str) -> Result<Vec<Status>, BoxError> {
        records(&self.snapshot_root(id)?, id)
    }

    pub(super) fn snapshot_restore_held(&self, id: &str) -> bool {
        self.inner.snapshot_restores.lock().unwrap().contains(id)
    }

    pub(super) fn snapshot_restore_failure(&self, id: &str) -> Option<&'static str> {
        match self.snapshot_restore_status(id) {
            Ok(Some(status)) if status.phase == Phase::NeedsAttention => Some(RESTORE_FAILURE),
            Err(_) => Some(RESTORE_FAILURE),
            _ => None,
        }
    }

    pub(super) fn snapshot_rollback_notice(&self, id: &str) -> Option<String> {
        let status = self.snapshot_restore_status(id).ok().flatten()?;
        let age = (chrono::Utc::now() - status.updated_at).to_std().ok()?;
        (status.phase == Phase::RolledBack && age < ROLLBACK_NOTICE_WINDOW)
            .then(|| RESTORE_ROLLED_BACK.to_owned())
    }

    pub(super) fn snapshot_first_boot(&self, id: &str) -> Option<Status> {
        self.snapshot_records(id)
            .ok()?
            .into_iter()
            .find(|status| status.phase == Phase::FilesRestored)
    }

    /// Only supervision can bypass the public operation block for first boot.
    pub(super) fn retryable_snapshot_first_boot(&self, id: &str) -> Option<Status> {
        if self.snapshot_restore_held(id)
            || self.cleanup_failure(id).is_some()
            || self.boot_failure(id) == Some(BootFailure::terminal(RESTORE_FAILURE))
        {
            return None;
        }
        self.snapshot_first_boot(id)
    }

    /// Called with the stack locked. Never wait here for an operation that
    /// could already hold the operation lock and be waiting for this stack.
    pub(super) fn queue_failed_snapshot_first_boot(&self, id: &str) {
        let Some(_operation) = self.try_workspace_operation(id) else {
            return;
        };
        let Some(status) = self.retryable_snapshot_first_boot(id) else {
            return;
        };
        let Ok(mut starting) = self.inner.starting.try_lock() else {
            return;
        };
        if !starting.insert(id.to_owned()) {
            return;
        }
        self.inner
            .snapshot_restores
            .lock()
            .unwrap()
            .insert(id.to_owned());
        let state = self.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            state
                .execute_snapshot_restore(&id, &status.restore_id, true)
                .await;
        });
    }

    pub(super) fn cleanup_failure(&self, id: &str) -> Option<&'static str> {
        workspace_relocation::blocked(self.app_data(), id).or_else(|| self.trash_failure(id))
    }

    fn trash_failure(&self, id: &str) -> Option<&'static str> {
        match lucidos_gateway_storage::trash::blocks(&self.app_data().join("deleted"), id) {
            Ok(false) => None,
            Ok(true) => Some(CLEANUP_INTERRUPTED),
            Err(_) => Some("Workspace cleanup records could not be read. Recovery is required before opening the workspace to protect its data."),
        }
    }

    pub(crate) fn recovery_blocks_workspace(&self, id: &str) -> bool {
        self.trash_failure(id).is_some()
            || self
                .snapshot_records(id)
                .map(|records| records.iter().any(|s| s.phase.active()))
                .unwrap_or(true)
    }

    pub(crate) fn snapshot_restore_blocks(&self, id: &str) -> bool {
        if self.cleanup_failure(id).is_some() {
            return true;
        }
        if !self.inner.registry.lock().unwrap().contains(id) {
            return false;
        }
        self.snapshot_restore_held(id)
            || self
                .snapshot_records(id)
                .map(|r| r.iter().any(|s| s.phase.active()))
                .unwrap_or(true)
    }

    pub(crate) async fn begin_snapshot_restore(
        &self,
        id: &str,
        restore_id: &str,
    ) -> Result<(), ApiError> {
        let _operation = self.workspace_operation(id).await;
        if let Some(message) = workspace_relocation::blocked(self.app_data(), id) {
            return Err(ApiError::conflict(message));
        }
        if !valid_restore_id(restore_id) {
            return Err(ApiError::bad_request("invalid restore id"));
        }
        let status = self
            .snapshot_restore_status(id)?
            .ok_or_else(|| ApiError::not_found("restore not found"))?;
        if status.restore_id != restore_id || status.phase != Phase::Requested {
            return Err(ApiError::conflict("snapshot restore phase refused"));
        }
        {
            let mut starting = self.inner.starting.lock().await;
            if starting.contains(id) {
                return Err(ApiError::conflict("workspace is starting"));
            }
            let mut restoring = self.inner.snapshot_restores.lock().unwrap();
            if !restoring.insert(id.to_owned()) {
                return Err(ApiError::conflict("workspace is restoring"));
            }
            starting.insert(id.to_owned());
        }
        let state = self.clone();
        let id = id.to_owned();
        let restore_id = restore_id.to_owned();
        tokio::spawn(async move {
            state
                .execute_snapshot_restore(&id, &restore_id, false)
                .await;
        });
        Ok(())
    }

    async fn execute_snapshot_restore(&self, id: &str, restore_id: &str, recovering: bool) {
        let result = self.snapshot_offline(id, restore_id, recovering).await;
        if result.is_err() && !recovering {
            let _ = self.snapshot_offline(id, restore_id, true).await;
        }
        let status = self.snapshot_records(id).ok().and_then(|records| {
            records
                .into_iter()
                .find(|status| status.restore_id == restore_id)
        });
        let spawn = status.is_some_and(|s| match s.phase {
            Phase::FilesRestored => !recovering && result.is_ok(),
            Phase::Completed | Phase::RolledBack | Phase::FailedUnchanged | Phase::Refused => true,
            _ => false,
        });
        self.finish_snapshot_bring_up(id, spawn).await;
    }

    async fn finish_snapshot_bring_up(&self, id: &str, spawn: bool) {
        if spawn {
            let ws = self.inner.registry.lock().unwrap().get(id).cloned();
            if let Some(ws) = ws {
                self.bring_up_after_snapshot(ws).await;
            }
        } else {
            self.set_boot_failure(id, BootFailure::terminal(RESTORE_FAILURE));
        }
        self.inner.starting.lock().await.remove(id);
        self.inner.snapshot_restores.lock().unwrap().remove(id);
    }

    async fn snapshot_offline(
        &self,
        id: &str,
        restore_id: &str,
        recovering: bool,
    ) -> Result<(), BoxError> {
        self.stop_for_snapshot(id, None)
            .await
            .map_err(|_| "workspace stop failed")?;
        #[cfg(test)]
        {
            let probe = self.inner.snapshot_test.lock().unwrap().clone();
            if let Some(probe) = probe {
                assert!(recovering);
                probe.entered.notify_one();
                probe.release.notified().await;
                if probe.fail_recovery {
                    return Err("fixture recovery failed".into());
                }
                let path = self
                    .snapshot_root(id)?
                    .join("journal")
                    .join(format!("{restore_id}.json"));
                let mut journal: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path)?)?;
                journal["phase"] = "rolled-back".into();
                journal["updated_at"] = serde_json::json!(chrono::Utc::now());
                std::fs::write(path, serde_json::to_vec(&journal)?)?;
                return Ok(());
            }
        }
        let ws = self
            .inner
            .registry
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or("workspace not found")?;
        let dir = ws.resolve_dir(self.app_data());
        let deadline = Instant::now() + Duration::from_secs(60);
        let child_may_run = recovering
            && self
                .snapshot_restore_status_for(id, Some(restore_id))
                .ok()
                .flatten()
                .is_some_and(|status| status.phase.offline_child_owns());
        if !child_may_run {
            stack::reclaim_stale_engine(&dir);
            while stack::live_engine_pid(&dir).is_some() {
                if Instant::now() >= deadline {
                    return Err("workspace stop timed out".into());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        loop {
            if let Some(owner) = lucidos_owner_lock::OwnerLock::try_acquire(
                &lucidos_owner_lock::engine::lock_path(&dir),
            )? {
                drop(owner);
                break;
            }
            if !recovering && Instant::now() >= deadline {
                return Err("workspace stop timed out".into());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let provisioned = self
            .ensure_postgres(&ws)
            .await
            .map_err(|_| "snapshot database unavailable")?;
        let command = if recovering {
            "snapshot-recover"
        } else {
            "snapshot-restore"
        };
        let output = offline_command(
            &self.inner.engine_bin,
            command,
            &dir,
            &self.snapshot_root(id)?,
            restore_id,
            id,
            &provisioned.database_url,
            crate::stack::DatabaseProvenance::of(&provisioned),
        )
        .output()
        .await?;
        if !output.status.success() {
            lucidos_gateway_base::log_legacy!(
                "[Gateway] {} for '{}' exited with {}: {}",
                command,
                id,
                output.status,
                offline_output_tail(&output, &provisioned.database_url)
            );
            return Err("snapshot offline command failed".into());
        }
        Ok(())
    }

    pub(super) async fn recover_snapshot_restores(&self) -> HashSet<String> {
        let workspaces = self.inner.registry.lock().unwrap().workspaces.clone();
        let mut claimed = HashSet::new();
        for ws in workspaces {
            let id = ws.id;
            if self.cleanup_failure(&id).is_some() {
                continue;
            }
            match self.snapshot_records(&id) {
                Ok(records) => {
                    if let Some(status) = records
                        .into_iter()
                        .find(|s| s.phase.active() && s.phase != Phase::NeedsAttention)
                    {
                        self.inner.starting.lock().await.insert(id.clone());
                        self.inner
                            .snapshot_restores
                            .lock()
                            .unwrap()
                            .insert(id.clone());
                        if status.phase == Phase::FilesRestored {
                            self.inner.handed_over.lock().unwrap().remove(&id);
                            self.inner.restart_spans.lock().unwrap().remove(&id);
                        }
                        claimed.insert(id.clone());
                        let state = self.clone();
                        tokio::spawn(async move {
                            if status.phase == Phase::FilesRestored {
                                state.finish_snapshot_bring_up(&id, true).await;
                            } else {
                                state
                                    .execute_snapshot_restore(&id, &status.restore_id, true)
                                    .await;
                            }
                        });
                    }
                }
                Err(_) => lucidos_gateway_base::log_legacy!(
                    "[Gateway] snapshot journal for '{}' needs attention; engine blocked",
                    id
                ),
            }
        }
        claimed
    }
}

/// The engine child that restores or recovers a stopped workspace's snapshot.
///
/// INVARIANT: Its Postgres tools reach the database at `database_url`, so it
/// gets that database's provenance, never the one this gateway inherited.
#[allow(clippy::too_many_arguments)]
fn offline_command(
    engine_bin: &Path,
    command: &str,
    dir: &Path,
    snapshot_root: &Path,
    restore_id: &str,
    id: &str,
    database_url: &str,
    provenance: crate::stack::DatabaseProvenance,
) -> tokio::process::Command {
    let mut child = tokio::process::Command::new(engine_bin);
    provenance.hand_to(child.as_std_mut());
    child
        .arg(command)
        .arg("--workspace-dir")
        .arg(dir)
        .arg("--snapshot-root")
        .arg(snapshot_root)
        .arg("--restore-id")
        .arg(restore_id)
        .env("DATABASE_URL", database_url)
        .env("LUCIDOS_WORKSPACE_ID", id)
        .env("LUCIDOS_WORKSPACE", dir)
        .stdin(std::process::Stdio::null());
    child
}

const OFFLINE_OUTPUT_TAIL_BYTES: usize = 4000;

/// The end of a failed offline child's output, with its database URL masked.
fn offline_output_tail(output: &std::process::Output, database_url: &str) -> String {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .replace(database_url, "<database-url>");
    let start = text.ceil_char_boundary(text.len().saturating_sub(OFFLINE_OUTPUT_TAIL_BYTES));
    text[start..].trim().to_owned()
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct OrderingProbe {
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
    pub spawned: tokio::sync::Notify,
    pub fail_recovery: bool,
    pub spawn_phase: Option<Phase>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_ids_without_accepting_paths_or_unknown_phases() {
        assert!(valid_restore_id("12345678-1234-1234-1234-123456789abc"));
        for id in ["../journal", "", "12345678-1234-1234-1234-123456789abZ"] {
            assert!(!valid_restore_id(id));
        }
        assert!(serde_json::from_str::<Phase>("\"future-phase\"").is_err());
    }

    #[test]
    fn a_failed_offline_child_reports_its_output_tail_without_the_database_url() {
        use std::os::unix::process::ExitStatusExt;
        let url = "postgres://lucidos:secret@127.0.0.1:5432/lucidos_example";
        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: format!(
                "{}[Snapshot] restore failed: cannot reach {url}\n",
                "é".repeat(3000)
            )
            .into_bytes(),
            stderr: b"Error: snapshot_restore_failed\n".to_vec(),
        };
        let tail = offline_output_tail(&output, url);
        assert!(tail.len() <= OFFLINE_OUTPUT_TAIL_BYTES, "{}", tail.len());
        assert!(tail.ends_with("Error: snapshot_restore_failed"), "{tail}");
        assert!(
            tail.contains("restore failed: cannot reach <database-url>"),
            "{tail}"
        );
        assert!(!tail.contains("secret"), "{tail}");
    }

    #[test]
    fn the_offline_child_gets_its_own_database_provenance_never_an_inherited_one() {
        use lucidos_home::database_container::CONTAINER_ENV;
        let envs = |container| {
            let provenance = crate::stack::DatabaseProvenance {
                managed: true,
                container,
            };
            let command = offline_command(
                Path::new("/engine"),
                "snapshot-restore",
                Path::new("/ws"),
                Path::new("/snapshots"),
                "restore-id",
                "ws-id",
                "postgres://local/ws",
                provenance,
            );
            command
                .as_std()
                .get_envs()
                .map(|(k, v)| (k.to_owned(), v.map(|v| v.to_owned())))
                .collect::<HashMap<_, _>>()
        };
        let container = std::ffi::OsString::from(CONTAINER_ENV);
        assert_eq!(envs(Some("pg"))[&container], Some("pg".into()));
        assert_eq!(envs(None)[&container], None);
        assert_eq!(
            envs(None)[&std::ffi::OsString::from("LUCIDOS_MANAGED_DATABASE")],
            Some("1".into())
        );
    }

    #[test]
    fn only_offline_phases_skip_engine_reclaim() {
        for phase in [
            Phase::RecoveryCapture,
            Phase::Staging,
            Phase::DbRestore,
            Phase::FileSwap,
            Phase::RollingBack,
        ] {
            assert!(phase.offline_child_owns(), "{phase:?}");
        }
        for phase in [
            Phase::Requested,
            Phase::FilesRestored,
            Phase::NeedsAttention,
            Phase::Completed,
        ] {
            assert!(!phase.offline_child_owns(), "{phase:?}");
        }
    }
    #[test]
    fn missing_store_is_empty_but_redirected_or_corrupt_journal_is_not() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("snapshots");
        assert!(records(&root, "demo").unwrap().is_empty());
        std::fs::create_dir(&root).unwrap();
        assert!(records(&root, "demo").is_err());
        std::fs::create_dir(root.join("journal")).unwrap();
        let id = "12345678-1234-1234-1234-123456789abc";
        let path = root.join("journal").join(format!("{id}.json"));
        let record = serde_json::json!({"restore_id":id,"workspace_id":"demo","phase":"file-swap","updated_at":"2026-01-01T00:00:00Z", "reason":"private-sentinel"});
        std::fs::write(&path, record.to_string()).unwrap();
        let status = records(&root, "demo").unwrap().remove(0);
        assert!(status.phase.active());
        assert!(!serde_json::to_string(&status)
            .unwrap()
            .contains("private-sentinel"));
        assert!(records(&root, "other").is_err());
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(temp.path().join("absent"), &path).unwrap();
        assert!(records(&root, "demo").is_err());
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use axum::response::IntoResponse;
    use futures::FutureExt;

    fn fixture() -> (tempfile::TempDir, GatewayState, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
        let ws = Workspace::gateway_provisioned("snapshot-demo".into(), "Demo".into(), 5555);
        state.inner.registry.lock().unwrap().add(ws).unwrap();
        let root = state.snapshot_root("snapshot-demo").unwrap();
        std::fs::create_dir_all(root.join("journal")).unwrap();
        (temp, state, root)
    }

    fn write(root: &Path, phase: &str) -> String {
        let id = "12345678-1234-1234-1234-123456789abc";
        std::fs::write(
            root.join("journal").join(format!("{id}.json")),
            serde_json::json!({"restore_id":id,"workspace_id":"snapshot-demo", "phase":phase,
                "updated_at":"2026-01-01T00:00:00Z"})
            .to_string(),
        )
        .unwrap();
        id.to_owned()
    }

    async fn install_dead_stack(state: &GatewayState) -> Arc<AsyncMutex<StackRuntime>> {
        let ws = state
            .inner
            .registry
            .lock()
            .unwrap()
            .get("snapshot-demo")
            .unwrap()
            .clone();
        let stack = Arc::new(AsyncMutex::new(StackRuntime {
            resolved_dir: ws.resolve_dir(state.app_data()),
            ws,
            pg: PgHandle::External,
            engine: None,
            keeper: EngineKeeper::Gateway,
            health: Health::Booting,
            restart_attempts: RESTART_CAP - 1,
            health_misses: DEAD_MISS_THRESHOLD,
            last_spawn: None,
            last_error: None,
            last_unread: None,
            last_successful_backup: None,
            row_subscription: Default::default(),
        }));
        state
            .inner
            .stacks
            .lock()
            .await
            .insert("snapshot-demo".into(), stack.clone());
        stack
    }

    #[tokio::test]
    async fn supervisor_retries_then_rolls_back_first_boot() {
        let (_temp, state, root) = fixture();
        let id = "snapshot-demo";
        write(&root, "files-restored");
        let probe = Arc::new(OrderingProbe::default());
        *state.inner.snapshot_test.lock().unwrap() = Some(probe.clone());
        let stack = install_dead_stack(&state).await;

        state.supervise_once().await;
        {
            let mut s = stack.lock().await;
            assert_eq!(s.restart_attempts, RESTART_CAP);
            assert_eq!(s.health, Health::Booting);
            s.last_spawn = None;
            s.health_misses = DEAD_MISS_THRESHOLD;
        }

        // A competing operation must leave supervision able to try again.
        let operation = state.workspace_operation(id).await;
        state.supervise_once().await;
        assert_eq!(stack.lock().await.health, Health::Booting);
        drop(operation);

        state.supervise_once().await;
        tokio::time::timeout(Duration::from_secs(5), probe.entered.notified())
            .await
            .unwrap();
        assert!(state.snapshot_restore_blocks(id));
        assert!(state.inner.stacks.lock().await.is_empty());
        assert!(state.inner.starting.lock().await.contains(id));
        probe.release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), probe.spawned.notified())
            .await
            .unwrap();
        assert_eq!(
            state.snapshot_restore_status(id).unwrap().unwrap().phase,
            Phase::RolledBack
        );
        assert!(!state.snapshot_restore_blocks(id));
        assert!(state.boot_failure(id).is_none());
        stack.lock().await.health = Health::Healthy;
        stack.lock().await.last_error = None;
        state
            .inner
            .stacks
            .lock()
            .await
            .insert(id.into(), stack.clone());
        let rows = state.list_status().await;
        assert_eq!(rows[0].health, Health::Healthy);
        assert!(rows[0]
            .last_error
            .as_deref()
            .unwrap()
            .contains("rolled back"));
        stack.lock().await.last_error = Some("engine failure".into());
        assert_eq!(
            state.list_status().await[0].last_error.as_deref(),
            Some("engine failure")
        );
    }

    #[test]
    fn historical_rollback_does_not_replace_workspace_status() {
        let (_temp, state, root) = fixture();
        write(&root, "rolled-back");
        assert!(state.snapshot_rollback_notice("snapshot-demo").is_none());
    }

    #[tokio::test]
    async fn failed_first_boot_rollback_needs_attention_without_another_spawn() {
        let (_temp, state, root) = fixture();
        let id = "snapshot-demo";
        write(&root, "files-restored");
        let probe = Arc::new(OrderingProbe {
            fail_recovery: true,
            ..Default::default()
        });
        *state.inner.snapshot_test.lock().unwrap() = Some(probe.clone());
        let stack = install_dead_stack(&state).await;
        state.set_boot_failure(id, BootFailure::terminal("first boot failed"));

        state
            .inner
            .snapshot_restores
            .lock()
            .unwrap()
            .insert(id.into());
        state.supervise_once().await;
        assert_eq!(stack.lock().await.health, Health::Booting);
        state.inner.snapshot_restores.lock().unwrap().remove(id);

        state.supervise_once().await;
        tokio::time::timeout(Duration::from_secs(5), probe.entered.notified())
            .await
            .unwrap();
        probe.release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), async {
            while state.inner.snapshot_restores.lock().unwrap().contains(id) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            state.snapshot_restore_status(id).unwrap().unwrap().phase,
            Phase::NeedsAttention
        );
        assert!(state.snapshot_restore_blocks(id));
        assert!(probe.spawned.notified().now_or_never().is_none());
    }

    #[test]
    fn a_relocated_private_dir_holds_the_snapshots() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = GatewayState::for_tests_with_static_dir(Some(temp.path().to_owned()));
        let private = temp.path().join("moved-private");
        state.storage_mut().relocated_private = Some(private.clone());
        let root = state.snapshot_root("snapshot-demo").unwrap();
        assert!(root.starts_with(private.join(lucidos_home::private::SNAPSHOTS_DIR)));
    }

    #[tokio::test]
    async fn offline_failure_is_observable_without_rewriting_the_authoritative_journal() {
        let (_temp, state, root) = fixture();
        let restore_id = write(&root, "requested");
        let journal = root.join("journal").join(format!("{restore_id}.json"));
        let before = std::fs::read(&journal).unwrap();
        let workspace = state
            .inner
            .registry
            .lock()
            .unwrap()
            .get("snapshot-demo")
            .unwrap()
            .resolve_dir(state.app_data());
        std::fs::create_dir_all(workspace.parent().unwrap()).unwrap();
        std::fs::write(&workspace, b"not a directory").unwrap();
        state
            .execute_snapshot_restore("snapshot-demo", &restore_id, false)
            .await;
        assert_eq!(
            state
                .snapshot_restore_status_for("snapshot-demo", Some(&restore_id))
                .unwrap()
                .unwrap()
                .phase,
            Phase::NeedsAttention
        );
        assert_eq!(std::fs::read(&journal).unwrap(), before);
        assert!(state.snapshot_restore_blocks("snapshot-demo"));
        assert!(state.start_workspace("snapshot-demo").is_err());
        let status = state.list_status().await;
        assert_eq!(status[0].health, Health::Restoring);
        assert!(status[0]
            .last_error
            .as_ref()
            .unwrap()
            .contains("needs attention"));
        let older = "12345678-1234-1234-1234-123456789abd";
        std::fs::write(
            root.join("journal").join(format!("{older}.json")),
            serde_json::json!({"restore_id":older,"workspace_id":"snapshot-demo", "phase":"completed",
                "updated_at":"2025-01-01T00:00:00Z"}).to_string(),
        ).unwrap();
        assert_eq!(
            state
                .snapshot_restore_status_for("snapshot-demo", Some(older))
                .unwrap()
                .unwrap()
                .phase,
            Phase::Completed
        );
        let response = serve_workspace(
            &state,
            "snapshot-demo",
            "/snapshot-demo/",
            axum::http::Request::builder()
                .uri("/snapshot-demo/api/v1/health")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(
            response.status(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(error["reason"], "snapshot_restore_needs_attention");
    }

    #[tokio::test]
    async fn journal_blocks_proxy_start_restart_stop_and_delete_without_mutation() {
        let (_temp, state, root) = fixture();
        for phase in [
            "requested",
            "db-restore",
            "file-swap",
            "files-restored",
            "rolling-back",
            "needs-attention",
        ] {
            write(&root, phase);
            assert!(state.snapshot_restore_blocks("snapshot-demo"));
            assert!(state.start_workspace("snapshot-demo").is_err());
            assert!(state
                .restart_workspace("snapshot-demo", None)
                .await
                .is_err());
            assert!(state.stop_workspace("snapshot-demo", None).await.is_err());
            {
                let mut registry = state.inner.registry.lock().unwrap();
                let workspace = registry
                    .workspaces
                    .iter_mut()
                    .find(|ws| ws.id == "snapshot-demo")
                    .unwrap();
                workspace.cleanup.origin = lucidos_gateway_base::registry::WorkspaceOrigin::Eval;
                workspace.cleanup.ephemeral = true;
                workspace.cleanup.owner_token_digest =
                    Some(lucidos_gateway_base::auth::digest("test-owner"));
            }
            let response = state
                .delete_workspace_authorized("snapshot-demo", Some("Demo"), Some("test-owner"))
                .await
                .unwrap_err()
                .into_response();
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()["error"],
                "workspace_restoring"
            );
            state.lazy_start("snapshot-demo").await;
            assert!(state.inner.stacks.lock().await.is_empty());
            let status = state.list_status().await;
            assert_eq!(status[0].health, Health::Restoring);
            let response = serve_workspace(
                &state,
                "snapshot-demo",
                "/snapshot-demo/",
                axum::http::Request::builder()
                    .uri("/snapshot-demo/api/v1/health")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(
                response.status(),
                axum::http::StatusCode::SERVICE_UNAVAILABLE
            );
            assert!(state
                .inner
                .registry
                .lock()
                .unwrap()
                .contains("snapshot-demo"));
        }
        write(&root, "rolled-back");
        assert!(!state.snapshot_restore_blocks("snapshot-demo"));
    }

    #[tokio::test]
    async fn startup_resumes_first_boot_and_consumes_reload_respawn() {
        let (_temp, state, root) = fixture();
        let id = "snapshot-demo";
        write(&root, "files-restored");
        let probe = Arc::new(OrderingProbe {
            spawn_phase: Some(Phase::FilesRestored),
            ..Default::default()
        });
        *state.inner.snapshot_test.lock().unwrap() = Some(probe.clone());
        state.inner.handed_over.lock().unwrap().insert(id.into());

        state
            .boot_registered_workspaces(
                &[(id.into(), Handover::Respawn)],
                BTreeMap::from([(id.into(), stack::EngineDrain::default())]),
            )
            .await;

        tokio::select! {
            _ = probe.entered.notified() => panic!("startup ran offline recovery after files-restored"),
            result = tokio::time::timeout(Duration::from_secs(5), probe.spawned.notified()) => {
                result.unwrap();
            }
        }
        assert!(!state.inner.handed_over.lock().unwrap().contains(id));
        assert!(state.stop_record(id).is_none());
    }

    #[tokio::test]
    async fn startup_snapshot_rollback_finishes_before_engine_spawn() {
        let (_temp, state, root) = fixture();
        let id = "snapshot-demo";
        write(&root, "file-swap");
        let probe = Arc::new(OrderingProbe::default());
        *state.inner.snapshot_test.lock().unwrap() = Some(probe.clone());
        state.inner.handed_over.lock().unwrap().insert(id.into());
        state
            .boot_registered_workspaces(&[(id.into(), Handover::Restart)], BTreeMap::new())
            .await;
        tokio::time::timeout(Duration::from_secs(5), probe.entered.notified())
            .await
            .unwrap();
        assert!(state.stop_record(id).is_some());
        assert!(state.inner.stacks.lock().await.is_empty());
        assert!(state.inner.starting.lock().await.contains("snapshot-demo"));
        assert_eq!(
            state
                .snapshot_restore_status("snapshot-demo")
                .unwrap()
                .unwrap()
                .phase,
            Phase::FileSwap
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(10), probe.spawned.notified())
                .await
                .is_err()
        );
        probe.release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), probe.spawned.notified())
            .await
            .unwrap();
        assert_eq!(
            state
                .snapshot_restore_status("snapshot-demo")
                .unwrap()
                .unwrap()
                .phase,
            Phase::RolledBack
        );
    }

    #[test]
    fn a_restore_completes_only_once_the_gateway_serves_the_workspace_again() {
        let (_temp, state, root) = fixture();
        let id = write(&root, "completed");
        let phase = |restore_id: Option<&str>| {
            state
                .snapshot_restore_status_for("snapshot-demo", restore_id)
                .unwrap()
                .unwrap()
                .phase
        };
        state
            .inner
            .snapshot_restores
            .lock()
            .unwrap()
            .insert("snapshot-demo".into());
        assert_eq!(phase(None), Phase::FilesRestored);
        assert_eq!(phase(Some(&id)), Phase::FilesRestored);
        assert!(state.snapshot_restore_blocks("snapshot-demo"));
        state
            .inner
            .snapshot_restores
            .lock()
            .unwrap()
            .remove("snapshot-demo");
        assert_eq!(phase(None), Phase::Completed);
        assert_eq!(phase(Some(&id)), Phase::Completed);
    }

    #[test]
    fn a_held_workspace_keeps_an_older_restore_completed() {
        let (_temp, state, root) = fixture();
        let older = write(&root, "completed");
        let newer = "22345678-1234-1234-1234-123456789abc";
        std::fs::write(
            root.join("journal").join(format!("{newer}.json")),
            serde_json::json!({"restore_id":newer,"workspace_id":"snapshot-demo",
                "phase":"requested","updated_at":"2026-01-02T00:00:00Z"})
            .to_string(),
        )
        .unwrap();
        state
            .inner
            .snapshot_restores
            .lock()
            .unwrap()
            .insert("snapshot-demo".into());
        let status = state
            .snapshot_restore_status_for("snapshot-demo", Some(&older))
            .unwrap()
            .unwrap();
        assert_eq!(status.phase, Phase::Completed);
    }

    #[test]
    fn trash_snapshot_retry_never_replaces_an_occupied_archive() {
        let (_temp, state, root) = fixture();
        write(&root, "completed");
        let trash = tempfile::tempdir_in(state.app_data()).unwrap();
        std::fs::create_dir(trash.path().join("snapshots")).unwrap();
        assert!(state
            .trash_snapshots("snapshot-demo", trash.path())
            .is_err());
        assert!(root.exists());
        assert_eq!(
            std::fs::read_dir(trash.path().join("snapshots"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn trash_keeps_snapshots_and_journals_out_of_a_reused_slug() {
        let (_temp, state, root) = fixture();
        write(&root, "completed");
        std::fs::write(root.join("archive-sentinel"), "retained").unwrap();
        let trash = tempfile::tempdir_in(state.app_data()).unwrap();
        state
            .trash_snapshots("snapshot-demo", trash.path())
            .unwrap();
        assert!(!root.exists());
        let retained = trash.path().join("snapshots");
        assert_eq!(
            std::fs::read_to_string(retained.join("archive-sentinel")).unwrap(),
            "retained"
        );
        assert_eq!(records(&retained, "snapshot-demo").unwrap().len(), 1);
        assert!(!state.snapshot_restore_blocks("snapshot-demo"));
    }

    #[test]
    fn exact_status_retains_older_terminal_journals_and_refuses_invalid_identity() {
        let (_temp, state, root) = fixture();
        let older = write(&root, "completed");
        let newer = "22345678-1234-1234-1234-123456789abc";
        std::fs::write(
            root.join("journal").join(format!("{newer}.json")),
            serde_json::json!({"restore_id":newer,"workspace_id":"snapshot-demo",
                "phase":"requested","updated_at":"2026-01-02T00:00:00Z"})
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            state
                .snapshot_restore_status("snapshot-demo")
                .unwrap()
                .unwrap()
                .restore_id,
            newer
        );
        let status = state
            .snapshot_restore_status_for("snapshot-demo", Some(&older))
            .unwrap()
            .unwrap();
        assert_eq!(status.restore_id, older);
        assert_eq!(status.phase, Phase::Completed);
        assert!(state
            .snapshot_restore_status_for(
                "snapshot-demo",
                Some("32345678-1234-1234-1234-123456789abc")
            )
            .unwrap()
            .is_none());
        assert!(state
            .snapshot_restore_status_for("snapshot-demo", Some("../escape"))
            .is_err());
        assert!(state
            .snapshot_restore_status_for("other", Some(&older))
            .is_err());
        std::fs::write(root.join("journal").join(format!("{newer}.json")), "{}").unwrap();
        assert!(state
            .snapshot_restore_status_for("snapshot-demo", Some(&older))
            .is_err());
    }

    #[tokio::test]
    async fn control_status_selects_exact_journal_without_starting_engine() {
        use tower::ServiceExt as _;
        let (_temp, state, root) = fixture();
        let older = write(&root, "completed");
        let newer = "22345678-1234-1234-1234-123456789abc";
        std::fs::write(
            root.join("journal").join(format!("{newer}.json")),
            serde_json::json!({"restore_id":newer,"workspace_id":"snapshot-demo",
                "phase":"requested","updated_at":"2026-01-02T00:00:00Z"})
            .to_string(),
        )
        .unwrap();
        for (query, credential, expected) in [
            (
                format!("?restore_id={older}"),
                true,
                axum::http::StatusCode::OK,
            ),
            (
                format!("?restore_id={older}"),
                false,
                axum::http::StatusCode::UNAUTHORIZED,
            ),
            (
                "?restore_id=invalid".into(),
                true,
                axum::http::StatusCode::BAD_REQUEST,
            ),
            (String::new(), true, axum::http::StatusCode::OK),
        ] {
            let mut request = axum::http::Request::builder().uri(format!(
                "/~/api/v1/control/workspaces/snapshot-demo/snapshot-restore-status{query}"
            ));
            if credential {
                request = request.header(
                    lucidos_gateway_base::auth::HEADER_LOCAL_TOKEN,
                    state.local_token(),
                );
            }
            let response = crate::server::gateway_router(state.clone())
                .oneshot(request.body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            if expected == axum::http::StatusCode::OK {
                let bytes = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(
                    body["restore"]["restore_id"],
                    if query.is_empty() { newer } else { &older }
                );
                assert!(body["restore"].get("actor").is_none());
            }
        }
        assert!(state.inner.stacks.lock().await.is_empty());
        assert!(state.inner.starting.lock().await.is_empty());
    }

    #[tokio::test]
    async fn missing_and_terminal_journals_cannot_launch_an_offline_command() {
        let (_temp, state, root) = fixture();
        let id = write(&root, "completed");
        assert!(state
            .begin_snapshot_restore("snapshot-demo", &id)
            .await
            .is_err());
        assert!(state
            .begin_snapshot_restore("snapshot-demo", "../escape")
            .await
            .is_err());
        assert!(state.begin_snapshot_restore("unknown", &id).await.is_err());
        assert!(state.inner.snapshot_restores.lock().unwrap().is_empty());
        assert!(state.inner.starting.lock().await.is_empty());
        let error = state
            .snapshot_restore_status("unknown")
            .unwrap_err()
            .into_response();
        assert_eq!(error.status(), axum::http::StatusCode::NOT_FOUND);
    }
}
