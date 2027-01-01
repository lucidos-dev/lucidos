//! The owner's *start-up machinery*: what runs a program without a further act
//! of the owner beyond a login, a new shell or a restart.

use std::collections::{HashSet, VecDeque};
#[cfg(target_os = "linux")]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};

use crate::{beneath, push_unique, temp_dirs, Placement, Policy};

/// Folders in the config folder. Each one covers every name in it.
const CONFIG_FOLDERS: &[&str] = if cfg!(target_os = "macos") {
    &["fish"]
} else {
    &[
        "fish",
        "systemd",
        "containers/systemd",
        "autostart",
        "environment.d",
        "plasma-workspace",
    ]
};

const DATA_FOLDERS: &[&str] = if cfg!(target_os = "macos") {
    &[]
} else {
    &["systemd", "dbus-1"]
};

/// Zsh runs a newer compiled `.zwc` file in place of the one it belongs to.
const ZSH_FILES: [&str; 10] = [
    ".zshenv",
    ".zshenv.zwc",
    ".zprofile",
    ".zprofile.zwc",
    ".zshrc",
    ".zshrc.zwc",
    ".zlogin",
    ".zlogin.zwc",
    ".zlogout",
    ".zlogout.zwc",
];

const HOME_FILES: [&str; 15] = [
    ".profile",
    ".bash_profile",
    ".bash_login",
    ".bashrc",
    ".bash_aliases",
    ".bash_logout",
    ".pam_environment",
    ".xinitrc",
    ".xprofile",
    ".xsession",
    ".xsessionrc",
    ".ssh/authorized_keys",
    ".ssh/authorized_keys2",
    ".ssh/rc",
    ".ssh/environment",
];

/// Where a start keeps spare folders in a user runtime folder. That folder is a
/// disk of its own, and no folder moves from one disk to another.
const RUNTIME_POOL: &str = "lucidos-spare-folders";

/// Folders that common tools create in the user runtime folder while the login
/// shell starts. That shell gets no placed folders.
const RUNTIME_FOLDERS: [&str; 1] = ["fnm_multishells"];

/// Before the name of a variable that only the owner's login shell sets. The
/// gateway passes on such a value under this name, so no program obeys it.
const SHELL_VALUE_PREFIX: &str = "LUCIDOS_LOGIN_SHELL_";

/// Where one machine keeps its start-up machinery.
#[derive(Debug, Clone, Default)]
pub struct Roots {
    pub home: PathBuf,
    /// Every folder that serves as `$XDG_CONFIG_HOME` for some program here.
    pub config: Vec<PathBuf>,
    /// The same for `$XDG_DATA_HOME`.
    pub data: Vec<PathBuf>,
    /// The same for `$ZDOTDIR`.
    pub zsh: Vec<PathBuf>,
    /// Paths named whole, such as the folders a running user manager reads.
    pub units: Vec<PathBuf>,
    /// Every user runtime folder. Only Linux has one.
    pub runtime: Vec<PathBuf>,
    /// Sockets, and folders of them, whose server starts programs on request.
    pub sockets: Vec<PathBuf>,
    /// The same, for names in the kernel's own socket namespace.
    pub abstract_sockets: Vec<Vec<u8>>,
}

impl Roots {
    /// The defaults below `home`, beside the values this process has.
    fn from_env(home: PathBuf, var: impl Fn(&str) -> Option<OsString>) -> Roots {
        let mut roots = Roots {
            config: vec![home.join(".config")],
            data: vec![home.join(".local/share")],
            zsh: vec![home.clone()],
            units: Vec::new(),
            runtime: Vec::new(),
            sockets: Vec::new(),
            abstract_sockets: Vec::new(),
            home,
        };
        roots.relocate(&var);
        roots
    }

    fn relocate(&mut self, var: &impl Fn(&str) -> Option<OsString>) {
        for (list, name) in [
            (&mut self.config, "XDG_CONFIG_HOME"),
            (&mut self.data, "XDG_DATA_HOME"),
            (&mut self.zsh, "ZDOTDIR"),
        ] {
            if let Some(dir) = absolute(var(name)) {
                push_unique(list, dir);
            }
        }
        #[cfg(target_os = "linux")]
        {
            if let Some(runtime) = absolute(var("XDG_RUNTIME_DIR")) {
                self.serve_from(&runtime);
            }
            if let Some(address) = var("DBUS_SESSION_BUS_ADDRESS") {
                self.serve_at(&address);
            }
        }
    }

