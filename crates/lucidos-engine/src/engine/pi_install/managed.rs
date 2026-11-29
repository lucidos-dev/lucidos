//! The owner's managed install, shared by all workspaces on this machine.
//! Disk and advisory locks are authoritative across engine restarts/processes.
use super::*;
use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::thread_events::MessageOrigin;
use crate::runtime::intelligence_ladder::ModelRoutes;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    NotInstalled,
    Installing,
    Installed,
    UnavailableOnThisPlatform,
    ProviderMissing,
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub state: State,
    pub pinned_version: &'static str,
    pub archive_size_bytes: Option<u64>,
    pub source_host: String,
    pub installed_version: Option<String>,
    pub last_error: Option<String>,
    pub unmanaged: bool,
    pub path: Option<PathBuf>,
    /// The managed pi is older than the pin. The next Pi turn fetches the pin.
    pub update_pending: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Attempt {
    in_progress: bool,
    error: Option<String>,
}

/// The folder under [`root`] that holds one pi profile per thread.
pub const PROFILES_DIR: &str = lucidos_home::MANAGED_PI_PROFILES_DIR;

/// How often a Pi turn looks again while another install holds the lock.
pub(super) const BUSY_RECHECK: std::time::Duration = std::time::Duration::from_millis(500);

#[cfg(feature = "e2e-test-hooks")]
fn fixture_root() -> Option<PathBuf> {
    // The harness engine shares HOME with the owner, but launches with its own workspace.
    std::env::var_os("LUCIDOS_WORKSPACE")
        .map(|workspace| PathBuf::from(workspace).join(".lucidos/e2e-pi-install"))
}

pub fn root() -> Result<PathBuf, InstallError> {
    #[cfg(feature = "e2e-test-hooks")]
    if let Some(root) = fixture_root() {
        return Ok(root);
    }

    lucidos_home::path()
        .map(|home| lucidos_home::managed_pi_dir_in(&home))
        .ok_or_else(|| InstallError::InvalidInstall("HOME is not set".into()))
}

pub fn download_source(_root: &Path) -> String {
    #[cfg(feature = "e2e-test-hooks")]
    if let Ok(url) = fs::read_to_string(_root.join("fixture-source")) {
        return url.trim().to_owned();
    }
    pin::download_base_url()
}

pub async fn settings_provider_available(_root: &Path, routes: &ModelRoutes) -> bool {
    #[cfg(feature = "e2e-test-hooks")]
    if fixture_root().as_deref() == Some(_root) {
        return _root.join("fixture-provider-ready").is_file();
    }
    provider_available(routes).await
}

fn operation_lock(root: &Path) -> Result<RootLock, InstallError> {
    super::lock_named(root, ".operation.lock")
}

fn save(root: &Path, attempt: &Attempt) -> Result<(), InstallError> {
    let mut temp = tempfile::NamedTempFile::new_in(root)?;
    use std::io::Write;
    temp.write_all(
        &serde_json::to_vec(attempt).map_err(|e| InstallError::InvalidInstall(e.to_string()))?,
    )?;
    temp.as_file().sync_all()?;
    temp.persist(root.join("attempt.json"))
        .map_err(|e| InstallError::Io(e.error))?;
    File::open(root)?.sync_all()?;
    Ok(())
}

fn mark_in_progress(root: &Path) -> Result<(), InstallError> {
    save(
        root,
        &Attempt {
            in_progress: true,
            error: None,
        },
    )
}

/// Another install in flight, as a test sees it: the lock held and the journal open.
#[cfg(test)]
pub(super) fn begin(root: &Path) -> Result<RootLock, InstallError> {
    let lock = operation_lock(root)?;
    mark_in_progress(root)?;
    Ok(lock)
}

fn busy(root: &Path) -> bool {
    let Ok(file) = File::open(root.join(".operation.lock")) else {
        return false;
    };
    FileExt::try_lock_shared(&file).is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
}

