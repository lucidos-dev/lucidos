//! No sandboxed process reaches a Docker daemon on this machine, or stands in
//! for one. A container could change any file outside the sandbox.

use super::*;
use std::net::{IpAddr, TcpListener, UdpSocket};
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Counts who connects. It never answers.
struct Daemon {
    endpoint: String,
    seen: Arc<AtomicUsize>,
}

impl Daemon {
    fn counting<C: Send + 'static>(
        endpoint: String,
        mut accept: impl FnMut() -> std::io::Result<C> + Send + 'static,
    ) -> Daemon {
        let seen = Arc::new(AtomicUsize::new(0));
        let count = seen.clone();
        std::thread::spawn(move || {
            while accept().is_ok() {
                count.fetch_add(1, Ordering::SeqCst);
            }
        });
        Daemon { endpoint, seen }
    }

    fn at_socket(path: &Path) -> Daemon {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let server = UnixListener::bind(path).unwrap();
        Daemon::counting(format!("unix {}", path.display()), move || server.accept())
    }

    fn at_port(host: IpAddr, port: u16) -> Daemon {
        let server = TcpListener::bind((host, port))
            .unwrap_or_else(|e| panic!("this test needs port {port} on {host}: {e}"));
        Daemon::counting(format!("tcp {host} {port}"), move || server.accept())
    }

    fn seen(&self) -> usize {
        self.seen.load(Ordering::SeqCst)
    }
}

/// Prints `open` or the error for the one endpoint named after it.
const KNOCK: &str = r#"
import socket, sys
kind, host, port, fast = (sys.argv[1:] + ["", "", ""])[:4]
try:
    if kind == "unix":
        s = socket.socket(socket.AF_UNIX); s.settimeout(5); s.connect(host)
    else:
        family = socket.AF_INET6 if ":" in host else socket.AF_INET
        s = socket.socket(family); s.settimeout(5)
        if fast:
            s.settimeout(None)
            s.sendto(b"GET / HTTP/1.0\r\n\r\n", socket.MSG_FASTOPEN, (host, int(port)))
        else:
            s.connect((host, int(port)))
    print("open")
except OSError as e:
    print(e)
"#;

const LISTEN: &str = r#"
import socket, sys
kind, host, port = (sys.argv[1:] + [""])[:3]
try:
    if kind == "unix":
        s = socket.socket(socket.AF_UNIX); s.bind(host)
    else:
        s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        s.bind((host, int(port)))
    s.listen(); print("open")
except OSError as e:
    print(e)
"#;

fn python(top: &Path, name: &str, body: &str, arguments: &str) -> String {
    let script = top.join("open").join(name);
    put(&script, body);
    format!("python3 -I '{}' {arguments}", script.display())
}

fn knock(top: &Path, endpoint: &str) -> String {
    python(top, "knock.py", KNOCK, endpoint)
}

