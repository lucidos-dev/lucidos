//! The Docker daemons of this machine, and what keeps agents away from them. A
//! container runs outside the sandbox and can write the owner's files.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{push_unique, resolve_existing_prefix, start_up, temp_dirs, Policy};

/// Where Docker listens for TCP by its own convention, plain and with TLS.
pub const USUAL_PORTS: [u16; 2] = [2375, 2376];

const ENGINE_SETTINGS: &str = "/etc/docker/daemon.json";

/// Sockets below the home folder.
const HOME_SOCKETS: [&str; 7] = [
    ".docker/run/docker.sock",
    ".docker/desktop/docker.sock",
    ".colima/default/docker.sock",
    ".colima/docker.sock",
    ".lima/docker/sock/docker.sock",
    ".orbstack/run/docker.sock",
    ".rd/docker.sock",
];

/// The same below a user runtime folder.
const RUNTIME_SOCKETS: [&str; 2] = ["docker.sock", "podman/podman.sock"];

const SYSTEM_SOCKETS: [&str; 2] = ["/var/run/docker.sock", "/run/podman/podman.sock"];

/// Where Docker Desktop keeps the sockets of its own parts.
const DESKTOP_FOLDERS: &[&str] = if cfg!(target_os = "macos") {
    &[
        ".docker/run",
        ".docker/desktop",
        "Library/Containers/com.docker.docker/Data",
        ".local/share/containers/podman/machine",
    ]
} else {
    &[".docker/run", ".docker/desktop"]
};

/// Where a program that runs Docker in a virtual machine keeps that machine. Any
/// socket there may control it, and it can mount the home folder.
const MACHINE_FOLDERS: &[&str] = if cfg!(target_os = "macos") {
    &[
        ".colima",
        ".config/colima",
        ".lima",
        ".orbstack",
        ".rd",
        "Library/Application Support/rancher-desktop/lima",
    ]
} else {
    &[
        ".colima",
        ".config/colima",
        ".lima",
        ".rd",
        ".local/share/rancher-desktop/lima",
    ]
};

/// The key that opens a shell in such a machine, below its folder.
const MACHINE_KEYS: [&str; 3] = ["_config/user", "_lima/_config/user", "ssh/id_ed25519"];

/// Agents may write the stored contexts, and each start reads them. So only so
/// much of each is read, and more names than this refuse the start.
const LARGEST_CONTEXT: u64 = 64 * 1024;
const MOST_NAMES: usize = 512;

/// The longest path that a socket address holds.
const LONGEST_SOCKET: usize = 107;

/// The socket that `host` names, if it names one.
pub fn socket_of(host: &str) -> Option<PathBuf> {
    match Named::parse(host)? {
        Named::Socket(path) => Some(path),
        _ => None,
    }
}

/// The daemon that Lucidos itself uses.
#[derive(Debug, Clone, Copy)]
pub struct Own<'a> {
    /// Its address, as `DOCKER_HOST` spells it.
    pub host: &'a str,
    /// The folder of its `ca.pem`, `cert.pem` and `key.pem`.
    pub keys: Option<&'a Path>,
}

/// Keeps every known Docker daemon of this machine out of reach in `policy`.
/// `memory` is a file that no agent reaches. It holds each name seen before, so
/// an agent opens nothing by deleting one.
pub fn guard(policy: &mut Policy, memory: Option<&Path>, own: Option<Own>) -> io::Result<()> {
    guard_from(policy, memory, own, &|name| std::env::var_os(name))
}