    /// The user runtime folder at `runtime`.
    #[cfg(target_os = "linux")]
    fn serve_from(&mut self, runtime: &Path) {
        push_unique(&mut self.runtime, runtime.to_path_buf());
        for folder in ["systemd", "dbus-1"] {
            push_unique(&mut self.units, runtime.join(folder));
        }
        for socket in ["bus", "systemd"] {
            push_unique(&mut self.sockets, runtime.join(socket));
        }
    }

    /// The session bus at `address`, in the form that the D-Bus specification sets.
    #[cfg(target_os = "linux")]
    fn serve_at(&mut self, address: &OsStr) {
        for socket in bus_sockets(address.as_bytes()) {
            match socket {
                BusSocket::Path(path) => push_unique(&mut self.sockets, path),
                BusSocket::Abstract(name) => {
                    if !self.abstract_sockets.contains(&name) {
                        self.abstract_sockets.push(name);
                    }
                }
            }
        }
    }

    /// `None` when this process has no home, so nothing here is the owner's.
    pub fn for_machine() -> Option<Roots> {
        let home = absolute(std::env::var_os("HOME"))?;
        let mut roots = Roots::from_env(home, |name| std::env::var_os(name));
        roots.relocate(&|name| std::env::var_os(format!("{SHELL_VALUE_PREFIX}{name}")));
        // A service has no `XDG_RUNTIME_DIR` when its owner is not logged in yet.
        #[cfg(target_os = "linux")]
        // SAFETY: getuid has no preconditions.
        roots.serve_from(&PathBuf::from(format!("/run/user/{}", unsafe {
            libc::getuid()
        })));
        #[cfg(target_os = "linux")]
        {
            let own = owner_folders("SCREENDIR").chain([roots.home.join(".screen")]);
            roots.units.extend(screen_pipes(own));
        }
        #[cfg(target_os = "macos")]
        {
            let multiplexers = Multiplexers {
                home: &roots.home,
                // SAFETY: getuid has no preconditions.
                uid: unsafe { libc::getuid() },
                temp: crate::temp_dirs::user_temp_dir(),
                tmux: owner_folders("TMUX_TMPDIR").collect(),
                screen: owner_folders("SCREENDIR").collect(),
            };
            let folders = multiplexers.server_folders(crate::temp_dirs::roots());
            roots.sockets.extend(folders.iter().cloned());
            roots.units.extend(folders);
        }
        #[cfg(target_os = "linux")]
        if let Some(manager) = manager::known() {
            roots.join(manager);
        }
        Some(roots)
    }

    /// Adds what the running user service manager reads.
    #[cfg(target_os = "linux")]
    fn join(&mut self, manager: &manager::Manager) {
        self.relocate(&|name| manager.var(name));
        for dir in &manager.unit_path {
            if owner_can_change(dir) {
                push_unique(&mut self.units, dir.clone());
            }
        }
    }

    /// The folders above start-up folders, where other programs keep their own.
    /// Landlock refuses every new entry there.
    fn shared_folders(&self) -> Vec<PathBuf> {
        let mut out = self.config.clone();
        let local = [self.home.join(".local")];
        for dir in self.data.iter().chain(&local).chain(&self.runtime) {
            push_unique(&mut out, dir.clone());
        }
        out
    }

    fn runtime_pools(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.runtime.iter().map(|dir| dir.join(RUNTIME_POOL))
    }

    /// How an agent gets new folders in the shared ones. `pool` serves the disk of
    /// the home folder.
    pub fn placement(&self, pool: PathBuf) -> Placement {
        Placement {
            pools: [pool].into_iter().chain(self.runtime_pools()).collect(),
            parents: self.shared_folders(),
        }
    }

    /// Creates what a login shell without placed folders needs in the runtime
    /// folder. A failure leaves the shell as it would be without this.
    pub fn prepare_runtime(&self) {
        for dir in &self.runtime {
            for name in RUNTIME_FOLDERS {
                let _ = std::fs::create_dir(dir.join(name));
            }
        }
    }

