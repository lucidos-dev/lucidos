//! Workspace update controls over the host's shared managed coding agents.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::core::{
    preference_catalog::{CODING_AGENT_AUTO_UPDATE, CODING_AGENT_SKIPPED_UPDATES},
    preferences::{try_read_pref_optional, PreferenceStore},
};
use crate::engine::event_bus::{BusEvent, EventEmitter, SystemEvent};
use crate::engine::managed_binary::{
    lock_named, newer_than, operation_status, InstallError, InstallEvent, InstallPolicy,
    OperationStatus, RecordedError, ResolvedRelease, RootLock, State, UpstreamSpec,
};
use crate::engine::thread_events::MessageOrigin;

/// Metadata for one coding agent that supports managed-binary updates.
#[derive(Clone)]
pub struct ManagedAgentSpec {
    pub id: String,
    pub display_name: String,
    pub binary_path_pref_key: &'static str,
    pub protocol_revision: Option<u32>,
    pub upstream: &'static UpstreamSpec,
}

/// Narrow host interface that `coding_agent_updates` needs from the engine.
#[async_trait::async_trait]
pub trait CodingAgentUpdateHost: Send + Sync + 'static {
    fn pool(&self) -> &sqlx::PgPool;
    fn event_bus(&self) -> &dyn EventEmitter;
    fn is_shutting_down(&self) -> bool;
    fn managed_agents(&self) -> Vec<ManagedAgentSpec>;
    fn managed_agent(&self, id: &str) -> Option<ManagedAgentSpec> {
        self.managed_agents().into_iter().find(|a| a.id == id)
    }
    async fn detect_coding_agent_binary(
        &self,
        agent_id: &str,
        override_path: Option<&str>,
    ) -> crate::runtime::agent_runtime::AgentBinaryStatus;
    fn probe_managed_install_usable(
        &self,
        agent_id: &str,
        root: PathBuf,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'static>>;
}

#[async_trait::async_trait]
impl<H: CodingAgentUpdateHost> CodingAgentUpdateHost for Arc<H> {
    fn pool(&self) -> &sqlx::PgPool {
        (**self).pool()
    }
    fn event_bus(&self) -> &dyn EventEmitter {
        (**self).event_bus()
    }
    fn is_shutting_down(&self) -> bool {
        (**self).is_shutting_down()
    }
    fn managed_agents(&self) -> Vec<ManagedAgentSpec> {
        (**self).managed_agents()
    }
    fn managed_agent(&self, id: &str) -> Option<ManagedAgentSpec> {
        (**self).managed_agent(id)
    }
    async fn detect_coding_agent_binary(
        &self,
        agent_id: &str,
        override_path: Option<&str>,
    ) -> crate::runtime::agent_runtime::AgentBinaryStatus {
        (**self)
            .detect_coding_agent_binary(agent_id, override_path)
            .await
    }
    fn probe_managed_install_usable(
        &self,
        agent_id: &str,
        root: PathBuf,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'static>> {
        (**self).probe_managed_install_usable(agent_id, root)
    }
}

mod verdict_cache;
pub mod verdicts;
use verdict_cache::VerdictSource;
use verdicts::{target, HoldReason, Target, VerifiedFeed};

#[cfg(test)]
#[path = "coding_agent_updates/tests.rs"]
mod verdict_tests;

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
    /// The pending or installing replacement is for a withdrawn version and cannot be skipped.
    pub rollback: bool,
    pub last_error: Option<String>,
    pub provider_missing: bool,
    pub check_error: Option<String>,
}

