//! Verified, crash-safe installation of the complete managed pi tree.
//! `current` is an atomically replaced relative symlink. Versioned trees stay
//! immutable until Remove, so an update cannot break a running pi's assets.

pub mod managed;
pub mod pin;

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

const STAGING_PREFIX: &str = ".pi-install-";
const RECEIPT: &str = "receipt.json";

#[derive(Clone, Copy, Debug)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPi {
    pub version: String,
    pub sha256: String,
    /// A versioned path, stable even if another install replaces `current`.
    pub binary: PathBuf,
}

impl InstalledPi {
    pub fn is_pinned(&self) -> bool {
        pin::for_target()
            .is_some_and(|archive| self.version == pin::VERSION && self.sha256 == archive.sha256)
    }
}

/// Callers distinguish a refused archive from network failure and a concurrent
/// operation, so neither a retry nor a picker can treat a refusal as installed.
#[derive(Debug)]
pub enum InstallError {
    UnavailablePlatform,
    Busy,
    InvalidUrl,
    Download(reqwest::Error),
    TooLarge { limit: u64 },
    HashMismatch { expected: String, actual: String },
    UnsafeArchive(String),
    InvalidInstall(String),
    Io(io::Error),
    Worker(tokio::task::JoinError),
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnavailablePlatform => write!(f, "Pi is not available on this platform"),
            Self::Busy => write!(f, "A Pi install or removal is already running"),
            Self::InvalidUrl => write!(
                f,
                "Pi downloads require HTTPS (HTTP is allowed only on loopback)"
            ),
            Self::Download(e) => write!(f, "Pi download failed: {}", with_causes(e)),
            Self::TooLarge { limit } => write!(
                f,
                "Pi download stopped: it is larger than the {limit} bytes of the pinned archive"
            ),
            Self::HashMismatch { expected, actual } => write!(
                f,
                "Pi archive SHA-256 mismatch: expected {expected}, received {actual}"
            ),
            Self::UnsafeArchive(reason) => write!(f, "Unsafe Pi archive: {reason}"),
            Self::InvalidInstall(reason) => write!(f, "Invalid Pi installation: {reason}"),
            Self::Io(e) => write!(f, "Pi installation failed: {e}"),
            Self::Worker(e) => write!(f, "Pi installation worker failed: {e}"),
        }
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

/// Install the compiled target's pin. `download_base_url` is a release directory
/// (normally [`pin::download_base_url`]); the pin alone supplies the file/hash.
/// The root belongs exclusively to this installer, and must be agent read-only.
pub async fn install(
    root: &Path,
    download_base_url: &str,
    mut progress: impl FnMut(DownloadProgress),
) -> Result<InstalledPi, InstallError> {
    let archive = pin::for_target().ok_or(InstallError::UnavailablePlatform)?;
    install_release(
        root,
        download_base_url,
        pin::VERSION,
        archive.file_name,
        archive.sha256,
        archive.size_bytes,
        &mut progress,
    )
    .await
}