    /// Every start-up path. A missing one is listed too.
    pub fn paths(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let below = |dirs: &[PathBuf], names: &[&str], out: &mut Vec<PathBuf>| {
            for dir in dirs {
                for name in names {
                    push_unique(out, dir.join(name));
                }
            }
        };
        below(&self.config, CONFIG_FOLDERS, &mut out);
        below(&self.data, DATA_FOLDERS, &mut out);
        below(&self.zsh, &ZSH_FILES, &mut out);
        below(std::slice::from_ref(&self.home), &HOME_FILES, &mut out);
        if cfg!(target_os = "macos") {
            push_unique(&mut out, self.home.join("Library/LaunchAgents"));
        }
        for dir in &self.units {
            push_unique(&mut out, dir.clone());
        }
        out
    }
}

/// Launcher sockets and placement pools must not bypass a thread's write boundary.
pub fn guard_launchers(policy: &mut Policy, roots: &Roots) {
    policy.refused_sockets.extend(roots.sockets.iter().cloned());
    policy
        .refused_abstract_sockets
        .extend(roots.abstract_sockets.iter().cloned());
    for pool in roots.runtime_pools() {
        push_unique(&mut policy.read_only, pool);
    }
}

/// Guard every start-up path in `policy`, with each link that leads to one, and
/// every socket that starts programs.
pub fn guard(policy: &mut Policy, roots: Option<Roots>) {
    let Some(roots) = roots else {
        return;
    };
    guard_launchers(policy, &roots);
    let mut folders = VecDeque::new();
    for path in roots.paths() {
        let way = follow(&path);
        for link in way.links {
            push_unique(&mut policy.kept_links, link);
        }
        folders.push_back(way.target.clone());
        push_unique(&mut policy.read_only, way.target);
        push_unique(&mut policy.read_only, path);
    }
    guard_linked(policy, folders, &roots.home, temp_dirs::roots());
}

/// Guards what the links inside `folders` lead to, and each link on the way. A
/// unit may stand in a repository, with only a link to it where the manager looks.
///
/// INVARIANT: Every entry is looked at. A limit would leave the rest open, and
/// nothing would say so.
fn guard_linked(
    policy: &mut Policy,
    mut folders: VecDeque<PathBuf>,
    home: &Path,
    temp: &[PathBuf],
) {
    let mut seen = HashSet::new();
    while let Some(folder) = folders.pop_front() {
        if !seen.insert(folder.clone()) {
            continue;
        }
        let entries = std::fs::read_dir(&folder).into_iter().flatten().flatten();
        for entry in entries {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                folders.push_back(entry.path());
            }
            if !kind.is_symlink() {
                continue;
            }
            let way = follow(&entry.path());
            // INVARIANT: A link on the way is kept even where the end needs nothing.
            // Whoever replaces it picks another end.
            for link in way.links {
                if !is_read_only(policy, &link) && may_be_closed(&link, home, temp) {
                    push_unique(&mut policy.kept_links, link);
                }
            }
            let end = way.target;
            if is_plain(&end) && may_be_closed(&end, home, temp) {
                if !is_read_only(policy, &end) {
                    policy.read_only.push(end.clone());
                }
                folders.push_back(end);
            }
        }
    }
}

fn is_read_only(policy: &Policy, path: &Path) -> bool {
    policy.read_only.iter().any(|dir| beneath(path, dir))
}

/// Whether `path` is a file, a folder or missing, and no device.
fn is_plain(path: &Path) -> bool {
    path.metadata()
        .map_or(true, |entry| entry.is_file() || entry.is_dir())
}

/// Whether `path` needs to be closed to agents, and they can still work then. On
/// Linux no folder above it takes a new entry, so a temporary folder must not be
/// one of those.
pub(crate) fn may_be_closed(path: &Path, home: &Path, temp: &[PathBuf]) -> bool {
    let closes_temp = temp
        .iter()
        .any(|dir| beneath(dir, path) || (beneath(path, dir) && !beneath(home, dir)));
    !beneath(home, path) && !closes_temp && owner_can_change(path)
}

