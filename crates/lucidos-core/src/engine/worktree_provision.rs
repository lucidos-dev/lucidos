use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use lucidos_store::core::agent_sandbox::Sandbox;
use lucidos_store::core::pinned_path::PinnedPath;
use lucidos_store::core::subprocess_secrets::withheld_env;
use lucidos_store::core::worktree_pin::pin_worktree_entry;
use lucidos_store::runtime::process_group::{isolate_in_process_group, wait_with_group_output};

/// Not one of the `.lucidos/` folders an agent can write.
const STAGING_SUBPATH: &str = ".lucidos/node-modules-staging";
const STAGING_ABANDONED_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

pub const NPM_WORKSPACE_MEMBERS: &[&str] = &["crates/lucidos-app", "packages/lucidos-sdk"];

/// INVARIANT: True if the dir looks like a real npm install — i.e. `npm install` /
/// `npm ci` ran here and wrote `.package-lock.json`. Plain directory
/// existence isn't enough: Vite creates `node_modules/.vite/` and
/// `.vite-temp/` cache dirs at runtime, which previously caused the CC
/// worktree setup to be skipped even though no packages were installed.
///
/// This marker only exists at the npm INSTALL ROOT (the repo root here). npm
/// never writes `.package-lock.json` into a workspace MEMBER's nested
/// `node_modules`. Member trees are gated on a non-dot entry instead, by
/// `member_node_modules_installed`, not on this marker.
pub async fn has_install_marker(node_modules_dir: &Path) -> bool {
    tokio::fs::metadata(node_modules_dir.join(".package-lock.json"))
        .await
        .is_ok()
}

/// INVARIANT: `(src, dst)` `node_modules` pairs for every workspace MEMBER that needs
/// linking into the worktree: the nested deps the root-only hardlink misses.
/// A member qualifies when it holds its own nested install in `repo_root` AND
/// the worktree copy is not already installed. The dst check makes
/// provisioning independent of the ROOT install marker: a worktree created by
/// the old root-only provisioning (root marker present, member tree absent)
/// still gets its member tree on the next spawn/resume. Members that fully
/// hoist are skipped.
///
/// Judge both sides with `member_node_modules_installed`, never with plain
/// directory existence. A member that hoists fully still grows a
/// `node_modules` holding only Vite's cache, which existence alone reads as a
/// nested install.
pub async fn member_node_modules_links(
    repo_root: &Path,
    wt_path: &Path,
) -> Vec<(PathBuf, PathBuf)> {
    let mut links = Vec::new();
    for member in NPM_WORKSPACE_MEMBERS {
        let src = repo_root.join(member).join("node_modules");
        let dst = wt_path.join(member).join("node_modules");
        if member_node_modules_installed(&src).await && !member_node_modules_installed(&dst).await {
            links.push((src, dst));
        }
    }
    links
}

pub async fn member_node_modules_installed(node_modules_dir: &Path) -> bool {
    let Ok(mut entries) = tokio::fs::read_dir(node_modules_dir).await else {
        return false;
    };
    while let Some(entry) = entries.next_entry().await.transpose() {
        if entry.is_ok_and(|entry| !entry.file_name().to_string_lossy().starts_with('.')) {
            return true;
        }
    }
    false
}

/// Put a copy of `src` at `rel` in the worktree, in place of what stands there.
async fn link_node_modules_tree(workspace: &Path, src: &Path, wt_path: &Path, rel: &Path) {
    log_legacy!("[AgentSession] Linking {} to worktree...", rel.display());
    let (workspace, src, wt) = (workspace.to_owned(), src.to_owned(), wt_path.to_owned());
    let to = rel.to_owned();
    let placed =
        tokio::task::spawn_blocking(move || place_node_modules(&workspace, &src, &wt, &to))
            .await
            .unwrap_or_else(|e| Err(io::Error::other(e)));
    match placed {
        Ok(how) => log_legacy!("[AgentSession] {} {} to worktree", rel.display(), how),
        Err(e) => log_legacy!("[AgentSession] Failed to link {}: {}", rel.display(), e),
    }
}

/// INVARIANT: `cp` follows a link that stands at its destination, and an agent
/// can plant one at any moment. So `cp` fills a folder no agent can write, and
/// a rename moves the result.
fn place_node_modules(
    workspace: &Path,
    src: &Path,
    wt_path: &Path,
    rel: &Path,
) -> io::Result<&'static str> {
    let dst = pin_worktree_entry(workspace, wt_path, rel)?;
    place_tree(&workspace.join(STAGING_SUBPATH), src, &dst, HARDLINKS)
}

