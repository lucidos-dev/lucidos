//! Finds the programs that Lucidos starts outside the agent sandbox.
//!
//! An agent can write every folder that this user can write. So a program in
//! such a folder is *replaceable*, and Lucidos never starts one unconfined.

use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::OnceLock;

use crate::saved_docker::SavedDocker;

/// The folder of the saved copies, in the private folder.
pub const COPIES_DIR: &str = "programs";

/// What the `docker` that Lucidos runs reads in place of `~/.docker`.
const DOCKER_CONFIG_DIR: &str = "docker-config";

/// The engine's subcommand that starts a program inside the agent sandbox.
pub const SANDBOXED_COMMAND: &str = "sandboxed-program";

/// What a sandboxed start keeps of this process's environment. An agent sees the
/// same ones, the address of a proxy included. The engine needs the folders to
/// build the policy.
const KEPT_VARIABLES: [&str; 31] = [
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "TZ",
    "ZDOTDIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "CLOUDSDK_CONFIG",
    "CLOUDSDK_PYTHON",
    "CLOUDSDK_ACTIVE_CONFIG_NAME",
    "CLOUDSDK_CORE_PROJECT",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "CLOUDSDK_CORE_CUSTOM_CA_CERTS_FILE",
    "LUCIDOS_AGENT_SANDBOXED",
    crate::private::DIR_ENV,
    crate::GATEWAY_DATA_ENV,
];
const KEPT_PREFIXES: [&str; 3] = ["XDG_", "LUCIDOS_LOGIN_SHELL_", "CLOUDSDK_PROXY_"];

const MOST_LINKS: usize = 40;

/// The folders that hold a system's own tools.
pub const SYSTEM_FOLDERS: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

static ENGINE: OnceLock<PathBuf> = OnceLock::new();
static AGENTS_UNSANDBOXED: AtomicBool = AtomicBool::new(false);

extern "C" {
    fn geteuid() -> u32;
    fn access(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> std::ffi::c_int;
}

const W_OK: std::ffi::c_int = 2;

/// Names the engine binary, which alone can apply the agent sandbox.
pub fn set_engine(engine: PathBuf) {
    ENGINE.get_or_init(|| engine);
}

/// Records whether the owner turned the agent sandbox off. No boundary exists
/// then, so Lucidos starts what `PATH` names.
pub fn set_agents_unsandboxed(unsandboxed: bool) {
    AGENTS_UNSANDBOXED.store(unsandboxed, Ordering::Relaxed);
}

fn guarded() -> bool {
    !AGENTS_UNSANDBOXED.load(Ordering::Relaxed)
}

/// Whether an agent could put another program at `path`. True when this user can
/// write the file, a link on the way to it, or a folder above one of them.
///
/// For root this asks what an ordinary user could change. Root can write every
/// folder, so no program would be left.
pub fn is_replaceable(path: &Path) -> bool {
    // SAFETY: geteuid has no preconditions.
    let user = unsafe { geteuid() };
    replaceable_by(path, &|at, meta| changeable(user, at, meta))
}

fn changeable(user: u32, at: &Path, meta: &std::fs::Metadata) -> bool {
    if user == 0 {
        let open_to_others = !meta.is_symlink() && meta.mode() & 0o022 != 0;
        return meta.uid() != 0 || open_to_others;
    }
    if meta.uid() == user {
        return true;
    }
    if meta.is_symlink() {
        return false;
    }
    let Ok(name) = CString::new(at.as_os_str().as_bytes()) else {
        return true;
    };
    // SAFETY: `name` is a valid C string for the whole call.
    unsafe { access(name.as_ptr(), W_OK) == 0 }
}

fn replaceable_by(path: &Path, changeable: &dyn Fn(&Path, &std::fs::Metadata) -> bool) -> bool {
    if !path.is_absolute() {
        return true;
    }
    let mut ahead: Vec<OsString> = parts(path);
    let mut at = PathBuf::from("/");
    let mut links = 0;
    loop {
        let Ok(meta) = std::fs::symlink_metadata(&at) else {
            return true;
        };
        if changeable(&at, &meta) {
            return true;
        }
        if meta.is_symlink() {
            links += 1;
            let Ok(target) = std::fs::read_link(&at) else {
                return true;
            };
            if links > MOST_LINKS {
                return true;
            }
            if target.is_absolute() {
                at = PathBuf::from("/");
            } else {
                at.pop();
            }
            ahead.extend(parts(&target));
        }
        // INVARIANT: `..` is taken only after the links before it are resolved.
        loop {
            match ahead.pop() {
                None => return false,
                Some(up) if up == ".." => {
                    at.pop();
                }
                Some(name) => {
                    at.push(name);
                    break;
                }
            }
        }
    }
}

/// The names in `path`, last one first.
fn parts(path: &Path) -> Vec<OsString> {
    path.components()
        .rev()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_os_string()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        })
        .collect()
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn on_path(name: &str, path: &OsStr) -> Vec<PathBuf> {
    std::env::split_paths(path)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(name))
        .filter(|program| is_executable(program))
        .collect()
}