/// Presentation and check timing only. Installs resolve their own descriptor.
#[derive(Default, Serialize, Deserialize)]
struct Cache {
    checked_at: Option<DateTime<Utc>>,
    #[serde(default)]
    source: CheckedSource,
    hints: BTreeMap<String, ReleaseHint>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum CheckedSource {
    #[default]
    Upstream,
    Verdicts {
        error: Option<String>,
    },
}

impl Cache {
    fn is_fresh(&self, verdicts: Option<VerdictSource<'_>>) -> bool {
        self.checked_at
            .and_then(|time| (Utc::now() - time).to_std().ok())
            .is_some_and(|age| age < CACHE_TTL)
            && match (&self.source, verdicts) {
                (CheckedSource::Upstream, None) => true,
                (CheckedSource::Verdicts { error: None }, Some(source)) => {
                    matches!(source.cached(), Ok(Some(_)))
                }
                _ => false,
            }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct ReleaseHint {
    version: Option<String>,
    size_bytes: Option<u64>,
    error: Option<String>,
    #[serde(default)]
    unavailable: bool,
    #[serde(skip)]
    rollback: bool,
}

impl ReleaseHint {
    fn failed(error: InstallError, name: &str) -> Self {
        Self {
            unavailable: matches!(error, InstallError::UnavailablePlatform),
            error: Some(error.describe(name)),
            ..Self::default()
        }
    }

    fn from_verdict(
        feed: &VerifiedFeed,
        spec: &UpstreamSpec,
        agent: &str,
        revision: Option<u32>,
        installed: Option<&Version>,
    ) -> Result<Self, InstallError> {
        let (decision, _, _) = verdict_target(feed, spec, agent, revision, installed)?;
        let error = decision
            .hold
            .map(|(version, reason)| match (reason, decision.withdrawal) {
                (HoldReason::Withdrawn, Some(reason)) => {
                    format!("Version {version} was withdrawn: {reason}")
                }
                (HoldReason::Withdrawn, None) => format!("Version {version} was withdrawn"),
                (HoldReason::NeedsNewerLucidos, _) => {
                    format!("Version {version} needs a newer Lucidos version")
                }
                (HoldReason::NotVerified, _) => {
                    format!("Version {version} is not verified for this platform yet")
                }
                (HoldReason::VerdictsUnavailable, _) => {
                    format!("No verdicts are available for version {version}")
                }
            });
        Ok(Self {
            version: decision.version.map(ToString::to_string),
            size_bytes: decision.size_bytes,
            error,
            rollback: decision.withdrawal.is_some(),
            ..Self::default()
        })
    }
}

fn verdict_target<'a>(
    feed: &'a VerifiedFeed,
    spec: &UpstreamSpec,
    agent: &str,
    revision: Option<u32>,
    installed: Option<&'a Version>,
) -> Result<(Target<'a>, u32, &'static str), InstallError> {
    let platform = spec.platform.ok_or(InstallError::UnavailablePlatform)?;
    let revision = revision
        .ok_or_else(|| InstallError::Metadata("missing driver protocol revision".into()))?;
    Ok((
        target(agent, installed, None, revision, platform, None, Some(feed)),
        revision,
        platform,
    ))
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

fn pending_flags(
    state: State,
    source: &str,
    installed: Option<&str>,
    latest: Option<&str>,
    hint_rollback: bool,
) -> (bool, bool) {
    let replacement = source != "override"
        && latest
            .zip(installed)
            .is_some_and(|(latest, installed)| hint_rollback || newer_than(latest, installed));
    let update_pending = state == State::Installed && replacement;
    let rollback =
        hint_rollback && matches!(state, State::Installed | State::Installing) && replacement;
    (update_pending, rollback)
}

/// Whether a recorded install error still concerns what is installed now. It
/// does until something works, then only for the update it was about.
fn error_matters(
    error: &RecordedError,
    state: State,
    source: &str,
    update_pending: bool,
    latest: Option<&str>,
) -> bool {
    if state != State::Installed {
        return source != "override";
    }
    source == "managed"
        && update_pending
        && error
            .version
            .as_deref()
            .is_none_or(|version| Some(version) == latest)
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

pub fn supported(engine: &dyn CodingAgentUpdateHost, id: &str) -> bool {
    engine.managed_agent(id).is_some()
}

struct StatusHints {
    cache: Cache,
    verdicts: Option<Result<Option<VerifiedFeed>, InstallError>>,
}

impl StatusHints {
    fn for_agent(
        &self,
        driver: &ManagedAgentSpec,
        fixture: bool,
        binary: &crate::runtime::agent_runtime::AgentBinaryStatus,
    ) -> Option<ReleaseHint> {
        let id = driver.id.as_str();
        let spec = driver.upstream;
        let Some(verdicts) = self.verdicts.as_ref().filter(|_| !fixture) else {
            return self.cache.hints.get(id).cloned();
        };
        if !spec.supported() || binary.source == "override" {
            return None;
        }
        let installed = binary
            .version
            .as_deref()
            .filter(|_| binary.source == "managed")
            .and_then(|version| Version::parse(version).ok());
        let mut hint = match verdicts {
            Ok(Some(feed)) => ReleaseHint::from_verdict(
                feed,
                spec,
                id,
                driver.protocol_revision,
                installed.as_ref(),
            )
            .unwrap_or_else(|error| ReleaseHint::failed(error, &driver.display_name)),
            Ok(None) => ReleaseHint::default(),
            Err(error) => ReleaseHint {
                error: Some(error.describe(&driver.display_name)),
                ..ReleaseHint::default()
            },
        };
        if let CheckedSource::Verdicts { error: Some(error) } = &self.cache.source {
            hint.error = Some(error.clone());
        }
        Some(hint)
    }
}

pub async fn statuses(engine: &dyn CodingAgentUpdateHost) -> Result<Vec<AgentUpdateStatus>, Error> {
    let home = lucidos_home::path();
    let hints = StatusHints {
        cache: home.as_deref().map(read_cache).unwrap_or_default(),
        verdicts: home
            .as_deref()
            .and_then(VerdictSource::production)
            .map(VerdictSource::cached),
    };
    let skipped = skipped_from(
        CODING_AGENT_SKIPPED_UPDATES
            .try_read(engine.pool())
            .await?
            .as_deref(),
    )?;
    let agents = engine.managed_agents();
    futures::future::join_all(
        agents
            .iter()
            .map(|driver| status_for(engine, driver, &hints, &skipped)),
    )
    .await
    .into_iter()
    .collect()
}

async fn status_for(
    engine: &dyn CodingAgentUpdateHost,
    driver: &ManagedAgentSpec,
    hints: &StatusHints,
    skipped: &Skipped,
) -> Result<AgentUpdateStatus, Error> {
    let id = driver.id.as_str();
    let spec = driver.upstream;
    let override_path = try_read_pref_optional(engine.pool(), driver.binary_path_pref_key).await?;
    let root = spec.root();
    let provider_probe = root
        .as_ref()
        .ok()
        .map(|root| engine.probe_managed_install_usable(id, root.clone()));
    let (binary, provider_available) = tokio::join!(
        engine.detect_coding_agent_binary(id, override_path.as_deref()),
        probe_provider(async move {
            match provider_probe {
                Some(fut) => fut.await,
                None => false,
            }
        }),
    );
    let fixture = root
        .as_ref()
        .is_ok_and(|root| spec.uses_fixture_source(root));
    let (operation, root_error) = match root {
        Ok(root) => (operation_status(&root, &driver.display_name), None),
        Err(error) => (
            OperationStatus::default(),
            Some(error.describe(&driver.display_name)),
        ),
    };
    let hint = hints.for_agent(driver, fixture, &binary);
    let state = install_state(
        operation.active,
        binary.valid,
        spec.supported(),
        hint.as_ref(),
    );
    let rollback = hint.as_ref().is_some_and(|hint| hint.rollback);
    let (latest, size, check_error) = hint
        .map(|hint| (hint.version, hint.size_bytes, hint.error))
        .unwrap_or_default();
    let (update_pending, rollback) = pending_flags(
        state,
        binary.source,
        binary.version.as_deref(),
        latest.as_deref(),
        rollback,
    );
    let recorded_error = operation
        .error
        .filter(|error| {
            error_matters(
                error,
                state,
                binary.source,
                update_pending,
                latest.as_deref(),
            )
        })
        .map(|error| error.message);
    let skipped = !rollback
        && latest
            .as_deref()
            .and_then(|version| Version::parse(version).ok())
            .as_ref()
            .is_some_and(|version| skipped.get(id) == Some(version));
    Ok(AgentUpdateStatus {
        agent: id.to_owned(),
        state,
        source: binary.source,
        path: binary.path.map(PathBuf::from),
        installed_version: binary.version,
        latest_version: latest,
        archive_size_bytes: size,
        source_host: spec.source_host.to_owned(),
        update_pending,
        skipped,
        rollback,
        last_error: binary.error.or(root_error).or(recorded_error),
        provider_missing: provider_available != Some(true),
        check_error: check_error.or_else(|| {
            provider_available.is_none().then(|| {
                format!(
                    "Checking {} provider readiness timed out",
                    driver.display_name
                )
            })
        }),
    })
}

fn skipped_from(stored: Option<&str>) -> Result<Skipped, serde_json::Error> {
    stored.map_or_else(|| Ok(Skipped::new()), serde_json::from_str)
}

pub async fn skip(
    engine: &dyn CodingAgentUpdateHost,
    versions: &[AgentVersion],
) -> Result<(), Error> {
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

fn read_cache(home: &Path) -> Cache {
    let path = lucidos_home::coding_agent_updates_cache_path_in(home);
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

pub async fn check(engine: &dyn CodingAgentUpdateHost, force: bool) -> Result<(), Error> {
    let home = lucidos_home::ensure()?;
    let _lock = lock_named(&home, lucidos_home::CODING_AGENT_UPDATES_LOCK)?;
    let verdicts = VerdictSource::production(&home);
    if !force && read_cache(&home).is_fresh(verdicts) {
        return Ok(());
    }

    let (hints, verified) = tokio::join!(upstream_hints(engine, verdicts.is_some()), async {
        match verdicts {
            Some(source) => source.refresh().await.map(|_| ()),
            None => Ok(()),
        }
    });
    let cache = Cache {
        checked_at: Some(Utc::now()),
        source: if verdicts.is_some() {
            CheckedSource::Verdicts {
                error: verified
                    .as_ref()
                    .err()
                    .map(|error| error.describe("Coding agent")),
            }
        } else {
            CheckedSource::Upstream
        },
        hints,
    };
    let mut file = tempfile::NamedTempFile::new_in(&home)?;
    file.write_all(&serde_json::to_vec(&cache)?)?;
    file.persist(lucidos_home::coding_agent_updates_cache_path_in(&home))
        .map_err(|error| error.error)?;
    changed(engine).await;
    Ok(verified?)
}

async fn upstream_hints(
    engine: &dyn CodingAgentUpdateHost,
    signed_mode: bool,
) -> BTreeMap<String, ReleaseHint> {
    let agents = engine.managed_agents();
    futures::future::join_all(agents.into_iter().filter_map(|driver| {
        let spec = driver.upstream;
        if !spec.supported() {
            return None;
        }
        let root = spec.root();
        if signed_mode
            && !root
                .as_ref()
                .is_ok_and(|root| spec.uses_fixture_source(root))
        {
            return None;
        }
        Some(async move {
            let hint = match root {
                Ok(root) => spec.check_latest(&root).await,
                Err(error) => Err(error),
            };
            let hint = match hint {
                Ok(hint) => ReleaseHint {
                    version: Some(hint.version.to_string()),
                    size_bytes: Some(hint.size_bytes),
                    ..ReleaseHint::default()
                },
                Err(error) => ReleaseHint::failed(error, &driver.display_name),
            };
            (driver.id, hint)
        })
    }))
    .await
    .into_iter()
    .collect()
}

pub async fn install(
    engine: &dyn CodingAgentUpdateHost,
    agent: &str,
    expected: Option<&semver::Version>,
    actor: Option<MessageOrigin>,
) -> Result<(), InstallError> {
    let Some(driver) = engine.managed_agent(agent) else {
        return Err(InstallError::InvalidInstall(
            "unknown managed coding agent".into(),
        ));
    };
    let spec = driver.upstream;
    let automatic = actor.is_none();
    if engine.is_shutting_down() {
        return Err(InstallError::InvalidInstall(
            "Lucidos is shutting down".into(),
        ));
    }
    let override_path = try_read_pref_optional(engine.pool(), driver.binary_path_pref_key)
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
    let home = lucidos_home::path();
    let verdicts = home.as_deref().and_then(VerdictSource::production);
    let (release, policy) = resolve_install(
        spec,
        &root,
        agent,
        driver.protocol_revision,
        expected,
        automatic,
        verdicts,
    )
    .await?;
    let events = InstallEmitter {
        engine,
        agent_id: &driver.id,
        version: release.version().to_string(),
        actor,
    };
    spec.install(&root, &release, policy, &driver.display_name, |event| {
        events.emit(event)
    })
    .await
}

async fn resolve_install(
    spec: &UpstreamSpec,
    root: &Path,
    agent: &str,
    revision: Option<u32>,
    expected: Option<&Version>,
    automatic: bool,
    verdicts: Option<VerdictSource<'_>>,
) -> Result<(ResolvedRelease, InstallPolicy), InstallError> {
    let mut policy = InstallPolicy {
        require_managed: automatic,
        rollback_from: None,
        before_publish: None,
    };
    let release = match verdicts.filter(|_| !spec.uses_fixture_source(root)) {
        Some(source) => {
            let feed = source.refresh().await?;
            let installed = match spec.layout.installed(root) {
                Ok(binary) => binary
                    .map(|binary| binary.version.parse::<Version>())
                    .transpose()
                    .map_err(|error| InstallError::InvalidInstall(error.to_string()))?,
                Err(error) if automatic => return Err(error),
                Err(_) => None, // Manual installs can repair a damaged managed copy.
            };
            let (decision, revision, platform) =
                verdict_target(&feed, spec, agent, revision, installed.as_ref())?;
            let version = decision.version.ok_or_else(|| {
                InstallError::InvalidInstall("No verified release is available to install".into())
            })?;
            let artifact = feed
                .expected_artifact(agent, version, revision, platform)
                .ok_or_else(|| InstallError::Metadata("missing signed artifact".into()))?;
            let release =
                spec.resolve_from_verdict(version.clone(), &artifact.sha256, artifact.size_bytes)?;
            let target_version = version.clone();
            let expected_artifact = artifact.clone();
            if decision.withdrawal.is_some() {
                policy.rollback_from = installed;
                policy.require_managed = true;
            }
            let home = source.home().to_path_buf();
            let verify = source.verify_fn();
            let agent_id = agent.to_owned();
            policy.before_publish = Some(Box::new(move || {
                recheck_verdict_before_publish(
                    &home,
                    verify,
                    &agent_id,
                    &target_version,
                    revision,
                    platform,
                    &expected_artifact,
                )
            }));
            release
        }
        None => spec.resolve_release(root, expected).await?,
    };
    check_target(expected, &release.version().to_string())?;
    Ok((release, policy))
}

fn recheck_verdict_before_publish(
    home: &Path,
    verify: verdict_cache::Verify,
    agent: &str,
    version: &Version,
    revision: u32,
    platform: &str,
    expected: &verdicts::ArtifactDigest,
) -> Result<Option<RootLock>, InstallError> {
    let lock = verdict_cache::lock_publish(home)?;
    let feed = verdict_cache::read_verified(home, verify)?.ok_or_else(|| {
        InstallError::InvalidInstall("signed verdict feed is no longer cached".into())
    })?;
    if feed.expected_artifact(agent, version, revision, platform) == Some(expected) {
        return Ok(Some(lock));
    }
    if let Some(reason) = feed
        .feed()
        .agents
        .get(agent)
        .and_then(|verdicts| verdicts.withdrawal(version))
    {
        return Err(InstallError::InvalidInstall(format!(
            "Version {version} was withdrawn before activation: {reason}"
        )));
    }
    Err(InstallError::InvalidInstall(format!(
        "Version {version} is no longer verified in the signed verdict feed"
    )))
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
    engine: &dyn CodingAgentUpdateHost,
    agent: &str,
    actor: MessageOrigin,
) -> Result<(), InstallError> {
    let Some(driver) = engine.managed_agent(agent) else {
        return Err(InstallError::InvalidInstall(
            "unknown managed coding agent".into(),
        ));
    };
    let root = driver.upstream.root()?;
    driver.upstream.remove(&root)?;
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
    engine: &'a dyn CodingAgentUpdateHost,
    agent_id: &'a str,
    version: String,
    actor: Option<MessageOrigin>,
}

impl InstallEmitter<'_> {
    async fn emit(&self, event: InstallEvent) {
        let agent = self.agent_id.to_string();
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

async fn emit(engine: &dyn CodingAgentUpdateHost, event: SystemEvent) {
    engine
        .event_bus()
        .emit_or_log(BusEvent::System(event), "[CodingAgentUpdates]")
        .await;
}

async fn changed(engine: &dyn CodingAgentUpdateHost) {
    emit(engine, SystemEvent::CodingAgentUpdatesChanged).await;
}

fn may_auto_update(status: &AgentUpdateStatus) -> bool {
    status.source == "managed" && status.update_pending && !status.skipped
}

async fn auto_update(engine: &dyn CodingAgentUpdateHost) -> Result<(), Error> {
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

async fn scheduled_check(engine: &dyn CodingAgentUpdateHost) -> Result<(), Error> {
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
fn disk_state(engine: &dyn CodingAgentUpdateHost) -> Vec<Option<std::time::SystemTime>> {
    let mut paths = Vec::new();
    if let Some(home) = lucidos_home::path() {
        paths.push(lucidos_home::coding_agent_updates_cache_path_in(&home));
        paths.push(lucidos_home::coding_agent_verdicts_path_in(&home));
    }
    for driver in engine.managed_agents() {
        if let Ok(root) = driver.upstream.root() {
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

pub fn start<H: CodingAgentUpdateHost>(engine: &Arc<H>, e2e_test_hooks: bool) {
    // E2E engines exercise their explicit fixture sources and cannot update the
    // host's coding agents in the background.
    if e2e_test_hooks {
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
            match scheduled_check(engine.as_ref()).await {
                Ok(()) => {
                    if let Err(error) = auto_update(engine.as_ref()).await {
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
    let mut disk = disk_state(engine.as_ref());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(SHARED_STATE_INTERVAL).await;
            let Some(engine) = weak.upgrade() else {
                break;
            };
            let current = disk_state(engine.as_ref());
            if current != disk {
                disk = current;
                changed(engine.as_ref()).await;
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
            rollback: false,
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
    fn rollback_stays_set_while_installing_a_withdrawal_replacement() {
        assert_eq!(
            pending_flags(
                State::Installed,
                "managed",
                Some("2.1.331"),
                Some("2.1.330"),
                true
            ),
            (true, true)
        );
        assert_eq!(
            pending_flags(
                State::Installing,
                "managed",
                Some("2.1.331"),
                Some("2.1.330"),
                true
            ),
            (false, true)
        );
        assert_eq!(
            pending_flags(State::Installed, "managed", Some("2.1.331"), None, true),
            (false, false)
        );
        assert_eq!(
            pending_flags(
                State::Installing,
                "managed",
                Some("2.1.331"),
                Some("2.1.332"),
                false
            ),
            (false, false)
        );
        assert_eq!(
            pending_flags(
                State::Installed,
                "override",
                Some("2.1.331"),
                Some("2.1.330"),
                true
            ),
            (false, false)
        );
        assert_eq!(
            pending_flags(
                State::NotInstalled,
                "not-found",
                None,
                Some("2.1.330"),
                true
            ),
            (false, false)
        );
    }

    #[test]
    fn an_install_error_shows_only_while_it_still_matters() {
        use State::{Installed, NotInstalled, UnavailableOnThisPlatform};
        for (why, version, state, source, pending, shows) in [
            (
                "a failed first install",
                Some("1.1.0"),
                NotInstalled,
                "not-found",
                false,
                true,
            ),
            (
                "a first install with no version",
                None,
                NotInstalled,
                "not-found",
                false,
                true,
            ),
            (
                "an unsupported host",
                None,
                UnavailableOnThisPlatform,
                "not-found",
                false,
                true,
            ),
            (
                "the user's own path",
                Some("1.1.0"),
                Installed,
                "override",
                false,
                false,
            ),
            (
                "a binary on PATH",
                Some("1.1.0"),
                Installed,
                "path",
                true,
                false,
            ),
            (
                "a current managed copy",
                Some("1.1.0"),
                Installed,
                "managed",
                false,
                false,
            ),
            (
                "the update that failed",
                Some("1.1.0"),
                Installed,
                "managed",
                true,
                true,
            ),
            (
                "a later update",
                Some("1.0.9"),
                Installed,
                "managed",
                true,
                false,
            ),
            ("an old record", None, Installed, "managed", true, true),
        ] {
            let error = RecordedError {
                message: "checksum mismatch".into(),
                version: version.map(str::to_owned),
            };
            assert_eq!(
                error_matters(&error, state, source, pending, Some("1.1.0")),
                shows,
                "{why}"
            );
        }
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
