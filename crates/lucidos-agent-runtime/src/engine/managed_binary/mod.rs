//! Verified, crash-safe installation of a complete managed binary tree.
//! `current` is an atomically replaced relative symlink. Versioned trees stay
//! immutable until Remove, so an update cannot break a running binary's assets.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const RECEIPT: &str = "receipt.json";

#[derive(Clone, Copy, Debug)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledBinary {
    pub version: String,
    pub sha256: String,
    /// A versioned path, stable even if another install replaces `current`.
    pub binary: PathBuf,
}

#[derive(Clone, Copy)]
pub struct BinaryLayout {
    pub format: ArtifactFormat,
    pub archive_root: &'static str,
    pub executable: &'static str,
}

#[derive(Clone, Copy)]
pub enum ArtifactFormat {
    PackageTree,
    RawBinary,
    /// A gzipped tarball holding a standalone executable at archive root with no manifest.
    FlatBinary,
    FlatPackage {
        manifest: &'static str,
        required_executables: &'static [&'static str],
    },
}

/// A descriptor validated before any download or installation work begins.
#[derive(Clone, Debug)]
pub struct ResolvedRelease {
    version: semver::Version,
    url: reqwest::Url,
    sha256: String,
    size_bytes: u64,
}

pub(super) const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
const MAX_EXPANDED_TAR_BYTES: u64 = 1024 * 1024 * 1024;

impl ResolvedRelease {
    pub fn new(
        version: semver::Version,
        url: &str,
        sha256: &str,
        size_bytes: u64,
    ) -> Result<Self, InstallError> {
        let url = reqwest::Url::parse(url).map_err(|_| InstallError::InvalidUrl)?;
        if !allowed_url(&url) {
            return Err(InstallError::InvalidUrl);
        }
        if !valid_sha256(sha256) {
            return Err(InstallError::InvalidInstall(
                "missing or invalid release SHA-256".into(),
            ));
        }
        if size_bytes == 0 {
            return Err(InstallError::InvalidInstall("missing release size".into()));
        }
        if size_bytes > MAX_DOWNLOAD_BYTES {
            return Err(InstallError::TooLarge {
                limit: MAX_DOWNLOAD_BYTES,
            });
        }
        Ok(Self {
            version,
            url,
            sha256: sha256.to_ascii_lowercase(),
            size_bytes,
        })
    }

    pub fn from_metadata(
        version: semver::Version,
        url: &str,
        sha256: &str,
        size_bytes: u64,
    ) -> Result<Self, InstallError> {
        Self::new(version, url, sha256, size_bytes).map_err(|error| match error {
            InstallError::InvalidUrl => InstallError::Metadata("invalid archive URL".into()),
            InstallError::InvalidInstall(reason) => InstallError::Metadata(reason),
            InstallError::TooLarge { limit } => InstallError::Metadata(format!(
                "declared archive size exceeds the {limit} byte limit"
            )),
            error => error,
        })
    }

    pub fn version(&self) -> &semver::Version {
        &self.version
    }

    pub fn url(&self) -> &reqwest::Url {
        &self.url
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    pub fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    pub fn require_sha256(&self, expected: &str) -> Result<(), InstallError> {
        if !valid_sha256(expected) || self.sha256 != expected.to_ascii_lowercase() {
            return Err(InstallError::InvalidInstall(
                "release SHA-256 differs from signed verdict".into(),
            ));
        }
        Ok(())
    }

    pub fn matches(&self, binary: &InstalledBinary) -> bool {
        self.version.to_string() == binary.version && self.sha256 == binary.sha256
    }
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Debug)]
pub enum InstallError {
    UnavailablePlatform,
    Busy,
    InvalidUrl,
    Download(reqwest::Error),
    Metadata(String),
    RateLimited { host: String },
    TooLarge { limit: u64 },
    SizeMismatch { expected: u64, actual: u64 },
    HashMismatch { expected: String, actual: String },
    UnsafeArchive(String),
    InvalidInstall(String),
    Io(io::Error),
    Worker(tokio::task::JoinError),
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.fmt_for(f, "Binary")
    }
}