/// Reads never create state. A stale journal with no live lock is a retryable
/// interruption, not an install which can stay stuck after a restart.
pub fn status(root: &Path, override_path: Option<&str>, provider: bool, platform: bool) -> Status {
    let attempt = fs::read(root.join("attempt.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Attempt>(&bytes).ok())
        .unwrap_or_default();
    let binary = resolve(root, override_path);
    let active = busy(root);
    let last_error = match &binary {
        Err(error) => Some(error.to_string()),
        _ if attempt.in_progress && !active => {
            Some("Pi installation was interrupted. Retry Install.".into())
        }
        _ => attempt.error,
    };
    let binary = binary.ok().flatten();
    let update_pending = override_path.is_none()
        && installed(root).is_ok_and(|pi| pi.is_some_and(|pi| !pi.is_pinned()));
    let installed_version = binary.as_ref().and_then(|b| b.version.clone()).or_else(|| {
        override_path
            .is_none()
            .then(|| installed(root).ok().flatten().map(|pi| pi.version))
            .flatten()
    });
    Status {
        state: if !platform {
            State::UnavailableOnThisPlatform
        } else if active {
            State::Installing
        } else if !provider {
            State::ProviderMissing
        } else if binary.is_some() || update_pending {
            State::Installed
        } else {
            State::NotInstalled
        },
        pinned_version: pin::VERSION,
        archive_size_bytes: pin::for_target().map(|p| p.size_bytes),
        source_host: reqwest::Url::parse(&pin::download_base_url())
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default(),
        installed_version,
        path: binary.map(|b| b.path),
        last_error,
        unmanaged: override_path.is_some(),
        update_pending,
    }
}

pub struct Binary {
    pub path: PathBuf,
    pub version: Option<String>,
}

impl From<InstalledPi> for Binary {
    fn from(pi: InstalledPi) -> Self {
        Self {
            path: pi.binary,
            version: Some(pi.version),
        }
    }
}

fn overridden(raw: &str) -> Result<Binary, InstallError> {
    let path = crate::runtime::spawn_env::resolve_binary_override(
        raw,
        "Pi (`pi`)",
        crate::core::prefs::CODING_AGENT_PI_PATH.key(),
    )
    .map_err(|e| InstallError::InvalidInstall(e.to_string()))?;
    Ok(Binary {
        path,
        version: None,
    })
}

/// The pi a turn runs: the override, else the managed pi at the pin.
///
/// An explicit override never falls back to managed or PATH. Managed callers
/// receive the immutable versioned path, never the mutable `current` link.
pub fn resolve(root: &Path, override_path: Option<&str>) -> Result<Option<Binary>, InstallError> {
    match override_path {
        Some(raw) => overridden(raw).map(Some),
        None => Ok(installed(root)?
            .filter(InstalledPi::is_pinned)
            .map(Binary::from)),
    }
}

/// The pi that runs as it is: the override, else the managed pi, at the pin or older.
pub fn resolve_installed(
    root: &Path,
    override_path: Option<&str>,
) -> Result<Option<Binary>, InstallError> {
    match override_path {
        Some(raw) => overridden(raw).map(Some),
        None => Ok(installed(root)?.map(Binary::from)),
    }
}

/// True when any configured Lucidos provider serves at least one model on Pi's menu
/// (ADR 0836).
pub async fn provider_available(routes: &ModelRoutes) -> bool {
    if routes.configured.is_empty() {
        return false;
    }
    let menu = crate::llm::coding_agent_models::pi_model_options();
    let candidates: Vec<_> = match routes.registry.read() {
        Ok(registry) => registry
            .iter()
            .filter(|(model, row)| {
                row.successor.is_none() && menu.iter().any(|opt| opt.value == **model)
            })
            .flat_map(|(model, row)| {
                row.routes
                    .iter()
                    .filter(|r| routes.configured.contains(&r.provider))
                    .map(|r| (r.provider, model.clone(), r.wire_id.clone()))
            })
            .collect(),
        Err(_) => return false,
    };
    for (provider_kind, model, wire) in candidates {
        match &routes.provider {
            Some(provider)
                if !provider
                    .route_available(provider_kind, &model, &wire)
                    .await
                    .unwrap_or(false) => {}
            _ => return true,
        }
    }
    false
}

/// A managed pi older than the pin counts: its next turn fetches the pin.
pub async fn usable(root: &Path, override_path: Option<&str>, routes: &ModelRoutes) -> bool {
    resolve_installed(root, override_path).is_ok_and(|binary| binary.is_some())
        && settings_provider_available(root, routes).await
}

const INSTALL_FIRST: &str = "Install Pi in Settings → Coding agents before starting a Pi thread";

pub async fn install(
    root: &Path,
    base: &str,
    updating: bool,
    bus: &EventBus,
    actor: Option<MessageOrigin>,
) -> Result<InstalledPi, InstallError> {
    let _lock = operation_lock(root)?;
    if updating {
        // INVARIANT: Looked at again under the lock. A Remove since the turn's own look
        // ends the update, so only the owner's Install fills an empty tree.
        match installed(root)? {
            None => return Err(InstallError::InvalidInstall(INSTALL_FIRST.into())),
            Some(pi) if pi.is_pinned() => return Ok(pi),
            Some(_) => {}
        }
    }
    mark_in_progress(root)?;
    bus.emit_or_log(
        BusEvent::System(SystemEvent::PiInstallStarted {
            version: pin::VERSION.into(),
            updating,
            actor: actor.clone(),
        }),
        "[Pi] PiInstallStarted",
    )
    .await;
    // INVARIANT: Nothing returns between `PiInstallStarted` and this event. A client
    // shows the download as running until a terminal event arrives.
    let result = download_and_journal(root, base, bus).await;
    let event = match &result {
        Ok(pi) => SystemEvent::PiInstalled {
            version: pi.version.clone(),
            actor,
        },
        Err(error) => SystemEvent::PiInstallFailed {
            error: error.to_string(),
            actor,
        },
    };
    bus.emit_or_log(BusEvent::System(event), "[Pi] install finished")
        .await;
    result
}

/// The work between `PiInstallStarted` and its terminal event. Every failure
/// here is the returned error, which [`install`] turns into that event.
async fn download_and_journal(
    root: &Path,
    base: &str,
    bus: &EventBus,
) -> Result<InstalledPi, InstallError> {
    let (send, mut receive) = tokio::sync::mpsc::channel(1);
    let mut download = std::pin::pin!(super::install(root, base, |progress| {
        let _ = send.try_send(progress);
    }));
    let result = loop {
        tokio::select! {
            result = &mut download => break result,
            Some(progress) = receive.recv() => {
                bus.emit_or_log(BusEvent::System(SystemEvent::PiDownloadProgressed {
                    downloaded_bytes: progress.downloaded_bytes, total_bytes: progress.total_bytes,
                }), "[Pi] PiDownloadProgressed").await;
            }
        }
    };
    let journaled = save(
        root,
        &Attempt {
            in_progress: false,
            error: result.as_ref().err().map(ToString::to_string),
        },
    );
    match (result, journaled) {
        (Ok(_), Err(journal)) => Err(journal),
        (Err(failure), Err(journal)) => {
            crate::log_legacy!(
                "[Pi] the install journal could not record a failed install: {}",
                journal
            );
            Err(failure)
        }
        (result, Ok(())) => result,
    }
}

pub fn remove(root: &Path) -> Result<(), InstallError> {
    let _lock = operation_lock(root)?;
    super::remove(root)?;
    match fs::remove_dir_all(root.join(PROFILES_DIR)) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    save(root, &Attempt::default())
}

/// An existing managed tree authorizes a pin update. A missing tree still
/// requires the owner's Install in Settings. A turn that meets another install
/// waits for it, then looks again. The returned path stays valid across later
/// updates. Overrides are untouched.
pub async fn ensure_pinned_before_turn(
    root: &Path,
    override_path: Option<&str>,
    bus: &EventBus,
) -> Result<Binary, InstallError> {
    while override_path.is_none() {
        let previous =
            installed(root)?.ok_or_else(|| InstallError::InvalidInstall(INSTALL_FIRST.into()))?;
        if previous.is_pinned() {
            break;
        }
        match install(root, &download_source(root), true, bus, None).await {
            Err(InstallError::Busy) => tokio::time::sleep(BUSY_RECHECK).await,
            outcome => {
                outcome?;
            }
        }
    }
    resolve(root, override_path)?
        .ok_or_else(|| InstallError::InvalidInstall("Pi is not installed".into()))
}
