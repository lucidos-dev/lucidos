//! Workspace update controls over the host's shared managed coding agents.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::core::{
    preference_catalog::{CODING_AGENT_AUTO_UPDATE, CODING_AGENT_SKIPPED_UPDATES},
    preferences::{try_read_pref_optional, PreferenceStore},
};
use crate::engine::event_bus::{BusEvent, SystemEvent};
use crate::engine::managed_binary::{
    lock_named, newer_than, operation_status, InstallError, InstallEvent, State, UpstreamSpec,
};
use crate::engine::thread_events::MessageOrigin;
use crate::runtime::agent_driver::CodingAgentDriver;

use super::{types::SharedEngine, LucidosEngine};

type Error = Box<dyn std::error::Error + Send + Sync>;
type Skipped = BTreeMap<String, semver::Version>;

const STARTUP_DELAY: Duration = Duration::from_secs(15);
const CHECK_INTERVAL: Duration = Duration::from_secs(4 * 3600);
const CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const SHARED_STATE_INTERVAL: Duration = Duration::from_secs(5);
const PROVIDER_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const PROVIDER_WARMUP_TIMEOUT: Duration = Duration::from_secs(40);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentVersion {
    pub agent: String,
    pub version: semver::Version,
}

#[derive(Serialize)]
pub struct AgentUpdateStatus {
    pub agent: String,
    pub state: State,
    pub source: &'static str,
    pub path: Option<PathBuf>,
    pub installed_version: Option<String>,
    pub latest_version: Option<String>,
    pub archive_size_bytes: Option<u64>,
    pub source_host: String,
    pub update_pending: bool,
    pub skipped: bool,
    pub last_error: Option<String>,
    pub provider_missing: bool,
    pub check_error: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Cache {
    checked_at: Option<DateTime<Utc>>,
    hints: BTreeMap<String, ReleaseHint>,
}

/// Shared disk cache is presentation data. Installation always resolves and
/// verifies a fresh descriptor from the upstream feed.
#[derive(Default, Serialize, Deserialize)]
struct ReleaseHint {
    version: Option<String>,
    size_bytes: Option<u64>,
    error: Option<String>,
    #[serde(default)]
    unavailable: bool,
}

impl ReleaseHint {
    fn failed(error: InstallError, name: &str) -> Self {
        Self {
            unavailable: matches!(error, InstallError::UnavailablePlatform),
            error: Some(error.describe(name)),
            ..Self::default()
        }
    }
}

fn install_state(
    active: bool,
    installed: bool,
    supported: bool,
    hint: Option<&ReleaseHint>,
) -> State {
    if active {
        State::Installing
    } else if installed {
        State::Installed
    } else if !supported || hint.is_some_and(|hint| hint.unavailable) {
        State::UnavailableOnThisPlatform
    } else {
        State::NotInstalled
    }
}

async fn probe_provider(
    probe: impl std::future::Future<Output = bool> + Send + 'static,
) -> Option<bool> {
    // Let a slow provider populate its own cache after the status request returns.
    let task = tokio::spawn(tokio::time::timeout(PROVIDER_WARMUP_TIMEOUT, probe));
    tokio::time::timeout(PROVIDER_PROBE_TIMEOUT, task)
        .await
        .ok()?
        .ok()?
        .ok()
}

pub fn supported(engine: &LucidosEngine, id: &str) -> bool {
    driver_and_spec(engine, id).is_some()
}

fn driver_and_spec<'a>(
    engine: &'a LucidosEngine,
    id: &str,
) -> Option<(&'a dyn CodingAgentDriver, &'static UpstreamSpec)> {
    let driver = engine.agent_registry().get_by_str(id)?.as_ref();
    Some((driver, driver.upstream_install_spec()?))
}