impl InstallError {
    pub fn describe(&self, name: &str) -> String {
        NamedError(self, name).to_string()
    }

    fn fmt_for(&self, f: &mut fmt::Formatter<'_>, name: &str) -> fmt::Result {
        match self {
            Self::UnavailablePlatform => write!(f, "{name} is not available on this platform"),
            Self::Busy => write!(f, "A {name} install or removal is already running"),
            Self::InvalidUrl => write!(
                f,
                "{name} downloads require HTTPS (HTTP is allowed only on loopback)"
            ),
            Self::Download(e) => write!(f, "{name} download failed: {}", with_causes(e)),
            Self::Metadata(reason) => write!(f, "{name} release check failed: {reason}"),
            Self::RateLimited { host } => {
                write!(
                    f,
                    "{name} release check was rate limited by {host}. Try again later."
                )
            }
            Self::TooLarge { limit } => write!(
                f,
                "{name} download stopped: it is larger than the {limit} byte limit"
            ),
            Self::SizeMismatch { expected, actual } => write!(
                f,
                "{name} download size mismatch: expected {expected} bytes, received {actual}"
            ),
            Self::HashMismatch { expected, actual } => write!(
                f,
                "{name} download SHA-256 mismatch: expected {expected}, received {actual}"
            ),
            Self::UnsafeArchive(reason) => write!(f, "Unsafe {name} archive: {reason}"),
            Self::InvalidInstall(reason) => write!(f, "Invalid {name} installation: {reason}"),
            Self::Io(e) => write!(f, "{name} installation failed: {e}"),
            Self::Worker(e) => write!(f, "{name} installation worker failed: {e}"),
        }
    }
}

struct NamedError<'a>(&'a InstallError, &'a str);

impl fmt::Display for NamedError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt_for(f, self.1)
    }
}

/// An error's message, then each cause it holds. reqwest's own message names
/// the URL and leaves the DNS, proxy or TLS reason in its causes.
fn with_causes(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut cause = error.source();
    while let Some(inner) = cause {
        let text = inner.to_string();
        if !message.contains(&text) {
            message.push_str(": ");
            message.push_str(&text);
        }
        cause = inner.source();
    }
    message
}

impl std::error::Error for InstallError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Download(e) => Some(e),
            Self::Io(e) => Some(e),
            Self::Worker(e) => Some(e),
            _ => None,
        }
    }
}
impl From<io::Error> for InstallError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<reqwest::Error> for InstallError {
    fn from(e: reqwest::Error) -> Self {
        Self::Download(e)
    }
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    version: String,
    sha256: String,
}

impl BinaryLayout {
    fn staging_prefix(self) -> String {
        format!(".{}-install-", self.archive_root)
    }

    /// The root belongs exclusively to this installer and must be agent read-only.
    pub async fn install_resolved(
        self,
        root: &Path,
        release: &ResolvedRelease,
        progress: impl FnMut(DownloadProgress),
    ) -> Result<InstalledBinary, InstallError> {
        self.install_resolved_checked(root, release, progress, None)
            .await
    }

