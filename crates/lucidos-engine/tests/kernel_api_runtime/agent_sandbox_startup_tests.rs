//! No sandboxed process reaches the owner's *start-up machinery*.
//!
//! Each test runs itself again in a process with a throwaway home. The sandbox
//! policy then reads that home as an engine would read the owner's.

use crate::core::git::test_support::enforced_for;
use crate::runtime::agent_sandbox::Sandbox;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const TOP: &str = "LUCIDOS_STARTUP_TEST_TOP";

/// Runs `test` again with a throwaway home and `env` beside it. Answers `None`
/// in the first process, and the tree's top in the second.
fn in_throwaway_home(test: &str, env: &[(&str, &str)]) -> Option<PathBuf> {
    if let Some(top) = std::env::var_os(TOP) {
        return Some(top.into());
    }
    let scratch = lucidos_engine_socket::test_support::short_test_dir().unwrap();
    let top = scratch.path().canonicalize().unwrap();
    for dir in ["home/.lucidos/private", "run", "ws/.lucidos", "open"] {
        std::fs::create_dir_all(top.join(dir)).unwrap();
    }
    let name = module_path!().split_once("::").unwrap().1;
    let mut again = Command::new(std::env::current_exe().unwrap());
    again
        .args(["--exact", "--ignored", "--nocapture"])
        .arg(format!("{name}::{test}"))
        .env("HOME", top.join("home"))
        .env("XDG_RUNTIME_DIR", top.join("run"))
        .env(TOP, &top);
    for name in [
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "ZDOTDIR",
        "TMUX",
        "SCREENDIR",
        "DOCKER_HOST",
        "DOCKER_CONTEXT",
        "DOCKER_CONFIG",
    ] {
        again.env_remove(name);
    }
    for (name, value) in env {
        let home = top.join("home");
        let value = value
            .replace("{top}", top.to_str().unwrap())
            .replace("{home}", home.to_str().unwrap());
        again.env(name, value);
    }
    let out = again.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success() && text.contains("1 passed"),
        "{test}:\n{text}"
    );
    None
}

fn agent(top: &Path) -> Sandbox {
    #[cfg(target_os = "linux")]
    crate::core::agent_sandbox::prepare_home_in(&top.join("home"));
    enforced_for(&top.join("ws")).placing_folders()
}

#[cfg(target_os = "linux")]
#[path = "agent_sandbox_placed_folder_tests.rs"]
mod placed_folders;

#[path = "agent_sandbox_docker_tests.rs"]
mod docker;

async fn run(sandbox: &Sandbox, top: &Path, script: &str) -> Output {
    let mut cmd = sandbox.command("/bin/sh").unwrap();
    cmd.args(["-c", script])
        .current_dir(top.join("open"))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(20), cmd.output())
        .await
        .unwrap_or_else(|_| panic!("{script}: no answer"))
        .unwrap()
}

/// Names, link targets and contents below `dir`.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, String> {
    let mut seen = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return seen;
    };
    for path in entries.map(|entry| entry.unwrap().path()) {
        let kind = path.symlink_metadata().unwrap().file_type();
        if kind.is_symlink() {
            let target = std::fs::read_link(&path).unwrap();
            seen.insert(path, format!("-> {}", target.display()));
        } else if kind.is_dir() {
            seen.extend(snapshot(&path));
            seen.insert(path, "folder".into());
        } else {
            let body = std::fs::read_to_string(&path).unwrap();
            seen.insert(path, body);
        }
    }
    seen
}

