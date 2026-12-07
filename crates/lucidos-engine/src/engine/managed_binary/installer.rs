//! The owner's managed install, shared by all workspaces on this machine.
//! Disk and advisory locks are authoritative across engine restarts/processes.
use super::*;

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
    /// The installed binary is older than the pin.
    pub update_pending: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Attempt {
    in_progress: bool,
    error: Option<String>,
}

pub const BUSY_RECHECK: Duration = Duration::from_millis(500);

pub struct InstallSpec {
    pub display_name: &'static str,
    pub layout: BinaryLayout,
    pub version: &'static str,
    pub archive: Option<ReleaseArchive<'static>>,
    pub download_base_url: fn() -> String,
    pub root_path: fn(&Path) -> PathBuf,
    pub fixture_subpath: &'static str,
    pub remove_subdirectory: Option<&'static str>,
    pub path_pref_key: &'static str,
    pub install_first: &'static str,
}

pub enum InstallEvent {
    Started { updating: bool },
    Progress(DownloadProgress),
    Finished(Result<String, String>),
}

impl InstallSpec {
    pub fn error_message(&self, error: &InstallError) -> String {
        error.describe(self.display_name)
    }

    #[cfg(feature = "e2e-test-hooks")]
    fn fixture_root(&self) -> Option<PathBuf> {
        std::env::var_os("LUCIDOS_WORKSPACE")
            .map(|workspace| PathBuf::from(workspace).join(self.fixture_subpath))
    }

    pub fn root(&self) -> Result<PathBuf, InstallError> {
        #[cfg(feature = "e2e-test-hooks")]
        if let Some(root) = self.fixture_root() {
            return Ok(root);
        }

        lucidos_home::path()
            .map(|home| (self.root_path)(&home))
            .ok_or_else(|| InstallError::InvalidInstall("HOME is not set".into()))
    }

    pub fn download_source(&self, _root: &Path) -> String {
        #[cfg(feature = "e2e-test-hooks")]
        if let Ok(url) = fs::read_to_string(_root.join("fixture-source")) {
            return url.trim().to_owned();
        }
        (self.download_base_url)()
    }

    pub fn fixture_provider_available(&self, _root: &Path) -> Option<bool> {
        #[cfg(feature = "e2e-test-hooks")]
        if self.fixture_root().as_deref() == Some(_root) {
            return Some(_root.join("fixture-provider-ready").is_file());
        }
        None
    }