async fn install_release(
    root: &Path,
    base: &str,
    version: &str,
    file_name: &str,
    expected_hash: &str,
    max_bytes: u64,
    progress: &mut impl FnMut(DownloadProgress),
) -> Result<InstalledPi, InstallError> {
    let lock = lock_root(root)?;
    clean_staging(root)?;
    let stage = tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .tempdir_in(root)?;
    let url = reqwest::Url::parse(&format!("{}/{file_name}", base.trim_end_matches('/')))
        .map_err(|_| InstallError::InvalidUrl)?;
    if !allowed_url(&url) {
        return Err(InstallError::InvalidUrl);
    }
    let require_tls = url.scheme() == "https";
    let client = reqwest::Client::builder()
        .use_native_tls()
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= 10 {
                attempt.error("Too many Pi download redirects")
            } else if !allowed_url(attempt.url())
                || (require_tls && attempt.url().scheme() != "https")
            {
                attempt.error("Pi download redirected to an insecure URL")
            } else {
                attempt.follow()
            }
        }))
        .build()?;
    let mut response = client.get(url).send().await?.error_for_status()?;
    let total_bytes = response.content_length();
    // INVARIANT: No byte past the pinned size reaches the disk. The hash is checked
    // only after the download, so the size is all that stops a wrong origin first.
    if total_bytes.is_some_and(|total| total > max_bytes) {
        return Err(InstallError::TooLarge { limit: max_bytes });
    }
    let archive_path = stage.path().join("archive.tar.gz");
    let mut output = tokio::fs::File::create(&archive_path).await?;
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

    let mut input = tokio::fs::File::open(&archive_path).await?;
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
    if actual != expected_hash {
        return Err(InstallError::HashMismatch {
            expected: expected_hash.into(),
            actual,
        });
    }
    drop(input);

    // INVARIANT: No decompression or extraction occurs until the complete file
    // matched the pin. The staging guard removes every byte on any error.
    let input = tokio::io::BufReader::new(tokio::fs::File::open(archive_path).await?);
    let mut decoder = async_compression::tokio::bufread::GzipDecoder::new(input);
    let tar_path = stage.path().join("archive.tar");
    let mut tar_file = tokio::fs::File::create(&tar_path).await?;
    tokio::io::copy(&mut decoder, &mut tar_file).await?;
    tar_file.flush().await?;
    drop(tar_file);
    let version = version.to_owned();
    let expected_hash = expected_hash.to_owned();
    // Move both guards into the worker: cancelling this future cannot unlock
    // the root while extraction is still using its staging directory.
    let (stage, _lock) = tokio::task::spawn_blocking(move || {
        let payload = stage.path().join("payload");
        fs::create_dir(&payload)?;
        unpack(&tar_path, &payload)?;
        validate_tree(&payload.join("pi"), &version)?;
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
    let mut candidate = Candidate {
        path: release.clone(),
        published: false,
    };
    // Make the complete tree and its parent entries durable before publishing.
    File::open(&releases)?.sync_all()?;
    File::open(root)?.sync_all()?;
    let relative = Path::new("releases")
        .join(release.file_name().unwrap())
        .join("pi");
    let link = stage.path().join("current");
    symlink(&relative, &link)?;
    // Read and validate the exact candidate before committing the pointer.
    let result = read_release(&release)?;
    fs::rename(&link, root.join("current"))?;
    candidate.published = true;
    File::open(root)?.sync_all()?;
    Ok(result)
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
        || (url.scheme() == "http"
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

pub(super) struct RootLock(File);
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

fn lock_named(root: &Path, name: &str) -> Result<RootLock, InstallError> {
    fs::create_dir_all(root)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(name))?;
    FileExt::try_lock_exclusive(&file).map_err(|e| {
        if e.kind() == io::ErrorKind::WouldBlock {
            InstallError::Busy
        } else {
            InstallError::Io(e)
        }
    })?;
    Ok(RootLock(file))
}

fn clean_staging(root: &Path) -> Result<(), InstallError> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGING_PREFIX)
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
pub fn installed(root: &Path) -> Result<Option<InstalledPi>, InstallError> {
    let target = match fs::read_link(root.join("current")) {
        Ok(target) => target,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let components: Vec<_> = target.components().collect();
    if components.len() != 3
        || components[0].as_os_str() != "releases"
        || !matches!(components[1], Component::Normal(_))
        || components[2].as_os_str() != "pi"
    {
        return Err(InstallError::InvalidInstall("invalid current link".into()));
    }
    read_release(root.join(target).parent().unwrap()).map(Some)
}

fn read_release(release: &Path) -> Result<InstalledPi, InstallError> {
    let receipt: Receipt = serde_json::from_slice(&fs::read(release.join(RECEIPT))?)
        .map_err(|e| InstallError::InvalidInstall(e.to_string()))?;
    if semver::Version::parse(&receipt.version).is_err()
        || receipt.sha256.len() != 64
        || !receipt.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(InstallError::InvalidInstall(
            "invalid verification receipt".into(),
        ));
    }
    validate_tree(&release.join("pi"), &receipt.version)?;
    Ok(InstalledPi {
        version: receipt.version,
        sha256: receipt.sha256,
        binary: release.join("pi/pi"),
    })
}

fn validate_tree(tree: &Path, version: &str) -> Result<(), InstallError> {
    let executable = fs::symlink_metadata(tree.join("pi"))?;
    if !executable.is_file() {
        return Err(InstallError::InvalidInstall(
            "pi is not a regular file".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if executable.permissions().mode() & 0o111 == 0 {
            return Err(InstallError::InvalidInstall("pi is not executable".into()));
        }
    }
    let package: serde_json::Value = serde_json::from_slice(&fs::read(tree.join("package.json"))?)
        .map_err(|e| InstallError::InvalidInstall(e.to_string()))?;
    if package["version"].as_str() != Some(version) {
        return Err(InstallError::InvalidInstall(
            "package version does not match the pin".into(),
        ));
    }
    Ok(())
}

/// Remove all managed versions. The root and its lock inode remain to serialize
/// callers; Phase 2b separately owns removal of the managed profile.
pub fn remove(root: &Path) -> Result<(), InstallError> {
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
    clean_staging(root)
}

fn safe_path(path: &Path) -> bool {
    let mut components = path.components();
    matches!(components.next(), Some(Component::Normal(name)) if name == "pi")
        && components.all(|c| matches!(c, Component::Normal(_)))
        && !path.to_string_lossy().contains('\\')
}

fn safe_link(path: &Path, target: &Path, hard: bool) -> bool {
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
    !target.to_string_lossy().contains('\\') && stack.first().is_some_and(|name| *name == "pi")
}

fn unpack(archive: &Path, destination: &Path) -> Result<(), InstallError> {
    let mut archive = tar::Archive::new(File::open(archive)?);
    let mut seen = HashSet::new();
    let mut links = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if !safe_path(&path) || !seen.insert(path.clone()) {
            return Err(InstallError::UnsafeArchive(format!(
                "invalid or duplicate path: {}",
                path.display()
            )));
        }
        let kind = entry.header().entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            let target = entry
                .link_name()?
                .ok_or_else(|| InstallError::UnsafeArchive("missing link target".into()))?
                .into_owned();
            if !safe_link(&path, &target, kind.is_hard_link()) {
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
    let tree = destination.join("pi").canonicalize()?;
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
        "Pi is not available on this platform",
    ))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod managed_tests;
