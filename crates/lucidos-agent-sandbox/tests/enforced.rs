#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::path::{Path, PathBuf};

use lucidos_agent_sandbox::{command, probe, Availability, Policy};

struct Tree {
    _scratch: tempfile::TempDir,
    top: PathBuf,
}

impl Tree {
    fn new() -> Self {
        let scratch = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(scratch.path()).unwrap();
        for dir in ["private", "gw/workspaces/ws/.lucidos/worktrees", "open"] {
            std::fs::create_dir_all(top.join(dir)).unwrap();
        }
        std::fs::write(top.join("private/secret"), "s3cret").unwrap();
        std::fs::write(top.join("gw/registry.json"), "{}").unwrap();
        std::fs::write(top.join("gw/workspaces/ws/.lucidos/grants"), "none").unwrap();
        Tree {
            _scratch: scratch,
            top,
        }
    }

    fn policy(&self) -> Policy {
        let ws = self.top.join("gw/workspaces/ws");
        Policy {
            hidden: vec![self.top.join("private"), self.top.join("gw")],
            open_within_hidden: vec![self.top.join("gw/workspaces")],
            read_only: vec![ws.join(".lucidos")],
            writable_within_read_only: vec![ws.join(".lucidos/worktrees")],
            ..Policy::default()
        }
    }

    fn sandboxed(&self, script: &str) -> bool {
        self.sandboxed_under(&self.policy(), script)
    }

