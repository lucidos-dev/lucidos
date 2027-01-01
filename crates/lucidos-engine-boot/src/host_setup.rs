use lucidos_core::log_legacy;

pub fn prepare() {
    raise_fd_limit();

    log_legacy!(@Engine, "[Startup] Lucidos Engine starting...");

    #[cfg(unix)]
    {
        // SAFETY: getppid / getpgrp / getsid are async-signal-safe and take no
        // pointer arguments, so calling them is well-defined.
        let ppid = unsafe { libc::getppid() };
        let pgid = unsafe { libc::getpgrp() };
        let sid = unsafe { libc::getsid(0) };
        log_legacy!(@Engine, "[Startup] ppid={} pgid={} sid={}", ppid, pgid, sid);
    }

    lucidos_core::core::user_path::augment_process_path();
    lucidos_core::core::git::clear_inherited_repository();

    git_preflight();
    python_preflight();
}

fn raise_fd_limit() {
    use std::mem::MaybeUninit;
    unsafe {
        let mut rlim = MaybeUninit::<libc::rlimit>::uninit();
        if libc::getrlimit(libc::RLIMIT_NOFILE, rlim.as_mut_ptr()) == 0 {
            let mut rlim = rlim.assume_init();
            if rlim.rlim_cur < 8192 {
                rlim.rlim_cur = rlim.rlim_max.min(8192);
                libc::setrlimit(libc::RLIMIT_NOFILE, &rlim);
            }
        }
    }
}

fn version_of(program: &str) -> std::io::Result<std::process::Output> {
    lucidos_home::programs::unprivileged(program)?
        .arg("--version")
        .output()
}

fn git_preflight() {
    match version_of("git") {
        Ok(out) if out.status.success() => {
            log_legacy!(@Engine,
                "[Startup] git: {}",
                String::from_utf8_lossy(&out.stdout).trim()
            );
        }
        Ok(out) => log_legacy!(@Engine,
            "[Startup] WARNING: `git --version` exited {} — coding agents, Apply, and repo \
             operations will fail. On macOS install the Command Line Tools: `xcode-select --install`",
            out.status
        ),
        Err(e) => log_legacy!(@Engine,
            "[Startup] WARNING: `git` not found ({e}) — coding agents, Apply, and repo \
             operations will fail. On macOS install the Command Line Tools: `xcode-select --install`"
        ),
    }
}

fn python_preflight() {
    match version_of("python3") {
        Ok(out) if out.status.success() => {
            log_legacy!(@Engine,
                "[Startup] python3: {}",
                String::from_utf8_lossy(&out.stdout).trim()
            );
        }
        Ok(out) => log_legacy!(@Engine,
            "[Startup] WARNING: `python3 --version` exited {} — the run_python tool will fail. \
             On macOS install the Command Line Tools: `xcode-select --install`",
            out.status
        ),
        Err(e) => log_legacy!(@Engine,
            "[Startup] WARNING: `python3` not found ({e}) — the run_python tool will fail. \
             On macOS install the Command Line Tools: `xcode-select --install`"
        ),
    }
}

#[cfg(test)]
mod inherited_repository_tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const CHILD_USER_DIR: &str = "LUCIDOS_TEST_PREPARED_USER_DIR";

    fn git_in(repo: &Path, args: &[&str]) -> bool {
        let mut git = Command::new("git");
        for var in lucidos_events::core::git::REPOSITORY_SELECTING_VARS {
            git.env_remove(var);
        }
        let output = git.args(args).current_dir(repo).output().unwrap();
        output.status.success()
    }

    fn has_commit(repo: &Path) -> bool {
        git_in(repo, &["rev-parse", "--verify", "--quiet", "HEAD"])
    }

    #[test]
    fn a_prepared_engine_commits_user_files_to_their_own_repo() {
        if let Some(user_dir) = std::env::var_os(CHILD_USER_DIR) {
            super::prepare();
            lucidos_core::core::user_dir::ensure_git_init(&PathBuf::from(user_dir));
            return;
        }
        let user_dir = tempfile::tempdir().unwrap();
        let inherited = tempfile::tempdir().unwrap();
        let inherited_git = inherited.path().join(".git");
        assert!(git_in(inherited.path(), &["init", "--quiet"]));

        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("host_setup::inherited_repository_tests::a_prepared_engine_commits_user_files_to_their_own_repo")
            .env(CHILD_USER_DIR, user_dir.path())
            .env("GIT_DIR", &inherited_git)
            .env("GIT_INDEX_FILE", inherited_git.join("index"))
            .envs(
                ["AUTHOR", "COMMITTER"].into_iter().flat_map(|who| {
                    [
                        (format!("GIT_{who}_NAME"), "Test"),
                        (format!("GIT_{who}_EMAIL"), "test@example.com"),
                    ]
                }),
            )
            .output()
            .unwrap();

        let report = String::from_utf8_lossy(&child.stdout);
        assert!(report.contains("1 passed"), "the child ran: {report}");
        assert!(has_commit(user_dir.path()), "the user files have no commit");
        assert!(
            !has_commit(inherited.path()),
            "the inherited repository gained a commit"
        );
    }
}
