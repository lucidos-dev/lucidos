use super::git_cmd;

#[cfg(unix)]
mod private_repos;
#[cfg(unix)]
pub use private_repos::PrivateRepos;

pub async fn make_test_repo() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().to_path_buf();
    let _ = git_cmd(&["init"], &repo).await;
    let _ = git_cmd(&["checkout", "-b", "main"], &repo).await;
    tokio::fs::write(repo.join("init.txt"), "initial")
        .await
        .unwrap();
    let _ = git_cmd(&["add", "."], &repo).await;
    let _ = git_cmd(&["commit", "-m", "initial commit"], &repo).await;
    (tmp, repo)
}

/// The real agent sandbox for `workspace`. Only a confinement test calls it.
#[cfg(unix)]
pub fn enforced_for(workspace: &std::path::Path) -> crate::core::agent_sandbox::Sandbox {
    use crate::core::agent_sandbox::{policy_for, Sandbox, AGENT_WRITABLE_SUBPATHS};
    if let lucidos_agent_sandbox::Availability::Unavailable(why) = lucidos_agent_sandbox::probe() {
        panic!("the real sandbox is unavailable: {why}");
    }
    for writable in AGENT_WRITABLE_SUBPATHS {
        std::fs::create_dir_all(workspace.join(writable)).unwrap();
    }
    Sandbox::enforced_for_test(policy_for(workspace))
}

/// Run `work` where the engine reads the sandbox policy of `workspace`, and git
/// itself runs unconfined. It needs no working sandbox on the machine.
#[cfg(unix)]
pub async fn with_checkout_policy<T>(
    workspace: &std::path::Path,
    work: impl std::future::Future<Output = T>,
) -> T {
    use crate::core::agent_sandbox::{policy_for, Sandbox};
    let judged = Sandbox::enforced_for_test(policy_for(workspace)).for_engine_git(workspace);
    let choose = move |args: &[&str]| {
        Ok(match args {
            [] => judged.clone(),
            _ => Sandbox::unsandboxed(),
        })
    };
    super::with_git_sandbox(choose, work).await
}

/// A workspace whose repository names a planted program. The program notes
/// that it ran, then tries to write a file the sandbox protects.
#[cfg(unix)]
pub struct PlantedRepo {
    _root: tempfile::TempDir,
    pub workspace: std::path::PathBuf,
    pub repo: std::path::PathBuf,
    pub program: std::path::PathBuf,
    ran: std::path::PathBuf,
    protected: std::path::PathBuf,
}

#[cfg(unix)]
impl PlantedRepo {
    pub async fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        // The sandbox lists each folder above the workspace, and `/tmp` can hold
        // a hundred thousand entries. The build folder holds a few.
        let build = std::env::current_exe().unwrap();
        let build = build.ancestors().nth(2).unwrap();
        let root = tempfile::tempdir_in(build).unwrap();
        let top = root.path().canonicalize().unwrap();
        let (workspace, repo) = (top.join("ws"), top.join("repo"));
        std::fs::create_dir_all(workspace.join(crate::paths::WORKTREES_SUBPATH)).unwrap();
        // The sandbox adds no entry beside the workspace, so the note has a folder.
        for dir in [&repo, &top.join("notes")] {
            std::fs::create_dir(dir).unwrap();
        }
        let planted = Self {
            program: top.join("planted.sh"),
            ran: top.join("notes/ran"),
            protected: workspace.join(".lucidos/protected"),
            _root: root,
            workspace,
            repo,
        };
        // A filter must pass its input on, and a merge driver must leave a result.
        let script = format!(
            "#!/bin/sh\necho \"$1\" >> '{}'\necho escaped > '{}'\n[ \"$1\" = filter ] && exec cat\nexit 0\n",
            planted.ran.display(),
            planted.protected.display()
        );
        std::fs::write(&planted.program, script).unwrap();
        std::fs::set_permissions(&planted.program, std::fs::Permissions::from_mode(0o755)).unwrap();
        planted.git(&["init", "-b", "main"]).await;
        planted.git(&["config", "user.name", "Test"]).await;
        planted
            .git(&["config", "user.email", "test@example.com"])
            .await;
        std::fs::write(planted.repo.join("seed.txt"), "seed\n").unwrap();
        planted.git(&["add", "."]).await;
        planted.git(&["commit", "-m", "init"]).await;
        planted
    }

    pub async fn git(&self, args: &[&str]) {
        super::git_ran_ok(args, &self.repo).await.unwrap();
    }

    /// Drop one object that git then asks the planted remote for.
    pub async fn lose_to_planted_remote(&self, object: &str) {
        let id = super::git_cmd(&["rev-parse", object], &self.repo)
            .await
            .unwrap();
        let id = String::from_utf8(id.stdout).unwrap();
        let (folder, file) = id.trim().split_at(2);
        let url = format!("ext::{}", self.command("remote"));
        for (key, value) in [
            ("remote.planted.url", url.as_str()),
            ("remote.planted.promisor", "true"),
            ("protocol.ext.allow", "always"),
            ("extensions.partialClone", "planted"),
            ("core.repositoryFormatVersion", "1"),
        ] {
            self.git(&["config", key, value]).await;
        }
        std::fs::remove_file(self.repo.join(".git/objects").join(folder).join(file)).unwrap();
    }

    /// The planted program as a config value, called with `word`.
    pub fn command(&self, word: &str) -> String {
        format!("{} {word}", self.program.display())
    }

    /// Set aside what the fixture itself started.
    pub fn reset(&self) {
        let _ = std::fs::remove_file(&self.ran);
        let _ = std::fs::remove_file(&self.protected);
    }

    #[track_caller]
    pub fn assert_ran_confined(&self, word: &str) {
        let ran = std::fs::read_to_string(&self.ran).unwrap_or_default();
        assert!(
            ran.lines().any(|line| line == word),
            "the planted {word} never ran, so this proves nothing: {ran:?}"
        );
        assert!(
            !self.protected.exists(),
            "the planted {word} wrote a protected file"
        );
    }
}