pub async fn statuses(engine: &LucidosEngine) -> Result<Vec<AgentUpdateStatus>, Error> {
    let cache = read_cache();
    let skipped = skipped_from(
        CODING_AGENT_SKIPPED_UPDATES
            .try_read(engine.pool())
            .await?
            .as_deref(),
    )?;
    futures::future::join_all(
        engine
            .agent_registry()
            .drivers()
            .iter()
            .filter_map(|driver| {
                let spec = driver.upstream_install_spec()?;
                let hint = cache.hints.get(driver.id().as_str());
                Some(status_for(engine, driver, spec, hint, &skipped))
            }),
    )
    .await
    .into_iter()
    .collect()
}

async fn status_for(
    engine: &LucidosEngine,
    driver: &Arc<dyn CodingAgentDriver>,
    spec: &UpstreamSpec,
    hint: Option<&ReleaseHint>,
    skipped: &Skipped,
) -> Result<AgentUpdateStatus, Error> {
    let id = driver.id().as_str();
    let override_path =
        try_read_pref_optional(engine.pool(), driver.binary_path_pref_key()).await?;
    let root = spec.root();
    let provider_root = root.as_ref().ok().cloned();
    let provider_driver = Arc::clone(driver);
    let routes = engine.model_routes();
    let (binary, provider_available) = tokio::join!(
        engine.detect_coding_agent_binary(driver.as_ref(), override_path.as_deref(), true),
        probe_provider(async move {
            match provider_root {
                Some(root) => provider_driver.managed_install_usable(&root, &routes).await,
                None => false,
            }
        }),
    );
    let (active, error) = match root {
        Ok(root) => operation_status(&root, driver.display_name()),
        Err(error) => (false, Some(error.describe(driver.display_name()))),
    };
    let state = install_state(active, binary.valid, spec.supported(), hint);
    let latest = hint.and_then(|hint| hint.version.clone());
    let update_pending = state == State::Installed
        && binary.source != "override"
        && latest
            .as_deref()
            .zip(binary.version.as_deref())
            .is_some_and(|(latest, installed)| newer_than(latest, installed));
    let skipped = latest
        .as_deref()
        .and_then(|version| semver::Version::parse(version).ok())
        .as_ref()
        .is_some_and(|version| skipped.get(id) == Some(version));
    Ok(AgentUpdateStatus {
        agent: id.to_owned(),
        state,
        source: binary.source,
        path: binary.path.map(PathBuf::from),
        installed_version: binary.version,
        latest_version: latest,
        archive_size_bytes: hint.and_then(|hint| hint.size_bytes),
        source_host: spec.source_host.to_owned(),
        update_pending,
        skipped,
        last_error: binary.error.or(error),
        provider_missing: provider_available != Some(true),
        check_error: hint.and_then(|hint| hint.error.clone()).or_else(|| {
            provider_available.is_none().then(|| {
                format!(
                    "Checking {} provider readiness timed out",
                    driver.display_name()
                )
            })
        }),
    })
}

fn skipped_from(stored: Option<&str>) -> Result<Skipped, serde_json::Error> {
    stored.map_or_else(|| Ok(Skipped::new()), serde_json::from_str)
}

pub async fn skip(engine: &LucidosEngine, versions: &[AgentVersion]) -> Result<(), Error> {
    let pool = engine.pool();
    let key = CODING_AGENT_SKIPPED_UPDATES.key();
    loop {
        let stored = CODING_AGENT_SKIPPED_UPDATES.try_read(pool).await?;
        let mut skipped = skipped_from(stored.as_deref())?;
        skipped.extend(
            versions
                .iter()
                .map(|item| (item.agent.clone(), item.version.clone())),
        );
        let result = serde_json::to_string(&skipped)?;
        if PreferenceStore::compare_set_silent(pool, key, stored.as_deref(), &result).await? {
            break;
        }
    }
    changed(engine).await;
    Ok(())
}

fn read_cache() -> Cache {
    let Some(home) = lucidos_home::path() else {
        return Cache::default();
    };
    let path = lucidos_home::coding_agent_updates_cache_path_in(&home);
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(cache) => cache,
            Err(error) => {
                crate::log_legacy!("[CodingAgentUpdates] Reading release cache: {error}");
                Cache::default()
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Cache::default(),
        Err(error) => {
            crate::log_legacy!("[CodingAgentUpdates] Reading release cache: {error}");
            Cache::default()
        }
    }
}

