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
}

#[derive(Default, Serialize, Deserialize)]
struct Attempt {
    in_progress: bool,
    error: Option<String>,
    /// The version the attempt was for. Absent in a record an older engine wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

/// What the install record and lock say about the managed copy.
#[derive(Default)]
pub(crate) struct OperationStatus {
    pub active: bool,
    pub error: Option<RecordedError>,
}

pub(crate) struct RecordedError {
    pub message: String,
    pub version: Option<String>,
}

pub enum InstallEvent {
    Started { updating: bool },
    Progress(DownloadProgress),
    Finished(Result<String, String>),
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
    mark_in_progress(root, None)?;
    Ok(lock)
}

fn mark_in_progress(root: &Path, version: Option<String>) -> Result<(), InstallError> {
    save(
        root,
        &Attempt {
            in_progress: true,
            error: None,
            version,
        },
    )
}

fn busy(root: &Path) -> bool {
    let Ok(file) = File::open(root.join(".operation.lock")) else {
        return false;
    };
    FileExt::try_lock_shared(&file).is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
}

pub(crate) fn operation_status(root: &Path, display_name: &str) -> OperationStatus {
    let attempt = fs::read(root.join("attempt.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Attempt>(&bytes).ok())
        .unwrap_or_default();
    let active = busy(root);
    let message = if attempt.in_progress && !active {
        Some(format!(
            "{display_name} installation was interrupted. Retry Install."
        ))
    } else {
        attempt.error
    };
    OperationStatus {
        active,
        error: message.map(|message| RecordedError {
            message,
            version: attempt.version,
        }),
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

async fn run_install<F, Fut>(
    root: &Path,
    layout: BinaryLayout,
    display_name: &str,
    updating: bool,
    release: &ResolvedRelease,
    before_publish: Option<BeforePublish>,
    mut emit: F,
) -> Result<InstalledBinary, InstallError>
where
    F: FnMut(InstallEvent) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let version = Some(release.version().to_string());
    mark_in_progress(root, version.clone())?;
    emit(InstallEvent::Started { updating }).await;
    let (send, mut receive) = tokio::sync::mpsc::channel(1);
    let notify = |progress| {
        let _ = send.try_send(progress);
    };
    let mut download =
        std::pin::pin!(layout.install_resolved_checked(root, release, notify, before_publish));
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
            version,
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

fn remove_subdirectory(root: &Path, subdirectory: Option<&str>) -> Result<(), InstallError> {
    if let Some(subdirectory) = subdirectory {
        match fs::remove_dir_all(root.join(subdirectory)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub(crate) type BeforePublish = Box<dyn FnOnce() -> Result<Option<RootLock>, InstallError> + Send>;

pub(crate) struct InstallPolicy {
    pub require_managed: bool,
    pub rollback_from: Option<semver::Version>,
    pub before_publish: Option<BeforePublish>,
}

impl UpstreamSpec {
    pub(crate) async fn install<F, Fut>(
        &self,
        root: &Path,
        release: &ResolvedRelease,
        policy: InstallPolicy,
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
            Err(error) if policy.require_managed => return Err(error),
            Err(_) => None,
        };
        if policy.require_managed && current.is_none() {
            return Ok(());
        }
        if current.as_ref().is_some_and(|binary| {
            release.matches(binary)
                || semver::Version::parse(&binary.version).is_ok_and(|version| {
                    version.cmp_precedence(release.version()).is_gt()
                        && policy.rollback_from.as_ref() != Some(&version)
                })
        }) {
            return Ok(());
        }
        run_install(
            root,
            self.layout,
            display_name,
            current.is_some(),
            release,
            policy.before_publish,
            emit,
        )
        .await
        .map(|_| ())
    }

    pub fn remove(&self, root: &Path) -> Result<(), InstallError> {
        let _lock = operation_lock(root)?;
        self.layout.remove(root)?;
        remove_subdirectory(root, self.remove_subdirectory)?;
        save(root, &Attempt::default())
    }
}

pub(crate) fn newer_than(latest: &str, installed: &str) -> bool {
    semver::Version::parse(latest)
        .ok()
        .zip(semver::Version::parse(installed).ok())
        .is_some_and(|(latest, installed)| latest.cmp_precedence(&installed).is_gt())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_download_failure_still_finishes_when_the_journal_cannot_be_written() {
        use axum::{http::StatusCode, routing::get, Router};

        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join("attempt.json");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/archive", listener.local_addr().unwrap());
        let handler = get(move || async move {
            fs::remove_file(&journal).unwrap();
            fs::create_dir(&journal).unwrap();
            StatusCode::SERVICE_UNAVAILABLE
        });
        let server = tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/archive", handler))
                .await
                .unwrap();
        });
        let layout = BinaryLayout {
            format: ArtifactFormat::RawBinary,
            archive_root: "example",
            executable: "example",
        };
        let release =
            ResolvedRelease::new(semver::Version::new(1, 0, 0), &url, &"0".repeat(64), 1).unwrap();
        let mut events = Vec::new();
        let _lock = operation_lock(root.path()).unwrap();
        let result = run_install(
            root.path(),
            layout,
            "Example",
            false,
            &release,
            None,
            |event| {
                events.push(event);
                std::future::ready(())
            },
        )
        .await;
        server.abort();
        assert!(matches!(result, Err(InstallError::Download(_))));
        assert!(root.path().join("attempt.json").is_dir());
        let [InstallEvent::Started { updating: false }, InstallEvent::Finished(Err(message))] =
            &events[..]
        else {
            panic!("expected a start and a single terminal failure");
        };
        assert!(message.contains("503"), "{message}");
    }

    #[tokio::test]
    async fn a_failed_install_records_the_version_it_was_for() {
        let root = tempfile::tempdir().unwrap();
        let layout = BinaryLayout {
            format: ArtifactFormat::RawBinary,
            archive_root: "example",
            executable: "example",
        };
        let release = ResolvedRelease::new(
            semver::Version::new(1, 2, 3),
            "http://127.0.0.1:9/archive",
            &"0".repeat(64),
            1,
        )
        .unwrap();
        let quiet = |_| std::future::ready(());
        run_install(root.path(), layout, "Example", false, &release, None, quiet)
            .await
            .map(|_| ())
            .unwrap_err();
        let error = operation_status(root.path(), "Example").error.unwrap();
        assert_eq!(error.version.as_deref(), Some("1.2.3"));
    }

    #[test]
    fn a_record_without_a_version_still_reads() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("attempt.json"),
            r#"{"in_progress":true,"error":null}"#,
        )
        .unwrap();
        let error = operation_status(root.path(), "Example").error.unwrap();
        assert!(error.message.contains("interrupted"));
        assert_eq!(error.version, None);
    }
}