fn guard_from(
    policy: &mut Policy,
    memory: Option<&Path>,
    own: Option<Own>,
    var: &impl Fn(&str) -> Option<OsString>,
) -> io::Result<()> {
    let usual = usual_sockets(var);
    let mut names = named(var)?;
    let own_name = own.and_then(|own| Named::parse(own.host));
    let keys = own_name.as_ref().and(own).and_then(|own| own.keys);
    if let Some(own) = own_name.filter(|own| !names.contains(own)) {
        names.push(own);
    }
    if let Some(memory) = memory {
        let known = recall(memory)?;
        let is_new = |one: &&Named| {
            !known.contains(one) && !matches!(one, Named::Socket(path) if usual.contains(path))
        };
        remember(memory, names.iter().filter(is_new))?;
        names.extend(known);
    }
    let mut sockets = usual;
    policy.refused_ports.extend(USUAL_PORTS);
    for name in names {
        match name {
            Named::Socket(path) => push_unique(&mut sockets, path),
            Named::Abstract(name) => policy.refused_abstract_sockets.push(name),
            Named::Port(port) if policy.refused_ports.contains(&port) => {}
            Named::Port(port) => policy.refused_ports.push(port),
        }
    }
    let home = folder(var, "HOME").unwrap_or_default();
    for machine in machine_folders(var) {
        policy
            .hidden
            .extend(MACHINE_KEYS.map(|key| machine.join(key)));
        policy.refused_sockets.push(machine.clone());
        close(policy, &machine, &home);
    }
    for desktop in desktop_folders(var) {
        policy.refused_sockets.push(desktop.clone());
        if cfg!(target_os = "macos") {
            close(policy, &desktop, &home);
        }
    }
    let set = var("DOCKER_HOST").and_then(|host| host.into_string().ok());
    for host in own.map(|own| own.host).into_iter().chain(set.as_deref()) {
        if let Some(socket) = socket_of(host) {
            close(policy, &socket, &home);
        }
    }
    // The key opens the daemon, and the other two say which one Lucidos trusts.
    if let Some(keys) = keys {
        policy.hidden.push(keys.join("key.pem"));
        for trusted in ["ca.pem", "cert.pem"] {
            close(policy, &keys.join(trusted), &home);
        }
    }
    // INVARIANT: Seatbelt judges a socket by its path, so no agent may move one.
    // On Linux the kernel names the listener, wherever its entry went.
    if cfg!(target_os = "macos") {
        for socket in &sockets {
            push_unique(&mut policy.kept_links, socket.clone());
            if let Some(real) = resolve_existing_prefix(socket) {
                push_unique(&mut policy.kept_links, real);
            }
        }
    }
    policy.refused_entries.extend(sockets);
    Ok(())
}

/// Closes `path` to writes, with each link that leads to it. On Linux that also
/// closes the folders above it to new entries, so a temporary folder stays open.
fn close(policy: &mut Policy, path: &Path, home: &Path) {
    let may_be_closed = |path: &Path| {
        cfg!(target_os = "macos") || start_up::may_be_closed(path, home, temp_dirs::roots())
    };
    let way = start_up::follow(path);
    for link in way.links {
        if may_be_closed(&link) {
            push_unique(&mut policy.kept_links, link);
        }
    }
    if may_be_closed(&way.target) {
        push_unique(&mut policy.read_only, way.target);
    }
}

fn folder(var: &impl Fn(&str) -> Option<OsString>, name: &str) -> Option<PathBuf> {
    var(name).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// Where Docker, Podman and the programs that bring them listen by default.
fn usual_sockets(var: &impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = SYSTEM_SOCKETS.map(PathBuf::from).into();
    if let Some(home) = folder(var, "HOME") {
        out.extend(HOME_SOCKETS.map(|socket| home.join(socket)));
    }
    // SAFETY: getuid has no preconditions.
    let runtime = PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }));
    let runtime = Some(runtime).filter(|_| cfg!(target_os = "linux"));
    for runtime in folder(var, "XDG_RUNTIME_DIR").into_iter().chain(runtime) {
        for socket in RUNTIME_SOCKETS {
            push_unique(&mut out, runtime.join(socket));
        }
    }
    out
}

fn machine_folders(var: &impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let home = folder(var, "HOME");
    let below = |home: PathBuf| MACHINE_FOLDERS.iter().map(move |name| home.join(name));
    let mut out: Vec<PathBuf> = home.into_iter().flat_map(below).collect();
    let config = folder(var, "XDG_CONFIG_HOME").map(|config| config.join("colima"));
    let moved = ["COLIMA_HOME", "LIMA_HOME"].map(|name| folder(var, name));
    for dir in moved.into_iter().chain([config]).flatten() {
        push_unique(&mut out, dir);
    }
    out
}

fn desktop_folders(var: &impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let home = folder(var, "HOME");
    let below = |home: PathBuf| DESKTOP_FOLDERS.iter().map(move |name| home.join(name));
    #[cfg(target_os = "macos")]
    let temp = temp_dirs::user_temp_dir();
    #[cfg(not(target_os = "macos"))]
    let temp: Option<PathBuf> = None;
    let podman = temp.map(|temp| temp.join("podman"));
    home.into_iter().flat_map(below).chain(podman).collect()
}

/// One daemon, as `DOCKER_HOST` or a stored context names it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Named {
    Socket(PathBuf),
    /// A name in the kernel's own socket namespace.
    Abstract(Vec<u8>),
    /// A TCP port of this machine.
    Port(u16),
}

