use super::*;

#[tokio::test]
async fn resolved_git_is_the_same_git_as_bare_git() {
    let resolved = std::process::Command::new(git_program().await)
        .arg("--version")
        .output()
        .expect("the resolved git runs");
    let bare = std::process::Command::new("git")
        .arg("--version")
        .output()
        .expect("bare git runs");
    assert!(resolved.status.success());
    assert_eq!(resolved.stdout, bare.stdout);
}

#[test]
fn a_directory_holding_git_resolves_to_that_git() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("git"), "").unwrap();
    let stdout = format!("{}\n", dir.path().display());
    assert_eq!(
        git_program_from_exec_path(Some(stdout.as_bytes())),
        dir.path().join("git")
    );
}

#[test]
fn an_unusable_probe_falls_back_to_bare_git() {
    let empty_dir = tempfile::tempdir().unwrap();
    let no_git = empty_dir.path().display().to_string();
    for stdout in [None, Some(&b""[..]), Some(b"  \n"), Some(no_git.as_bytes())] {
        assert_eq!(git_program_from_exec_path(stdout), PathBuf::from("git"));
    }
}

#[tokio::test]
async fn a_vanished_binary_falls_back_to_bare_git() {
    let gone = tempfile::tempdir().unwrap().path().join("git");
    let output = run_git(&gone, &["--version"], Path::new("."), GitCall::default())
        .await
        .expect("bare git runs in its place");
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("git version"));
}

#[test]
fn only_the_macos_xcrun_shim_is_bypassed() {
    let usr_bin = Some(Path::new("/usr/bin/git"));
    assert!(is_xcrun_git_shim(usr_bin, true));
    assert!(
        !is_xcrun_git_shim(usr_bin, false),
        "Linux /usr/bin/git is no shim"
    );
    let wrapper = Some(Path::new("/home/user/bin/git"));
    assert!(
        !is_xcrun_git_shim(wrapper, true),
        "a PATH wrapper keeps running"
    );
    assert!(!is_xcrun_git_shim(None, true));
}

const INHERITED_GIT_DIR_CHILD: &str = "LUCIDOS_TEST_INHERITED_GIT_DIR_REPO";

#[tokio::test]
async fn a_commit_lands_in_the_named_repo_under_an_inherited_git_dir() {
    if let Some(repo) = std::env::var_os(INHERITED_GIT_DIR_CHILD) {
        let repo = PathBuf::from(repo);
        std::fs::write(repo.join("note.txt"), "text\n").unwrap();
        git_ran_ok(&["add", "note.txt"], &repo).await.unwrap();
        let commit = ["commit", "-m", "note"];
        let output = git_cmd_env(&commit, &repo, &lucidos_identity_env())
            .await
            .unwrap();
        assert!(output.status.success());
        return;
    }
    let named = tempfile::tempdir().unwrap();
    let inherited = tempfile::tempdir().unwrap();
    for dir in [named.path(), inherited.path()] {
        git_ran_ok(&["init"], dir).await.unwrap();
    }

    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture"])
        .arg(
            "core::git::program_tests::a_commit_lands_in_the_named_repo_under_an_inherited_git_dir",
        )
        .env(INHERITED_GIT_DIR_CHILD, named.path())
        .env("GIT_DIR", inherited.path().join(".git"))
        .env("GIT_INDEX_FILE", inherited.path().join(".git/index"))
        .output()
        .unwrap();

    let report = String::from_utf8_lossy(&child.stdout);
    assert!(report.contains("1 passed"), "the child ran: {report}");
    let head = ["rev-parse", "--verify", "HEAD"];
    assert!(git_ran_ok(&head, named.path()).await.is_ok());
    assert!(
        git_ran_ok(&head, inherited.path()).await.is_err(),
        "the inherited repository gained a commit"
    );
}

#[tokio::test]
async fn every_engine_git_call_passes_auto_maintenance_off_as_arguments() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let record = seen.clone();
    let choose = move |args: &[&str]| {
        record
            .lock()
            .unwrap()
            .extend(args.iter().map(|arg| arg.to_string()));
        Ok(crate::core::agent_sandbox::Sandbox::unsandboxed())
    };
    let output = with_git_sandbox(choose, git_cmd(&["--version"], Path::new(".")))
        .await
        .expect("git runs");
    assert!(output.status.success());
    let args = seen.lock().unwrap().clone();
    for (key, value) in AUTO_MAINTENANCE_OFF {
        let pair = format!("{key}={value}");
        assert!(
            args.windows(2).any(|w| w[0] == "-c" && w[1] == pair),
            "argv {args:?} lacks -c {pair}"
        );
    }
}

#[tokio::test]
async fn repository_config_cannot_turn_auto_maintenance_back_on() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(repo.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "maintenance.auto", "true"]);
    git(&["config", "gc.auto", "6700"]);
    for (key, value) in AUTO_MAINTENANCE_OFF {
        let out = git_cmd(&["config", "--get", key], repo.path())
            .await
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), value, "{key}");
    }
}