/// The flags of one `cp` run, and the word for it in the log.
pub type CopyWay = (&'static str, &'static str);

const HARDLINKS: &[CopyWay] = &[("-al", "hardlinked"), ("-a", "copied")];

/// Put a copy of the folder `src` at `dst`, in place of what stands there, by
/// the first of `ways` that works.
pub fn place_tree(
    staging: &Path,
    src: &Path,
    dst: &PinnedPath,
    ways: &[CopyWay],
) -> io::Result<&'static str> {
    let staging = new_staging_folder(staging)?;
    let (staged, how) = stage_tree(src, staging.path(), ways)?;
    match dst.remove_all() {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => dst.place_folder(&staged)?,
    }
    Ok(how)
}

/// Each try gets its own name, because `cp` nests its result in a folder that
/// exists.
fn stage_tree(
    src: &Path,
    staging: &Path,
    ways: &[CopyWay],
) -> io::Result<(PinnedPath, &'static str)> {
    let mut failure = String::new();
    for &(flags, how) in ways {
        let staged = staging.join(how);
        let out = lucidos_home::programs::system("cp")?
            .args(flags.split(' '))
            .args([src, &staged])
            .output()?;
        if out.status.success() {
            return Ok((PinnedPath::resolve(staged)?, how));
        }
        failure = String::from_utf8_lossy(&out.stderr).trim().to_string();
    }
    Err(io::Error::other(failure))
}

/// An engine that dies while it stages leaves a folder, so each call removes
/// the old ones.
pub fn new_staging_folder(root: &Path) -> io::Result<tempfile::TempDir> {
    std::fs::create_dir_all(root)?;
    for entry in std::fs::read_dir(root)?.flatten() {
        let abandoned = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > STAGING_ABANDONED_AFTER));
        if abandoned {
            if let Err(e) = std::fs::remove_dir_all(entry.path()) {
                log_legacy!(
                    "[AgentSession] Failed to remove {}: {}",
                    entry.path().display(),
                    e
                );
            }
        }
    }
    tempfile::tempdir_in(root)
}

const CODEGEN_TIMEOUT: Duration = Duration::from_secs(120);
const NPM_CI_TIMEOUT: Duration = Duration::from_secs(600);

/// The sandbox for the programs that set up a worktree, or `None` where the
/// machine or the database refuses one. Their files are the agent's to write.
pub async fn setup_sandbox(pool: &sqlx::PgPool, workspace: &Path) -> Option<Sandbox> {
    match Sandbox::resolve(pool, workspace).await {
        Ok(sandbox) => Some(sandbox),
        Err(e) => {
            log_legacy!("[AgentSession] Skipping worktree setup programs: {}", e);
            None
        }
    }
}

/// Run one setup program. A program that outlives `timeout` is killed with
/// everything it started.
pub async fn run_setup(
    sandbox: &Sandbox,
    program: &'static str,
    args: &[&OsStr],
    wt_path: &Path,
    stdin: Stdio,
    timeout: Duration,
) -> Result<Output, String> {
    let sandbox = sandbox.clone();
    let mut cmd = tokio::task::spawn_blocking(move || sandbox.command(program))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    cmd.args(args)
        .current_dir(wt_path)
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for name in withheld_env() {
        cmd.env_remove(name);
    }
    isolate_in_process_group(&mut cmd);
    let child = cmd.spawn().map_err(|e| e.to_string())?;
    match tokio::time::timeout(timeout, wait_with_group_output(child, None)).await {
        Ok(output) => output.map_err(|e| e.to_string()),
        Err(_) => Err(format!("timed out after {}s", timeout.as_secs())),
    }
}