impl Named {
    /// `None` for a daemon that no socket or port of this machine can be.
    fn parse(host: &str) -> Option<Named> {
        let (scheme, rest) = split_scheme(host);
        match scheme {
            "unix" => {
                if rest.len() > LONGEST_SOCKET || rest.contains(['\n', '\0']) {
                    return None;
                }
                if let Some(name) = rest.strip_prefix('@') {
                    return Some(Named::Abstract(name.into()));
                }
                let path = PathBuf::from(rest);
                path.is_absolute().then_some(Named::Socket(path))
            }
            "tcp" | "http" | "https" => {
                let (host, port) = split_port(rest.split(['/', '?']).next()?)?;
                may_be_here(host).then_some(Named::Port(port))
            }
            _ => None,
        }
    }

    /// The line that [`Named::parse`] reads back.
    fn line(&self) -> Option<String> {
        Some(match self {
            Named::Socket(path) => format!("unix://{}", path.to_str()?),
            Named::Abstract(name) => format!("unix://@{}", std::str::from_utf8(name).ok()?),
            Named::Port(port) => format!("tcp://localhost:{port}"),
        })
    }
}

/// `docker` reads an address without a scheme as TCP.
fn split_scheme(host: &str) -> (&str, &str) {
    let host = host.trim();
    host.split_once("://").unwrap_or(("tcp", host))
}

fn split_port(authority: &str) -> Option<(&str, u16)> {
    let (host, port) = match authority.strip_prefix('[') {
        Some(rest) => {
            let (host, port) = rest.split_once(']')?;
            (host, port.strip_prefix(':'))
        }
        None => match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        },
    };
    let port = port.map_or(Some(USUAL_PORTS[0]), |port| port.parse().ok())?;
    Some((host, port))
}

/// Whether `host` may be this machine. Only a lookup could place a host name, and
/// closing the port here costs a daemon on another machine nothing.
fn may_be_here(host: &str) -> bool {
    let ip = host.parse::<IpAddr>();
    ip.map_or(true, |ip| is_own(SocketAddr::new(ip, 0)))
}

/// Whether a connect to `address` ends at this machine. The system decides, since
/// it binds only to its own addresses. Where it gives no answer, this says yes.
pub fn is_own(mut address: SocketAddr) -> bool {
    address.set_port(0);
    if let SocketAddr::V6(six) = address {
        if let Some(four) = six.ip().to_ipv4_mapped() {
            address.set_ip(four.into());
        }
    }
    !matches!(UdpSocket::bind(address), Err(e) if e.kind() == io::ErrorKind::AddrNotAvailable)
}

/// What `DOCKER_HOST`, the stored contexts and the settings of the engine name.
fn named(var: &impl Fn(&str) -> Option<OsString>) -> io::Result<Vec<Named>> {
    let mut hosts: Vec<String> = Vec::new();
    hosts.extend(var("DOCKER_HOST").and_then(|host| host.into_string().ok()));
    let config = folder(var, "HOME").map(|home| home.join(".docker"));
    for config in folder(var, "DOCKER_CONFIG").into_iter().chain(config) {
        hosts.extend(context_hosts(&config)?);
    }
    hosts.extend(engine_hosts(Path::new(ENGINE_SETTINGS)));
    let mut out = Vec::new();
    for name in hosts.iter().filter_map(|host| Named::parse(host)) {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    Ok(out)
}

fn context_hosts(config: &Path) -> io::Result<Vec<String>> {
    let folder = config.join("contexts/meta");
    let contexts: Vec<_> = std::fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .take(MOST_NAMES + 1)
        .collect();
    if contexts.len() > MOST_NAMES {
        return Err(too_many(&folder));
    }
    let host = |context: io::Result<std::fs::DirEntry>| {
        let meta = read_json(&context.ok()?.path().join("meta.json"))?;
        Some(meta["Endpoints"]["docker"]["Host"].as_str()?.to_string())
    };
    Ok(contexts.into_iter().filter_map(host).collect())
}

fn too_many(place: &Path) -> io::Error {
    io::Error::other(format!(
        "{} names more than {MOST_NAMES} Docker daemons",
        place.display()
    ))
}

fn engine_hosts(settings: &Path) -> Vec<String> {
    let settings = read_json(settings).unwrap_or_default();
    let hosts = settings["hosts"].as_array().into_iter().flatten();
    hosts
        .filter_map(|host| Some(host.as_str()?.to_string()))
        .collect()
}

/// INVARIANT: Opening a named pipe never waits for a writer here.
fn read_json(path: &Path) -> Option<serde_json::Value> {
    let mut opening = std::fs::File::options();
    let opening = opening.read(true).custom_flags(libc::O_NONBLOCK);
    let file = opening.open(path).ok()?;
    let entry = file.metadata().ok()?;
    let mut text = Vec::new();
    (entry.is_file() && entry.len() <= LARGEST_CONTEXT).then_some(())?;
    file.take(LARGEST_CONTEXT).read_to_end(&mut text).ok()?;
    serde_json::from_slice(&text).ok()
}

fn recall(memory: &Path) -> io::Result<Vec<Named>> {
    let text = match std::fs::read_to_string(memory) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        text => text?,
    };
    let mut out = Vec::new();
    // A line that was cut short may read as another name.
    let whole = |line: &str| Named::parse(line).filter(|n| n.line().as_deref() == Some(line));
    for name in text.lines().filter_map(whole) {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    if out.len() > MOST_NAMES {
        return Err(too_many(memory));
    }
    Ok(out)
}

/// INVARIANT: Each write only appends, since engines and the gateway share the file.
/// The line break before a name ends a line that a crash cut short.
fn remember<'a>(memory: &Path, new: impl Iterator<Item = &'a Named>) -> io::Result<()> {
    let lines: String = new
        .filter_map(Named::line)
        .map(|line| format!("\n{line}\n"))
        .collect();
    if lines.is_empty() {
        return Ok(());
    }
    if let Some(folder) = memory.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut opening = std::fs::File::options();
    let mut file = opening.append(true).create(true).mode(0o600).open(memory)?;
    file.write_all(lines.as_bytes())
}

