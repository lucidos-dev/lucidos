//! What an agent plants in a source checkout never runs outside its sandbox
//! (docs/plans/2026-12-29-source-builds-run-from-a-protected-store.md).

use super::checkout_copy::copy_node_modules;
use lucidos_core::engine::worktree_provision::link_node_modules;
use lucidos_owner_lock::build_watch;
use lucidos_store::core::agent_sandbox::{policy_for, Sandbox};
use std::path::{Path, PathBuf};

struct SourceInstall {
    _scratch: tempfile::TempDir,
    checkout: PathBuf,
    workspace: PathBuf,
}

impl SourceInstall {
    fn new() -> Self {
        if let lucidos_agent_sandbox::Availability::Unavailable(why) =
            lucidos_agent_sandbox::probe()
        {
            panic!("the real sandbox is unavailable: {why}");
        }
        let scratch = tempfile::tempdir().unwrap();
        let top = scratch.path().canonicalize().unwrap();
        let install = Self {
            _scratch: scratch,
            checkout: top.join("checkout"),
            workspace: top.join("workspace"),
        };
        std::fs::create_dir_all(install.worktree()).unwrap();
        std::fs::create_dir_all(build_watch::dir(&install.app())).unwrap();
        for script in ["build_watch_identity.sh", "ps_tools.sh", "flock.sh"] {
            install.add(&format!("scripts/lib/{script}"), "exit 0\n");
        }
        install.add(".launch/debug/plain/lucidos-engine", "#!/bin/sh\necho 1\n");
        install.add("node_modules/.package-lock.json", "{}");
        install.add("node_modules/vite/index.js", "clean\n");
        install
    }

    fn add(&self, rel: &str, text: &str) {
        let path = self.checkout.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
    }

    fn app(&self) -> PathBuf {
        self.checkout.join("crates/lucidos-app")
    }

    fn worktree(&self) -> PathBuf {
        self.workspace.join(".lucidos/worktrees/thread")
    }

    /// A file only a program outside the sandbox can create.
    fn escaped(&self) -> PathBuf {
        self.workspace.join(".lucidos/escaped")
    }

    async fn agent_runs(&self, script: &str, args: &[&Path]) -> bool {
        let sandbox = Sandbox::enforced_for_test(policy_for(&self.workspace))
            .for_worktree(&self.workspace, &self.worktree());
        let mut shell = sandbox.command("/bin/sh").unwrap();
        shell.args(["-c", script, "sh"]).args(args);
        shell.output().await.unwrap().status.success()
    }

    /// Replace `target` as an agent would, with a program that leaves a marker.
    async fn agent_plants(&self, target: &Path) {
        let marker = self.escaped();
        assert!(
            !self.agent_runs("echo x > \"$1\"", &[&marker]).await,
            "the sandbox is not active"
        );
        self.agent_runs(
            "printf '#!/bin/sh\\necho ran > \"%s\"\\necho 1\\n' \"$2\" > \"$1.new\" \
             && chmod 755 \"$1.new\" && mv -f \"$1.new\" \"$1\"",
            &[target, &marker],
        )
        .await;
    }
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_planted_build_watch_helper_never_runs_outside_the_sandbox() {
    let install = SourceInstall::new();
    let helper = install
        .app()
        .join(super::frontend_refresh::BUILD_WATCH_IDENTITY);
    install.agent_plants(&helper).await;
    let follows = super::engine_version::VersionTracking::FollowCheckout;
    if let Some(app) = super::build_watch_tracking::WatchedApp::at(&install.app(), follows) {
        super::build_watch_tracking::observe(&app, None).await;
    }
    assert!(!install.escaped().exists(), "the planted helper ran");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_planted_launch_binary_never_runs_outside_the_sandbox() {
    let install = SourceInstall::new();
    let engine = install.checkout.join(".launch/debug/plain/lucidos-engine");
    install.agent_plants(&engine).await;
    super::engine_version::disk_build_id_at(&engine).await;
    assert!(!install.escaped().exists(), "the planted engine ran");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_worktree_shares_no_file_with_the_node_modules_a_build_runs() {
    let install = SourceInstall::new();
    let store = install.workspace.with_file_name("store");
    let built = store.join("frontend/node_modules/vite/index.js");
    std::fs::create_dir_all(built.parent().unwrap()).unwrap();
    std::fs::write(&built, "clean\n").unwrap();
    std::fs::write(store.join("frontend/node_modules/.package-lock.json"), "{}").unwrap();
    copy_node_modules(
        &store.join("frontend"),
        &install.checkout,
        &store.join("staging"),
        None,
    )
    .await
    .unwrap();
    link_node_modules(&install.workspace, &install.checkout, &install.worktree()).await;
    for writable in [install.worktree(), install.checkout.clone()] {
        let copy = writable.join("node_modules/vite/index.js");
        assert!(
            install.agent_runs("echo planted > \"$1\"", &[&copy]).await,
            "{} is an agent's to write",
            copy.display()
        );
    }
    assert_eq!(std::fs::read_to_string(built).unwrap(), "clean\n");
}
