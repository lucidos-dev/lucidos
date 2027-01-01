//! What a macOS profile can refuse about one TCP port, and whether a program
//! still runs from a copy. The Docker refusals and saved copies rest on both.
#![cfg(target_os = "macos")]

use std::io::{ErrorKind, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use lucidos_agent_sandbox::seatbelt::SANDBOX_EXEC;

const ASK: &str = "LUCIDOS_TEST_PORT_ASK";

/// The address this Mac has on its network. No packet is sent.
fn own_address() -> IpAddr {
    let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
    socket.connect("192.0.2.1:9").expect("a network");
    socket.local_addr().unwrap().ip()
}

/// Whether this Mac reaches its own address at all. A full VPN tunnel can route
/// it into a device that never answers, and then no profile is tested there.
fn reaches_own_address() -> bool {
    let Ok(server) = TcpListener::bind((own_address(), 0)) else {
        return false;
    };
    let at = server.local_addr().unwrap();
    TcpStream::connect_timeout(&at, Duration::from_secs(3)).is_ok()
}

fn said(result: std::io::Result<()>) -> &'static str {
    match result {
        Ok(()) => "open",
        Err(e) if e.kind() == ErrorKind::PermissionDenied => "refused",
        Err(_) => "failed",
    }
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn asker() {
    let Ok(ask) = std::env::var(ASK) else {
        return;
    };
    let (verb, address) = ask.split_once(' ').unwrap();
    let address: SocketAddr = address.parse().unwrap();
    let result = match verb {
        "connect" => TcpStream::connect_timeout(&address, Duration::from_secs(5)).map(drop),
        _ => TcpListener::bind(address).map(drop),
    };
    println!("\nANSWER {}", said(result));
}

fn ask(rules: &str, verb: &str, address: SocketAddr) -> String {
    let profile = format!("(version 1)\n(allow default)\n{rules}\n");
    let out = Command::new(SANDBOX_EXEC)
        .args(["-p", &profile])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "--ignored", "--nocapture", "asker"])
        .env(ASK, format!("{verb} {address}"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let answer = text.lines().find_map(|line| line.strip_prefix("ANSWER "));
    answer.map_or_else(|| format!("no answer: {out:?}"), str::to_string)
}

/// `[loopback, IPv6 loopback, own address, another port]`
fn asked(rules: &str, verb: &str, ports: [u16; 2]) -> [String; 4] {
    let at = |ip: IpAddr, port| ask(rules, verb, SocketAddr::new(ip, port));
    let loopback: IpAddr = "127.0.0.1".parse().unwrap();
    [
        at(loopback, ports[0]),
        at("::1".parse().unwrap(), ports[0]),
        at(own_address(), ports[0]),
        at(loopback, ports[1]),
    ]
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn one_port_can_be_refused_and_the_others_stay_open() {
    let listen = |port| TcpListener::bind(("::", port)).unwrap();
    let servers = [listen(0), listen(0)];
    let ports = [0, 1].map(|i: usize| servers[i].local_addr().unwrap().port());
    let connect = |host: &str| {
        let rule = format!(
            "(deny network-outbound (remote tcp \"{host}:{}\"))",
            ports[0]
        );
        asked(&rule, "connect", ports)
    };
    let (none, localhost, any) = (
        asked("", "connect", ports),
        connect("localhost"),
        connect("*"),
    );
    drop(servers);
    let bind = |host: &str| {
        let rule = format!("(deny network-bind (local tcp \"{host}:{}\"))", ports[0]);
        asked(&rule, "bind", ports)
    };
    let (bind_localhost, bind_any) = (bind("localhost"), bind("*"));
    let facts = format!(
        "[127.0.0.1, ::1, own address, another port]\n\
         connect, no rule:   {none:?}\nconnect, localhost: {localhost:?}\n\
         connect, any host:  {any:?}\nbind, localhost:    {bind_localhost:?}\n\
         bind, any host:     {bind_any:?}"
    );
    // INVARIANT: Past the capture, since a passing run must show the own address too.
    writeln!(std::io::stdout(), "{facts}").unwrap();
    let tested = reaches_own_address();
    if !tested {
        println!(
            "not verified here: this Mac does not reach {}",
            own_address()
        );
    }
    // A bind needs no answer, so only the connect rows skip the own address.
    let seen = |row: &[String; 4]| -> Vec<String> {
        let skipped = |i: &usize| tested || *i != 2;
        (0..4).filter(skipped).map(|i| row[i].clone()).collect()
    };
    let refused = ["refused", "refused", "refused", "open"].map(String::from);
    assert_eq!(
        seen(&none),
        seen(&["open"; 4].map(String::from)),
        "not verified\n{facts}"
    );
    assert_eq!(seen(&localhost), seen(&refused), "{facts}");
    assert_eq!(seen(&any), seen(&refused), "{facts}");
    assert_eq!(bind_any, refused, "{facts}");
}

fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

fn runs(program: &Path, argument: &str) -> bool {
    let out = Command::new(program).arg(argument).output();
    out.is_ok_and(|out| out.status.success())
}

/// Whether `program` loads a library by a path relative to itself, which a lone
/// copy cannot find. Homebrew's `node` loads `@rpath/libnode.dylib`.
fn needs_its_folder(program: &Path) -> bool {
    let out = Command::new("/usr/bin/otool")
        .arg("-L")
        .arg(program)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "not verified: otool needs the developer tools"
    );
    let linked = String::from_utf8_lossy(&out.stdout);
    linked
        .lines()
        .skip(1)
        .any(|line| line.trim_start().starts_with('@'))
}

/// `node` carries a developer's signature, and Homebrew signs `rg` and `tmux` itself.
/// The saved copies are self-contained programs, so one that needs its folder is skipped.
#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_copied_program_still_runs() {
    let folder = tempfile::tempdir().unwrap();
    let mut tried = Vec::new();
    for (name, argument) in [("node", "--version"), ("rg", "--version"), ("tmux", "-V")] {
        let Some(program) = on_path(name).filter(|program| runs(program, argument)) else {
            continue;
        };
        let real = program.canonicalize().unwrap();
        if needs_its_folder(&real) {
            println!("{} loads a library beside it: skipped", real.display());
            continue;
        }
        let signed = Command::new("/usr/bin/codesign")
            .args(["-dv", "--verbose=2"])
            .arg(&real)
            .output()
            .unwrap();
        println!(
            "{}:\n{}",
            real.display(),
            String::from_utf8_lossy(&signed.stderr)
        );
        let copy = folder.path().join(name);
        std::fs::copy(&real, &copy).unwrap();
        tried.push((name, runs(&copy, argument)));
    }
    println!("{tried:?}");
    assert!(!tried.is_empty(), "not verified: no program to copy");
    assert!(tried.iter().all(|(_, ran)| *ran), "{tried:?}");
}