pub async fn provision_generated_files(wt_path: &Path, sandbox: Option<&Sandbox>) {
    let Some(sandbox) = sandbox else { return };
    let script = wt_path.join("scripts/codegen.sh");
    if !tokio::fs::metadata(&script)
        .await
        .is_ok_and(|metadata| metadata.is_file())
    {
        return;
    }
    let args = [script.as_os_str(), OsStr::new("--cached-only")];
    match run_setup(
        sandbox,
        "bash",
        &args,
        wt_path,
        Stdio::null(),
        CODEGEN_TIMEOUT,
    )
    .await
    {
        Ok(o) if o.status.success() => log_legacy!(
            "[AgentSession] generated files provisioned: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Ok(o) => log_legacy!(
            "[AgentSession] codegen --cached-only failed in worktree: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => log_legacy!("[AgentSession] Failed to run codegen in worktree: {}", e),
    }
}

pub async fn provision_node_modules(
    workspace: &Path,
    repo_root: &Path,
    wt_path: &Path,
    sandbox: Option<&Sandbox>,
) {
    let installed = has_install_marker(&wt_path.join("node_modules")).await
        || has_install_marker(&repo_root.join("node_modules")).await;
    if let Some(sandbox) = sandbox.filter(|_| !installed) {
        // INVARIANT: At the workspace root, so every member installs. `npm ci` wipes
        // node_modules itself, so a stale Vite cache here does no harm.
        log_legacy!("[AgentSession] No node_modules in main repo to copy, running npm ci...");
        let args = ["ci", "--prefer-offline"].map(OsStr::new);
        match run_setup(
            sandbox,
            "npm",
            &args,
            wt_path,
            Stdio::null(),
            NPM_CI_TIMEOUT,
        )
        .await
        {
            Ok(o) if o.status.success() => {
                log_legacy!("[AgentSession] node_modules installed in worktree");
            }
            Ok(o) => log_legacy!(
                "[AgentSession] npm ci failed in worktree: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ),
            Err(e) => log_legacy!("[AgentSession] Failed to run npm ci in worktree: {}", e),
        }
    }
    link_node_modules(workspace, repo_root, wt_path).await;
}

/// INVARIANT: Hardlink the main checkout's installed `node_modules` into a worktree.
/// Links nothing the main checkout lacks or the worktree already has.
///
/// The repo is an npm workspace, so dependencies hoist to the repo root. The
/// root tree goes first: its member symlinks are relative, and Node resolution
/// walks up to `<wt>/node_modules`. Pointing the root link at a member once
/// sent every worktree to a cold `npm ci` that saturated the disk
/// (docs/plans/2026-06-27-mobile-webkit-shard-contention.md). A member tree
/// holds only what npm could not hoist. It links independently of the root
/// marker, so an older root-only worktree still gets it.
///
/// Never a symlink to the tree itself: an `npm install` in the worktree would
/// follow it and corrupt the main checkout's real `node_modules`.
pub async fn link_node_modules(workspace: &Path, repo_root: &Path, wt_path: &Path) {
    let wt_node_modules = wt_path.join("node_modules");
    let src_node_modules = repo_root.join("node_modules");
    if !has_install_marker(&wt_node_modules).await && has_install_marker(&src_node_modules).await {
        let rel = Path::new("node_modules");
        link_node_modules_tree(workspace, &src_node_modules, wt_path, rel).await;
    }
    for (member_src, member_dst) in member_node_modules_links(repo_root, wt_path).await {
        let rel = member_dst.strip_prefix(wt_path).unwrap_or(&member_dst);
        link_node_modules_tree(workspace, &member_src, wt_path, rel).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_codegen_and_dependency_markers_are_probed_off_worker() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let repo = tempfile::tempdir().unwrap();
            let worktree = tempfile::tempdir().unwrap();
            let sandbox = Sandbox::unsandboxed();
            let (release, hold) = tokio::sync::oneshot::channel::<()>();
            let blocker = tokio::task::spawn_blocking(move || hold.blocking_recv());
            let mut codegen =
                std::pin::pin!(provision_generated_files(worktree.path(), Some(&sandbox)));
            let mut link =
                std::pin::pin!(link_node_modules(repo.path(), repo.path(), worktree.path()));
            let codegen_queued = futures::poll!(&mut codegen).is_pending();
            let link_queued = futures::poll!(&mut link).is_pending();
            release.send(()).unwrap();
            blocker.await.unwrap().unwrap();
            assert!(codegen_queued && link_queued);
            codegen.await;
            link.await;
            assert!(!worktree.path().join("node_modules").exists());
        });
    }

    const MEMBER: &str = "crates/lucidos-app/node_modules";

    /// A main checkout with a root and a member install, and a worktree. A
    /// planted link leads to `outside`.
    struct Trees {
        _tmp: tempfile::TempDir,
        workspace: PathBuf,
        repo: PathBuf,
        wt: PathBuf,
        outside: PathBuf,
    }

    fn trees() -> Trees {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap();
        let workspace = top.join("ws");
        let wt = workspace
            .join(crate::paths::WORKTREES_SUBPATH)
            .join("thread-1");
        let (repo, outside) = (top.join("repo"), top.join("outside"));
        for file in [
            repo.join("node_modules/.package-lock.json"),
            repo.join("node_modules/dep/index.js"),
            repo.join(MEMBER).join("nested/index.js"),
            wt.join("crates/lucidos-app/package.json"),
            outside.join("node_modules/.vite/keep"),
            outside.join("lucidos-app/node_modules/.vite/keep"),
        ] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "original").unwrap();
        }
        Trees {
            _tmp: tmp,
            workspace,
            repo,
            wt,
            outside,
        }
    }

    impl Trees {
        async fn link(&self) {
            link_node_modules(&self.workspace, &self.repo, &self.wt).await;
        }

        fn swap(&self, rel: &str, target: &Path) {
            let link = self.wt.join(rel);
            if link.exists() {
                std::fs::rename(&link, self.workspace.join("aside")).unwrap();
            }
            std::os::unix::fs::symlink(target, link).unwrap();
        }

        fn assert_outside_untouched(&self) {
            for (folder, names) in [
                ("", 2),
                ("node_modules", 1),
                ("lucidos-app/node_modules", 1),
            ] {
                let folder = self.outside.join(folder);
                assert_eq!(std::fs::read_dir(&folder).unwrap().count(), names);
            }
            for kept in ["node_modules", "lucidos-app/node_modules"] {
                assert!(self.outside.join(kept).join(".vite/keep").is_file());
            }
        }

        fn assert_nothing_staged(&self) {
            let staged = std::fs::read_dir(self.workspace.join(STAGING_SUBPATH)).unwrap();
            assert_eq!(staged.count(), 0, "a staged tree was left behind");
        }
    }

    #[tokio::test]
    async fn node_modules_replace_a_stale_tree_and_share_its_files() {
        use std::os::unix::fs::MetadataExt;
        let t = trees();
        std::fs::create_dir_all(t.wt.join("node_modules/.vite")).unwrap();
        t.link().await;
        assert!(!t.wt.join("node_modules/.vite").exists());
        for file in [
            "node_modules/dep/index.js".into(),
            format!("{MEMBER}/nested/index.js"),
        ] {
            let inode = |root: &Path| std::fs::metadata(root.join(&file)).unwrap().ino();
            assert_eq!(inode(&t.wt), inode(&t.repo), "{file} is a copy");
        }
        t.assert_nothing_staged();
    }

    #[tokio::test]
    async fn a_link_planted_at_node_modules_is_replaced_and_never_followed() {
        let t = trees();
        t.swap("node_modules", &t.outside.join("node_modules"));
        t.swap(MEMBER, &t.outside.join("node_modules"));
        t.link().await;
        t.assert_outside_untouched();
        for tree in ["node_modules", MEMBER] {
            let placed = std::fs::symlink_metadata(t.wt.join(tree)).unwrap();
            assert!(placed.is_dir(), "{tree}");
        }
    }

    #[tokio::test]
    async fn a_link_planted_while_node_modules_are_replaced_is_refused() {
        let t = trees();
        let (link, target) = (t.wt.join("node_modules"), t.outside.join("node_modules"));
        let at = link.clone();
        // Use 0 removes the old tree, and use 1 places the new one.
        lucidos_store::core::pinned_path::swap_hook::before_use(&at, 1, move || {
            std::os::unix::fs::symlink(target, link).unwrap();
        });
        t.link().await;
        t.assert_outside_untouched();
        assert!(std::fs::symlink_metadata(at).unwrap().is_symlink());
        t.assert_nothing_staged();
    }

    #[test]
    fn an_abandoned_staging_folder_is_removed_and_a_fresh_one_kept() {
        let root = tempfile::tempdir().unwrap();
        let fresh = new_staging_folder(root.path()).unwrap();
        let old = root.path().join("old");
        std::fs::create_dir_all(old.join("dep")).unwrap();
        let long_ago = std::time::SystemTime::now() - 2 * STAGING_ABANDONED_AFTER;
        std::fs::File::open(&old)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        new_staging_folder(root.path()).unwrap();
        assert!(!old.exists());
        assert!(fresh.path().is_dir());
    }

    #[tokio::test]
    async fn a_linked_folder_above_node_modules_is_refused() {
        let t = trees();
        t.swap("crates", &t.outside);
        t.link().await;
        t.assert_outside_untouched();
        assert!(has_install_marker(&t.wt.join("node_modules")).await);

        let t = trees();
        std::fs::rename(&t.wt, t.workspace.join("aside")).unwrap();
        std::os::unix::fs::symlink(&t.outside, &t.wt).unwrap();
        t.link().await;
        t.assert_outside_untouched();
    }

    fn write_codegen(worktree: &Path, body: &str) {
        std::fs::create_dir_all(worktree.join("scripts")).unwrap();
        std::fs::write(worktree.join("scripts/codegen.sh"), body).unwrap();
    }

    #[tokio::test]
    async fn no_setup_program_runs_without_a_sandbox() {
        let (repo, wt) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write_codegen(wt.path(), "touch ran\n");
        let manifest = r#"{"name":"x","scripts":{"preinstall":"touch ran"}}"#;
        std::fs::write(wt.path().join("package.json"), manifest).unwrap();
        provision_node_modules(repo.path(), repo.path(), wt.path(), None).await;
        provision_generated_files(wt.path(), None).await;
        assert!(!wt.path().join("ran").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_setup_program_that_hangs_is_killed_with_what_it_started() {
        let wt = tempfile::tempdir().unwrap();
        let script = "sleep 300 & echo $! > started; wait";
        let args = ["-c", script].map(OsStr::new);
        let limit = Duration::from_secs(1);
        let hung = run_setup(
            &Sandbox::unsandboxed(),
            "sh",
            &args,
            wt.path(),
            Stdio::null(),
            limit,
        )
        .await;
        assert!(hung.unwrap_err().contains("timed out"));
        let pid = std::fs::read_to_string(wt.path().join("started")).unwrap();
        let pid: i32 = pid.trim().parse().unwrap();
        // SAFETY: signal 0 only asks whether the process this test started lives.
        let alive = || unsafe { libc::kill(pid, 0) } == 0;
        for _ in 0..100 {
            if !alive() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the background program outlived its script");
    }

    const ENV_CHILD: &str = "LUCIDOS_TEST_PROVISION_WORKTREE";

    #[tokio::test]
    async fn a_setup_program_sees_no_inherited_secret() {
        if let Some(worktree) = std::env::var_os(ENV_CHILD) {
            let sandbox = Sandbox::unsandboxed();
            provision_generated_files(Path::new(&worktree), Some(&sandbox)).await;
            return;
        }
        let wt = tempfile::tempdir().unwrap();
        write_codegen(wt.path(), "env > seen\n");
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("engine::worktree_provision::tests::a_setup_program_sees_no_inherited_secret")
            .env(ENV_CHILD, wt.path())
            .env("OPENAI_API_KEY", "inherited-provider-key")
            .env("GITHUB_TOKEN", "inherited-host-token")
            .env("DATABASE_URL", "postgres://engine:secret@h/d")
            .env("HTTPS_PROXY", "http://proxy.example.com")
            .output()
            .unwrap();
        let printed = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success(), "{printed}");
        let seen = std::fs::read_to_string(wt.path().join("seen")).unwrap();
        for secret in [
            "inherited-provider-key",
            "inherited-host-token",
            "engine:secret",
        ] {
            assert!(!seen.contains(secret), "{seen}");
        }
        assert!(seen.contains("proxy.example.com"), "{seen}");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
    async fn confined_setup_programs_cannot_write_a_protected_file() {
        use lucidos_store::core::git::test_support::{enforced_for, PlantedRepo};
        let planted = PlantedRepo::new().await;
        let sandbox = enforced_for(&planted.workspace);
        let wt = planted.repo.as_path();
        let elsewhere = planted.workspace.as_path();

        let body = format!(
            "{}\necho made > generated.out\n",
            planted.command("codegen")
        );
        write_codegen(wt, &body);
        provision_generated_files(wt, Some(&sandbox)).await;
        planted.assert_ran_confined("codegen");
        assert!(wt.join("generated.out").is_file());

        let manifest = serde_json::json!({
            "name": "planted",
            "version": "1.0.0",
            "scripts": { "preinstall": planted.command("npm") },
        });
        std::fs::write(wt.join("package.json"), manifest.to_string()).unwrap();
        let lock = r#"{"name":"planted","version":"1.0.0","lockfileVersion":3,"packages":{"":{"name":"planted","version":"1.0.0"}}}"#;
        std::fs::write(wt.join("package-lock.json"), lock).unwrap();
        planted.reset();
        provision_node_modules(elsewhere, elsewhere, wt, Some(&sandbox)).await;
        planted.assert_ran_confined("npm");
    }
}