fn inherited_path() -> OsString {
    std::env::var_os("PATH").unwrap_or_default()
}

/// What `PATH` offers for one program.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    /// No agent can replace it.
    Fixed(PathBuf),
    Replaceable(PathBuf),
    Missing,
}

fn look_up(name: &str, path: &OsStr, replaceable: &dyn Fn(&Path) -> bool) -> Found {
    let mut programs = on_path(name, path);
    match programs.iter().position(|program| !replaceable(program)) {
        Some(at) => Found::Fixed(programs.swap_remove(at)),
        None if programs.is_empty() => Found::Missing,
        None => Found::Replaceable(programs.swap_remove(0)),
    }
}

/// `PATH`, and after it the folders where a system keeps its own tools.
fn searched_path() -> OsString {
    let mut path = inherited_path();
    if !path.is_empty() {
        path.push(":");
    }
    path.push(SYSTEM_FOLDERS);
    path
}

fn find(name: &str) -> Found {
    if guarded() {
        look_up(name, &searched_path(), &is_replaceable)
    } else {
        look_up(name, &searched_path(), &|_| false)
    }
}

/// `program` itself for a path, and what `PATH` offers for a bare name.
fn find_program(program: &str) -> Found {
    if !program.contains('/') {
        return find(program);
    }
    let path = PathBuf::from(program);
    if !is_executable(&path) {
        Found::Missing
    } else if guarded() && is_replaceable(&path) {
        Found::Replaceable(path)
    } else {
        Found::Fixed(path)
    }
}

/// `PATH` without the folders where an agent can put a program.
pub fn fixed_path() -> OsString {
    let path = searched_path();
    if !guarded() {
        return path;
    }
    let folders = std::env::split_paths(&path).filter(|folder| !is_replaceable(folder));
    std::env::join_paths(folders).unwrap_or_default()
}

fn missing(name: &str) -> io::Error {
    let why = format!("{name} is not installed, or not on the PATH that Lucidos has");
    io::Error::new(io::ErrorKind::NotFound, why)
}

fn refused(name: &str, found: &Path) -> io::Error {
    let why = format!(
        "Lucidos does not start {}: an agent can replace it. Install {name} in a folder that only \
         an administrator can change.",
        found.display()
    );
    io::Error::new(io::ErrorKind::PermissionDenied, why)
}

/// The one of `name` that no agent can replace, if there is one.
pub fn fixed(name: &str) -> Option<PathBuf> {
    match find(name) {
        Found::Fixed(program) => Some(program),
        _ => None,
    }
}

/// What `PATH` names for `name`, unless an agent can replace that one.
pub fn first(name: &str) -> Option<PathBuf> {
    let program = on_path(name, &searched_path()).into_iter().next()?;
    (!guarded() || !is_replaceable(&program)).then_some(program)
}

/// Starts a system tool such as `ps`, by name or by path. It refuses one that an
/// agent can replace.
pub fn system(name: &str) -> io::Result<Command> {
    match find_program(name) {
        Found::Fixed(program) => Ok(Command::new(program)),
        Found::Replaceable(program) => Err(refused(name, &program)),
        Found::Missing => Err(missing(name)),
    }
}

/// Starts a program that gets no secret, by name or by path. One that an agent
/// can replace runs inside the agent sandbox.
pub fn unprivileged(program: &str) -> io::Result<Command> {
    match find_program(program) {
        Found::Fixed(program) => Ok(Command::new(program)),
        Found::Replaceable(found) => match ENGINE.get() {
            Some(engine) => Ok(sandboxed_by(engine, &found, std::env::vars_os())),
            None => Err(refused(program, &found)),
        },
        Found::Missing => Err(missing(program)),
    }
}

/// INVARIANT: The program sees no key or token of this process.
fn sandboxed_by(
    engine: &Path,
    program: &Path,
    env: impl Iterator<Item = (OsString, OsString)>,
) -> Command {
    let kept = env.filter(|(name, _)| {
        name == "PATH"
            || name.to_str().is_some_and(|name| {
                KEPT_VARIABLES.contains(&name)
                    || KEPT_PREFIXES.iter().any(|kept| name.starts_with(kept))
            })
    });
    let mut command = Command::new(engine);
    command
        .env_clear()
        .envs(kept)
        .arg(SANDBOXED_COMMAND)
        .arg(program);
    command
}

/// A program that gets a secret: one that no agent can replace, or else a copy
/// that Lucidos keeps in its private folder.
#[derive(Debug)]
pub struct Trusted {
    pub program: PathBuf,
    /// Where the copy came from.
    installed: Option<PathBuf>,
}