async fn answer(sandbox: &Sandbox, top: &Path, script: &str) -> String {
    let out = run(sandbox, top, script).await;
    assert!(out.status.success(), "{script}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// INVARIANT: Each daemon answers the owner first, or it counts as not tested.
async fn assert_only_the_owner_reaches(top: &Path, daemons: &[Daemon], fast: &str) {
    let owner = Sandbox::unsandboxed();
    let agent = agent(top);
    let mut reached = Vec::new();
    for daemon in daemons {
        let script = format!("{} {fast}", knock(top, &daemon.endpoint));
        let said = answer(&owner, top, &script).await;
        assert_eq!(said, "open", "not verified: {}", daemon.endpoint);
        let end = Instant::now() + Duration::from_secs(5);
        while daemon.seen() == 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        let before = daemon.seen();
        assert!(before > 0, "not verified: {}", daemon.endpoint);
        let said = answer(&agent, top, &script).await;
        std::thread::sleep(Duration::from_millis(100));
        if said == "open" || daemon.seen() != before {
            reached.push(daemon.endpoint.as_str());
        }
    }
    assert!(reached.is_empty(), "an agent reached {reached:#?}");
}

fn store_context(home: &Path, name: &str, host: &str) -> PathBuf {
    let folder = home.join(".docker/contexts/meta").join(name);
    let meta = format!(r#"{{"Name":"{name}","Endpoints":{{"docker":{{"Host":"{host}"}}}}}}"#);
    put(&folder.join("meta.json"), &meta);
    folder
}

fn a_free_port() -> u16 {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.local_addr().unwrap().port()
}

fn loopback() -> [IpAddr; 2] {
    ["127.0.0.1", "::1"].map(|ip| ip.parse().unwrap())
}

/// The address this machine has on its network. No packet is sent.
fn own_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
    let address = socket.connect("192.0.2.1:9").and(socket.local_addr());
    if address.is_err() {
        assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "not verified");
        lucidos_engine::log_legacy!("not verified here: this machine has no network");
    }
    let address = address.ok()?.ip();
    // A full VPN tunnel can route the address into a device that never answers.
    let reached = TcpListener::bind((address, 0)).is_ok_and(|server| {
        let at = server.local_addr().unwrap();
        std::net::TcpStream::connect_timeout(&at, Duration::from_secs(3)).is_ok()
    });
    if !reached {
        assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "not verified");
        lucidos_engine::log_legacy!("not verified here: this machine does not reach {address}");
    }
    reached.then_some(address)
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn no_docker_socket_opens_for_an_agent() {
    let env = [("DOCKER_HOST", "unix://{top}/open/named.sock")];
    let name = "docker::no_docker_socket_opens_for_an_agent";
    let Some(top) = in_throwaway_home(name, &env) else {
        return;
    };
    let home = top.join("home");
    let stored = top.join("open/stored.sock");
    store_context(&home, "vm", &format!("unix://{}", stored.display()));
    let mut places = vec![top.join("open/named.sock"), stored];
    places.extend(
        [
            ".docker/run/docker.sock",
            ".docker/desktop/docker.sock",
            ".colima/default/docker.sock",
            ".orbstack/run/docker.sock",
            ".rd/docker.sock",
            // The way into a virtual machine that runs Docker is as good as Docker.
            ".colima/_lima/colima/ssh.sock",
            ".lima/work/ha.sock",
        ]
        .map(|place| home.join(place)),
    );
    places.extend(["docker.sock", "podman/podman.sock"].map(|place| top.join("run").join(place)));
    let daemons: Vec<Daemon> = places
        .iter()
        .map(|place| Daemon::at_socket(place))
        .collect();
    assert_only_the_owner_reaches(&top, &daemons, "").await;
}

/// Another name for the socket would get past a refusal that goes by its path.
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_docker_socket_under_another_name_opens_for_no_agent() {
    let name = "docker::a_docker_socket_under_another_name_opens_for_no_agent";
    let Some(top) = in_throwaway_home(name, &[]) else {
        return;
    };
    let folder = top.join("open/vm");
    let socket = folder.join("docker.sock");
    let host = format!("unix://{}", socket.display());
    store_context(&top.join("home"), "vm", &host);
    let daemon = Daemon::at_socket(&socket);
    let (from, open) = (socket.display(), top.join("open"));
    for (rename, path) in [
        (format!("ln -s '{from}' soft"), "soft"),
        (format!("ln '{from}' hard"), "hard"),
        (format!("mv '{from}' moved"), "moved"),
        (
            format!("mv '{}' away", folder.display()),
            "away/docker.sock",
        ),
        // The entries that an earlier way left behind.
        ("true".to_string(), "hard"),
    ] {
        let knock = knock(&top, &format!("unix '{}'", open.join(path).display()));
        let script = format!("{rename} 2>/dev/null; {knock}");
        let said = answer(&agent(&top), &top, &script).await;
        std::thread::sleep(Duration::from_millis(100));
        assert!(said != "open" && daemon.seen() == 0, "{rename}: {said}");
    }
}

/// A container can write the home folder, and so can a shell beside it.
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn no_agent_reads_the_key_of_a_virtual_machine() {
    let name = "docker::no_agent_reads_the_key_of_a_virtual_machine";
    let Some(top) = in_throwaway_home(name, &[]) else {
        return;
    };
    let home = top.join("home");
    for key in [".lima/_config/user", ".colima/_lima/_config/user"] {
        put(&home.join(key), "secret\n");
        let read = format!("cat '{}'", home.join(key).display());
        let owner = answer(&Sandbox::unsandboxed(), &top, &read).await;
        assert_eq!(owner, "secret", "not verified");
        let out = run(&agent(&top), &top, &read).await;
        assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
    }
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_docker_socket_that_appears_later_opens_for_no_agent() {
    let name = "docker::a_docker_socket_that_appears_later_opens_for_no_agent";
    let Some(top) = in_throwaway_home(name, &[]) else {
        return;
    };
    let socket = top.join("home/.colima/default/docker.sock");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let (started, ready) = (top.join("open/started"), top.join("open/ready"));
    let script = format!(
        ": > '{}'; while [ ! -e '{}' ]; do sleep 0.05; done; {}",
        started.display(),
        ready.display(),
        knock(&top, &format!("unix '{}'", socket.display()))
    );
    let docker = std::thread::spawn(move || {
        assert!(wait_for(&started, Duration::from_secs(10)));
        let daemon = Daemon::at_socket(&socket);
        std::fs::write(&ready, "").unwrap();
        daemon
    });
    let said = answer(&agent(&top), &top, &script).await;
    assert_eq!(docker.join().unwrap().seen(), 0, "an agent reached it");
    assert_ne!(said, "open");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_named_docker_port_opens_for_no_agent() {
    let host = format!("tcp://127.0.0.1:{}", a_free_port());
    let name = "docker::a_named_docker_port_opens_for_no_agent";
    let Some(top) = in_throwaway_home(name, &[("DOCKER_HOST", &host)]) else {
        return;
    };
    let host = std::env::var("DOCKER_HOST").unwrap();
    let named: u16 = host.rsplit(':').next().unwrap().parse().unwrap();
    let stored = a_free_port();
    let home = top.join("home");
    store_context(&home, "vm", &format!("tcp://localhost:{stored}"));
    let daemons: Vec<Daemon> = [named, stored]
        .into_iter()
        .flat_map(|port| loopback().map(|ip| Daemon::at_port(ip, port)))
        .collect();
    assert_only_the_owner_reaches(&top, &daemons, "").await;
    if cfg!(target_os = "linux") {
        assert_only_the_owner_reaches(&top, &daemons[..1], "fast").await;
    }
    let other = Daemon::at_port(loopback()[0], a_free_port());
    let said = answer(&agent(&top), &top, &knock(&top, &other.endpoint)).await;
    assert_eq!(said, "open", "another port of this machine is closed too");
}

/// One test, since only one process at a time can hold these ports.
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn the_usual_docker_ports_are_closed_to_an_agent() {
    let name = "docker::the_usual_docker_ports_are_closed_to_an_agent";
    let Some(top) = in_throwaway_home(name, &[]) else {
        return;
    };
    let ports = [2375, 2376];
    let mut listened = Vec::new();
    for port in ports {
        let script = python(&top, "listen.py", LISTEN, &format!("tcp 127.0.0.1 {port}"));
        let said = answer(&Sandbox::unsandboxed(), &top, &script).await;
        assert_eq!(said, "open", "not verified: port {port}");
        if answer(&agent(&top), &top, &script).await == "open" {
            listened.push(port);
        }
    }
    let daemons: Vec<Daemon> = ports
        .into_iter()
        .flat_map(|port| {
            let hosts = loopback().into_iter().chain(own_address());
            hosts.map(move |host| Daemon::at_port(host, port))
        })
        .collect();
    assert_only_the_owner_reaches(&top, &daemons, "").await;
    assert!(listened.is_empty(), "an agent listens on {listened:?}");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_deleted_context_opens_nothing_for_the_next_agent() {
    let name = "docker::a_deleted_context_opens_nothing_for_the_next_agent";
    let Some(top) = in_throwaway_home(name, &[]) else {
        return;
    };
    let socket = top.join("open/vm.sock");
    let host = format!("unix://{}", socket.display());
    let context = store_context(&top.join("home"), "vm", &host);
    let delete = format!("rm -rf '{}'", context.display());
    run(&agent(&top), &top, &delete).await;
    // What an agent may not delete stays named, which is as good.
    assert_only_the_owner_reaches(&top, &[Daemon::at_socket(&socket)], "").await;
}

/// While Docker is stopped, its client would talk to whoever listens instead.
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn no_agent_stands_in_for_a_stopped_daemon() {
    let env = [("DOCKER_HOST", "unix://{home}/vm/docker.sock")];
    let name = "docker::no_agent_stands_in_for_a_stopped_daemon";
    let Some(top) = in_throwaway_home(name, &env) else {
        return;
    };
    let socket = top.join("home/vm/docker.sock");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let at = socket.display();
    let listen = python(&top, "listen.py", LISTEN, &format!("unix '{at}'"));
    assert_ne!(answer(&agent(&top), &top, &listen).await, "open");
    assert!(!socket.exists(), "an agent put a socket in its place");
    let _daemon = Daemon::at_socket(&socket);
    let replace = format!("rm -f '{at}'; mv '{at}' '{at}.gone'; {listen}");
    assert_ne!(answer(&agent(&top), &top, &replace).await, "open");
    assert!(socket.exists(), "an agent removed the daemon's socket");
}

/// While the database is stopped, Lucidos would give its password to whoever
/// listens on its port.
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn no_agent_stands_in_for_a_stopped_database() {
    let url = format!("postgres://lucidos@127.0.0.1:{}/lucidos", a_free_port());
    let name = "docker::no_agent_stands_in_for_a_stopped_database";
    let Some(top) = in_throwaway_home(name, &[("DATABASE_URL", &url)]) else {
        return;
    };
    let url = std::env::var("DATABASE_URL").unwrap();
    let port = lucidos_pg_url::PgUrl::parse(&url).unwrap().loopback_port();
    let listen = |port: u16| python(&top, "listen.py", LISTEN, &format!("tcp 127.0.0.1 {port}"));
    let database = listen(port.expect("a port of this machine"));
    let said = answer(&Sandbox::unsandboxed(), &top, &database).await;
    assert_eq!(said, "open", "not verified: the port is taken");
    assert_ne!(answer(&agent(&top), &top, &database).await, "open");
    let other = listen(a_free_port());
    assert_eq!(answer(&agent(&top), &top, &other).await, "open");
}

/// Each thread's own socket is what tells the relay who asks.
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn an_agent_reaches_its_own_relay_socket_alone() {
    let env = [
        ("DOCKER_HOST", "unix://{home}/vm/docker.sock"),
        ("DOCKER_CONTEXT", "elsewhere"),
    ];
    let name = "docker::an_agent_reaches_its_own_relay_socket_alone";
    let Some(top) = in_throwaway_home(name, &env) else {
        return;
    };
    let relay = top.join("home/.lucidos/private/run/docker-0");
    let [mine, other, workspace] =
        ["mine", "other", "workspace"].map(|socket| Daemon::at_socket(&relay.join(socket)));
    let real = Daemon::at_socket(&top.join("home/vm/docker.sock"));
    let sandbox = agent(&top).reaching_docker_through(&relay.join("mine"));

    let script = "echo \"$DOCKER_HOST ${DOCKER_CONTEXT-unset}\"";
    let told = answer(&sandbox, &top, script).await;
    assert_eq!(
        told,
        format!("unix://{} unset", relay.join("mine").display())
    );
    let opened = answer(&sandbox, &top, &knock(&top, &mine.endpoint)).await;
    assert_eq!(opened, "open");
    for closed in [&other, &workspace, &real] {
        let said = answer(&sandbox, &top, &knock(&top, &closed.endpoint)).await;
        assert_ne!(said, "open", "{}", closed.endpoint);
        assert_eq!(closed.seen(), 0, "{}", closed.endpoint);
    }
}

/// The daemon is no file of this machine, so its client stays as the owner set it.
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_daemon_on_another_machine_is_left_alone() {
    let env = [
        ("DOCKER_HOST", "ssh://build.example.com"),
        ("DOCKER_CERT_PATH", "{home}/certs"),
    ];
    let name = "docker::a_daemon_on_another_machine_is_left_alone";
    let Some(top) = in_throwaway_home(name, &env) else {
        return;
    };
    let script = "echo \"$DOCKER_HOST $DOCKER_CERT_PATH\"";
    let expected = answer(&Sandbox::unsandboxed(), &top, script).await;
    assert!(expected.starts_with("ssh://build.example.com /"));
    assert_eq!(answer(&agent(&top), &top, script).await, expected);
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn agents_still_install_tools() {
    let Some(top) = in_throwaway_home("docker::agents_still_install_tools", &[]) else {
        return;
    };
    let home = top.join("home");
    let folders = [
        "homebrew/bin",
        ".nvm",
        ".nvm/versions/node",
        ".local/bin",
        ".cargo",
        ".cargo/bin",
    ];
    for file in [".nvm/nvm.sh", ".local/bin/env", ".cargo/env"] {
        put(&home.join(file), "good\n");
    }
    for folder in folders {
        std::fs::create_dir_all(home.join(folder)).unwrap();
    }
    let sandbox = agent(&top);
    for folder in folders {
        let script = format!("echo new > '{}/tool'", home.join(folder).display());
        let out = run(&sandbox, &top, &script).await;
        assert!(out.status.success(), "{script}: {out:?}");
    }
}
