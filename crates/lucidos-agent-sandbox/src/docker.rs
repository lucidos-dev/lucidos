//! Whether an agent can reach a Docker daemon on this machine. A container runs
//! outside the sandbox and can write the owner's files.

use std::ffi::{CString, OsString};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const HOST_SCHEME: &str = "unix://";

/// Agents may write the stored contexts, and each health check reads them. So
/// only so many are read, and only so much of each.
const MOST_CONTEXTS: usize = 64;
const LARGEST_CONTEXT: u64 = 64 * 1024;

/// INVARIANT: This only asks for the right to connect. A connect would make
/// systemd start an idle daemon, and running the `docker` program would start
/// whatever an agent put first on `PATH`.
pub fn reachable() -> bool {
    sockets(|name| std::env::var_os(name)).any(|socket| may_connect(&socket))
}

/// Where Docker listens: its own defaults, `$DOCKER_HOST`, and last each context
/// that its command line tool has stored.
fn sockets(var: impl Fn(&str) -> Option<OsString>) -> impl Iterator<Item = PathBuf> {
    let folder = |name: &str| var(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let home = folder("HOME");
    let known = [
        Some(PathBuf::from("/var/run/docker.sock")),
        folder("XDG_RUNTIME_DIR").map(|runtime| runtime.join("docker.sock")),
        home.as_ref()
            .map(|home| home.join(".docker/run/docker.sock")),
        var("DOCKER_HOST").and_then(|host| socket_of(host.to_str()?)),
    ];
    let config = folder("DOCKER_CONFIG").or_else(|| home.map(|home| home.join(".docker")));
    let stored = config.into_iter().flat_map(context_sockets);
    known.into_iter().flatten().chain(stored)
}

fn socket_of(host: &str) -> Option<PathBuf> {
    host.strip_prefix(HOST_SCHEME)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn context_sockets(config: PathBuf) -> impl Iterator<Item = PathBuf> {
    let contexts = std::fs::read_dir(config.join("contexts/meta"));
    let contexts = contexts.into_iter().flatten().take(MOST_CONTEXTS);
    contexts.filter_map(|context| {
        let text = read_context(&context.ok()?.path().join("meta.json"))?;
        let meta: serde_json::Value = serde_json::from_slice(&text).ok()?;
        socket_of(meta["Endpoints"]["docker"]["Host"].as_str()?)
    })
}

/// INVARIANT: Opening a named pipe never waits for a writer here.
fn read_context(path: &Path) -> Option<Vec<u8>> {
    let mut opening = std::fs::File::options();
    let opening = opening.read(true).custom_flags(libc::O_NONBLOCK);
    let file = opening.open(path).ok()?;
    let entry = file.metadata().ok()?;
    let mut text = Vec::new();
    (entry.is_file() && entry.len() <= LARGEST_CONTEXT).then_some(())?;
    file.take(LARGEST_CONTEXT).read_to_end(&mut text).ok()?;
    Some(text)
}

/// Whether this user may connect to `path`. Both systems ask for write access.
fn may_connect(path: &Path) -> bool {
    let is_socket = std::fs::metadata(path).is_ok_and(|meta| meta.file_type().is_socket());
    let Ok(name) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `name` is a valid C string for the whole call.
    is_socket && unsafe { libc::access(name.as_ptr(), libc::W_OK) } == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    fn found(vars: &[(&str, &Path)]) -> Vec<PathBuf> {
        sockets(|name| {
            vars.iter()
                .find(|(known, _)| *known == name)
                .map(|(_, value)| value.as_os_str().to_owned())
        })
        .collect()
    }

    #[test]
    fn the_defaults_follow_the_home_and_runtime_folders() {
        let found = found(&[
            ("HOME", Path::new("/home/u")),
            ("XDG_RUNTIME_DIR", Path::new("/run/user/7")),
        ]);
        for socket in [
            "/var/run/docker.sock",
            "/run/user/7/docker.sock",
            "/home/u/.docker/run/docker.sock",
        ] {
            assert!(found.contains(&PathBuf::from(socket)), "{socket}");
        }
    }

    #[test]
    fn a_host_counts_only_when_it_names_a_local_socket() {
        let local = found(&[("DOCKER_HOST", Path::new("unix:///srv/d.sock"))]);
        assert!(local.contains(&PathBuf::from("/srv/d.sock")));
        let remote = found(&[("DOCKER_HOST", Path::new("ssh://build.example.com"))]);
        assert_eq!(remote, found(&[]));
    }

    #[test]
    fn a_stored_context_names_its_socket() {
        let config = tempfile::tempdir().unwrap();
        for (id, meta) in [
            (
                "a",
                r#"{"Name":"vm","Endpoints":{"docker":{"Host":"unix:///srv/vm.sock"}}}"#,
            ),
            ("b", "not json"),
        ] {
            let folder = config.path().join("contexts/meta").join(id);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("meta.json"), meta).unwrap();
        }
        let found = found(&[("DOCKER_CONFIG", config.path())]);
        assert!(found.contains(&PathBuf::from("/srv/vm.sock")));
    }

    #[test]
    fn a_context_that_is_no_small_file_is_passed_over() {
        let config = tempfile::tempdir().unwrap();
        let folder = |id: &str| {
            let folder = config.path().join("contexts/meta").join(id);
            std::fs::create_dir_all(&folder).unwrap();
            folder.join("meta.json")
        };
        let pipe = CString::new(folder("pipe").as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        std::os::unix::fs::symlink("/dev/zero", folder("endless")).unwrap();
        let host = r#"{"Endpoints":{"docker":{"Host":"unix:///srv/big.sock"}}}"#;
        let padded = host.to_string() + &" ".repeat(LARGEST_CONTEXT as usize);
        std::fs::write(folder("large"), padded).unwrap();
        let known = found(&[]);
        assert_eq!(found(&[("DOCKER_CONFIG", config.path())]), known);
    }

    #[test]
    fn only_a_socket_that_exists_may_be_connected_to() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("docker.sock");
        assert!(!may_connect(&socket));
        std::fs::write(&socket, "").unwrap();
        assert!(!may_connect(&socket), "a plain file is no socket");
        std::fs::remove_file(&socket).unwrap();
        let _listener = UnixListener::bind(&socket).unwrap();
        assert!(may_connect(&socket));
    }
}
