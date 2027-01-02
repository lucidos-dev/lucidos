use super::*;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;

type Vars<'a> = &'a [(&'a str, &'a Path)];

fn lookup(vars: Vars<'_>) -> impl Fn(&str) -> Option<OsString> + '_ {
    |name| {
        let found = vars.iter().find(|(known, _)| *known == name);
        found.map(|(_, value)| value.as_os_str().to_owned())
    }
}

/// A home short enough for its socket path, as
/// `lucidos_engine_socket::test_support::short_test_dir` makes one. This crate
/// depends on no other Lucidos crate, so it keeps its own copy.
fn short_home() -> tempfile::TempDir {
    use io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
    let mut builder = tempfile::Builder::new();
    builder.prefix("");
    match builder.tempdir_in(crate::temp_dirs::SHARED[0]) {
        Err(error) if matches!(error.kind(), PermissionDenied | ReadOnlyFilesystem) => {
            builder.tempdir()
        }
        made => made,
    }
    .unwrap()
}

fn guarded(vars: Vars<'_>, memory: Option<&Path>) -> io::Result<Policy> {
    let mut policy = Policy::default();
    guard_from(&mut policy, memory, None, &lookup(vars))?;
    Ok(policy)
}

fn store_context(config: &Path, id: &str, host: &str) -> PathBuf {
    let folder = config.join("contexts/meta").join(id);
    std::fs::create_dir_all(&folder).unwrap();
    let meta = format!(r#"{{"Name":"vm","Endpoints":{{"docker":{{"Host":"{host}"}}}}}}"#);
    std::fs::write(folder.join("meta.json"), meta).unwrap();
    folder
}

#[test]
fn the_defaults_follow_the_home_and_runtime_folders() {
    let policy = guarded(
        &[
            ("HOME", Path::new("/home/u")),
            ("XDG_RUNTIME_DIR", Path::new("/run/user/7")),
        ],
        None,
    )
    .unwrap();
    for socket in [
        "/var/run/docker.sock",
        "/run/podman/podman.sock",
        "/run/user/7/docker.sock",
        "/run/user/7/podman/podman.sock",
        "/home/u/.docker/run/docker.sock",
    ] {
        let socket = PathBuf::from(socket);
        assert!(policy.refused_entries.contains(&socket), "{socket:?}");
    }
    assert_eq!(policy.refused_ports, USUAL_PORTS);
}

#[test]
fn a_virtual_machine_is_closed_with_its_key() {
    let vars: Vars = &[
        ("HOME", Path::new("/home/u")),
        ("LIMA_HOME", Path::new("/srv/lima")),
    ];
    let policy = guarded(vars, None).unwrap();
    for folder in ["/home/u/.lima", "/home/u/.colima", "/srv/lima"] {
        let folder = PathBuf::from(folder);
        assert!(policy.refused_sockets.contains(&folder), "{folder:?}");
        assert!(policy.hides(&folder.join("_config/user")), "{folder:?}");
    }
    assert!(!policy.refused_sockets.contains(&"/home/u/.docker".into()));
}

#[test]
fn a_host_is_read_as_the_docker_client_reads_it() {
    let socket = |path: &str| Some(Named::Socket(path.into()));
    let port = |port| Some(Named::Port(port));
    for (host, expected) in [
        ("unix:///srv/d.sock", socket("/srv/d.sock")),
        ("unix://d.sock", None),
        ("unix://@vm", Some(Named::Abstract(b"vm".to_vec()))),
        ("ssh://build.example.com", None),
        ("tcp://127.0.0.1:4243", port(4243)),
        ("tcp://[::1]:4243/v1", port(4243)),
        ("tcp://:4243", port(4243)),
        ("tcp://localhost", port(2375)),
        ("tcp://192.0.2.1:2376", None),
        ("tcp://build.example.com:2376", port(2376)),
        ("tcp://localhost:x", None),
        ("127.0.0.1:4243", port(4243)),
        ("192.0.2.1:4243", None),
    ] {
        assert_eq!(Named::parse(host), expected, "{host}");
    }
    let long = format!("unix:///{}", "x".repeat(LONGEST_SOCKET));
    assert_eq!(Named::parse(&long), None);
}

#[test]
fn a_daemon_on_another_machine_closes_no_further_port() {
    let ports = |host: &str| {
        let policy = guarded(&[("DOCKER_HOST", Path::new(host))], None).unwrap();
        policy.refused_ports
    };
    assert_eq!(ports("tcp://192.0.2.1:4243"), USUAL_PORTS);
    assert_eq!(ports("tcp://build.example.com:2376"), USUAL_PORTS);
    assert_eq!(ports("tcp://127.0.0.1:4243"), [2375, 2376, 4243]);
}

#[test]
fn the_settings_of_the_engine_name_its_hosts() {
    let folder = tempfile::tempdir().unwrap();
    let settings = folder.path().join("daemon.json");
    assert!(engine_hosts(&settings).is_empty());
    std::fs::write(&settings, r#"{"hosts":["fd://","tcp://0.0.0.0:4243",7]}"#).unwrap();
    assert_eq!(engine_hosts(&settings), ["fd://", "tcp://0.0.0.0:4243"]);
}

#[test]
fn a_deleted_context_is_remembered() {
    let folder = tempfile::tempdir().unwrap();
    let (config, memory) = (folder.path().join("docker"), folder.path().join("p/seen"));
    let vars: Vars = &[("DOCKER_CONFIG", &config)];
    let contexts = [
        ("vm", "unix:///srv/vm.sock"),
        ("tcp", "tcp://127.0.0.1:4243"),
        ("far", "tcp://192.0.2.1:4244"),
        ("usual", "unix:///var/run/docker.sock"),
    ]
    .map(|(id, host)| store_context(&config, id, host));
    guarded(vars, Some(&memory)).unwrap();
    let written = std::fs::read_to_string(&memory).unwrap();
    guarded(vars, Some(&memory)).unwrap();
    assert_eq!(std::fs::read_to_string(&memory).unwrap(), written);
    for context in contexts {
        std::fs::remove_dir_all(context).unwrap();
    }
    let policy = guarded(vars, Some(&memory)).unwrap();
    assert!(policy.refused_entries.contains(&"/srv/vm.sock".into()));
    assert_eq!(policy.refused_ports, [2375, 2376, 4243]);
    assert_eq!(written.split_whitespace().count(), 2, "{written}");
}

#[test]
fn a_line_that_was_cut_short_costs_no_other_name() {
    let folder = tempfile::tempdir().unwrap();
    let memory = folder.path().join("seen");
    std::fs::write(&memory, "\nunix:///srv/a.sock\n\nunix:/").unwrap();
    let new = Named::Socket("/srv/b.sock".into());
    remember(&memory, [&new].into_iter()).unwrap();
    let known = recall(&memory).unwrap();
    assert_eq!(known, [Named::Socket("/srv/a.sock".into()), new]);
}

/// A limit that dropped names would let an agent push a real one out.
#[test]
fn more_names_than_the_limit_are_an_error() {
    let config = tempfile::tempdir().unwrap();
    let vars: Vars = &[("DOCKER_CONFIG", config.path())];
    for id in 0..MOST_NAMES {
        store_context(config.path(), &id.to_string(), "unix:///srv/x.sock");
    }
    assert!(guarded(vars, None).is_ok());
    store_context(config.path(), "more", "unix:///srv/x.sock");
    assert!(guarded(vars, None).is_err());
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
    std::fs::write(folder("text"), "not json").unwrap();
    let host = r#"{"Endpoints":{"docker":{"Host":"unix:///srv/big.sock"}}}"#;
    let padded = host.to_string() + &" ".repeat(LARGEST_CONTEXT as usize);
    std::fs::write(folder("large"), padded).unwrap();
    assert!(context_hosts(config.path()).unwrap().is_empty());
}

#[test]
fn the_socket_of_the_owner_is_closed_but_no_temporary_folder_is() {
    let folder = short_home();
    let home = folder.path().canonicalize().unwrap();
    let closed = |home: &Path, socket: &Path| {
        let host = format!("unix://{}", socket.display());
        let vars: Vars = &[("HOME", home), ("DOCKER_HOST", Path::new(&host))];
        let policy = guarded(vars, None).unwrap();
        let real = resolve_existing_prefix(socket).unwrap();
        policy.read_only.contains(&real)
    };
    assert!(closed(&home, &home.join("vm/docker.sock")));
    let temporary = closed(Path::new("/home/u"), Path::new("/tmp/docker.sock"));
    assert_eq!(temporary, cfg!(target_os = "macos"));
}

#[test]
fn an_address_leads_here_or_to_another_machine() {
    let here = |address, tls| OwnerDaemon::Here(Daemon { address, tls });
    let socket = Address::Socket("/srv/d.sock".into());
    assert_eq!(daemon_at("unix:///srv/d.sock", None), here(socket, None));
    let tls = Tls {
        folder: "/k".into(),
        verified: true,
    };
    let tcp = Address::Tcp {
        host: "127.0.0.1".into(),
        port: 2376,
    };
    let found = daemon_at("tcp://127.0.0.1:2376", Some(tls.clone()));
    assert_eq!(found, here(tcp, Some(tls)));
    for far in ["ssh://build", "tcp://192.0.2.1:2376"] {
        assert_eq!(daemon_at(far, None), OwnerDaemon::Elsewhere);
    }
}

/// The owner's setup may name another daemon by now, and Lucidos keeps its own.
#[test]
fn the_daemon_of_lucidos_is_closed_even_when_nothing_else_names_it() {
    let folder = short_home();
    let home = folder.path().canonicalize().unwrap();
    let socket = home.join("vm/docker.sock");
    let host = format!("unix://{}", socket.display());
    let mut policy = Policy::default();
    let vars: Vars = &[("HOME", &home)];
    let own = Own {
        host: &host,
        keys: None,
    };
    guard_from(&mut policy, None, Some(own), &lookup(vars)).unwrap();
    assert!(policy.refused_entries.contains(&socket));
    let real = resolve_existing_prefix(&socket).unwrap();
    assert!(policy.read_only.contains(&real));
}

#[test]
fn the_keys_of_a_daemon_here_are_closed_and_those_of_another_machine_are_not() {
    let folder = short_home();
    let home = folder.path().canonicalize().unwrap();
    let keys = home.join(".docker");
    std::fs::create_dir(&keys).unwrap();
    for name in ["ca.pem", "cert.pem", "key.pem"] {
        std::fs::write(keys.join(name), "").unwrap();
    }
    let vars: Vars = &[("HOME", &home)];
    for (host, is_here) in [
        ("tcp://127.0.0.1:2376", true),
        ("tcp://192.0.2.1:2376", false),
        ("ssh://build", false),
    ] {
        let mut policy = Policy::default();
        let own = Own {
            host,
            keys: Some(&keys),
        };
        guard_from(&mut policy, None, Some(own), &lookup(vars)).unwrap();
        assert_eq!(policy.hidden.contains(&keys.join("key.pem")), is_here);
        for trusted in ["ca.pem", "cert.pem"] {
            let is_closed = policy.read_only.contains(&keys.join(trusted));
            assert_eq!(is_closed, is_here, "{host} {trusted}");
        }
    }
}