pub async fn check(engine: &LucidosEngine, force: bool) -> Result<(), Error> {
    let home = lucidos_home::ensure()?;
    let _lock = lock_named(&home, lucidos_home::CODING_AGENT_UPDATES_LOCK)?;
    if !force
        && read_cache()
            .checked_at
            .and_then(|time| (Utc::now() - time).to_std().ok())
            .is_some_and(|age| age < CACHE_TTL)
    {
        return Ok(());
    }

    let hints = futures::future::join_all(engine.agent_registry().drivers().iter().filter_map(
        |driver| {
            let spec = driver.upstream_install_spec()?;
            if !spec.supported() {
                return None;
            }
            Some(async move {
                let release = match spec.root() {
                    Ok(root) => spec.resolve_release(&root, None).await,
                    Err(error) => Err(error),
                };
                let hint = match release {
                    Ok(release) => ReleaseHint {
                        version: Some(release.version().to_string()),
                        size_bytes: Some(release.size_bytes()),
                        ..ReleaseHint::default()
                    },
                    Err(error) => ReleaseHint::failed(error, driver.display_name()),
                };
                (driver.id().to_string(), hint)
            })
        },
    ))
    .await
    .into_iter()
    .collect();

    let cache = Cache {
        checked_at: Some(Utc::now()),
        hints,
    };
    let mut file = tempfile::NamedTempFile::new_in(&home)?;
    file.write_all(&serde_json::to_vec(&cache)?)?;
    file.persist(lucidos_home::coding_agent_updates_cache_path_in(&home))
        .map_err(|error| error.error)?;
    changed(engine).await;
    Ok(())
}

pub async fn install(
    engine: &LucidosEngine,
    agent: &str,
    expected: Option<&semver::Version>,
    actor: Option<MessageOrigin>,
) -> Result<(), InstallError> {
    let Some((driver, spec)) = driver_and_spec(engine, agent) else {
        return Err(InstallError::InvalidInstall(
            "unknown managed coding agent".into(),
        ));
    };
    let automatic = actor.is_none();
    if engine.is_shutting_down() {
        return Err(InstallError::InvalidInstall(
            "Lucidos is shutting down".into(),
        ));
    }
    let override_path = try_read_pref_optional(engine.pool(), driver.binary_path_pref_key())
        .await
        .map_err(|error| InstallError::InvalidInstall(error.to_string()))?;
    if override_path.is_some() {
        return Err(InstallError::InvalidInstall(
            "Clear the custom binary path before installing a managed copy".into(),
        ));
    }

    if !spec.supported() {
        return Err(InstallError::UnavailablePlatform);
    }
    let root = spec.root()?;
    let release = spec.resolve_release(&root, expected).await?;
    let version = release.version().to_string();
    check_target(expected, &version)?;
    let events = InstallEmitter {
        engine,
        driver,
        version,
        actor,
    };
    spec.install(&root, &release, automatic, driver.display_name(), |event| {
        events.emit(event)
    })
    .await
}

fn check_target(expected: Option<&semver::Version>, current: &str) -> Result<(), InstallError> {
    if expected.is_some_and(|expected| expected.to_string() != current) {
        return Err(InstallError::InvalidInstall(
            "The available version changed. Check for updates again.".into(),
        ));
    }
    Ok(())
}

pub async fn remove(
    engine: &LucidosEngine,
    agent: &str,
    actor: MessageOrigin,
) -> Result<(), InstallError> {
    let Some((_, spec)) = driver_and_spec(engine, agent) else {
        return Err(InstallError::InvalidInstall(
            "unknown managed coding agent".into(),
        ));
    };
    let root = spec.root()?;
    spec.remove(&root)?;
    emit(
        engine,
        SystemEvent::CodingAgentRemoved {
            agent: agent.to_owned(),
            actor: Some(actor),
        },
    )
    .await;
    Ok(())
}

