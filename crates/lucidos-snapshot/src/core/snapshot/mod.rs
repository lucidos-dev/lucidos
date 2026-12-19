pub mod boot_guard;
pub mod boundary;
pub mod capacity;
pub mod check;
mod database_capacity;
pub mod events;
pub mod file_swap;
pub mod first_boot;
pub use lucidos_events::core::snapshot::handle;
pub mod identity;
pub mod jobs;
pub mod journal;
pub mod manifest;
pub mod offline;
pub mod registry_binding;
pub mod restore_database;
pub mod restore_files;
pub mod service;
pub mod source_authority;
pub mod store;
pub mod worktree_exemptions;

pub use lucidos_events::core::snapshot::{
    ArchiveJobGuard, ArchiveJobKind, ArchiveJobSlot, BoxError, Busy,
};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_slot_is_shared_and_released_on_unwind() {
        let slot = ArchiveJobSlot::default();
        let clone = slot.clone();
        let result = std::panic::catch_unwind(|| {
            let _guard = slot.try_acquire(ArchiveJobKind::SnapshotCapture).unwrap();
            assert!(clone.try_acquire(ArchiveJobKind::Backup).is_none());
            assert!(!slot.is_running(ArchiveJobKind::Backup));
            assert!(slot.is_running(ArchiveJobKind::SnapshotCapture));
            panic!("synthetic capture failure");
        });
        assert!(result.is_err());
        assert!(!clone.is_busy());
        let guard = clone.try_acquire(ArchiveJobKind::Backup).unwrap();
        assert!(slot.is_running(ArchiveJobKind::Backup));
        assert!(slot.try_acquire(ArchiveJobKind::SnapshotCheck).is_none());
        assert!(slot.try_acquire(ArchiveJobKind::SnapshotRestore).is_none());
        drop(guard);
        assert!(!slot.is_busy());
    }

    #[tokio::test]
    async fn a_backup_waits_out_a_snapshot_job_but_not_another_backup() {
        let slot = ArchiveJobSlot::default();
        let limit = std::time::Duration::from_secs(5);
        let check = slot.try_acquire(ArchiveJobKind::SnapshotCheck).unwrap();
        let waiting = tokio::spawn({
            let slot = slot.clone();
            async move { slot.acquire_for_backup(limit).await.map(drop) }
        });
        tokio::task::yield_now().await;
        drop(check);
        assert_eq!(waiting.await.unwrap(), Ok(()));

        let backup = slot.try_acquire(ArchiveJobKind::Backup).unwrap();
        assert_eq!(
            slot.acquire_for_backup(limit).await.err(),
            Some(Busy::Backup)
        );
        drop(backup);

        let _capture = slot.try_acquire(ArchiveJobKind::SnapshotCapture).unwrap();
        let short = std::time::Duration::from_millis(50);
        assert_eq!(
            slot.acquire_for_backup(short).await.err(),
            Some(Busy::Snapshot)
        );
    }
}
