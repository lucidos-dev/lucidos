use super::*;
use lucidos_store::core::git::test_support::enforced_for;
use lucidos_store::paths::WORKTREES_SUBPATH;

#[test]
fn the_wrapper_names_the_server_and_quotes_the_program() {
    let script = wrapper_script(
        Path::new("/opt/it's here/sccache"),
        5123,
        Path::new("/home/u/it's/.s"),
    );
    assert!(script.contains("/dev/tcp/127.0.0.1/5123"), "{script}");
    assert!(script.contains("SCCACHE_SERVER_PORT=5123 exec '/opt/it'\\''s here/sccache' \"$@\""));
    assert!(script.contains("scratch='/home/u/it'\\''s/.s'"), "{script}");
    assert!(script.ends_with("fi\nexec \"$@\"\n"), "{script}");
}

#[test]
fn without_a_server_the_wrapper_runs_the_compiler_itself() {
    let tmp = tempfile::tempdir().unwrap();
    let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let wrapper = tmp.path().join(WRAPPER);
    let script = wrapper_script(Path::new("/nonexistent/sccache"), port, Path::new("/s"));
    replace(&wrapper, script.as_bytes(), 0o755).unwrap();
    let out = std::process::Command::new("bash")
        .arg(&wrapper)
        .args(["printf", "%s|", "a b", "c"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "a b|c|", "{out:?}");
}

/// A server answers here, so only the wrapper's own rules keep a build local.
#[test]
fn the_wrapper_shares_rust_builds_outside_private_scratch_only() {
    let tmp = tempfile::tempdir().unwrap();
    let top = tmp.path().canonicalize().unwrap();
    let (scratch, tree) = (top.join("s"), top.join("tree"));
    for dir in [scratch.join("t1"), tree.clone()] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let program = |name: &str, says: &str| {
        let path = top.join(name);
        let script = format!("#!/usr/bin/env bash\necho {says}\n");
        replace(&path, script.as_bytes(), 0o755).unwrap();
        path
    };
    let server = program("server", "shared");
    let [rustc, clippy, cc] = ["rustc", "clippy-driver", "cc"].map(|name| program(name, "alone"));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let wrapper = top.join(WRAPPER);
    let script = wrapper_script(&server, port, &scratch);
    replace(&wrapper, script.as_bytes(), 0o755).unwrap();
    let inside = scratch.join("t1/out").display().to_string();
    let run = |compiler: &Path, args: &[&str], cwd: &Path| {
        let out = std::process::Command::new("bash")
            .arg(&wrapper)
            .arg(compiler)
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    for compiler in [&rustc, &clippy] {
        assert_eq!(run(compiler, &["lib.rs"], &tree), "shared");
    }
    assert_eq!(run(&cc, &["a.c"], &tree), "alone");
    assert_eq!(run(&rustc, &["lib.rs"], &scratch.join("t1")), "alone");
    for args in [
        ["--out-dir", &inside],
        ["-L", &format!("dependency={inside}")],
    ] {
        assert_eq!(run(&rustc, &args, &tree), "alone", "{args:?}");
    }
}

#[test]
fn a_record_that_cannot_be_parsed_counts_as_none() {
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(read_record(tmp.path()).unwrap(), None);
    std::fs::write(tmp.path().join(RECORD), "{").unwrap();
    assert_eq!(read_record(tmp.path()).unwrap(), None);
}

struct Fixture {
    _tmp: tempfile::TempDir,
    server: Server,
    workspaces: [PathBuf; 2],
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap();
        let workspaces = ["one", "two"].map(|name| top.join(name));
        for ws in &workspaces {
            std::fs::create_dir_all(ws.join("data")).unwrap();
            for tree in ["a", "b"] {
                let tree = ws.join(WORKTREES_SUBPATH).join(tree);
                std::fs::create_dir_all(&tree).unwrap();
                std::fs::write(tree.join("lib.rs"), "pub fn f() {}\n").unwrap();
            }
        }
        let path = std::env::var_os("PATH");
        let server = Server {
            dir: top.join("compile-server"),
            cache: top.join("cache"),
            program: find_on_path(OsStr::new("sccache"), path.as_deref())
                .expect("this test needs sccache"),
            env: Vec::new(),
        };
        std::fs::create_dir_all(&server.dir).unwrap();
        Self {
            _tmp: tmp,
            server,
            workspaces,
        }
    }

    fn tree(&self, ws: usize, name: &str) -> PathBuf {
        self.workspaces[ws].join(WORKTREES_SUBPATH).join(name)
    }

    async fn ensure(&self, workspaces: &[PathBuf]) -> Record {
        let scope = CompileServerScope {
            workspaces: workspaces.iter().cloned().collect(),
            ..Default::default()
        };
        let sandbox = enforced_for(&self.workspaces[0]);
        self.server
            .ensure(&sandbox, move |_| Ok(scope))
            .await
            .unwrap();
        read_record(&self.server.dir).unwrap().unwrap()
    }

    /// A compile by the agent of `tree`, with its output in `out`.
    async fn compile(&self, ws: usize, tree: &str, out: &Path) -> std::process::Output {
        self.compile_in(&self.thread(ws, tree), ws, tree, out).await
    }

    /// The sandbox of a new thread in `tree`, with its own private scratch.
    fn thread(&self, ws: usize, tree: &str) -> Sandbox {
        enforced_for(&self.workspaces[ws])
            .with_new_scratch_for_test()
            .for_worktree(&self.workspaces[ws], &self.tree(ws, tree))
    }

    async fn compile_in(
        &self,
        thread: &Sandbox,
        ws: usize,
        tree: &str,
        out: &Path,
    ) -> std::process::Output {
        let tree = self.tree(ws, tree);
        thread
            .command(self.server.dir.join(WRAPPER))
            .unwrap()
            .args(["rustc", "--crate-name", "probe", "--crate-type", "rlib"])
            .args(["--emit=dep-info,metadata,link", "--out-dir"])
            .arg(out)
            .arg("lib.rs")
            .env_remove("SCCACHE_SERVER_PORT")
            .current_dir(&tree)
            .output()
            .await
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(Some(record)) = read_record(&self.server.dir) {
            super::super::spawn_env::kill_child_process_group_now(record.pid);
        }
    }
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn confined_builds_of_every_worktree_go_through_one_server() {
    let fx = Fixture::new();
    let record = fx.ensure(&fx.workspaces).await;
    for (ws, tree) in [(0, "a"), (0, "b"), (1, "a")] {
        let out = fx.tree(ws, tree);
        let built = fx.compile(ws, tree, &out).await;
        assert!(built.status.success(), "{ws}/{tree}: {built:?}");
        assert!(out.join("libprobe.rlib").is_file(), "{ws}/{tree}");
    }
    assert!(
        std::fs::read_dir(&fx.server.cache).unwrap().count() > 0,
        "nothing went through the server"
    );
    let data = fx.workspaces[0].join("data");
    let refused = fx.compile(0, "a", &data).await;
    assert!(!refused.status.success(), "the server wrote the workspace");
    assert!(!data.join("libprobe.rlib").exists());
    assert_eq!(
        fx.ensure(&fx.workspaces).await,
        record,
        "a fitting server stays"
    );
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn confined_builds_work_without_the_server_and_start_none() {
    let fx = Fixture::new();
    let record = fx.ensure(&fx.workspaces).await;
    fx.server
        .stop(&enforced_for(&fx.workspaces[0]), record.port)
        .await
        .unwrap();
    let out = fx.tree(0, "b");
    let built = fx.compile(0, "b", &out).await;
    assert!(built.status.success(), "{built:?}");
    assert!(out.join("libprobe.rlib").is_file());
    assert!(port_refused(record.port), "an agent started a server");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn confined_server_that_misses_a_workspace_is_replaced() {
    let fx = Fixture::new();
    let first = fx.ensure(&fx.workspaces[..1]).await;
    let second = fx.ensure(&fx.workspaces).await;
    assert_ne!(first.pid, second.pid);
    assert!(port_refused(first.port), "the old server still runs");
    let out = fx.tree(1, "a");
    let built = fx.compile(1, "a", &out).await;
    assert!(built.status.success(), "{built:?}");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn confined_server_outlives_a_thread_and_never_sees_its_scratch() {
    let fx = Fixture::new();
    let record = fx.ensure(&fx.workspaces).await;
    let first = fx.thread(0, "a");
    let scratch = first.thread_scratch().unwrap().to_path_buf();
    std::fs::write(scratch.join("secret"), "private").unwrap();
    let server = enforced_for(&fx.workspaces[0])
        .for_compile_server(&record.scope)
        .unwrap();
    for script in [r#"cat "$1/secret""#, r#"echo x > "$1/planted""#] {
        let tried = server
            .command("/bin/sh")
            .unwrap()
            .args(["-c", script, "sh"])
            .arg(&scratch)
            .output()
            .await
            .unwrap();
        assert!(!tried.status.success(), "{script}: {tried:?}");
        assert!(tried.stdout.is_empty(), "{script}: {tried:?}");
    }
    assert!(!scratch.join("planted").exists());
    let built = fx.compile_in(&first, 0, "a", &scratch).await;
    assert!(built.status.success(), "{built:?}");
    assert!(scratch.join("libprobe.rlib").is_file());
    drop(first);
    assert!(!scratch.exists(), "the first thread is gone");
    let out = fx.tree(0, "b");
    let built = fx.compile(0, "b", &out).await;
    assert!(built.status.success(), "{built:?}");
    assert!(out.join("libprobe.rlib").is_file());
    assert_eq!(fx.ensure(&fx.workspaces).await, record);
}
