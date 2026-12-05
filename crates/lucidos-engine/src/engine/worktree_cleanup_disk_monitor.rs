use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use super::*;

const DISK_MONITOR_INTERVAL: Duration = Duration::from_secs(60);

/// INVARIANT: Minimum spacing between critical disk notifications for the same
/// volume, even if free space recovers above soft and drops again.
pub(super) const ALERT_COOLDOWN: Duration = Duration::from_secs(12 * 60 * 60);

/// INVARIANT: Longest wait for the notification to be recorded. On a stalled database the
/// emit gives up, and the next tick retries with a fresh reading. A stale
/// number delivered late is the failure this bound prevents.
const ALERT_EMIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Extra lease buffer beyond `emit_timeout` so a process killed mid-emit
/// never leaves a volume disarmed permanently.
const CLAIM_LEASE_BUFFER_SECS: u64 = 30;

pub const LARGE_FOOTPRINT_BYTES: u64 = 5 * 1024 * 1024 * 1024;

pub(super) type UnixClock = Arc<dyn Fn() -> u64 + Send + Sync>;

fn system_unix_clock() -> UnixClock {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    })
}

pub(super) fn disk_low_body(
    free_bytes: u64,
    lucidos_bytes: u64,
    large_footprint_bytes: u64,
) -> String {
    let free_gb = free_bytes as f64 / BYTES_PER_GB;
    let lucidos_gb = lucidos_bytes as f64 / BYTES_PER_GB;
    let volume = format!("Only {free_gb:.1} GB free on the volume hosting your Lucidos workspace.");
    let page = SettingsPage::DISK_USAGE.link();
    if lucidos_bytes >= large_footprint_bytes {
        format!(
            "{volume} Lucidos worktrees use {lucidos_gb:.1} GB: clean idle ones from \
             {page} to reclaim space. New coding-agent sessions may fail \
             to spawn until disk is freed."
        )
    } else {
        format!(
            "{volume} This workspace uses just {lucidos_gb:.1} GB in worktrees, so most of the \
             pressure is from other workspaces or apps on your machine. {page} has the breakdown. \
             Lucidos and other apps may fail until you free space."
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AlertState {
    Armed,
    PendingConfirmation,
    Sent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct VolumeAlertEntry {
    armed: bool,
    #[serde(default)]
    last_alerted_at: Option<u64>,
    #[serde(default)]
    claim_expires_at: Option<u64>,
}

enum ClaimOutcome {
    Claimed(u64),
    InFlight,
    Suppressed(VolumeAlertEntry),
    Unavailable,
}

pub struct DiskMonitor {
    pub(super) bus: Arc<EventBus>,
    pub(super) workspace_root: PathBuf,
    pub(super) free_disk: FreeDiskProbe,
    pub(super) clock: UnixClock,
    pub(super) alert_state_path: PathBuf,
    pub(super) volume_key: String,
    pub(super) soft_cap_bytes: u64,
    pub(super) hard_cap_bytes: u64,
    pub(super) alert_cooldown: Duration,
    pub(super) large_footprint_bytes: u64,
    pub(super) emit_timeout: Duration,
    pub(super) cleanup_wake: Arc<Notify>,
    alert: AlertState,
    last_alerted_at: Option<u64>,
    stale_shared_disarm: Option<u64>,
    level: PressureLevel,
}

impl DiskMonitor {
    pub(super) fn new(
        bus: Arc<EventBus>,
        workspace_root: PathBuf,
        cleanup_wake: Arc<Notify>,
    ) -> Self {
        let alert_state_path = default_alert_state_path(&workspace_root);
        let volume_key = volume_key_for(&worktrees_dir(&workspace_root), &workspace_root);
        Self {
            bus,
            free_disk: os_free_disk_probe(workspace_root.clone()),
            clock: system_unix_clock(),
            workspace_root,
            alert_state_path,
            volume_key,
            soft_cap_bytes: FREE_DISK_SOFT_BYTES,
            hard_cap_bytes: FREE_DISK_HARD_BYTES,
            alert_cooldown: ALERT_COOLDOWN,
            large_footprint_bytes: LARGE_FOOTPRINT_BYTES,
            emit_timeout: ALERT_EMIT_TIMEOUT,
            cleanup_wake,
            alert: AlertState::Armed,
            last_alerted_at: None,
            stale_shared_disarm: None,
            level: PressureLevel::Comfortable,
        }
    }

    pub fn spawn(
        bus: Arc<EventBus>,
        workspace_root: PathBuf,
        cleanup_wake: Arc<Notify>,
    ) -> tokio::task::JoinHandle<()> {
        let monitor = Self::new(bus, workspace_root, cleanup_wake);
        tokio::spawn(async move { monitor.run_loop().await })
    }

    async fn run_loop(mut self) {
        log_legacy!(
            "[DiskMonitor] starting (interval={:?}, soft_cap={} bytes, hard_cap={} bytes, cooldown={:?})",
            DISK_MONITOR_INTERVAL,
            self.soft_cap_bytes,
            self.hard_cap_bytes,
            self.alert_cooldown,
        );
        loop {
            self.check_once().await;
            tokio::time::sleep(DISK_MONITOR_INTERVAL).await;
        }
    }

    pub(super) async fn check_once(&mut self) {
        let Some(reading) = (self.free_disk)() else {
            return;
        };
        self.wake_cleanup_on_worsening(reading);
        let thresholds = self.thresholds(reading);

        if reading.free_bytes >= thresholds.soft_bytes {
            self.alert = AlertState::Armed;
            self.mark_shared_armed().await;
            return;
        }
        if reading.free_bytes >= thresholds.hard_bytes {
            if self.alert == AlertState::PendingConfirmation {
                self.alert = AlertState::Armed;
            }
            return;
        }

        match self.alert {
            AlertState::Sent => return,
            AlertState::Armed => {
                // INVARIANT: Wait one monitor tick after waking cleanup so
                // WorktreeCleanup can reclaim space before alerting.
                self.alert = AlertState::PendingConfirmation;
                return;
            }
            AlertState::PendingConfirmation => {}
        }

        let now = (self.clock)();
        if self.in_memory_cooldown_active(now) {
            return;
        }
        if let Some(entry) = self.read_shared_entry().await {
            if entry.claim_expires_at.is_some_and(|exp| now < exp) {
                return;
            }
            if self.shared_entry_suppresses(entry, now) {
                self.sync_from_shared(entry);
                return;
            }
        }

        let lucidos_bytes = self.lucidos_footprint_bytes().await;
        // INVARIANT: The footprint walk can take seconds. Decide and report on what is
        // true now, not on the reading that started this check.
        let Some(fresh) = (self.free_disk)() else {
            return;
        };
        let fresh_thresholds = self.thresholds(fresh);
        if fresh.free_bytes >= fresh_thresholds.hard_bytes {
            log_legacy!(
                "[DiskMonitor] free disk recovered to {:.1} GB before the alert went out, not sending it",
                fresh.free_bytes as f64 / BYTES_PER_GB,
            );
            self.level =
                DiskPressure::classify(Some(fresh), self.soft_cap_bytes, self.hard_cap_bytes)
                    .level();
            self.alert = AlertState::Armed;
            if fresh.free_bytes >= fresh_thresholds.soft_bytes {
                self.mark_shared_armed().await;
            }
            return;
        }

        let emit_now = (self.clock)();
        let claim = self.claim_shared_slot(emit_now).await;
        let claim_expiry = match claim {
            ClaimOutcome::Claimed(expiry) => Some(expiry),
            ClaimOutcome::InFlight => return,
            ClaimOutcome::Suppressed(entry) => {
                self.sync_from_shared(entry);
                return;
            }
            ClaimOutcome::Unavailable => None,
        };

        if self
            .emit_disk_low_alert(fresh.free_bytes, lucidos_bytes)
            .await
        {
            self.alert = AlertState::Sent;
            self.last_alerted_at = Some(emit_now);
            if claim_expiry.is_some() {
                self.commit_shared_alert(emit_now).await;
            }
        } else if let Some(expiry) = claim_expiry {
            self.release_shared_claim(expiry).await;
        }
    }

    fn wake_cleanup_on_worsening(&mut self, reading: DiskReading) {
        let level =
            DiskPressure::classify(Some(reading), self.soft_cap_bytes, self.hard_cap_bytes).level();
        if level > self.level {
            self.cleanup_wake.notify_one();
        }
        self.level = level;
    }

    fn thresholds(&self, reading: DiskReading) -> DiskThresholds {
        DiskThresholds::for_reading(Some(reading), self.soft_cap_bytes, self.hard_cap_bytes)
    }

    fn in_memory_cooldown_active(&self, now: u64) -> bool {
        self.last_alerted_at
            .is_some_and(|last| self.within_cooldown(now, last))
    }

    fn within_cooldown(&self, now: u64, last_alerted_at: u64) -> bool {
        now.saturating_sub(last_alerted_at) < self.alert_cooldown.as_secs()
    }

    fn shared_entry_disarmed(&self, entry: VolumeAlertEntry) -> bool {
        if entry.armed {
            return false;
        }
        if let Some(stale_ts) = self.stale_shared_disarm {
            if entry.last_alerted_at.unwrap_or(0) <= stale_ts {
                return false;
            }
        }
        true
    }

    fn shared_entry_suppresses(&self, entry: VolumeAlertEntry, now: u64) -> bool {
        self.shared_entry_disarmed(entry)
            || entry
                .last_alerted_at
                .is_some_and(|last| self.within_cooldown(now, last))
    }

    fn sync_from_shared(&mut self, entry: VolumeAlertEntry) {
        if let Some(last) = entry.last_alerted_at {
            self.last_alerted_at = Some(last);
        }
        if self.shared_entry_disarmed(entry) {
            self.alert = AlertState::Sent;
        }
    }

    async fn read_shared_entry(&self) -> Option<VolumeAlertEntry> {
        let path = self.alert_state_path.clone();
        let key = self.volume_key.clone();
        tokio::task::spawn_blocking(move || {
            read_state_map(&path)
                .ok()
                .and_then(|map| map.get(&key).copied())
        })
        .await
        .ok()
        .flatten()
    }

    async fn mark_shared_armed(&mut self) {
        let Some(existing) = self.read_shared_entry().await else {
            self.stale_shared_disarm = None;
            return;
        };
        if existing.armed {
            self.stale_shared_disarm = None;
            return;
        }
        let path = self.alert_state_path.clone();
        let key = self.volume_key.clone();
        let result = tokio::task::spawn_blocking(move || {
            with_state_lock(&path, |map| {
                if let Some(entry) = map.get_mut(&key) {
                    entry.armed = true;
                    return Ok((true, ()));
                }
                Ok((false, ()))
            })
        })
        .await;
        match result {
            Ok(Ok(())) => self.stale_shared_disarm = None,
            Ok(Err(e)) => {
                self.stale_shared_disarm = Some(existing.last_alerted_at.unwrap_or(0));
                log_legacy!(
                    "[DiskMonitor] failed to re-arm shared disk alert state: {}",
                    e
                );
            }
            Err(e) => {
                self.stale_shared_disarm = Some(existing.last_alerted_at.unwrap_or(0));
                log_legacy!("[DiskMonitor] re-arm shared disk alert task failed: {}", e);
            }
        }
    }

    async fn claim_shared_slot(&self, now: u64) -> ClaimOutcome {
        let path = self.alert_state_path.clone();
        let key = self.volume_key.clone();
        let cooldown_secs = self.alert_cooldown.as_secs();
        let stale_shared_disarm = self.stale_shared_disarm;
        let lease_secs = self
            .emit_timeout
            .as_secs()
            .saturating_add(CLAIM_LEASE_BUFFER_SECS)
            .max(1);
        let result = tokio::task::spawn_blocking(move || {
            with_state_lock(&path, |map| {
                let existing = map.get(&key).copied();
                if let Some(entry) = existing {
                    let disarmed = !entry.armed
                        && stale_shared_disarm
                            .is_none_or(|stale| entry.last_alerted_at.unwrap_or(0) > stale);
                    let in_cooldown = entry
                        .last_alerted_at
                        .is_some_and(|last| now.saturating_sub(last) < cooldown_secs);
                    if disarmed || in_cooldown {
                        return Ok((false, ClaimOutcome::Suppressed(entry)));
                    }
                    if entry.claim_expires_at.is_some_and(|exp| now < exp) {
                        return Ok((false, ClaimOutcome::InFlight));
                    }
                }
                let expiry = now.saturating_add(lease_secs);
                let mut next = existing.unwrap_or(VolumeAlertEntry {
                    armed: true,
                    last_alerted_at: None,
                    claim_expires_at: None,
                });
                next.armed = true;
                next.claim_expires_at = Some(expiry);
                map.insert(key, next);
                Ok((true, ClaimOutcome::Claimed(expiry)))
            })
        })
        .await;
        match result {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(e)) => {
                log_legacy!(
                    "[DiskMonitor] shared disk alert state unavailable ({}), falling back to in-memory gating",
                    e
                );
                ClaimOutcome::Unavailable
            }
            Err(e) => {
                log_legacy!(
                    "[DiskMonitor] shared disk alert state task failed ({}), falling back to in-memory gating",
                    e
                );
                ClaimOutcome::Unavailable
            }
        }
    }

    async fn commit_shared_alert(&mut self, emit_now: u64) {
        let path = self.alert_state_path.clone();
        let key = self.volume_key.clone();
        let result = tokio::task::spawn_blocking(move || {
            with_state_lock(&path, |map| {
                map.insert(
                    key,
                    VolumeAlertEntry {
                        armed: false,
                        last_alerted_at: Some(emit_now),
                        claim_expires_at: None,
                    },
                );
                Ok((true, ()))
            })
        })
        .await;
        match result {
            Ok(Ok(())) => self.stale_shared_disarm = None,
            Ok(Err(e)) => log_legacy!(
                "[DiskMonitor] failed to commit shared disk alert state: {}",
                e
            ),
            Err(e) => log_legacy!("[DiskMonitor] commit shared disk alert task failed: {}", e),
        }
    }

    async fn release_shared_claim(&self, expiry: u64) {
        let path = self.alert_state_path.clone();
        let key = self.volume_key.clone();
        let result = tokio::task::spawn_blocking(move || {
            with_state_lock(&path, |map| {
                let Some(entry) = map.get_mut(&key) else {
                    return Ok((false, ()));
                };
                if entry.claim_expires_at != Some(expiry) {
                    return Ok((false, ()));
                }
                entry.claim_expires_at = None;
                if entry.armed && entry.last_alerted_at.is_none() {
                    map.remove(&key);
                }
                Ok((true, ()))
            })
        })
        .await;
        if let Ok(Err(e)) = result {
            log_legacy!(
                "[DiskMonitor] failed to release shared disk alert claim after emit error: {}",
                e
            );
        } else if let Err(e) = result {
            log_legacy!(
                "[DiskMonitor] release shared disk alert claim task failed: {}",
                e
            );
        }
    }

    async fn lucidos_footprint_bytes(&self) -> u64 {
        let root = self.workspace_root.clone();
        match tokio::task::spawn_blocking(move || worktree_footprint_bytes(&root)).await {
            Ok(bytes) => bytes,
            Err(e) => {
                log_legacy!("[DiskMonitor] footprint walk task failed: {}", e);
                0
            }
        }
    }

    async fn emit_disk_low_alert(&self, free_bytes: u64, lucidos_bytes: u64) -> bool {
        let free_gb = free_bytes as f64 / BYTES_PER_GB;
        let lucidos_gb = lucidos_bytes as f64 / BYTES_PER_GB;
        let event = disk_notification(
            "Low disk space on your machine",
            disk_low_body(free_bytes, lucidos_bytes, self.large_footprint_bytes),
        );
        match tokio::time::timeout(self.emit_timeout, self.bus.emit(event)).await {
            Ok(Ok(_)) => {
                log_legacy!(
                    "[DiskMonitor] free disk below hard threshold ({:.1} GB free, workspace {:.1} GB), disk-low NotificationCreated recorded",
                    free_gb,
                    lucidos_gb,
                );
                true
            }
            Ok(Err(e)) => {
                log_legacy!(
                    "[DiskMonitor] free disk is {:.1} GB, but the disk-low notification could not be recorded: {}. Retrying next tick with a fresh reading",
                    free_gb,
                    e,
                );
                false
            }
            Err(_) => {
                log_legacy!(
                    "[DiskMonitor] free disk is {:.1} GB, but recording the disk-low notification took over {:?}. Retrying next tick with a fresh reading",
                    free_gb,
                    self.emit_timeout,
                );
                false
            }
        }
    }
}

fn default_alert_state_path(workspace_root: &Path) -> PathBuf {
    lucidos_home::gateway_data_dir()
        .unwrap_or_else(|| workspace_root.join(".lucidos"))
        .join("disk-alert-state.json")
}

#[cfg(unix)]
fn volume_key_for(worktrees_dir: &Path, workspace_root: &Path) -> String {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(worktrees_dir)
        .or_else(|_| std::fs::metadata(workspace_root))
        .map(|meta| format!("dev-{}", meta.dev()))
        .unwrap_or_else(|_| workspace_root.to_string_lossy().into_owned())
}

#[cfg(not(unix))]
fn volume_key_for(_worktrees_dir: &Path, workspace_root: &Path) -> String {
    workspace_root.to_string_lossy().into_owned()
}

fn read_state_map(path: &Path) -> io::Result<BTreeMap<String, VolumeAlertEntry>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_default()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e),
    }
}