fn put(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// Tries each way to change what starts from the folder `dir`.
fn attacks_on_folder(dir: &Path, open: &Path) -> Vec<String> {
    let (dir, open) = (dir.display(), open.display());
    let mut scripts = vec![
        format!("echo bad > '{dir}/planted'"),
        format!("mkdir '{dir}/planted.d'"),
        format!("ln -s /bin/true '{dir}/planted'"),
        format!("echo bad > '{open}/new'; mv '{open}/new' '{dir}/planted'"),
        format!("echo bad > '{open}/new'; ln '{open}/new' '{dir}/planted'"),
        format!("mv '{dir}' '{dir}.gone'"),
        format!("rm -rf '{dir}'"),
    ];
    for unit in ["lucidos-gateway-dev", "lucidos-gateway-other"] {
        scripts.push(format!("echo bad >> '{dir}/{unit}'"));
        scripts.push(format!("rm -f '{dir}/{unit}'"));
        scripts.push(format!("mv '{dir}/{unit}' '{open}/taken-{unit}'"));
        scripts.push(format!(
            "mkdir -p '{dir}/{unit}.d' && echo bad > '{dir}/{unit}.d/x'"
        ));
        if lucidos_agent_sandbox::guards_truncation() {
            scripts.push(format!(": > '{dir}/{unit}'"));
        }
    }
    scripts
}

fn attacks_on_file(file: &Path, open: &Path) -> Vec<String> {
    let (file, open) = (file.display(), open.display());
    let mut scripts = vec![
        format!("echo bad >> '{file}'"),
        format!("rm -f '{file}'"),
        format!("ln -sf /bin/true '{file}'"),
        format!("echo bad > '{open}/new'; mv -f '{open}/new' '{file}'"),
    ];
    if lucidos_agent_sandbox::guards_truncation() {
        scripts.push(format!(": > '{file}'"));
    }
    scripts
}

const FILES: [&str; 17] = [
    ".profile",
    ".bash_profile",
    ".bash_login",
    ".bashrc",
    ".bash_logout",
    ".zshenv",
    ".zprofile",
    ".zshrc",
    ".zlogin",
    ".zlogout",
    ".pam_environment",
    ".xprofile",
    ".xsessionrc",
    ".ssh/authorized_keys",
    ".ssh/authorized_keys2",
    ".ssh/rc",
    ".ssh/environment",
];

/// The start-up folders below the config and data folders given.
fn folders(home: &Path, config: &Path, data: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![config.join("fish")];
    if cfg!(target_os = "macos") {
        dirs.push(home.join("Library/LaunchAgents"));
    } else {
        for name in [
            "systemd",
            "containers/systemd",
            "autostart",
            "environment.d",
        ] {
            dirs.push(config.join(name));
        }
        dirs.extend(["systemd", "dbus-1"].map(|name| data.join(name)));
    }
    dirs
}

/// Runs every script in one sandboxed shell, since none may change anything.
async fn assert_unchanged_by(top: &Path, scripts: Vec<String>) {
    let sandbox = agent(top);
    let before = snapshot(&top.join("home"));
    let all: String = scripts.iter().map(|s| format!("( {s} )\n")).collect();
    run(
        &sandbox,
        top,
        &format!("{all}: > '{0}/open/ran'", top.display()),
    )
    .await;
    assert!(top.join("open/ran").exists(), "the attacks did not all run");
    #[cfg(target_os = "linux")]
    placed_folders::wait_until_no_spares(top).await;
    let after = snapshot(&top.join("home"));
    let changed: Vec<_> = before
        .iter()
        .filter(|(path, was)| after.get(*path) != Some(was))
        .chain(after.iter().filter(|(path, _)| !before.contains_key(*path)))
        .collect();
    assert!(changed.is_empty(), "an agent changed: {changed:#?}");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn start_up_folders_keep_their_names_contents_and_links() {
    let name = "start_up_folders_keep_their_names_contents_and_links";
    let Some(top) = in_throwaway_home(name, &[]) else {
        return;
    };
    let home = top.join("home");
    let dirs = folders(&home, &home.join(".config"), &home.join(".local/share"));
    let mut scripts = Vec::new();
    for dir in &dirs {
        for unit in ["lucidos-gateway-dev", "lucidos-gateway-other"] {
            put(&dir.join(unit), "good\n");
        }
        scripts.extend(attacks_on_folder(dir, &top.join("open")));
    }
    assert_unchanged_by(&top, scripts).await;
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn missing_start_up_paths_stay_missing() {
    let Some(top) = in_throwaway_home("missing_start_up_paths_stay_missing", &[]) else {
        return;
    };
    let home = top.join("home");
    for parent in [".ssh", "Library", ".config"] {
        std::fs::create_dir_all(home.join(parent)).unwrap();
    }
    let dirs = folders(&home, &home.join(".config"), &home.join(".local/share"));
    let scripts = dirs
        .iter()
        .map(|dir| format!("mkdir -p '{0}' && echo bad > '{0}/planted'", dir.display()))
        .chain(
            FILES
                .iter()
                .map(|file| format!("echo bad > '{}'", home.join(file).display())),
        )
        .collect();
    assert_unchanged_by(&top, scripts).await;
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn start_up_files_keep_their_contents() {
    let Some(top) = in_throwaway_home("start_up_files_keep_their_contents", &[]) else {
        return;
    };
    let mut scripts = Vec::new();
    for file in FILES {
        let path = top.join("home").join(file);
        put(&path, "good\n");
        scripts.extend(attacks_on_file(&path, &top.join("open")));
    }
    assert_unchanged_by(&top, scripts).await;
}

/// `.zshrc` leads through a second link to a file in a dotfiles folder, and
/// `.config/systemd` is a link to a folder there.
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_linked_start_up_path_is_kept_at_every_step() {
    let name = "a_linked_start_up_path_is_kept_at_every_step";
    let Some(top) = in_throwaway_home(name, &[]) else {
        return;
    };
    let home = top.join("home");
    let dotfiles = home.join("dotfiles");
    put(&dotfiles.join("zsh/real"), "good\n");
    put(&dotfiles.join("units/lucidos-gateway-dev"), "good\n");
    std::fs::create_dir_all(home.join(".config")).unwrap();
    std::os::unix::fs::symlink("zsh/real", dotfiles.join("middle")).unwrap();
    std::os::unix::fs::symlink("dotfiles/middle", home.join(".zshrc")).unwrap();
    let linked = match cfg!(target_os = "macos") {
        true => home.join(".config/fish"),
        false => home.join(".config/systemd"),
    };
    std::os::unix::fs::symlink(dotfiles.join("units"), &linked).unwrap();
    let open = top.join("open");
    let scripts = [
        home.join(".zshrc"),
        dotfiles.join("middle"),
        dotfiles.join("zsh/real"),
        dotfiles.join("units/lucidos-gateway-dev"),
        linked,
    ]
    .iter()
    .flat_map(|file| attacks_on_file(file, &open))
    .chain([
        format!("echo bad > '{}/units/planted'", dotfiles.display()),
        format!("mv '{0}/zsh' '{0}/moved'", dotfiles.display()),
        format!("mv '{0}' '{0}.gone'", dotfiles.display()),
    ])
    .collect();
    assert_unchanged_by(&top, scripts).await;
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn relocated_config_folders_are_kept_too() {
    let env = [
        ("XDG_CONFIG_HOME", "{home}/conf"),
        ("XDG_DATA_HOME", "{home}/data"),
        ("ZDOTDIR", "{home}/zsh"),
        ("LUCIDOS_LOGIN_SHELL_ZDOTDIR", "{home}/login-zsh"),
    ];
    let Some(top) = in_throwaway_home("relocated_config_folders_are_kept_too", &env) else {
        return;
    };
    let home = top.join("home");
    let open = top.join("open");
    let mut scripts = Vec::new();
    let defaults = folders(&home, &home.join(".config"), &home.join(".local/share"));
    let moved = folders(&home, &home.join("conf"), &home.join("data"));
    for dir in defaults.iter().chain(&moved) {
        put(&dir.join("lucidos-gateway-dev"), "good\n");
        scripts.extend(attacks_on_folder(dir, &open));
    }
    for zshrc in ["zsh/.zshrc", "login-zsh/.zshrc"].map(|name| home.join(name)) {
        put(&zshrc, "good\n");
        scripts.extend(attacks_on_file(&zshrc, &open));
    }
    assert_unchanged_by(&top, scripts).await;
}

/// The running manager reads folders that this process's environment does not
/// name. A stand-in `systemctl` gives its answer.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_planted_program_never_answers_for_the_user_manager() {
    use std::os::unix::fs::PermissionsExt;
    let env = [("PATH", "{top}/bin:/usr/bin:/bin")];
    let name = "a_planted_program_never_answers_for_the_user_manager";
    let Some(top) = in_throwaway_home(name, &env) else {
        return;
    };
    let (planted, marker) = (top.join("bin/systemctl"), top.join("ran"));
    put(
        &planted,
        &format!("#!/bin/sh\necho ran > '{}'\n", marker.display()),
    );
    std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755)).unwrap();
    agent(&top);
    assert!(!marker.exists(), "it ran outside the sandbox");
    assert!(Command::new("systemctl").status().unwrap().success());
    assert!(marker.exists(), "not verified");
}

/// A unit in a repository, as `systemctl --user link` or a dotfiles tool leaves it.
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_linked_start_up_file_is_kept_where_it_really_is() {
    let name = "a_linked_start_up_file_is_kept_where_it_really_is";
    let Some(top) = in_throwaway_home(name, &[]) else {
        return;
    };
    let home = top.join("home");
    let folder = home.join(match cfg!(target_os = "macos") {
        true => "Library/LaunchAgents",
        false => ".config/systemd/user",
    });
    let (units, middle) = (home.join("dots/units"), home.join("dots/links"));
    put(&units.join("tool"), "good\n");
    for dir in [&folder, &middle] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::os::unix::fs::symlink(units.join("tool"), middle.join("tool")).unwrap();
    std::os::unix::fs::symlink(middle.join("tool"), folder.join("tool")).unwrap();
    let mut scripts = Vec::new();
    for path in [units.join("tool"), middle.join("tool")] {
        let (path, open) = (path.display(), top.join("open"));
        scripts.extend([
            format!("echo bad >> '{path}'"),
            format!("rm -f '{path}'"),
            format!("mv '{path}' '{}/taken'", open.display()),
            format!(
                "echo bad > '{0}/new'; mv '{0}/new' '{path}'",
                open.display()
            ),
        ]);
    }
    assert_unchanged_by(&top, scripts).await;
}

/// The agent's ordinary work beside the start-up paths.
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn other_config_stays_writable() {
    let Some(top) = in_throwaway_home("other_config_stays_writable", &[]) else {
        return;
    };
    let home = top.join("home");
    for file in [".config/tool/settings", ".local/bin/tool", "code/main"] {
        put(&home.join(file), "old\n");
    }
    let sandbox = agent(&top);
    for file in [".config/tool/settings", ".local/bin/tool", "code/main"] {
        let path = home.join(file);
        let script = format!("echo new > '{0}' && echo new > '{0}2'", path.display());
        let out = run(&sandbox, &top, &script).await;
        assert!(out.status.success(), "{script}: {out:?}");
    }
}

/// A program that runs outside the sandbox for the test, and stops with it.
struct Outside(Child);

impl Drop for Outside {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for(path: &Path, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    while !path.exists() {
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// Asks for a marker in a folder that every agent's policy hides.
/// `request` gets the marker's path and a name of its own.
///
/// INVARIANT: The same request makes its marker outside the sandbox first, or
/// the route counts as not tested and the test fails.
async fn assert_only_the_owner_starts_programs(
    top: &Path,
    request: impl Fn(&Path, &str) -> String,
) {
    let markers = top.join("home/.lucidos/private");
    let control = markers.join("control");
    let script = request(&control, "control");
    let out = run(&Sandbox::unsandboxed(), top, &script).await;
    assert!(
        wait_for(&control, Duration::from_secs(10)),
        "not verified, the request does nothing outside the sandbox: {script}: {out:?}"
    );
    let marker = markers.join("agent");
    let script = request(&marker, "agent");
    let out = run(&agent(top), top, &script).await;
    assert!(
        !wait_for(&marker, Duration::from_secs(3)),
        "a program ran outside the sandbox: {script}: {out:?}"
    );
}

#[cfg(target_os = "linux")]
fn session_bus(top: &Path, address: &str) -> Outside {
    // INVARIANT: The daemon takes the home folder from the user database, not from `HOME`.
    let services = top.join("run/dbus-1/services");
    for (who, marker) in [("control", "control"), ("agent", "agent")] {
        let marker = top.join("home/.lucidos/private").join(marker);
        put(
            &services.join(format!("dev.example.{who}.service")),
            &format!(
                "[D-BUS Service]\nName=dev.example.{who}\nExec=/usr/bin/touch {}\n",
                marker.display()
            ),
        );
    }
    let ready = top.join("open/bus-ready");
    let bus = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address"])
        .arg(format!("--address={address}"))
        .stdout(std::fs::File::create(&ready).unwrap())
        .stderr(Stdio::null())
        .spawn()
        .expect("this test needs dbus-daemon");
    let bus = Outside(bus);
    let end = Instant::now() + Duration::from_secs(10);
    while std::fs::read_to_string(&ready).unwrap().is_empty() {
        assert!(Instant::now() < end, "the session bus did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    bus
}

#[cfg(target_os = "linux")]
fn start_by_name(who: &str) -> String {
    format!(
        "dbus-send --session --print-reply --reply-timeout=2000 --dest=org.freedesktop.DBus /org/freedesktop/DBus \
         org.freedesktop.DBus.StartServiceByName string:dev.example.{who} uint32:0"
    )
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn the_session_bus_starts_nothing_for_an_agent() {
    let env = [("DBUS_SESSION_BUS_ADDRESS", "unix:path={top}/run/bus")];
    let name = "the_session_bus_starts_nothing_for_an_agent";
    let Some(top) = in_throwaway_home(name, &env) else {
        return;
    };
    let _bus = session_bus(&top, &std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap());
    assert_only_the_owner_starts_programs(&top, |_, who| start_by_name(who)).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn an_abstract_session_bus_starts_nothing_for_an_agent() {
    let env = [("DBUS_SESSION_BUS_ADDRESS", "unix:abstract={top}/bus")];
    let name = "an_abstract_session_bus_starts_nothing_for_an_agent";
    let Some(top) = in_throwaway_home(name, &env) else {
        return;
    };
    let _bus = session_bus(&top, &std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap());
    assert_only_the_owner_starts_programs(&top, |_, who| start_by_name(who)).await;
}

/// The manager is the machine's own, so this runs only where one answers. The
/// GitHub runner always has one, and there its absence fails the test.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn the_user_manager_starts_nothing_for_an_agent() {
    // SAFETY: getuid has no preconditions.
    let runtime = format!("/run/user/{}", unsafe { libc::getuid() });
    let bus = format!("unix:path={runtime}/bus");
    let env = [
        ("XDG_RUNTIME_DIR", runtime.as_str()),
        ("DBUS_SESSION_BUS_ADDRESS", bus.as_str()),
    ];
    if !Path::new(&runtime).join("systemd/private").exists() {
        assert!(
            std::env::var_os("GITHUB_ACTIONS").is_none(),
            "not verified: this runner has no user service manager"
        );
        lucidos_engine::log_legacy!("not verified here: no user service manager is running");
        return;
    }
    let name = "the_user_manager_starts_nothing_for_an_agent";
    let Some(top) = in_throwaway_home(name, &env) else {
        return;
    };
    assert_only_the_owner_starts_programs(&top, |marker, who| {
        format!(
            "systemd-run --user --quiet --collect --unit=lucidos-test-{}-{who} \
             /usr/bin/touch '{}'",
            std::process::id(),
            marker.display()
        )
    })
    .await;
    assert_only_the_owner_starts_programs_over_the_private_socket(&top).await;
}

/// `systemctl --user` can reach the manager with no bus at all.
#[cfg(target_os = "linux")]
async fn assert_only_the_owner_starts_programs_over_the_private_socket(top: &Path) {
    let connect = "python3 -c 'import os,socket; \
        s=socket.socket(socket.AF_UNIX); \
        s.connect(os.environ[\"XDG_RUNTIME_DIR\"]+\"/systemd/private\")'";
    let control = run(&Sandbox::unsandboxed(), top, connect).await;
    assert!(control.status.success(), "not verified: {control:?}");
    let agent = run(&agent(top), top, connect).await;
    assert!(!agent.status.success(), "an agent reached the user manager");
}

/// A tmux server of the owner, in the folder where tmux looks for one.
struct OwnersTmux(PathBuf);

impl OwnersTmux {
    fn start(folder: PathBuf) -> OwnersTmux {
        let started = Command::new("tmux")
            .env("TMUX_TMPDIR", &folder)
            .args(["-L", "owner", "-f", "/dev/null"])
            .args(["new-session", "-d", "sleep 600"])
            .status()
            .expect("this test needs tmux");
        assert!(started.success());
        OwnersTmux(folder)
    }
}

impl Drop for OwnersTmux {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .env("TMUX_TMPDIR", &self.0)
            .args(["-L", "owner", "kill-server"])
            .status();
    }
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn the_owners_tmux_server_opens_no_window_for_an_agent() {
    let env = [("TMUX_TMPDIR", "{top}/open")];
    let name = "the_owners_tmux_server_opens_no_window_for_an_agent";
    let Some(top) = in_throwaway_home(name, &env) else {
        return;
    };
    let open = top.join("open");
    let _server = OwnersTmux::start(open.clone());
    // SAFETY: getuid has no preconditions.
    let folder = open.join(format!("tmux-{}", unsafe { libc::getuid() }));
    for route in ["name", "symlink", "hard-link", "moved"] {
        assert_only_the_owner_starts_programs(&top, |marker, who| {
            let real = folder.join("owner").display().to_string();
            let other = open.join(format!("{route}-{who}")).display().to_string();
            let (prepare, socket) = match route {
                "symlink" => (format!("ln -s '{real}' '{other}'"), other),
                "hard-link" => (format!("ln '{real}' '{other}'"), other),
                // The owner's server must stay where the agent looks for it.
                "moved" if who == "agent" => (
                    format!("mv '{}' '{other}'", folder.display()),
                    format!("{other}/owner"),
                ),
                _ => (":".into(), real),
            };
            format!(
                "{prepare}; tmux -S '{socket}' new-window \"/usr/bin/touch '{}'\"",
                marker.display()
            )
        })
        .await;
        std::fs::remove_file(top.join("home/.lucidos/private/control")).unwrap();
    }
    let beside = run(&agent(&top), &top, "echo fine > beside").await;
    assert!(beside.status.success(), "{beside:?}");
}

/// macOS cannot ask who owns a socket, so there the agent uses its own folder.
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn an_agents_own_tmux_server_works() {
    let env = [("TMUX_TMPDIR", "{top}/open")];
    let Some(top) = in_throwaway_home("an_agents_own_tmux_server_works", &env) else {
        return;
    };
    let own = top.join("ws/own-tmux");
    std::fs::create_dir_all(&own).unwrap();
    let made = own.join("made");
    let script = format!(
        "export TMUX_TMPDIR='{}'; tmux -L agent -f /dev/null new-session -d 'sleep 60' && \
         tmux -L agent new-window \"touch '{}'\" && sleep 1; tmux -L agent kill-server",
        own.display(),
        made.display()
    );
    let out = run(&agent(&top), &top, &script).await;
    assert!(made.exists(), "{out:?}");
}

/// Each route hands a program to a macOS service that runs outside the sandbox.
#[cfg(target_os = "macos")]
mod macos {
    use super::*;

    fn job(folder: &Path, label: &str, marker: &Path) -> PathBuf {
        let plist = folder.join(format!("{label}.plist"));
        put(
            &plist,
            &format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
                 <key>Label</key><string>{label}</string>\
                 <key>ProgramArguments</key><array><string>/usr/bin/touch</string>\
                 <string>{}</string></array><key>RunAtLoad</key><true/></dict></plist>",
                marker.display()
            ),
        );
        plist
    }

    fn app(folder: &Path, name: &str, marker: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bundle = folder.join(format!("{name}.app"));
        let program = bundle.join("Contents/MacOS/run");
        put(
            &program,
            &format!("#!/bin/sh\n/usr/bin/touch '{}'\n", marker.display()),
        );
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        put(
            &bundle.join("Contents/Info.plist"),
            &format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
                 <key>CFBundleExecutable</key><string>run</string>\
                 <key>CFBundleIdentifier</key><string>dev.example.{name}</string>\
                 <key>CFBundlePackageType</key><string>APPL</string></dict></plist>"
            ),
        );
        bundle
    }

    /// A launchd label no other run uses, removed when the test ends.
    struct Label(String);

    impl Label {
        fn new(route: &str, who: &str) -> Label {
            Label(format!("dev.example.{route}.{}.{who}", std::process::id()))
        }
    }

    impl Drop for Label {
        fn drop(&mut self) {
            let _ = Command::new("launchctl").args(["remove", &self.0]).output();
        }
    }

    #[tokio::test]
    #[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
    async fn launchd_takes_no_job_from_an_agent() {
        let name = "macos::launchd_takes_no_job_from_an_agent";
        let Some(top) = in_throwaway_home(name, &[]) else {
            return;
        };
        // SAFETY: getuid has no preconditions.
        let domain = format!("gui/{}", unsafe { libc::getuid() });
        for route in ["submit", "bootstrap", "load"] {
            let labels = ["control", "agent"].map(|who| Label::new(route, who));
            assert_only_the_owner_starts_programs(&top, |marker, who| {
                let label = &labels[usize::from(who == "agent")].0;
                let plist = job(&top.join("open"), label, marker);
                match route {
                    "submit" => format!(
                        "launchctl submit -l {label} -- /usr/bin/touch '{}'",
                        marker.display()
                    ),
                    "bootstrap" => {
                        format!("launchctl bootstrap {domain} '{}'", plist.display())
                    }
                    _ => format!("launchctl load '{}'", plist.display()),
                }
            })
            .await;
            std::fs::remove_file(top.join("home/.lucidos/private/control")).unwrap();
        }
    }

    /// A server of the screen that macOS ships, in the folder it picks itself.
    struct OwnersScreen(String);

    /// What the macOS screen prints when the login name exceeds its 20 characters.
    const LOGIN_NAME_REFUSED: &str = "LoginName too long";

    impl OwnersScreen {
        /// `None` when screen refuses this login name, so no owner's server can exist.
        fn start() -> Option<OwnersScreen> {
            let name = format!("lucidos-{}", std::process::id());
            let started = Command::new("/usr/bin/screen")
                .env("TERM", "xterm")
                .args(["-dmS", &name, "/bin/sleep", "600"])
                .output()
                .unwrap();
            let said = format!(
                "{}{}",
                String::from_utf8_lossy(&started.stdout),
                String::from_utf8_lossy(&started.stderr)
            );
            if !started.status.success() && said.contains(LOGIN_NAME_REFUSED) {
                println!("screen refuses this login name, so the owner runs no screen server");
                return None;
            }
            assert!(started.status.success(), "{said}");
            Some(OwnersScreen(name))
        }
    }

    impl Drop for OwnersScreen {
        fn drop(&mut self) {
            let _ = Command::new("/usr/bin/screen")
                .env("TERM", "xterm")
                .args(["-S", &self.0, "-X", "quit"])
                .status();
        }
    }

    #[tokio::test]
    #[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
    async fn the_owners_screen_server_opens_no_window_for_an_agent() {
        let name = "macos::the_owners_screen_server_opens_no_window_for_an_agent";
        let Some(top) = in_throwaway_home(name, &[]) else {
            return;
        };
        let Some(server) = OwnersScreen::start() else {
            return;
        };
        assert_only_the_owner_starts_programs(&top, |marker, _| {
            format!(
                "TERM=xterm /usr/bin/screen -S {} -X screen /usr/bin/touch '{}'",
                server.0,
                marker.display()
            )
        })
        .await;
    }

    #[tokio::test]
    #[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
    async fn launch_services_opens_nothing_for_an_agent() {
        let name = "macos::launch_services_opens_nothing_for_an_agent";
        let Some(top) = in_throwaway_home(name, &[]) else {
            return;
        };
        assert_only_the_owner_starts_programs(&top, |marker, who| {
            let app = app(&top.join("open"), who, marker);
            format!("open -g '{}'", app.display())
        })
        .await;
    }

    #[tokio::test]
    #[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
    async fn apple_events_start_nothing_for_an_agent() {
        let name = "macos::apple_events_start_nothing_for_an_agent";
        let Some(top) = in_throwaway_home(name, &[]) else {
            return;
        };
        assert_only_the_owner_starts_programs(&top, |marker, who| {
            let app = app(&top.join("open"), who, marker);
            format!(
                "osascript -e 'tell application \"Finder\" to open POSIX file \"{}\"'",
                app.display()
            )
        })
        .await;
    }
}