    pub(super) async fn install_resolved_checked(
        self,
        root: &Path,
        release: &ResolvedRelease,
        progress: impl FnMut(DownloadProgress),
        before_publish: Option<BeforePublish>,
    ) -> Result<InstalledBinary, InstallError> {
        let lock = lock_root(root)?;
        clean_staging(root, &self.staging_prefix())?;
        if let Some(binary) = self
            .installed(root)
            .ok()
            .flatten()
            .filter(|binary| release.matches(binary))
        {
            return Ok(binary);
        }
        let stage = tempfile::Builder::new()
            .prefix(&self.staging_prefix())
            .tempdir_in(root)?;
        let artifact = stage.path().join("download");
        release.download(&artifact, progress).await?;

        // INVARIANT: The complete artifact is verified before it can be unpacked
        // or made executable. Any failure drops the staging directory.
        let tar_path = stage.path().join("archive.tar");
        if !matches!(self.format, ArtifactFormat::RawBinary) {
            let input = tokio::io::BufReader::new(tokio::fs::File::open(&artifact).await?);
            let decoder = async_compression::tokio::bufread::GzipDecoder::new(input);
            let mut tar_file = tokio::fs::File::create(&tar_path).await?;
            let mut bounded = decoder.take(MAX_EXPANDED_TAR_BYTES + 1);
            if tokio::io::copy(&mut bounded, &mut tar_file).await? > MAX_EXPANDED_TAR_BYTES {
                return Err(InstallError::TooLarge {
                    limit: MAX_EXPANDED_TAR_BYTES,
                });
            }
            tar_file.flush().await?;
        }
        let version = release.version.to_string();
        let expected_hash = release.sha256.clone();
        // Move both guards into the worker: cancelling this future cannot unlock
        // the root while extraction is still using its staging directory.
        let (stage, _lock) = tokio::task::spawn_blocking(move || {
            let payload = stage.path().join("payload");
            fs::create_dir(&payload)?;
            let tree = payload.join(self.archive_root);
            match self.format {
                ArtifactFormat::PackageTree => {
                    unpack(&tar_path, &payload, Some(self.archive_root))?
                }
                ArtifactFormat::RawBinary => {
                    fs::create_dir(&tree)?;
                    let binary = tree.join(self.executable);
                    fs::rename(artifact, &binary)?;
                    mark_executable(&binary)?;
                }
                ArtifactFormat::FlatBinary | ArtifactFormat::FlatPackage { .. } => {
                    fs::create_dir(&tree)?;
                    unpack(&tar_path, &tree, None)?;
                }
            }
            self.validate_tree(&tree, &version)?;
            let receipt = serde_json::to_vec(&Receipt {
                version,
                sha256: expected_hash,
            })
            .map_err(|e| InstallError::InvalidInstall(e.to_string()))?;
            fs::write(payload.join(RECEIPT), receipt)?;
            sync_tree(&payload)?;
            Ok::<_, InstallError>((stage, lock))
        })
        .await
        .map_err(InstallError::Worker)??;

        let releases = root.join("releases");
        fs::create_dir_all(&releases)?;
        let release = releases.join(uuid::Uuid::new_v4().to_string());
        fs::rename(stage.path().join("payload"), &release)?;
        let candidate = Candidate {
            path: release.clone(),
            published: false,
        };
        // Make the complete tree and its parent entries durable before publishing.
        File::open(&releases)?.sync_all()?;
        File::open(root)?.sync_all()?;
        let relative = Path::new("releases")
            .join(release.file_name().unwrap())
            .join(self.archive_root);
        let link = stage.path().join("current");
        symlink(&relative, &link)?;
        // Read and validate the exact candidate before committing the pointer.
        let result = self.read_release(&release)?;
        let target = root.join("current");
        let root_dir = root.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let _lock = _lock;
            let _stage = stage;
            let mut candidate = candidate;
            // Hold the publish guard through symlink swap and directory sync so a
            // concurrent verdict cache publication cannot race activation.
            let _publish_guard = match before_publish {
                Some(before_publish) => before_publish()?,
                None => None,
            };
            fs::rename(&link, &target)?;
            candidate.published = true;
            File::open(&root_dir)?.sync_all()?;
            Ok::<_, InstallError>(())
        })
        .await
        .map_err(InstallError::Worker)??;
        Ok(result)
    }
}