/// Whether this user could change `path`, make it, or put another in its place.
fn owner_can_change(path: &Path) -> bool {
    path.ancestors().any(|path| {
        std::ffi::CString::new(path.as_os_str().as_bytes())
            // SAFETY: a NUL-terminated path that outlives the call.
            .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
    })
}

/// Older builds of screen take commands over a named pipe. No connect filter sees
/// that, so each running server's pipe is guarded as a file.
#[cfg(target_os = "linux")]
fn screen_pipes(own: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    use std::os::unix::fs::FileTypeExt;

    let entries = |dir: PathBuf| std::fs::read_dir(dir).into_iter().flatten().flatten();
    let shared = ["/run/screen", "/tmp/screens", "/tmp/uscreens"]
        .into_iter()
        .flat_map(|dir| entries(dir.into()))
        .map(|entry| entry.path());
    own.chain(shared)
        .flat_map(entries)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_fifo()))
        .map(|entry| entry.path())
        .collect()
}

/// Where tmux and screen look for a running server. Seatbelt cannot ask who owns
/// a socket, so on macOS these folders stand for the owner's servers.
#[cfg(any(target_os = "macos", test))]
struct Multiplexers<'a> {
    home: &'a Path,
    uid: u32,
    /// The user's own temporary folder, where the screen of macOS keeps its sockets.
    temp: Option<PathBuf>,
    /// Each known `$TMUX_TMPDIR`.
    tmux: Vec<PathBuf>,
    /// Each known `$SCREENDIR`.
    screen: Vec<PathBuf>,
}

#[cfg(any(target_os = "macos", test))]
impl Multiplexers<'_> {
    /// INVARIANT: No answer holds the home folder or one of `temp_roots`, since agents
    /// must still write there.
    fn server_folders(self, temp_roots: &[PathBuf]) -> Vec<PathBuf> {
        let tmux = [PathBuf::from("/tmp")].into_iter().chain(self.tmux);
        let mut out: Vec<PathBuf> = tmux
            .map(|dir| dir.join(format!("tmux-{}", self.uid)))
            .collect();
        out.extend(["/tmp/screens", "/tmp/uscreens"].map(PathBuf::from));
        out.push(self.home.join(".screen"));
        out.extend(self.temp.map(|dir| dir.join(".screen")));
        out.extend(self.screen);
        out.retain(|dir| {
            !self.home.starts_with(dir) && !temp_roots.iter().any(|root| root.starts_with(dir))
        });
        out
    }
}

/// The folder that `name` holds, here and in the owner's login shell.
fn owner_folders(name: &str) -> impl Iterator<Item = PathBuf> {
    [name.to_string(), format!("{SHELL_VALUE_PREFIX}{name}")]
        .into_iter()
        .filter_map(|name| absolute(std::env::var_os(name)))
}

fn absolute(value: Option<OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
enum BusSocket {
    Path(PathBuf),
    Abstract(Vec<u8>),
}

/// Every local socket in a D-Bus address such as `unix:path=/run/bus,guid=0a;…`.
#[cfg(target_os = "linux")]
fn bus_sockets(address: &[u8]) -> Vec<BusSocket> {
    let pairs = address
        .split(|byte| *byte == b';')
        .filter_map(|one| one.strip_prefix(b"unix:"))
        .flat_map(|one| one.split(|byte| *byte == b','));
    pairs
        .filter_map(|pair| {
            let at = pair.iter().position(|byte| *byte == b'=')?;
            let value = unescape(&pair[at + 1..]);
            match &pair[..at] {
                b"path" => Some(BusSocket::Path(OsString::from_vec(value).into())),
                b"abstract" => Some(BusSocket::Abstract(value)),
                _ => None,
            }
        })
        .collect()
}

/// `%2f` and the like, as the D-Bus specification writes a byte.
#[cfg(target_os = "linux")]
fn unescape(value: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut left = value;
    while let Some((byte, rest)) = left.split_first() {
        let escaped = (*byte == b'%')
            .then(|| std::str::from_utf8(rest.get(..2)?).ok())
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(escaped.unwrap_or(*byte));
        left = if escaped.is_some() { &rest[2..] } else { rest };
    }
    out
}

pub(crate) struct Way {
    pub links: Vec<PathBuf>,
    pub target: PathBuf,
}

/// As many links as Linux follows before it answers ELOOP.
const MOST_LINKS: usize = 40;

/// Each link on the way from `/` to what `path` names, where each really is.
/// What does not exist is kept as written.
pub(crate) fn follow(path: &Path) -> Way {
    let mut links = Vec::new();
    let mut here = PathBuf::from("/");
    let mut left: Vec<OsString> = names(path);
    while let Some(name) = left.pop() {
        if name == ".." {
            here.pop();
            continue;
        }
        let next = here.join(&name);
        match std::fs::read_link(&next) {
            Ok(target) if links.len() < MOST_LINKS => {
                if target.is_absolute() {
                    here = PathBuf::from("/");
                }
                left.extend(names(&target));
                links.push(next);
            }
            _ => here = next,
        }
    }
    Way {
        links,
        target: here,
    }
}

/// The names in `path`, last one first.
fn names(path: &Path) -> Vec<OsString> {
    path.components()
        .rev()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_os_string()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        })
        .collect()
}