struct InstallEmitter<'a> {
    engine: &'a LucidosEngine,
    driver: &'a dyn CodingAgentDriver,
    version: String,
    actor: Option<MessageOrigin>,
}

impl InstallEmitter<'_> {
    async fn emit(&self, event: InstallEvent) {
        let agent = self.driver.id().to_string();
        let actor = self.actor.clone();
        let event = match event {
            InstallEvent::Started { updating } => SystemEvent::CodingAgentInstallStarted {
                agent,
                version: self.version.clone(),
                updating,
                actor,
            },
            InstallEvent::Progress(progress) => SystemEvent::CodingAgentDownloadProgressed {
                agent,
                downloaded_bytes: progress.downloaded_bytes,
                total_bytes: progress.total_bytes,
            },
            InstallEvent::Finished(Ok(version)) => SystemEvent::CodingAgentInstalled {
                agent,
                version,
                actor,
            },
            InstallEvent::Finished(Err(error)) => SystemEvent::CodingAgentInstallFailed {
                agent,
                error,
                actor,
            },
        };
        emit(self.engine, event).await;
    }
}

async fn emit(engine: &LucidosEngine, event: SystemEvent) {
    engine
        .event_bus
        .emit_or_log(BusEvent::System(event), "[CodingAgentUpdates]")
        .await;
}

async fn changed(engine: &LucidosEngine) {
    emit(engine, SystemEvent::CodingAgentUpdatesChanged).await;
}

fn may_auto_update(status: &AgentUpdateStatus) -> bool {
    status.source == "managed" && status.update_pending && !status.skipped
}

async fn auto_update(engine: &LucidosEngine) -> Result<(), Error> {
    if !CODING_AGENT_AUTO_UPDATE.try_read(engine.pool()).await? {
        return Ok(());
    }
    for status in statuses(engine).await?.into_iter().filter(may_auto_update) {
        let expected = status
            .latest_version
            .as_deref()
            .and_then(|version| semver::Version::parse(version).ok());
        if let Err(error) = install(engine, &status.agent, expected.as_ref(), None).await {
            if !matches!(error, InstallError::Busy) {
                crate::log_legacy!("[CodingAgentUpdates] Updating {}: {error}", status.agent);
            }
        }
    }
    Ok(())
}

async fn scheduled_check(engine: &LucidosEngine) -> Result<(), Error> {
    // Other workspace engines start together. Wait for their shared check,
    // so this workspace can apply its own auto-update preference afterwards.
    for _ in 0..8 {
        match check(engine, false).await {
            Err(error) if check_is_busy(error.as_ref()) => {
                tokio::time::sleep(SHARED_STATE_INTERVAL).await;
            }
            result => return result,
        }
    }
    check(engine, false).await
}