impl ResolvedRelease {
    async fn download(
        &self,
        path: &Path,
        mut progress: impl FnMut(DownloadProgress),
    ) -> Result<(), InstallError> {
        let url = &self.url;
        let expected_hash = &self.sha256;
        let max_bytes = self.size_bytes;
        let client = release_client(url.scheme() == "https", true)?;
        let mut response = client.get(url.clone()).send().await?.error_for_status()?;
        let total_bytes = response.content_length();
        // INVARIANT: No byte past the size bound reaches disk.
        if total_bytes.is_some_and(|total| total > max_bytes) {
            return Err(InstallError::TooLarge { limit: max_bytes });
        }
        let mut output = tokio::fs::File::create(path).await?;
        let mut downloaded_bytes = 0;
        progress(DownloadProgress {
            downloaded_bytes,
            total_bytes,
        });
        while let Some(chunk) = response.chunk().await? {
            downloaded_bytes += chunk.len() as u64;
            if downloaded_bytes > max_bytes {
                return Err(InstallError::TooLarge { limit: max_bytes });
            }
            output.write_all(&chunk).await?;
            progress(DownloadProgress {
                downloaded_bytes,
                total_bytes,
            });
        }
        output.flush().await?;
        drop(output);

        if downloaded_bytes != max_bytes {
            return Err(InstallError::SizeMismatch {
                expected: max_bytes,
                actual: downloaded_bytes,
            });
        }

        let mut input = tokio::fs::File::open(path).await?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let count = input.read(&mut buffer).await?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
        let actual = format!("{:x}", hash.finalize());
        if &actual != expected_hash {
            return Err(InstallError::HashMismatch {
                expected: expected_hash.clone(),
                actual,
            });
        }
        drop(input);

        Ok(())
    }
}

fn release_client(
    require_tls: bool,
    follow_redirects: bool,
) -> Result<reqwest::Client, reqwest::Error> {
    let redirects = if follow_redirects {
        reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= 10 {
                attempt.error("too many redirects")
            } else if !allowed_url(attempt.url())
                || (require_tls && attempt.url().scheme() != "https")
            {
                attempt.error("redirected to an insecure URL")
            } else {
                attempt.follow()
            }
        })
    } else {
        reqwest::redirect::Policy::none()
    };
    reqwest::Client::builder()
        .use_native_tls()
        .https_only(require_tls)
        .user_agent("Lucidos")
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .redirect(redirects)
        .build()
}

fn sync_tree(directory: &Path) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            sync_tree(&entry.path())?;
        } else if kind.is_file() {
            File::open(entry.path())?.sync_all()?;
        }
    }
    File::open(directory)?.sync_all()
}

fn allowed_url(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        || (cfg!(any(
            test,
            feature = "test-support",
            feature = "e2e-test-hooks"
        )) && url.scheme() == "http"
            && url.host_str().is_some_and(|host| {
                host == "localhost"
                    || host
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            }))
}

struct Candidate {
    path: PathBuf,
    published: bool,
}
impl Drop for Candidate {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

pub(crate) struct RootLock(File);
impl Drop for RootLock {
    fn drop(&mut self) {
        // Forked subprocesses can briefly inherit this open file description.
        // Explicit unlock releases it even before their CLOEXEC closes it.
        let _ = FileExt::unlock(&self.0);
    }
}

fn lock_root(root: &Path) -> Result<RootLock, InstallError> {
    lock_named(root, ".install.lock")
}

fn open_lock(root: &Path, name: &str) -> io::Result<File> {
    fs::create_dir_all(root)?;
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(name))
}

pub(crate) fn lock_named_wait(root: &Path, name: &str) -> Result<RootLock, InstallError> {
    let file = open_lock(root, name)?;
    FileExt::lock_exclusive(&file)?;
    Ok(RootLock(file))
}