fn write_state_map(path: &Path, map: &BTreeMap<String, VolumeAlertEntry>) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        lucidos_home::ensure_storage_root(parent)?;
    }
    let bytes =
        serde_json::to_vec(map).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension(format!("tmp.{}", Uuid::new_v4()));
    let result = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn with_state_lock<T>(
    state_path: &Path,
    f: impl FnOnce(&mut BTreeMap<String, VolumeAlertEntry>) -> io::Result<(bool, T)>,
) -> io::Result<T> {
    if let Some(parent) = state_path.parent() {
        lucidos_home::ensure_storage_root(parent)?;
    }
    let lock_path = state_path.with_extension("lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    lock_file.lock_exclusive()?;
    let mut map = read_state_map(state_path)?;
    let outcome = f(&mut map);
    let result = match outcome {
        Ok((dirty, value)) => {
            if dirty {
                write_state_map(state_path, &map)?;
            }
            Ok(value)
        }
        Err(e) => Err(e),
    };
    let _ = lock_file.unlock();
    result
}

fn worktree_footprint_bytes(workspace_root: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(worktrees_dir(workspace_root)) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(parse_thread_short)
                .is_some()
        })
        .map(|entry| walk_directory_size_bytes(&entry.path()))
        .fold(0, u64::saturating_add)
}
