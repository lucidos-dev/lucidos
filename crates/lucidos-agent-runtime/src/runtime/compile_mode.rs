use std::path::{Path, PathBuf};

use lucidos_store::core::subprocess_secrets::withheld_env;
use lucidos_store::core::worktree_pin::pin_in_worktree;

use super::agent_sandbox::{AgentSandbox, Sandbox};
use crate::engine::thread_events::SandboxMode;

const PIN_FILE: &str = ".lucidos-compile-mode";
const PREBUILT_ROOT: &str = "openssl";
const PREBUILT_COMPLETE: &str = ".complete";
const SEED_SCRIPT: &str = "scripts/build-openssl-prebuilt.sh";
const SEED_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(60 * 60);
/// INVARIANT: The `openssl-src` features openssl-sys asks for when it vendors. The seed
/// builds with them, and the cache key names them, so a prebuilt made with
/// another set is never mistaken for this one.
const PREBUILT_FEATURES: &str = "legacy";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OpenSslSource {
    Vendored,
    Prebuilt(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompileMode {
    openssl: OpenSslSource,
}

impl CompileMode {
    fn vendored() -> Self {
        Self {
            openssl: OpenSslSource::Vendored,
        }
    }

    fn env(&self) -> Vec<(&'static str, String)> {
        match &self.openssl {
            OpenSslSource::Vendored => Vec::new(),
            OpenSslSource::Prebuilt(dir) => vec![
                ("OPENSSL_NO_VENDOR", "1".to_string()),
                ("OPENSSL_DIR", dir.to_string_lossy().into_owned()),
                ("OPENSSL_STATIC", "1".to_string()),
            ],
        }
    }

    fn to_pin(&self) -> String {
        match &self.openssl {
            OpenSslSource::Vendored => "openssl=vendored\n".to_string(),
            OpenSslSource::Prebuilt(dir) => {
                format!("openssl=prebuilt\nopenssl_dir={}\n", dir.display())
            }
        }
    }

    fn from_pin(text: &str) -> Option<Self> {
        let value = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
        };
        let openssl = match value("openssl")? {
            "vendored" => OpenSslSource::Vendored,
            "prebuilt" => OpenSslSource::Prebuilt(PathBuf::from(value("openssl_dir")?)),
            _ => return None,
        };
        Some(Self { openssl })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Resolution {
    pub mode: CompileMode,
    pub pin_to_write: Option<String>,
    pub seed: Option<Seed>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Seed {
    pub version: String,
    pub dest: PathBuf,
}

fn is_lucidos_source_tree(worktree: &Path) -> bool {
    worktree.join("crates/lucidos-engine/Cargo.toml").is_file()
}

fn lockfile_openssl_src_version(lockfile: &str) -> Option<String> {
    let mut lines = lockfile.lines();
    lines.find(|line| line.trim() == r#"name = "openssl-src""#)?;
    let version = lines.next()?.trim().strip_prefix("version = \"")?;
    let version = version.strip_suffix('"')?;
    // INVARIANT: The version becomes a folder name in the shared cache, and an
    // agent writes the lockfile. No semver holds a path separator.
    semver::Version::parse(version).ok()?;
    Some(version.to_string())
}

fn prebuilt_dir(cache_root: &Path, version: &str) -> PathBuf {
    cache_root.join(PREBUILT_ROOT).join(format!(
        "{version}-{PREBUILT_FEATURES}-{}-{}",
        std::env::consts::ARCH,
        std::env::consts::OS
    ))
}

fn prebuilt_is_complete(dir: &Path) -> bool {
    dir.join(PREBUILT_COMPLETE).is_file()
}

/// INVARIANT: Whether a `target/` already holds a vendored OpenSSL build. A worktree
/// built before pins existed has one, and must stay vendored.
fn target_has_vendored_openssl(target: &Path) -> bool {
    let Ok(profiles) = std::fs::read_dir(target) else {
        return false;
    };
    profiles.flatten().any(|profile| {
        let Ok(builds) = std::fs::read_dir(profile.path().join("build")) else {
            return false;
        };
        builds.flatten().any(|build| {
            build
                .file_name()
                .to_string_lossy()
                .starts_with("openssl-sys-")
                && build.path().join("out/openssl-build").is_dir()
        })
    })
}

pub(crate) fn resolve(worktree: &Path, cache_root: &Path) -> Resolution {
    let target = worktree.join("target");
    let wanted = std::fs::read_to_string(worktree.join("Cargo.lock"))
        .ok()
        .and_then(|lock| lockfile_openssl_src_version(&lock))
        .map(|version| {
            let dest = prebuilt_dir(cache_root, &version);
            (version, dest)
        });
    let seed = wanted.as_ref().and_then(|(version, dest)| {
        (!prebuilt_is_complete(dest)).then(|| Seed {
            version: version.clone(),
            dest: dest.clone(),
        })
    });

    let ready = wanted
        .as_ref()
        .map(|(_, dest)| dest)
        .filter(|dest| prebuilt_is_complete(dest));
    let from_lockfile = || match ready {
        Some(dest) => CompileMode {
            openssl: OpenSslSource::Prebuilt(dest.clone()),
        },
        None => CompileMode::vendored(),
    };
    let pinned = std::fs::read_to_string(target.join(PIN_FILE))
        .ok()
        .and_then(|text| CompileMode::from_pin(&text));
    let (mode, write) = match pinned {
        Some(mode) => match &mode.openssl {
            OpenSslSource::Vendored => (mode, false),
            OpenSslSource::Prebuilt(dir) if Some(dir) == ready => (mode, false),
            OpenSslSource::Prebuilt(_) => (from_lockfile(), true),
        },
        None if target_has_vendored_openssl(&target) => (CompileMode::vendored(), true),
        None => (from_lockfile(), true),
    };
    Resolution {
        pin_to_write: write.then(|| mode.to_pin()),
        mode,
        seed,
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn seed_ran_recently(log: &Path) -> bool {
    std::fs::metadata(log)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age < SEED_RETRY_AFTER)
}

/// Whether a seed may start in `sandbox`. A confined agent cannot write the
/// cache, and the confinement run's sandbox is no sandbox at all.
fn may_seed_in(sandbox: &Sandbox) -> bool {
    sandbox.mode() != SandboxMode::PermittedOutside
        && sandbox.compile_cache() != AgentSandbox::WritesConfined
}

/// INVARIANT: The script is the agent's to write, so it runs in the agent's own
/// sandbox. The shell there makes the folder and the log too, so a planted link
/// leads it nowhere the agent could not write.
fn start_seed(worktree: &Path, seed: &Seed, sandbox: &Sandbox) {
    let log = with_suffix(&seed.dest, ".seed.log");
    if seed_ran_recently(&log) {
        return;
    }
    let mut shell = match sandbox.command("/bin/sh") {
        Ok(shell) => shell,
        Err(e) => {
            crate::log_legacy!("[CompileMode] could not confine the OpenSSL seed: {e}");
            return;
        }
    };
    for name in withheld_env() {
        shell.env_remove(name);
    }
    let spawned = shell
        .arg("-c")
        .arg(r#"mkdir -p "$(dirname "$4")" && { "$0" "$1" "$2" "$3" > "$4" 2>&1 & }"#)
        .arg(worktree.join(SEED_SCRIPT))
        .arg(&seed.version)
        .arg(PREBUILT_FEATURES)
        .arg(&seed.dest)
        .arg(&log)
        .env("RUSTC_WRAPPER", "")
        .current_dir(worktree)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .blocking_status();
    match spawned {
        Ok(status) if !status.success() => crate::log_legacy!(
            "[CompileMode] the OpenSSL seed could not write {}",
            log.display()
        ),
        Ok(_) => crate::log_legacy!(
            "[CompileMode] seeding prebuilt OpenSSL {} (log: {})",
            seed.version,
            log.display()
        ),
        Err(e) => crate::log_legacy!("[CompileMode] could not start the OpenSSL seed: {e}"),
    }
}

/// INVARIANT: `target/` is the agent's, so a link planted there is refused, and
/// the rename leaves a hard-linked file's other name alone.
fn write_pin(workspace: &Path, worktree: &Path, pin: &str) -> std::io::Result<()> {
    let folder = pin_in_worktree(workspace, worktree, Path::new(""))?;
    folder
        .descend(&Path::new("target").join(PIN_FILE))
        .ok_or_else(|| std::io::Error::other("the pin is not a file name"))?
        .write_atomic(pin.as_bytes())
}

/// The compile env of `worktree`, which also starts a missing prebuilt in
/// `seed_in`. A strict review passes `None` and starts nothing.
pub(crate) fn env_for_worktree(
    workspace: &Path,
    worktree: &Path,
    cache_root: Option<&Path>,
    seed_in: Option<&Sandbox>,
) -> Vec<(&'static str, String)> {
    let Some(cache_root) = cache_root else {
        return Vec::new();
    };
    if !is_lucidos_source_tree(worktree) {
        return Vec::new();
    }
    let resolution = resolve(worktree, cache_root);
    if let Some(pin) = &resolution.pin_to_write {
        if let Err(e) = write_pin(workspace, worktree, pin) {
            crate::log_legacy!("[CompileMode] cannot pin {}: {e}", worktree.display());
        }
    }
    let seed_in = seed_in.filter(|sandbox| may_seed_in(sandbox));
    if let (Some(seed), Some(sandbox)) = (&resolution.seed, seed_in) {
        start_seed(worktree, seed, sandbox);
    }
    resolution.mode.env()
}

#[cfg(test)]
#[path = "compile_mode_tests.rs"]
mod tests;