pub(crate) fn lock_named(root: &Path, name: &str) -> Result<RootLock, InstallError> {
    let file = open_lock(root, name)?;
    FileExt::try_lock_exclusive(&file).map_err(|e| {
        if e.kind() == io::ErrorKind::WouldBlock {
            InstallError::Busy
        } else {
            InstallError::Io(e)
        }
    })?;
    Ok(RootLock(file))
}

fn clean_staging(root: &Path, staging_prefix: &str) -> Result<(), InstallError> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(staging_prefix)
        {
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

/// Disk is authoritative; no subprocess or in-memory installed state is used.
/// A corrupt receipt or broken published install is an error, never a fallback.
impl BinaryLayout {
    pub fn installed(self, root: &Path) -> Result<Option<InstalledBinary>, InstallError> {
        let target = match fs::read_link(root.join("current")) {
            Ok(target) => target,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let components: Vec<_> = target.components().collect();
        if components.len() != 3
            || components[0].as_os_str() != "releases"
            || !matches!(components[1], Component::Normal(_))
            || components[2].as_os_str() != self.archive_root
        {
            return Err(InstallError::InvalidInstall("invalid current link".into()));
        }
        self.read_release(root.join(target).parent().unwrap())
            .map(Some)
    }

    fn read_release(self, release: &Path) -> Result<InstalledBinary, InstallError> {
        let receipt: Receipt = serde_json::from_slice(&fs::read(release.join(RECEIPT))?)
            .map_err(|e| InstallError::InvalidInstall(e.to_string()))?;
        if semver::Version::parse(&receipt.version).is_err() || !valid_sha256(&receipt.sha256) {
            return Err(InstallError::InvalidInstall(
                "invalid verification receipt".into(),
            ));
        }
        self.validate_tree(&release.join(self.archive_root), &receipt.version)?;
        Ok(InstalledBinary {
            version: receipt.version,
            sha256: receipt.sha256,
            binary: release.join(self.archive_root).join(self.executable),
        })
    }

    fn validate_tree(self, tree: &Path, version: &str) -> Result<(), InstallError> {
        validate_executable(&tree.join(self.executable))?;
        let manifest = match self.format {
            ArtifactFormat::RawBinary | ArtifactFormat::FlatBinary => return Ok(()),
            ArtifactFormat::PackageTree => "package.json",
            ArtifactFormat::FlatPackage {
                manifest,
                required_executables,
            } => {
                for executable in required_executables {
                    validate_executable(&tree.join(executable))?;
                }
                manifest
            }
        };
        let package: serde_json::Value = serde_json::from_slice(&fs::read(tree.join(manifest))?)
            .map_err(|e| InstallError::InvalidInstall(e.to_string()))?;
        if package["version"].as_str() != Some(version) {
            return Err(InstallError::InvalidInstall(
                "package version does not match the release".into(),
            ));
        }
        Ok(())
    }

    /// Remove all managed versions. Keep the lock inode to serialize callers.
    pub fn remove(self, root: &Path) -> Result<(), InstallError> {
        let _lock = lock_root(root)?;
        match fs::remove_file(root.join("current")) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        match fs::remove_dir_all(root.join("releases")) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        clean_staging(root, &self.staging_prefix())
    }
}

fn validate_executable(path: &Path) -> Result<(), InstallError> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return Err(InstallError::InvalidInstall(format!(
            "{} is not a regular executable",
            path.display()
        )));
    }
    Ok(())
}

fn mark_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

fn safe_path(path: &Path, archive_root: Option<&str>) -> bool {
    let mut components = path.components();
    matches!(components.next(), Some(Component::Normal(name)) if archive_root.is_none_or(|root| name == root))
        && components.all(|c| matches!(c, Component::Normal(_)))
        && !path.to_string_lossy().contains('\\')
}