    fn sandboxed_under(&self, policy: &Policy, script: &str) -> bool {
        let out = command("/bin/sh", policy)
            .unwrap()
            .arg("-c")
            .arg(script)
            .current_dir(&self.top)
            .output()
            .unwrap();
        if !out.status.success() {
            eprintln!("{script}: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        out.status.success()
    }

    fn trigger_policy(&self) -> Policy {
        std::fs::create_dir_all(self.top.join("scope")).unwrap();
        Policy {
            write_scope: Some(vec![self.top.join("scope"), "/dev".into()]),
            ..self.policy()
        }
    }

    fn at(&self, rel: &str) -> String {
        self.top.join(rel).display().to_string()
    }
}

fn require_sandbox() {
    if let Availability::Unavailable(why) = probe() {
        panic!("the real sandbox is unavailable: {why}");
    }
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn private_scratch_created_after_child_start_remains_unreadable() {
    use std::io::{BufRead, Read, Write};
    use std::process::Stdio;

    require_sandbox();
    let t = Tree::new();
    let secret = t.top.join("private/tmp/backup-run/secret");
    let mut child = command("/bin/sh", &t.policy())
        .unwrap()
        .args(["-c", "echo ready; read signal; cat \"$1\"", "sh"])
        .arg(&secret)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    stdout.read_line(&mut ready).unwrap();
    assert_eq!(ready.trim(), "ready");
    std::fs::create_dir_all(secret.parent().unwrap()).unwrap();
    std::fs::write(&secret, "backup-secret").unwrap();
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    let mut output = String::new();
    stdout.read_to_string(&mut output).unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(output.is_empty(), "{output}");
    assert_eq!(std::fs::read_to_string(secret).unwrap(), "backup-secret");
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_hidden_file_cannot_be_read_written_or_replaced() {
    require_sandbox();
    let t = Tree::new();
    let secret = t.at("private/secret");
    assert!(!t.sandboxed(&format!("cat '{secret}'")));
    assert!(!t.sandboxed(&format!("echo x > '{secret}'")));
    assert!(!t.sandboxed(&format!("rm '{secret}'")));
    assert!(!t.sandboxed(&format!("echo x > '{}'", t.at("private/new"))));
    assert!(!t.sandboxed(&format!("cat '{}'", t.at("gw/registry.json"))));
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "s3cret");
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_folder_above_a_fenced_root_cannot_be_moved() {
    require_sandbox();
    let t = Tree::new();
    let moved = format!("{}-moved", t.at(""));
    assert!(!t.sandboxed(&format!(
        "mv '{}' '{moved}' && cat '{moved}/private/secret'",
        t.at("")
    )));
    let ws = t.at("gw/workspaces/ws");
    assert!(!t.sandboxed(&format!(
        "mv '{ws}' '{ws}2' && echo x > '{ws}2/.lucidos/grants'"
    )));
    assert_eq!(
        std::fs::read_to_string(t.top.join("gw/workspaces/ws/.lucidos/grants")).unwrap(),
        "none"
    );
    assert!(t.sandboxed(&format!("echo x > '{}'", t.at("open/beside"))));
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_workspace_inside_a_hidden_data_dir_stays_usable() {
    require_sandbox();
    let t = Tree::new();
    let worktree = t.at("gw/workspaces/ws/.lucidos/worktrees/f");
    assert!(t.sandboxed(&format!("echo x > '{worktree}' && cat '{worktree}'")));
    assert!(t.sandboxed(&format!(
        "cat '{}'",
        t.at("gw/workspaces/ws/.lucidos/grants")
    )));
    assert!(!t.sandboxed(&format!(
        "echo all > '{}'",
        t.at("gw/workspaces/ws/.lucidos/grants")
    )));
    assert_eq!(
        std::fs::read_to_string(t.top.join("gw/workspaces/ws/.lucidos/grants")).unwrap(),
        "none"
    );
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn everything_else_stays_open() {
    require_sandbox();
    let t = Tree::new();
    let open = t.at("open");
    assert!(t.sandboxed(&format!(
        "mkdir '{open}/a' && echo x > '{open}/a/f' && mv '{open}/a/f' '{open}/g' && cat '{open}/g'"
    )));
    assert!(t.sandboxed("ls / >/dev/null && echo ok >/dev/null"));
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn each_start_protects_what_the_policy_names_at_that_moment() {
    require_sandbox();
    let t = Tree::new();
    let late = t.top.join("open/late");
    let mut policy = t.policy();
    policy.hidden.push(late.clone());
    std::fs::write(t.top.join("open/before"), "x").unwrap();
    assert!(t.sandboxed_under(&policy, &format!("cat '{}'", t.at("open/before"))));

    std::fs::create_dir(&late).unwrap();
    std::fs::write(late.join("secret"), "s3cret").unwrap();
    std::fs::write(t.top.join("open/after"), "x").unwrap();
    assert!(!t.sandboxed_under(&policy, &format!("cat '{}'", t.at("open/late/secret"))));
    assert!(t.sandboxed_under(&policy, &format!("cat '{}'", t.at("open/after"))));
}

/// `Ruleset::open` takes its path for a folder, as a stale listing would.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_wrong_kind_opens_the_entry_itself_and_nothing_else() {
    use lucidos_agent_sandbox::landlock::Ruleset;

    require_sandbox();
    let t = Tree::new();
    for name in ["file", "target", "beside"] {
        std::fs::write(t.top.join("open").join(name), "keep").unwrap();
    }
    std::os::unix::fs::symlink(t.top.join("open/target"), t.top.join("open/link")).unwrap();
    let policy = Policy {
        write_scope: Some(Vec::new()),
        ..t.policy()
    };
    let open = t.top.join("open");
    // Landlock confines the calling thread alone.
    let writable = std::thread::spawn(move || {
        let ruleset = Ruleset::for_policy(&policy).unwrap();
        for name in ["file", "link", "gone"] {
            ruleset.open(&open.join(name)).unwrap();
        }
        ruleset.restrict_self().unwrap();
        ["file", "link", "target", "beside"].map(|name| {
            std::fs::OpenOptions::new()
                .append(true)
                .open(open.join(name))
                .is_ok()
        })
    });
    assert_eq!(writable.join().unwrap(), [true, false, false, false]);
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_missing_program_still_fails_as_a_spawn() {
    require_sandbox();
    let t = Tree::new();
    let status = command(Path::new("/nonexistent/lucidos-program"), &t.policy())
        .unwrap()
        .status();
    match status {
        Ok(status) => assert!(!status.success()),
        Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::NotFound),
    }
}

fn nested_layout(private: bool) -> (Tree, Policy, PathBuf) {
    let t = Tree::new();
    let gateway = t.top.join(if private { "private/gateway" } else { "gw" });
    let ws = gateway.join("workspaces/ws");
    std::fs::create_dir_all(ws.join(".lucidos/runtime/python")).unwrap();
    std::fs::write(gateway.join("registry.json"), "{}").unwrap();
    std::fs::write(t.top.join("local-token"), "secret").unwrap();
    let policy = Policy {
        hidden: vec![
            t.top.join("private"),
            gateway.clone(),
            t.top.join("local-token"),
        ],
        open_within_hidden: vec![gateway.join("workspaces")],
        ..Policy::default()
    };
    (t, policy, ws)
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn realpath_inside_reopened_workspaces() {
    require_sandbox();
    for private in [false, true] {
        let (_t, policy, ws) = nested_layout(private);
        let out = command("realpath", &policy)
            .unwrap()
            .arg(ws.join(".lucidos/runtime/python"))
            .current_dir(&ws)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn reopened_ancestors_keep_hidden_contents_denied() {
    require_sandbox();
    for private in [false, true] {
        let (t, policy, ws) = nested_layout(private);
        let gateway = ws.parent().unwrap().parent().unwrap();
        for (program, path) in [
            #[cfg(target_os = "macos")]
            ("ls", gateway.to_path_buf()),
            #[cfg(target_os = "macos")]
            ("ls", t.top.join("private")),
            ("cat", gateway.join("registry.json")),
            #[cfg(target_os = "macos")]
            ("stat", gateway.join("registry.json")),
            ("cat", t.top.join("private/secret")),
            #[cfg(target_os = "macos")]
            ("stat", t.top.join("private/secret")),
            #[cfg(target_os = "macos")]
            ("stat", t.top.join("local-token")),
            ("touch", gateway.join("new")),
        ] {
            let out = command(program, &policy)
                .unwrap()
                .arg(&path)
                .current_dir(&ws)
                .output()
                .unwrap();
            assert!(
                !out.status.success(),
                "{program} {} succeeded",
                path.display()
            );
        }
    }
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn stock_venv_starts_inside_reopened_workspace() {
    require_sandbox();
    let info = match std::process::Command::new("python3")
        .args([
            "-c",
            "import sysconfig; print(sysconfig.get_config_var('PYTHONFRAMEWORK'))",
        ])
        .output()
    {
        Ok(out) => {
            assert!(out.status.success());
            out
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipped: python3 unavailable");
            return;
        }
        Err(e) => panic!("python3: {e}"),
    };
    eprintln!(
        "python3 framework: {}",
        String::from_utf8_lossy(&info.stdout).trim()
    );
    for private in [false, true] {
        let (_t, policy, ws) = nested_layout(private);
        let venv = ws.join(".lucidos/runtime/python/venv");
        assert!(std::process::Command::new("python3")
            .args(["-m", "venv", "--without-pip"])
            .arg(&venv)
            .status()
            .unwrap()
            .success());
        let out = command(venv.join("bin/python"), &policy)
            .unwrap()
            .args(["-c", "import sys; print(sys.prefix)"])
            .current_dir(&ws)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            venv.to_str().unwrap()
        );
    }
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn one_hidden_socket_connects_without_opening_its_folder() {
    use std::os::unix::net::UnixListener;

    require_sandbox();
    let t = Tree::new();
    let socket = t.top.join("private/allowed");
    let sibling = t.top.join("private/sibling");
    let _allowed = UnixListener::bind(&socket).unwrap();
    let _sibling = UnixListener::bind(&sibling).unwrap();
    let mut policy = t.policy();
    policy.connectable_sockets.push(socket.clone());
    let connect = |path: &Path| {
        command("python3", &policy)
            .unwrap()
            .args([
                "-c",
                "import socket,sys; s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1])",
            ])
            .arg(path)
            .output()
            .unwrap()
    };
    let out = connect(&socket);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    #[cfg(target_os = "macos")]
    assert!(!connect(&sibling).status.success());
    for (program, path) in [
        ("cat", t.top.join("private/secret")),
        ("touch", t.top.join("private/new")),
        #[cfg(target_os = "macos")]
        ("ls", t.top.join("private")),
    ] {
        let out = command(program, &policy)
            .unwrap()
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "{program} {} succeeded",
            path.display()
        );
    }
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_write_scope_refuses_outside_changes_including_metadata() {
    require_sandbox();
    let t = Tree::new();
    let policy = t.trigger_policy();
    let existing = t.at("open/existing");
    std::fs::write(&existing, "keep").unwrap();
    let metadata = std::fs::metadata(&existing).unwrap();
    let mut refused = vec![
        format!("echo x > '{}'", t.at("open/new")),
        format!("mv '{existing}' '{}'", t.at("open/renamed")),
        format!("mkdir '{}'", t.at("open/dir")),
        format!("rm '{existing}'"),
    ];
    if lucidos_agent_sandbox::guards_truncation() {
        refused.push(format!(": > '{existing}'"));
    }
    if lucidos_agent_sandbox::guards_metadata() {
        refused.extend([
            format!("chmod 600 '{existing}'"),
            format!("chown \"$(id -u)\" '{existing}'"),
            format!("touch -t 200001010000 '{existing}'"),
            set_xattr(&existing),
        ]);
    }
    for script in &refused {
        assert!(!t.sandboxed_under(&policy, script), "{script} succeeded");
    }
    assert!(!t.top.join("open/new").exists());
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "keep");
    let after = std::fs::metadata(&existing).unwrap();
    assert_eq!(
        (after.permissions(), after.modified().unwrap()),
        (metadata.permissions(), metadata.modified().unwrap())
    );

    let scope = t.at("scope");
    for script in [
        format!("mkdir '{scope}/d' && echo x > '{scope}/d/f' && mv '{scope}/d/f' '{scope}/g'"),
        format!("chmod 600 '{scope}/g' && touch '{scope}/g' && : > '{scope}/g'"),
        "printf '' > /dev/null && printf '' > /dev/stderr && printf '' > /dev/fd/2".to_string(),
        "if [ -d /dev/shm ]; then echo x > /dev/shm/lucidos-scope-$$ && rm /dev/shm/lucidos-scope-$$; fi"
            .to_string(),
        "mkdir rel && echo x > rel/f".to_string(),
    ] {
        let out = command("/bin/sh", &policy)
            .unwrap()
            .arg("-c")
            .arg(&script)
            .current_dir(t.top.join("scope"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{script}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn only_a_write_scope_enters_a_mount_namespace_and_the_report_matches() {
    require_sandbox();
    let t = Tree::new();
    let own = std::fs::read_link("/proc/self/ns/mnt").unwrap();
    let child_ns = |policy: &Policy| {
        let out = command("readlink", policy)
            .unwrap()
            .arg("/proc/self/ns/mnt")
            .output()
            .unwrap();
        assert!(out.status.success());
        PathBuf::from(String::from_utf8_lossy(&out.stdout).trim())
    };
    assert_eq!(child_ns(&t.policy()), own);
    assert_eq!(
        child_ns(&t.trigger_policy()) != own,
        lucidos_agent_sandbox::guards_metadata()
    );
    eprintln!(
        "metadata guarded: {}",
        lucidos_agent_sandbox::guards_metadata()
    );
}

fn set_xattr(path: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("xattr -w com.example.lucidos x '{path}'")
    } else {
        format!(
            "command -v python3 >/dev/null || exit 0; python3 -c 'import os,sys; os.setxattr(sys.argv[1], \"user.lucidos\", b\"x\")' '{path}'"
        )
    }
}

#[cfg(target_os = "linux")]
thread_local! {
    static FORKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(target_os = "linux")]
extern "C" fn count_fork() {
    FORKS.set(FORKS.get() + 1);
}

/// A `fork` copies the memory map, which takes 80 ms in an engine that holds 3 GB.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_confined_start_never_copies_the_process() {
    require_sandbox();
    // SAFETY: the handler only touches a thread-local counter.
    assert_eq!(
        unsafe { libc::pthread_atfork(Some(count_fork), None, None) },
        0
    );
    let t = Tree::new();
    let mut hooked = std::process::Command::new("true");
    // SAFETY: the hook does nothing.
    unsafe { std::os::unix::process::CommandExt::pre_exec(&mut hooked, || Ok(())) };
    hooked.output().unwrap();
    assert_eq!(FORKS.replace(0), 1, "the counter sees a fork");

    let out = command("/bin/sh", &t.policy())
        .unwrap()
        .args(["-c", "cat private/secret; echo ran"])
        .current_dir(&t.top)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ran\n");
    assert_eq!(FORKS.get(), 0);
    assert_eq!(
        std::fs::read_to_string(t.top.join("private/secret")).unwrap(),
        "s3cret",
        "the starting process stays free"
    );
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn two_hundred_workspaces_confine_inactive_and_compile_fast() {
    require_sandbox();
    let scratch = tempfile::tempdir().unwrap();
    let top = std::fs::canonicalize(scratch.path()).unwrap();
    let data = top.join("gateway");
    std::fs::create_dir_all(&data).unwrap();

    let active = top.join("workspaces/active");
    std::fs::create_dir_all(active.join(".lucidos/worktrees")).unwrap();
    std::fs::create_dir_all(active.join(".lucidos/tmp")).unwrap();
    std::fs::write(active.join(".lucidos/grants"), "none").unwrap();

    let inactive_sample = top.join("workspaces/ws-0");
    std::fs::create_dir_all(inactive_sample.join(".lucidos/tmp")).unwrap();
    std::fs::write(inactive_sample.join(".lucidos/grants"), "none").unwrap();

    let mut workspaces = vec![active.clone()];
    workspaces.extend((0..200).map(|i| top.join(format!("workspaces/ws-{i}"))));
    let writable = [
        ".lucidos/worktrees",
        ".lucidos/pi-sessions",
        ".lucidos/copilot-sessions",
        ".lucidos/runtime",
        ".lucidos/tmp",
        ".lucidos/exhaust",
        ".lucidos/staging",
    ];
    let policy = Policy::for_topology_with_active(&[data], &active, &workspaces, &writable);

    let start = std::time::Instant::now();
    let out = command("/usr/bin/true", &policy).unwrap().output().unwrap();
    let elapsed = start.elapsed();
    assert!(out.status.success(), "{out:?}");
    if cfg!(target_os = "macos") {
        // 2s accommodates nice +10 / parallel-test host jitter while staying far
        // below the multi-second ungrouped-profile Seatbelt compile regression.
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "200-workspace Seatbelt compile + spawn took {elapsed:?} (expected < 2s)"
        );
    }

    let run = |script: &str| {
        command("/bin/sh", &policy)
            .unwrap()
            .args(["-c", script])
            .current_dir(&top)
            .output()
            .unwrap()
            .status
            .success()
    };

    // Active writable subpath succeeds.
    assert!(run(&format!(
        "echo ok > '{}'",
        active.join(".lucidos/tmp/ok").display()
    )));
    // Active protected .lucidos file fails.
    assert!(!run(&format!(
        "echo bad > '{}'",
        active.join(".lucidos/grants").display()
    )));
    // Inactive .lucidos/tmp fails (no writable carve-out for inactive workspaces).
    assert!(!run(&format!(
        "echo bad > '{}'",
        inactive_sample.join(".lucidos/tmp/bad").display()
    )));
    // Fenced ancestor cannot be moved.
    assert!(!run(&format!(
        "mv '{}' '{}'",
        top.join("workspaces").display(),
        top.join("workspaces-moved").display()
    )));
}

/// Two workspaces with a git history each, and a policy for an agent of `own`.
struct Spaces {
    _scratch: tempfile::TempDir,
    top: PathBuf,
    policy: Policy,
}

impl Spaces {
    fn new() -> Self {
        let scratch = tempfile::tempdir().unwrap();
        let top = scratch.path().canonicalize().unwrap();
        std::fs::create_dir(top.join("outside")).unwrap();
        let (own, other) = (top.join("spaces/own"), top.join("spaces/other"));
        let built = std::process::Command::new("/bin/sh")
            .args(["-ec", BUILD_WORKSPACES, "sh"])
            .args([&own, &other])
            .output()
            .unwrap();
        assert!(built.status.success(), "{built:?}");
        let policy = Policy::for_topology_with_active(
            &[],
            &own,
            &[own.clone(), other],
            &[".lucidos/worktrees"],
        );
        Spaces {
            _scratch: scratch,
            top,
            policy,
        }
    }

    fn run(&self, script: &str) -> std::process::Output {
        command("/bin/bash", &self.policy)
            .unwrap()
            .args(["-c", script])
            .current_dir(self.top.join("outside"))
            .env("TOP", &self.top)
            .env("OWN", self.top.join("spaces/own"))
            .env("OTHER", self.top.join("spaces/other"))
            .output()
            .unwrap()
    }

    /// Every path of the workspace `name`, with the bytes of each file.
    fn contents(&self, name: &str) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found = Vec::new();
        let mut folders = vec![self.top.join("spaces").join(name)];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path.clone());
                    found.push((path, Vec::new()));
                } else {
                    let bytes = std::fs::read(&path).unwrap();
                    found.push((path, bytes));
                }
            }
        }
        found.sort();
        found
    }
}

const BUILD_WORKSPACES: &str = r#"
for ws in "$1" "$2"; do
    mkdir -p "$ws/data/artifacts" "$ws/data/blobs" "$ws/data/apps/a" "$ws/.lucidos/worktrees"
    for file in artifacts/n.md artifacts/m.md apps/a/i.html blobs/b1; do
        echo "text $file" > "$ws/data/$file"
    done
    printf '.lucidos/\ndata/blobs/\n' > "$ws/.gitignore"
    git -C "$ws" init -q -b main
    git -C "$ws" config user.name t
    git -C "$ws" config user.email t@example.com
    git -C "$ws" config gc.auto 0
    git -C "$ws" add -A
    git -C "$ws" commit -qm one
done
"#;

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn no_way_of_deleting_another_workspace_changes_it() {
    require_sandbox();
    let removals = [
        r#"rm -rf "$OTHER""#,
        r#"rm -rf "$TOP/spaces""#,
        r#"mv "$OTHER" "$TOP/outside/gone""#,
        r#"mv "$TOP/spaces" "$TOP/outside/gone""#,
        r#"find "$OTHER" -delete"#,
        r#"perl -MFile::Path -e 'File::Path::remove_tree($ENV{OTHER})'"#,
        r#"printf 'rm -rf "$OTHER"\n' > x.sh; sh x.sh"#,
        r#"perl -MPOSIX -e 'if (!fork) { POSIX::setsid(); system(q(rm -rf "$OTHER")); exit } wait'"#,
        r#"git -C "$OTHER" rm -rqf .; git -C "$OTHER" clean -xffdq"#,
        r#"echo new > "$OTHER/data/new"; mkdir "$OTHER/data/folder"; ln -s /tmp "$OTHER/link""#,
        r#"find "$OTHER/data" -type f -exec sh -c ': > "$1"' _ {} \;"#,
        r#"find "$OTHER/data" -type f -exec cp /dev/null {} \;"#,
    ];
    let truncation = r#"perl -e 'truncate("$ENV{OTHER}/data/artifacts/n.md", 0)'"#;
    let ways = removals
        .into_iter()
        .chain(lucidos_agent_sandbox::guards_truncation().then_some(truncation));
    let mut spaces = Spaces::new();
    let before = spaces.contents("other");
    for way in ways {
        let out = spaces.run(way);
        assert!(spaces.top.join("spaces/other").is_dir(), "{way}: {out:?}");
        let after = spaces.contents("other");
        assert_eq!(
            after.iter().map(|(path, _)| path).collect::<Vec<_>>(),
            before.iter().map(|(path, _)| path).collect::<Vec<_>>(),
            "{way}: {out:?}"
        );
        assert!(after == before, "{way} changed a file: {out:?}");
    }
    // `rm -rf` of the shared parent also emptied the agent's own workspace.
    spaces = Spaces::new();
    let removed = spaces.run(r#"rm -rf "$OTHER""#);
    let stderr = String::from_utf8_lossy(&removed.stderr);
    assert!(!removed.status.success(), "{removed:?}");
    assert!(stderr.contains("spaces/other"), "{removed:?}");
    let read = spaces.run(r#"cat "$OTHER/data/artifacts/n.md" && git -C "$OTHER" log --oneline"#);
    assert!(read.status.success(), "{read:?}");
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn ordinary_work_in_the_own_workspace_still_succeeds() {
    require_sandbox();
    let spaces = Spaces::new();
    for work in [
        r#"cd "$OWN" && echo new > data/artifacts/new.md && git add -A && git commit -qm two"#,
        r#"cd "$OWN/data/artifacts" && echo x > t && mv t n.md && rm m.md"#,
        r#"mkdir "$OWN/data/folder" && echo x > "$OWN/data/folder/file""#,
        r#"cd "$OWN" && git worktree add -q .lucidos/worktrees/w -b side &&
           cd .lucidos/worktrees/w && echo n > data/artifacts/w.md &&
           git add -A && git commit -qm three"#,
    ] {
        let out = spaces.run(work);
        assert!(out.status.success(), "{work}: {out:?}");
    }
}

#[test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
fn a_workspace_inside_another_one_stays_usable() {
    require_sandbox();
    let mut spaces = Spaces::new();
    let other = spaces.top.join("spaces/other");
    let inner = other.join("data/own");
    std::fs::rename(spaces.top.join("spaces/own"), &inner).unwrap();
    spaces.policy = Policy::for_topology_with_active(
        &[],
        &inner,
        &[inner.clone(), other],
        &[".lucidos/worktrees"],
    );
    let inside = spaces.run(
        r#"cd "$OTHER/data/own" && mkdir data/folder && echo x > data/folder/new &&
           git add -A && git commit -qm two"#,
    );
    assert!(inside.status.success(), "{inside:?}");
    for refused in [
        r#"echo x > "$OTHER/data/new""#,
        r#"echo x > "$OTHER/data/own/.lucidos/new""#,
    ] {
        assert!(!spaces.run(refused).status.success(), "{refused}");
    }
}