/// Where the address of a Docker daemon leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerDaemon {
    Here(Daemon),
    /// On another machine, where a container cannot change files of this one.
    Elsewhere,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Daemon {
    pub address: Address,
    pub tls: Option<Tls>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    Socket(PathBuf),
    /// A name in the kernel's own socket namespace.
    Abstract(Vec<u8>),
    Tcp {
        host: String,
        port: u16,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tls {
    /// The folder of `ca.pem`, `cert.pem` and `key.pem`.
    pub folder: PathBuf,
    /// Whether the certificate of the daemon must be valid.
    pub verified: bool,
}

/// The daemon at `host`, as `DOCKER_HOST` spells it. INVARIANT: It may look up a
/// host name, so it can block for up to [`LONGEST_LOOKUP`].
pub fn daemon_at(host: &str, tls: Option<Tls>) -> OwnerDaemon {
    let here = |address, tls| OwnerDaemon::Here(Daemon { address, tls });
    match Named::parse(host) {
        Some(Named::Socket(path)) => here(Address::Socket(path), None),
        Some(Named::Abstract(name)) => here(Address::Abstract(name), None),
        Some(Named::Port(port)) => {
            let authority = split_scheme(host).1.split(['/', '?']).next();
            let host = authority.and_then(split_port).map_or("", |(host, _)| host);
            let host = if host.is_empty() { "localhost" } else { host };
            if is_this_machine(host) {
                let host = host.to_string();
                return here(Address::Tcp { host, port }, tls);
            }
            OwnerDaemon::Elsewhere
        }
        None => OwnerDaemon::Elsewhere,
    }
}

/// How long a name lookup may take.
const LONGEST_LOOKUP: Duration = Duration::from_secs(2);

/// Whether `host` leads here. A name that cannot be looked up counts as here,
/// so its daemon stays behind the permission.
fn is_this_machine(host: &str) -> bool {
    if host == "localhost" || host.parse::<IpAddr>().is_ok() {
        return may_be_here(host);
    }
    let (send, found) = std::sync::mpsc::channel();
    let name = host.to_string();
    std::thread::spawn(move || {
        let _ = send.send((name.as_str(), 0).to_socket_addrs().map(Vec::from_iter));
    });
    match found.recv_timeout(LONGEST_LOOKUP) {
        Ok(Ok(addresses)) => addresses.into_iter().any(is_own),
        _ => true,
    }
}

/// Creates the folder that the first build needs. No agent can create it beside
/// a protected socket or key.
pub fn prepare_config(config: &Path, own: Option<Own>) -> io::Result<()> {
    let socket = own.and_then(|own| socket_of(own.host));
    let keys = own.and_then(|own| own.keys);
    let mut closed = socket.as_deref().into_iter().chain(keys);
    if closed.any(|closed| closed.starts_with(config)) {
        std::fs::create_dir_all(config.join("buildx"))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "docker_tests.rs"]
mod tests;