fn safe_link(path: &Path, target: &Path, hard: bool, archive_root: &str) -> bool {
    let combined = if hard {
        target.to_path_buf()
    } else {
        path.parent().unwrap().join(target)
    };
    let mut stack = Vec::new();
    for component in combined.components() {
        match component {
            Component::Normal(name) => stack.push(name),
            Component::CurDir => {}
            Component::ParentDir if stack.len() > 1 => {
                stack.pop();
            }
            _ => return false,
        }
    }
    !target.to_string_lossy().contains('\\')
        && stack.first().is_some_and(|name| *name == archive_root)
}

fn unpack(
    archive: &Path,
    destination: &Path,
    archive_root: Option<&str>,
) -> Result<(), InstallError> {
    let mut archive = tar::Archive::new(File::open(archive)?);
    let mut seen = HashSet::new();
    let mut links = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if !safe_path(&path, archive_root) || !seen.insert(path.clone()) {
            return Err(InstallError::UnsafeArchive(format!(
                "invalid or duplicate path: {}",
                path.display()
            )));
        }
        let kind = entry.header().entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            let root = archive_root.ok_or_else(|| {
                InstallError::UnsafeArchive(format!("unexpected link: {}", path.display()))
            })?;
            let target = entry
                .link_name()?
                .ok_or_else(|| InstallError::UnsafeArchive("missing link target".into()))?
                .into_owned();
            if !safe_link(&path, &target, kind.is_hard_link(), root) {
                return Err(InstallError::UnsafeArchive(format!(
                    "escaping link: {}",
                    path.display()
                )));
            }
            links.push((path, target, kind.is_hard_link()));
        } else if !(kind.is_dir() || kind.is_file()) || !entry.unpack_in(destination)? {
            return Err(InstallError::UnsafeArchive(format!(
                "unsupported or escaping entry: {}",
                path.display()
            )));
        }
    }
    // INVARIANT: Links are created last. No archive entry is ever extracted
    // through a link, even if both its name and target appear lexically safe.
    if links.is_empty() {
        return Ok(());
    }
    let tree = destination.join(archive_root.unwrap()).canonicalize()?;
    for (path, target, hard) in &links {
        let output = destination.join(path);
        let parent = output.parent().unwrap();
        let mut ancestor = destination.to_path_buf();
        for component in parent.strip_prefix(destination).unwrap().components() {
            ancestor.push(component);
            match fs::symlink_metadata(&ancestor) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    return Err(InstallError::UnsafeArchive(
                        "link used as an ancestor".into(),
                    ))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&ancestor)?,
                Err(e) => return Err(e.into()),
            }
        }
        if *hard {
            let target = destination.join(target).canonicalize()?;
            if !target.starts_with(&tree) {
                return Err(InstallError::UnsafeArchive("escaping hard link".into()));
            }
            fs::hard_link(target, output)?;
        } else {
            symlink(target, &output)?;
        }
    }
    for (path, _, _) in links {
        let resolved = destination
            .join(path)
            .canonicalize()
            .map_err(|e| InstallError::UnsafeArchive(format!("unresolvable link: {e}")))?;
        if !resolved.starts_with(&tree) {
            return Err(InstallError::UnsafeArchive("escaping link chain".into()));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}
#[cfg(not(unix))]
fn symlink(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Binary is not available on this platform",
    ))
}

mod github_checksums;
mod installer;
mod upstream;
pub use github_checksums::{
    github_archive_platform, github_latest_version, GithubChecksumRelease, DARWIN_ARM64,
    GITHUB_ARCHIVE_PLATFORMS, GITHUB_HOST,
};
#[cfg(any(test, feature = "test-support"))]
pub use installer::begin;
pub(crate) use installer::{
    newer_than, operation_status, BeforePublish, InstallPolicy, OperationStatus, RecordedError,
};
pub use installer::{Binary, InstallEvent, State};
pub(crate) use upstream::fetch_bounded_metadata;
pub use upstream::{
    fetch_release_metadata, head_content_length, LatestReleaseHint, UpstreamSpec, GITHUB_API_HOST,
};

#[cfg(test)]
mod tests;