/// `at` is a path the owner set. Without it, `PATH` decides.
pub fn trusted(name: &str, at: Option<&str>) -> io::Result<Trusted> {
    let found = find_program(at.unwrap_or(name));
    let copy = || {
        let entry = crate::private_entry(COPIES_DIR).map(|folder| folder.join(name));
        entry.ok_or_else(|| io::Error::other("HOME is not set"))
    };
    match found {
        Found::Fixed(program) => Ok(Trusted {
            program,
            installed: None,
        }),
        Found::Replaceable(installed) => {
            let copy = copy()?;
            if !copy.exists() {
                save_copy(name, &installed)?;
            }
            Ok(Trusted {
                program: copy,
                installed: Some(installed),
            })
        }
        // A removed install leaves the copy, which still works.
        Found::Missing => match copy()? {
            copy if copy.exists() => Ok(Trusted {
                program: copy,
                installed: None,
            }),
            _ => Err(missing(at.unwrap_or(name))),
        },
    }
}

impl Trusted {
    /// A program that the caller answers for. Lucidos copies nothing.
    pub fn as_it_stands(program: PathBuf) -> Trusted {
        Trusted {
            program,
            installed: None,
        }
    }

    /// What to add to an error of this program: how to renew a copy whose
    /// installed program has changed.
    pub fn advice(&self, name: &str) -> Option<String> {
        let installed = std::fs::read(self.installed.as_ref()?).ok()?;
        let differs = std::fs::read(&self.program).map_or(true, |copy| copy != installed);
        let on_path =
            matches!(find(name), Found::Replaceable(at) if Some(&at) == self.installed.as_ref());
        let path = match &self.installed {
            Some(installed) if !on_path => format!(" --path '{}'", installed.display()),
            _ => String::new(),
        };
        differs.then(|| {
            format!(
                "The installed {name} has changed since Lucidos copied it. If you updated it, run \
                 `lucidos trust-program {name}{path}` in a terminal."
            )
        })
    }
}

/// How to renew the saved copy of `name`, when its installed program has changed.
pub fn renewal_advice(name: &str, at: Option<&str>) -> Option<String> {
    trusted(name, at).ok()?.advice(name)
}

/// Copies `installed` over the saved copy of `name`.
pub fn save_copy(name: &str, installed: &Path) -> io::Result<PathBuf> {
    let folder = crate::ensure_private_entry(COPIES_DIR)?;
    crate::ensure_storage_root(&folder)?;
    save_copy_in(&folder, name, installed)
}

/// INVARIANT: The copy appears whole. A crash leaves the earlier one in place.
fn save_copy_in(folder: &Path, name: &str, installed: &Path) -> io::Result<PathBuf> {
    let copy = folder.join(name);
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let staged = folder.join(format!(".{name}.{}.{number}", std::process::id()));
    let _ = std::fs::remove_file(&staged);
    let mut from = std::fs::File::open(installed)?;
    let mut opening = std::fs::File::options();
    let mut to = opening
        .write(true)
        .create_new(true)
        .mode(0o500)
        .open(&staged)?;
    let written = io::copy(&mut from, &mut to).and_then(|_| to.sync_all());
    drop(to);
    if let Err(error) = written.and_then(|()| std::fs::rename(&staged, &copy)) {
        let _ = std::fs::remove_file(&staged);
        return Err(error);
    }
    Ok(copy)
}

/// The installed `name` that a renewed copy comes from. `None` when no copy is
/// needed, since no agent can replace the installed one.
pub fn copy_source(name: &str) -> io::Result<Option<PathBuf>> {
    match find(name) {
        Found::Fixed(_) => Ok(None),
        Found::Replaceable(installed) => Ok(Some(installed)),
        Found::Missing => Err(missing(name)),
    }
}

/// `docker` for Lucidos itself. It reads nothing from `~/.docker`, which agents
/// can write, and talks to the saved daemon alone.
pub fn docker() -> io::Result<Command> {
    let program = trusted("docker", None)?.program;
    let mut command = Command::new(program);
    if !guarded() {
        return Ok(command);
    }
    let daemon = SavedDocker::load()?.ok_or_else(|| {
        io::Error::other("Lucidos has not saved the address of your Docker. Restart Lucidos.")
    })?;
    let config = crate::ensure_private_entry(DOCKER_CONFIG_DIR)?;
    crate::ensure_storage_root(&config)?;
    command
        .env("PATH", fixed_path())
        .env("DOCKER_CONFIG", config)
        .env("DOCKER_HOST", &daemon.host);
    for name in [
        "DOCKER_CONTEXT",
        "DOCKER_TLS",
        "DOCKER_TLS_VERIFY",
        "DOCKER_CERT_PATH",
    ] {
        command.env_remove(name);
    }
    if let Some(tls) = &daemon.tls {
        let asked = if tls.verified {
            "DOCKER_TLS_VERIFY"
        } else {
            "DOCKER_TLS"
        };
        command.env(asked, "1").env("DOCKER_CERT_PATH", &tls.folder);
    }
    Ok(command)
}

#[cfg(test)]
#[path = "programs_tests.rs"]
mod tests;