/// What the running user service manager itself says it reads. Its environment
/// can differ from this process's.
#[cfg(target_os = "linux")]
mod manager {
    use std::ffi::OsString;
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    #[derive(Debug, Default, PartialEq, Eq)]
    pub struct Manager {
        pub unit_path: Vec<PathBuf>,
        environment: Vec<(String, String)>,
    }

    impl Manager {
        pub fn var(&self, name: &str) -> Option<OsString> {
            self.environment
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into())
        }

        pub(super) fn parse(unit_path: &str, environment: &str) -> Manager {
            Manager {
                unit_path: unit_path
                    .split_whitespace()
                    .map(PathBuf::from)
                    .filter(|dir| dir.is_absolute())
                    .collect(),
                environment: environment
                    .lines()
                    .filter_map(|line| line.split_once('='))
                    .map(|(name, value)| (name.to_string(), unquote(value)))
                    .collect(),
            }
        }
    }

    /// `systemctl show-environment` writes a value that needs it as `$'…'`.
    fn unquote(value: &str) -> String {
        let Some(quoted) = value
            .strip_prefix("$'")
            .and_then(|rest| rest.strip_suffix('\''))
        else {
            return value.to_string();
        };
        let mut out = String::new();
        let mut chars = quoted.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => out.extend(chars.next()),
                c => out.push(c),
            }
        }
        out
    }

    /// The manager's answer, asked once per process. `None` with no manager.
    pub fn known() -> Option<&'static Manager> {
        static KNOWN: OnceLock<Option<Manager>> = OnceLock::new();
        KNOWN
            .get_or_init(|| {
                let unit_path = ask(&["show", "--property=UnitPath", "--value"])?;
                let environment = ask(&["show-environment"]).unwrap_or_default();
                Some(Manager::parse(&unit_path, &environment))
            })
            .as_ref()
    }

    /// INVARIANT: This runs outside the sandbox, so `PATH` never picks the program.
    /// Agents may write in folders that the owner's `PATH` names.
    const PROGRAMS: [&str; 3] = [
        "/usr/bin/systemctl",
        "/bin/systemctl",
        "/run/current-system/sw/bin/systemctl",
    ];

    const LIMIT: Duration = Duration::from_secs(2);

    fn ask(args: &[&str]) -> Option<String> {
        let program = PROGRAMS.iter().find(|path| Path::new(path).exists())?;
        let mut asking = Command::new(program);
        asking.arg("--user").args(args);
        answer(asking, LIMIT)
    }

    /// What `asking` says when it succeeds within `limit`.
    ///
    /// INVARIANT: Starts no thread, since the gateway asks before it sets variables.
    pub(super) fn answer(mut asking: Command, limit: Duration) -> Option<String> {
        let end = Instant::now() + limit;
        let mut child = asking
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let said = read_until(&mut child, end);
        while said.is_some() && Instant::now() < end {
            match child.try_wait() {
                Ok(Some(status)) => return said.filter(|_| status.success()),
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        None
    }

    /// All that `child` writes. `None` when it still writes at `end`.
    ///
    /// INVARIANT: Reads while the child runs. A full pipe would stop it.
    fn read_until(child: &mut Child, end: Instant) -> Option<String> {
        let mut pipe = child.stdout.take()?;
        let mut said = Vec::new();
        let mut part = [0; 4096];
        loop {
            let left = end.checked_duration_since(Instant::now())?;
            let mut ready = libc::pollfd {
                fd: pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one descriptor that stays open for the call.
            match unsafe { libc::poll(&mut ready, 1, left.as_millis() as i32 + 1) } {
                0 => return None,
                -1 => continue,
                _ => {}
            }
            match pipe.read(&mut part).ok()? {
                0 => return Some(String::from_utf8_lossy(&said).into_owned()),
                read => said.extend_from_slice(&part[..read]),
            }
        }
    }
}

/// Creates the file that `ssh` adds each new host to. No agent can create it
/// beside the protected files in `~/.ssh`.
pub fn prepare_known_hosts(ssh: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    if !ssh.is_dir() {
        return Ok(());
    }
    let made = std::fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(ssh.join("known_hosts"));
    match made {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn roots_with(vars: &[(&str, &str)]) -> Roots {
        Roots::from_env("/home/u".into(), |name| {
            let (_, value) = vars.iter().find(|(key, _)| *key == name)?;
            Some(value.into())
        })
    }

    #[test]
    fn a_relocated_folder_joins_the_default_one() {
        let paths = roots_with(&[("XDG_CONFIG_HOME", "/conf"), ("ZDOTDIR", "/z")]).paths();
        for path in [
            "/home/u/.config/fish",
            "/conf/fish",
            "/home/u/.zshrc",
            "/z/.zshrc",
        ] {
            assert!(paths.contains(&path.into()), "{path}");
        }
    }

    #[test]
    fn a_relative_or_empty_folder_is_ignored() {
        let plain = roots_with(&[]).paths();
        let odd = roots_with(&[("XDG_CONFIG_HOME", ""), ("ZDOTDIR", "z")]);
        assert_eq!(odd.paths(), plain);
    }

    #[test]
    fn every_link_on_the_way_is_kept_and_its_target_is_read_only() {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().canonicalize().unwrap();
        std::fs::create_dir(home.join("dot")).unwrap();
        symlink("dot/middle", home.join(".zshrc")).unwrap();
        symlink("../dot/real", home.join("dot/middle")).unwrap();
        let mut policy = Policy::default();
        guard(&mut policy, Some(Roots::from_env(home.clone(), |_| None)));
        assert_eq!(
            policy.kept_links,
            [home.join(".zshrc"), home.join("dot/middle")]
        );
        assert!(policy.read_only.contains(&home.join("dot/real")));
    }

    fn multiplexers<'a>(tmux: &[&str], screen: &[&str]) -> Multiplexers<'a> {
        Multiplexers {
            home: Path::new("/Users/me"),
            uid: 501,
            temp: Some("/var/folders/ab/T/".into()),
            tmux: tmux.iter().map(PathBuf::from).collect(),
            screen: screen.iter().map(PathBuf::from).collect(),
        }
    }

    #[test]
    fn every_folder_of_a_multiplexer_server_is_named() {
        let found = multiplexers(&["/t"], &["/s"]).server_folders(&[]);
        for folder in [
            "/tmp/tmux-501",
            "/t/tmux-501",
            "/s",
            "/Users/me/.screen",
            "/var/folders/ab/T/.screen",
            "/tmp/uscreens",
        ] {
            assert!(found.contains(&folder.into()), "{folder}: {found:?}");
        }
    }

    #[test]
    fn a_server_folder_never_takes_the_temporary_folder_or_the_home_with_it() {
        let temp = [PathBuf::from("/var/folders/ab/T")];
        let odd = ["/var/folders/ab/T", "/Users", "/Users/me"];
        let found = multiplexers(&["/var/folders/ab/T"], &odd).server_folders(&temp);
        assert!(found.contains(&"/var/folders/ab/T/tmux-501".into()));
        for folder in odd {
            assert!(!found.contains(&folder.into()), "{folder}: {found:?}");
        }
    }

    /// A home with one start-up folder, and `guard` over it.
    fn guarded(prepare: impl Fn(&Path, &Path)) -> (tempfile::TempDir, PathBuf, Policy) {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().canonicalize().unwrap();
        let fish = home.join(".config/fish");
        std::fs::create_dir_all(&fish).unwrap();
        prepare(&home, &fish);
        let mut policy = Policy::default();
        guard(&mut policy, Some(Roots::from_env(home.clone(), |_| None)));
        (scratch, home, policy)
    }

    #[test]
    fn what_a_link_inside_a_start_up_folder_leads_to_is_read_only() {
        let (_dir, home, policy) = guarded(|home, fish| {
            std::fs::create_dir_all(home.join("dots/more")).unwrap();
            std::fs::create_dir(fish.join("conf.d")).unwrap();
            std::fs::write(home.join("dots/real"), "").unwrap();
            symlink(home.join("dots/real"), home.join("dots/middle")).unwrap();
            symlink("../../../dots/middle", fish.join("conf.d/a.fish")).unwrap();
            symlink(home.join("dots/more"), fish.join("functions")).unwrap();
            symlink(home.join("dots/far"), home.join("dots/more/b.fish")).unwrap();
        });
        for target in ["dots/real", "dots/more", "dots/far"] {
            assert!(policy.read_only.contains(&home.join(target)), "{target}");
        }
        assert!(policy.kept_links.contains(&home.join("dots/middle")));
    }

    #[test]
    fn a_link_never_closes_what_agents_need() {
        let (_dir, home, policy) = guarded(|home, fish| {
            std::fs::write(fish.join("own"), "").unwrap();
            for (name, target) in [
                ("masked", Path::new("/dev/null")),
                ("system", Path::new("/usr/bin/env")),
                ("home", home),
                ("above", home.parent().unwrap()),
                ("beside", &fish.join("own")),
                ("loop", &fish.join("loop")),
            ] {
                symlink(target, fish.join(name)).unwrap();
            }
        });
        let plain = Roots::from_env(home, |_| None).paths();
        assert_eq!(policy.read_only.len(), plain.len());
        for path in plain {
            assert!(policy.read_only.contains(&path), "{path:?}");
        }
    }

    #[test]
    fn a_link_into_a_temporary_folder_leaves_that_folder_open() {
        let scratch = tempfile::tempdir().unwrap();
        let top = scratch.path().canonicalize().unwrap();
        let (home, temp) = (top.join("home"), [top.join("temp")]);
        for dir in [&home, &temp[0]] {
            std::fs::create_dir(dir).unwrap();
        }
        let file = temp[0].join("file");
        std::fs::write(&file, "").unwrap();
        assert!(may_be_closed(&file, &home, &[]));
        assert!(!may_be_closed(&file, &home, &temp));
    }

    #[test]
    fn a_link_on_the_way_to_a_guarded_or_a_system_file_is_kept() {
        let (_dir, home, policy) = guarded(|home, fish| {
            std::fs::create_dir(home.join("dots")).unwrap();
            std::fs::write(fish.join("own"), "").unwrap();
            for (name, target) in [
                ("own", fish.join("own")),
                ("system", "/usr/bin/env".into()),
                ("masked", "/dev/null".into()),
            ] {
                let middle = home.join("dots").join(name);
                symlink(target, &middle).unwrap();
                symlink(middle, fish.join(format!("{name}.fish"))).unwrap();
            }
        });
        for name in ["own", "system", "masked"] {
            let middle = home.join("dots").join(name);
            assert!(policy.kept_links.contains(&middle), "{name}");
        }
        let inside = |link: &PathBuf| link.starts_with(home.join(".config/fish"));
        assert!(!policy.kept_links.iter().any(inside));
    }

    #[test]
    fn a_link_beside_very_many_files_is_followed() {
        let (_dir, home, policy) = guarded(|home, fish| {
            std::fs::create_dir_all(fish.join("many")).unwrap();
            for number in 0..12_000 {
                std::fs::File::create(fish.join("many").join(number.to_string())).unwrap();
            }
            std::fs::create_dir(fish.join("many/last")).unwrap();
            symlink(home.join("real"), fish.join("many/last/a.fish")).unwrap();
        });
        assert!(policy.read_only.contains(&home.join("real")));
    }

    #[test]
    fn a_link_loop_ends() {
        let scratch = tempfile::tempdir().unwrap();
        let link = scratch.path().canonicalize().unwrap().join("loop");
        symlink("loop", &link).unwrap();
        assert_eq!(follow(&link).links.len(), MOST_LINKS);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_session_bus_is_refused_wherever_it_listens() {
        let roots = roots_with(&[
            ("XDG_RUNTIME_DIR", "/run/me"),
            (
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/tmp/a%20bus,guid=0a;tcp:host=h,path=/no;unix:abstract=/tmp/dbus-x",
            ),
        ]);
        for socket in ["/run/me/bus", "/run/me/systemd", "/tmp/a bus"] {
            assert!(roots.sockets.contains(&socket.into()), "{socket}");
        }
        assert!(!roots.sockets.contains(&"/no".into()));
        assert!(roots.paths().contains(&"/run/me/dbus-1".into()));
        assert_eq!(roots.abstract_sockets, [b"/tmp/dbus-x".to_vec()]);
        let mut policy = Policy::default();
        guard(&mut policy, Some(roots.clone()));
        assert_eq!(policy.refused_sockets, roots.sockets);
        assert_eq!(policy.refused_abstract_sockets, roots.abstract_sockets);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_runtime_folder_has_a_pool_that_no_agent_changes() {
        let roots = roots_with(&[("XDG_RUNTIME_DIR", "/run/me")]);
        let placement = roots.placement("/pool".into());
        let own = PathBuf::from("/run/me/lucidos-spare-folders");
        assert_eq!(placement.pools, ["/pool".into(), own.clone()]);
        assert!(placement.parents.contains(&"/run/me".into()));
        let mut policy = Policy::default();
        guard(&mut policy, Some(roots));
        assert!(policy.read_only.contains(&own));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_running_screens_pipe_is_found() {
        let scratch = tempfile::tempdir().unwrap();
        let pipe = scratch.path().join("7.owner");
        let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        std::fs::write(scratch.path().join("file"), "").unwrap();
        let found = screen_pipes([scratch.path().to_path_buf()].into_iter());
        assert!(found.contains(&pipe));
        assert!(!found.contains(&scratch.path().join("file")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_broken_escape_in_a_bus_address_is_kept_as_written() {
        assert_eq!(unescape(b"%2ftmp%2"), b"/tmp%2");
        assert_eq!(unescape(b"%zz%"), b"%zz%");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_managers_own_folders_are_read_from_its_answer() {
        let manager = manager::Manager::parse(
            "/m/conf/systemd/user /etc/systemd/user\n",
            "LANG=C\nXDG_CONFIG_HOME=$'/m/it\\'s'\nXDG_DATA_HOME=/m/data\n",
        );
        assert_eq!(manager.unit_path.len(), 2);
        assert_eq!(manager.var("XDG_CONFIG_HOME"), Some("/m/it's".into()));
        assert_eq!(manager.var("XDG_DATA_HOME"), Some("/m/data".into()));
        assert_eq!(manager.var("ZDOTDIR"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_managers_own_folders_are_guarded() {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().canonicalize().unwrap();
        let manager = manager::Manager::parse(
            &format!("{}/units /usr/lib/systemd/user\n", home.display()),
            &format!("XDG_CONFIG_HOME={}/conf\n", home.display()),
        );
        let mut roots = Roots::from_env(home.clone(), |_| None);
        roots.join(&manager);
        let paths = roots.paths();
        for dir in ["units", "conf/systemd"] {
            assert!(paths.contains(&home.join(dir)), "{dir}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_long_answer_arrives_whole_and_a_late_one_is_dropped() {
        use std::process::Command;
        use std::time::Duration;
        let shell = |script: &str| {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", script]);
            cmd
        };
        let long = "head -c 300000 /dev/zero | tr '\\0' x";
        let minute = Duration::from_secs(60);
        assert_eq!(manager::answer(shell(long), minute).unwrap().len(), 300_000);
        assert_eq!(manager::answer(shell("echo half; exit 1"), minute), None);
        let short = Duration::from_millis(100);
        assert_eq!(manager::answer(shell("echo; exec sleep 60"), short), None);
    }
}