fn check_is_busy(error: &(dyn std::error::Error + 'static)) -> bool {
    matches!(
        error.downcast_ref::<InstallError>(),
        Some(InstallError::Busy)
    )
}

/// Observe publications in other workspaces without contacting an upstream feed.
fn disk_state(engine: &LucidosEngine) -> Vec<Option<std::time::SystemTime>> {
    let mut paths = Vec::new();
    if let Some(home) = lucidos_home::path() {
        paths.push(lucidos_home::coding_agent_updates_cache_path_in(&home));
    }
    for driver in engine.agent_registry().drivers() {
        if let Some(root) = driver
            .upstream_install_spec()
            .and_then(|spec| spec.root().ok())
        {
            paths.extend([root.join("current"), root.join("attempt.json")]);
        }
    }
    paths.into_iter().map(|path| modified(&path)).collect()
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    fs::symlink_metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
}

pub fn start(engine: &SharedEngine) {
    // E2E engines exercise their explicit fixture sources and cannot update the
    // host's coding agents in the background.
    if cfg!(feature = "e2e-test-hooks") {
        return;
    }
    let weak = Arc::downgrade(engine);
    tokio::spawn(async move {
        let mut checks =
            tokio::time::interval_at(tokio::time::Instant::now() + STARTUP_DELAY, CHECK_INTERVAL);
        checks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            checks.tick().await;
            let Some(engine) = weak.upgrade() else {
                break;
            };
            if engine.is_shutting_down() {
                break;
            }
            match scheduled_check(&engine).await {
                Ok(()) => {
                    if let Err(error) = auto_update(&engine).await {
                        crate::log_legacy!("[CodingAgentUpdates] Updating managed agents: {error}");
                    }
                }
                Err(error)
                    if error
                        .downcast_ref::<InstallError>()
                        .is_some_and(|error| matches!(error, InstallError::Busy)) => {}
                Err(error) => crate::log_legacy!("[CodingAgentUpdates] Checking releases: {error}"),
            }
        }
    });
    let weak = Arc::downgrade(engine);
    let mut disk = disk_state(engine);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(SHARED_STATE_INTERVAL).await;
            let Some(engine) = weak.upgrade() else {
                break;
            };
            let current = disk_state(&engine);
            if current != disk {
                disk = current;
                changed(&engine).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn an_unresponsive_provider_returns_before_the_settings_request_times_out() {
        let start = tokio::time::Instant::now();
        let (ready, warmed) = tokio::sync::oneshot::channel();
        assert_eq!(
            probe_provider(async move {
                tokio::time::sleep(Duration::from_secs(3)).await;
                ready.send(()).unwrap();
                true
            })
            .await,
            None
        );
        assert!(start.elapsed() < Duration::from_secs(10));
        warmed.await.unwrap();
        assert_eq!(probe_provider(std::future::ready(true)).await, Some(true));
    }

    #[test]
    fn a_missing_host_asset_preserves_installed_and_installing_states() {
        let hint = ReleaseHint::failed(InstallError::UnavailablePlatform, "Pi");
        assert_eq!(
            install_state(false, false, true, Some(&hint)),
            State::UnavailableOnThisPlatform
        );
        assert_eq!(
            install_state(false, true, true, Some(&hint)),
            State::Installed
        );
        assert_eq!(
            install_state(true, false, true, Some(&hint)),
            State::Installing
        );
        let hint = ReleaseHint::failed(
            InstallError::InvalidInstall("temporary failure".into()),
            "Pi",
        );
        assert_eq!(
            install_state(false, false, true, Some(&hint)),
            State::NotInstalled
        );
    }

    #[test]
    fn auto_update_requires_a_managed_copy_and_an_unskipped_newer_release() {
        let mut status = AgentUpdateStatus {
            agent: "codex".into(),
            state: State::Installed,
            source: "managed",
            path: None,
            installed_version: Some("1.0.0".into()),
            latest_version: Some("1.1.0".into()),
            archive_size_bytes: None,
            source_host: String::new(),
            update_pending: true,
            skipped: false,
            last_error: None,
            check_error: None,
            provider_missing: false,
        };
        assert!(may_auto_update(&status));
        for source in ["path", "detected", "override", "not-found"] {
            status.source = source;
            assert!(!may_auto_update(&status));
        }
        status.source = "managed";
        status.skipped = true;
        assert!(!may_auto_update(&status));
        status.skipped = false;
        status.update_pending = false;
        assert!(!may_auto_update(&status));
    }

    #[test]
    fn a_skip_is_tied_to_a_version_and_updates_use_semver_order() {
        let skipped = skipped_from(Some(r#"{"codex":"1.2.9"}"#)).unwrap();
        assert_eq!(skipped.get("codex"), Some(&semver::Version::new(1, 2, 9)));
        assert!(newer_than("1.2.10", "1.2.9"));
        assert!(newer_than("1.2.9", "1.2.9-beta.1"));
        assert!(!newer_than("1.2.9+new", "1.2.9+old"));
        assert!(!newer_than("1.2.9", "unknown"));
        assert!(check_target(skipped.get("codex"), "1.2.10").is_err());
    }
}
