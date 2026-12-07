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
    lock_named, newer_than, operation_status, InstallError, InstallEvent, InstallSpec, State,
    UpstreamSpec,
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
}

#[derive(Clone, Copy)]
enum Source {
    Pinned(&'static InstallSpec),
    Upstream(&'static UpstreamSpec),
}

impl Source {
    fn for_driver(driver: &dyn CodingAgentDriver) -> Option<Self> {
        driver
            .managed_install_spec()
            .map(Self::Pinned)
            .or_else(|| driver.upstream_install_spec().map(Self::Upstream))
    }

    fn root(self) -> Result<PathBuf, InstallError> {
        match self {
            Self::Pinned(spec) => spec.root(),
            Self::Upstream(spec) => spec.root(),
        }
    }
}

pub fn supported(engine: &LucidosEngine, id: &str) -> bool {
    driver_and_source(engine, id).is_some()
}

fn driver_and_source<'a>(
    engine: &'a LucidosEngine,
    id: &str,
) -> Option<(&'a dyn CodingAgentDriver, Source)> {
    let driver = engine.agent_registry().get_by_str(id)?.as_ref();
    Some((driver, Source::for_driver(driver)?))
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
                let source = Source::for_driver(driver.as_ref())?;
                let hint = cache.hints.get(driver.id().as_str());
                Some(status_for(engine, driver.as_ref(), source, hint, &skipped))
            }),
    )
    .await
    .into_iter()
    .collect()
}

async fn status_for(
    engine: &LucidosEngine,
    driver: &dyn CodingAgentDriver,
    source: Source,
    hint: Option<&ReleaseHint>,
    skipped: &Skipped,
) -> Result<AgentUpdateStatus, Error> {
    let id = driver.id().as_str();
    let override_path =
        try_read_pref_optional(engine.pool(), driver.binary_path_pref_key()).await?;
    let root = source.root();
    let (state, origin, path, installed, latest, size, host, error) = match source {
        Source::Pinned(spec) => {
            let root = root?;
            let provider = driver
                .managed_install_usable(&root, &engine.model_routes())
                .await;
            let status = spec.status(
                &root,
                override_path.as_deref(),
                provider,
                spec.archive.is_some(),
            );
            let (origin, installed) = if override_path.is_some() {
                ("override", None)
            } else {
                let origin = if status.installed_version.is_some() {
                    "managed"
                } else {
                    "not-found"
                };
                (origin, status.installed_version)
            };
            (
                status.state,
                origin,
                status.path,
                installed,
                spec.archive.as_ref().map(|_| spec.version.to_owned()),
                status.archive_size_bytes,
                status.source_host,
                status.last_error,
            )
        }
        Source::Upstream(spec) => {
            let binary = engine
                .detect_coding_agent_binary(driver, override_path.as_deref(), false)
                .await;
            let (active, error) = match &root {
                Ok(root) => operation_status(root, driver.display_name()),
                Err(error) => (false, Some(error.to_string())),
            };
            let state = if active {
                State::Installing
            } else if binary.valid {
                State::Installed
            } else if !spec.supported() {
                State::UnavailableOnThisPlatform
            } else {
                State::NotInstalled
            };
            (
                state,
                binary.source,
                binary.path.map(PathBuf::from),
                binary.version,
                hint.and_then(|hint| hint.version.clone()),
                hint.and_then(|hint| hint.size_bytes),
                spec.source_host.to_owned(),
                binary.error.or(error),
            )
        }
    };
    let update_pending = state == State::Installed
        && origin != "override"
        && latest
            .as_deref()
            .zip(installed.as_deref())
            .is_some_and(|(latest, installed)| newer_than(latest, installed));
    let skipped = latest
        .as_deref()
        .and_then(|version| semver::Version::parse(version).ok())
        .as_ref()
        .is_some_and(|version| skipped.get(id) == Some(version));
    Ok(AgentUpdateStatus {
        agent: id.to_owned(),
        state,
        source: origin,
        path,
        installed_version: installed,
        latest_version: latest,
        archive_size_bytes: size,
        source_host: host,
        update_pending,
        skipped,
        last_error: error,
        check_error: hint.and_then(|hint| hint.error.clone()),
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
            let spec = driver
                .upstream_install_spec()
                .filter(|spec| spec.supported())?;
            Some(async move {
                let hint = match (spec.latest)().await {
                    Ok(release) => ReleaseHint {
                        version: Some(release.version().to_string()),
                        size_bytes: Some(release.size_bytes()),
                        error: None,
                    },
                    Err(error) => ReleaseHint {
                        error: Some(error.describe(driver.display_name())),
                        ..ReleaseHint::default()
                    },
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
    let Some((driver, source)) = driver_and_source(engine, agent) else {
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

    let root = source.root()?;
    let emitter = |version: String| InstallEmitter {
        engine,
        driver,
        version,
        actor,
    };
    match source {
        Source::Pinned(spec) => {
            if spec.archive.is_none() {
                return Err(InstallError::UnavailablePlatform);
            }
            check_target(expected, spec.version)?;
            let events = emitter(spec.version.to_owned());
            let base = spec.download_source(&root);
            if automatic {
                spec.install_newer(&root, &base, |event| events.emit(event))
                    .await?;
            } else {
                spec.install(&root, &base, false, |event| events.emit(event))
                    .await?;
            }
        }
        Source::Upstream(spec) => {
            if !spec.supported() {
                return Err(InstallError::UnavailablePlatform);
            }
            let release = match expected {
                Some(version) => (spec.release)(version.clone()).await?,
                None => (spec.latest)().await?,
            };
            let version = release.version().to_string();
            check_target(expected, &version)?;
            let events = emitter(version);
            spec.install(&root, &release, automatic, driver.display_name(), |event| {
                events.emit(event)
            })
            .await?;
        }
    }
    Ok(())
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
    let Some((_, source)) = driver_and_source(engine, agent) else {
        return Err(InstallError::InvalidInstall(
            "unknown managed coding agent".into(),
        ));
    };
    let root = source.root()?;
    match source {
        Source::Pinned(spec) => spec.remove(&root)?,
        Source::Upstream(spec) => spec.remove(&root)?,
    }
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
        if let Some(legacy) = self.driver.pinned_install_event(&event, self.actor.clone()) {
            emit(self.engine, legacy).await;
        }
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
        if let Some(root) =
            Source::for_driver(driver.as_ref()).and_then(|source| source.root().ok())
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