    pub fn is_pinned(&self, binary: &InstalledBinary) -> bool {
        self.archive
            .as_ref()
            .is_some_and(|archive| binary.matches(archive))
    }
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

#[cfg(any(test, feature = "test-support"))]
pub fn begin(root: &Path) -> Result<impl Drop, InstallError> {
    let lock = operation_lock(root)?;
    mark_in_progress(root)?;
    Ok(lock)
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

fn busy(root: &Path) -> bool {
    let Ok(file) = File::open(root.join(".operation.lock")) else {
        return false;
    };
    FileExt::try_lock_shared(&file).is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
}

pub(crate) fn operation_status(root: &Path, display_name: &str) -> (bool, Option<String>) {
    let attempt = fs::read(root.join("attempt.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Attempt>(&bytes).ok())
        .unwrap_or_default();
    let active = busy(root);
    let error = if attempt.in_progress && !active {
        Some(format!(
            "{display_name} installation was interrupted. Retry Install."
        ))
    } else {
        attempt.error
    };
    (active, error)
}

/// Reads never create state. A stale journal with no live lock is a retryable
/// interruption, not an install which can stay stuck after a restart.
impl InstallSpec {
    pub fn status(
        &self,
        root: &Path,
        override_path: Option<&str>,
        provider: bool,
        platform: bool,
    ) -> Status {
        let binary = self.resolve(root, override_path);
        let (active, last_error) = operation_status(root, self.display_name);
        let last_error = match &binary {
            Err(error) => Some(self.error_message(error)),
            _ => last_error,
        };
        let binary = binary.ok().flatten();
        let update_pending = override_path.is_none()
            && self
                .layout
                .installed(root)
                .is_ok_and(|binary| binary.is_some_and(|binary| !self.is_pinned(&binary)));
        let installed_version = binary.as_ref().and_then(|b| b.version.clone()).or_else(|| {
            override_path
                .is_none()
                .then(|| {
                    self.layout
                        .installed(root)
                        .ok()
                        .flatten()
                        .map(|binary| binary.version)
                })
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
            pinned_version: self.version,
            archive_size_bytes: self.archive.as_ref().map(|p| p.size_bytes),
            source_host: reqwest::Url::parse(&(self.download_base_url)())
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
}

pub struct Binary {
    pub path: PathBuf,
    pub version: Option<String>,
}

impl From<InstalledBinary> for Binary {
    fn from(installed: InstalledBinary) -> Self {
        Self {
            path: installed.binary,
            version: Some(installed.version),
        }
    }
}

impl InstallSpec {
    fn overridden(&self, raw: &str) -> Result<Binary, InstallError> {
        let path = crate::runtime::spawn_env::resolve_binary_override(
            raw,
            &format!("{} (`{}`)", self.display_name, self.layout.executable),
            self.path_pref_key,
        )
        .map_err(|e| InstallError::InvalidInstall(e.to_string()))?;
        Ok(Binary {
            path,
            version: None,
        })
    }

    /// Resolve the override or the managed binary at the pin.
    ///
    /// An explicit override never falls back to managed or PATH. Managed callers
    /// receive the immutable versioned path, never the mutable `current` link.
    pub fn resolve(
        &self,
        root: &Path,
        override_path: Option<&str>,
    ) -> Result<Option<Binary>, InstallError> {
        match override_path {
            Some(raw) => self.overridden(raw).map(Some),
            None => Ok(self
                .layout
                .installed(root)?
                .filter(|binary| self.is_pinned(binary))
                .map(Binary::from)),
        }
    }

    /// Resolve the override or the installed managed binary.
    pub fn resolve_installed(
        &self,
        root: &Path,
        override_path: Option<&str>,
    ) -> Result<Option<Binary>, InstallError> {
        match override_path {
            Some(raw) => self.overridden(raw).map(Some),
            None => Ok(self.layout.installed(root)?.map(Binary::from)),
        }
    }

    pub async fn install<F, Fut>(
        &self,
        root: &Path,
        base: &str,
        updating: bool,
        emit: F,
    ) -> Result<InstalledBinary, InstallError>
    where
        F: FnMut(InstallEvent) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        self.install_pin(root, base, updating, false, emit).await
    }

    pub(crate) async fn install_newer<F, Fut>(
        &self,
        root: &Path,
        base: &str,
        emit: F,
    ) -> Result<InstalledBinary, InstallError>
    where
        F: FnMut(InstallEvent) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        self.install_pin(root, base, true, true, emit).await
    }

    async fn install_pin<F, Fut>(
        &self,
        root: &Path,
        base: &str,
        updating: bool,
        only_newer: bool,
        emit: F,
    ) -> Result<InstalledBinary, InstallError>
    where
        F: FnMut(InstallEvent) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let _lock = operation_lock(root)?;
        if updating {
            let binary = self
                .layout
                .installed(root)?
                .ok_or_else(|| InstallError::InvalidInstall(self.install_first.into()))?;
            if self.is_pinned(&binary) || (only_newer && !newer_than(self.version, &binary.version))
            {
                return Ok(binary);
            }
        }
        let artifact = InstallArtifact::Pinned {
            base,
            archive: self.archive.as_ref(),
        };
        run_install(
            root,
            self.layout,
            self.display_name,
            updating,
            artifact,
            emit,
        )
        .await
    }

    pub fn remove(&self, root: &Path) -> Result<(), InstallError> {
        let _lock = operation_lock(root)?;
        self.layout.remove(root)?;
        if let Some(subdirectory) = self.remove_subdirectory {
            match fs::remove_dir_all(root.join(subdirectory)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        save(root, &Attempt::default())
    }

    /// An existing managed tree authorizes a pin update. A missing tree still
    /// requires the owner's Install in Settings. A turn that meets another install
    /// waits for it, then looks again. The returned path stays valid across later
    /// updates. Overrides are untouched.
    pub async fn ensure_pinned_before_turn<F, Fut>(
        &self,
        root: &Path,
        override_path: Option<&str>,
        mut emit: F,
    ) -> Result<Binary, InstallError>
    where
        F: FnMut(InstallEvent) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        while override_path.is_none() {
            let previous = self
                .layout
                .installed(root)?
                .ok_or_else(|| InstallError::InvalidInstall(self.install_first.into()))?;
            if self.is_pinned(&previous) {
                break;
            }
            match self
                .install(root, &self.download_source(root), true, &mut emit)
                .await
            {
                Err(InstallError::Busy) => tokio::time::sleep(BUSY_RECHECK).await,
                outcome => {
                    outcome?;
                }
            }
        }
        self.resolve(root, override_path)?.ok_or_else(|| {
            InstallError::InvalidInstall(format!("{} is not installed", self.display_name))
        })
    }
}

enum InstallArtifact<'a> {
    Pinned {
        base: &'a str,
        archive: Option<&'a ReleaseArchive<'static>>,
    },
    Resolved(&'a ResolvedRelease),
}

/// Both entry points hold the same operation lock across journal writes and publication.
async fn run_install<F, Fut>(
    root: &Path,
    layout: BinaryLayout,
    display_name: &str,
    updating: bool,
    artifact: InstallArtifact<'_>,
    mut emit: F,
) -> Result<InstalledBinary, InstallError>
where
    F: FnMut(InstallEvent) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    mark_in_progress(root)?;
    emit(InstallEvent::Started { updating }).await;
    let (send, mut receive) = tokio::sync::mpsc::channel(1);
    let notify = |progress| {
        let _ = send.try_send(progress);
    };
    let mut download = std::pin::pin!(async {
        match artifact {
            InstallArtifact::Pinned { base, archive } => {
                layout
                    .install_release(
                        root,
                        base,
                        archive.ok_or(InstallError::UnavailablePlatform)?,
                        notify,
                    )
                    .await
            }
            InstallArtifact::Resolved(release) => {
                layout.install_resolved(root, release, notify).await
            }
        }
    });
    let result = loop {
        tokio::select! {
            result = &mut download => break result,
            Some(progress) = receive.recv() => emit(InstallEvent::Progress(progress)).await,
        }
    };
    let outcome = result
        .as_ref()
        .map(|binary| binary.version.clone())
        .map_err(|error| error.describe(display_name));
    let journaled = save(
        root,
        &Attempt {
            in_progress: false,
            error: outcome.as_ref().err().cloned(),
        },
    );
    let outcome = match (outcome, &journaled) {
        (Ok(_), Err(error)) => Err(error.describe(display_name)),
        (outcome, _) => outcome,
    };
    emit(InstallEvent::Finished(outcome)).await;
    match (result, journaled) {
        (Ok(_), Err(journal)) => Err(journal),
        (Err(failure), Err(journal)) => {
            crate::log_legacy!(
                "[{display_name}] the install journal could not record a failed install: {journal}"
            );
            Err(failure)
        }
        (result, Ok(())) => result,
    }
}

impl UpstreamSpec {
    pub(crate) async fn install<F, Fut>(
        &self,
        root: &Path,
        release: &ResolvedRelease,
        require_managed: bool,
        display_name: &str,
        emit: F,
    ) -> Result<(), InstallError>
    where
        F: FnMut(InstallEvent) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let _lock = operation_lock(root)?;
        let current = self.layout.installed(root);
        // An auto-update never installs following a concurrent removal. A
        // manual install can repair a damaged managed copy.
        let current = match current {
            Ok(current) => current,
            Err(error) if require_managed => return Err(error),
            Err(_) => None,
        };
        if require_managed && current.is_none() {
            return Ok(());
        }
        if current.as_ref().is_some_and(|binary| {
            release.matches(binary)
                || semver::Version::parse(&binary.version)
                    .is_ok_and(|version| version.cmp_precedence(release.version()).is_gt())
        }) {
            return Ok(());
        }
        run_install(
            root,
            self.layout,
            display_name,
            current.is_some(),
            InstallArtifact::Resolved(release),
            emit,
        )
        .await
        .map(|_| ())
    }

    pub(crate) fn remove(&self, root: &Path) -> Result<(), InstallError> {
        let _lock = operation_lock(root)?;
        self.layout.remove(root)?;
        save(root, &Attempt::default())
    }
}

pub(crate) fn newer_than(latest: &str, installed: &str) -> bool {
    semver::Version::parse(latest)
        .ok()
        .zip(semver::Version::parse(installed).ok())
        .is_some_and(|(latest, installed)| latest.cmp_precedence(&installed).is_gt())
}
