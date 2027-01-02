use super::*;

/// INVARIANT: The fixture's own git runs no automatic maintenance. A detached
/// run started by `git commit` holds `maintenance.lock` and races the pass.
fn git(dir: &Path, args: &[&str]) -> String {
    let maintenance_off = crate::core::git::AUTO_MAINTENANCE_OFF
        .iter()
        .flat_map(|(key, value)| ["-c".to_string(), format!("{key}={value}")]);
    let out = std::process::Command::new("git")
        .args(maintenance_off)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn repo() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("seed.txt"), "seed\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    (root, repo)
}

fn loose_object(repo: &Path, content: &str) -> String {
    let file = repo.join(format!("{content}.blob"));
    std::fs::write(&file, content).unwrap();
    let oid = git(repo, &["hash-object", "-w", file.to_str().unwrap()]);
    std::fs::remove_file(file).unwrap();
    oid
}

fn packed(repo: &Path, oid: &str) -> bool {
    let pack_dir = repo.join(".git/objects/pack");
    std::fs::read_dir(pack_dir)
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "idx"))
        .any(|idx| {
            let out = std::process::Command::new("git")
                .arg("show-index")
                .stdin(std::fs::File::open(idx.path()).unwrap())
                .current_dir(repo)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).contains(oid)
        })
}

fn ran(pass: &RepoPass) -> &[String] {
    match pass {
        RepoPass::Ran { ran, .. } => ran,
        RepoPass::Skipped(why) => panic!("skipped: {why}"),
    }
}

#[tokio::test]
async fn the_pass_packs_objects_and_keeps_a_worktree_whose_folder_is_gone() {
    let (root, repo) = repo();
    let wt = root.path().join("wt");
    git(
        &repo,
        &["worktree", "add", "-q", "--detach", wt.to_str().unwrap()],
    );
    std::fs::write(wt.join("staged.txt"), "staged only\n").unwrap();
    git(&wt, &["add", "staged.txt"]);
    let staged = git(&wt, &["rev-parse", ":staged.txt"]);
    git(&wt, &["commit", "-q", "--allow-empty", "-m", "detached"]);
    let detached = git(&wt, &["rev-parse", "HEAD"]);
    std::fs::remove_dir_all(&wt).unwrap();
    let registry = repo.join(".git/worktrees");
    let registrations = std::fs::read_dir(&registry).unwrap().count();
    let loose = loose_object(&repo, "loose");
    git(&repo, &["config", "maintenance.loose-objects.auto", "1"]);
    let config_before = std::fs::read(repo.join(".git/config")).unwrap();

    let pass = maintain_repository(&repo, &TASKS).await;

    assert!(
        ran(&pass).contains(&"loose-objects".to_string()),
        "{pass:?}"
    );
    assert_eq!(std::fs::read_dir(&registry).unwrap().count(), registrations);
    for oid in [&staged, &detached, &loose] {
        git(&repo, &["cat-file", "-e", oid]);
    }
    assert!(packed(&repo, &loose), "the loose object was not packed");
    assert_eq!(
        std::fs::read(repo.join(".git/config")).unwrap(),
        config_before
    );
}

#[tokio::test]
async fn the_pass_deletes_nothing_through_a_linked_registry() {
    let (_root, repo) = repo();
    let git_dir = repo.join(".git");
    git(&repo, &["config", "maintenance.loose-objects.auto", "1"]);
    loose_object(&repo, "linked");
    std::os::unix::fs::symlink(".", git_dir.join("worktrees")).unwrap();

    maintain_repository(&repo, &TASKS).await;

    for kept in ["objects", "refs", "hooks"] {
        assert!(git_dir.join(kept).is_dir(), "{kept} is gone");
    }
    assert!(git_dir.join("config").is_file());
}

#[tokio::test]
async fn a_task_git_refuses_fails_alone() {
    let (_root, repo) = repo();
    let pass = maintain_repository(&repo, &["no-such-task", "loose-objects"]).await;
    assert_eq!(
        pass,
        RepoPass::Ran {
            ran: vec!["loose-objects".into()],
            failed: vec!["no-such-task".into()],
        }
    );
}

#[tokio::test]
async fn the_users_opt_out_wins_in_any_boolean_spelling() {
    let (_root, repo) = repo();
    git(&repo, &["config", "maintenance.auto", "off"]);
    assert!(matches!(
        maintain_repository(&repo, &TASKS).await,
        RepoPass::Skipped(_)
    ));

    git(&repo, &["config", "--unset", "maintenance.auto"]);
    git(
        &repo,
        &["config", "maintenance.loose-objects.enabled", "no"],
    );
    let pass = maintain_repository(&repo, &TASKS).await;
    assert!(
        !ran(&pass).contains(&"loose-objects".to_string()),
        "{pass:?}"
    );
}

#[tokio::test]
async fn an_unset_setting_is_no_opt_out() {
    let (_root, repo) = repo();
    let pass = maintain_repository(&repo, &["loose-objects"]).await;
    assert_eq!(ran(&pass), ["loose-objects".to_string()]);
}

#[tokio::test]
async fn every_task_turned_off_runs_no_maintenance_at_all() {
    let (_root, repo) = repo();
    for task in TASKS {
        git(
            &repo,
            &["config", &format!("maintenance.{task}.enabled"), "false"],
        );
    }
    let pass = maintain_repository(&repo, &TASKS).await;
    assert_eq!(
        pass,
        RepoPass::Skipped("the user turned every task off".into())
    );
}

#[tokio::test]
async fn an_unreadable_setting_skips_the_repository() {
    let (_root, repo) = repo();
    git(&repo, &["config", "maintenance.auto", "maybe"]);
    assert!(matches!(
        maintain_repository(&repo, &TASKS).await,
        RepoPass::Skipped(_)
    ));
}

#[tokio::test]
async fn a_missing_repository_is_skipped() {
    let root = tempfile::tempdir().unwrap();
    assert!(matches!(
        maintain_repository(&root.path().join("gone"), &TASKS).await,
        RepoPass::Skipped(_)
    ));
}

#[tokio::test]
async fn a_held_lock_is_left_in_place() {
    let (_root, repo) = repo();
    let lock = repo.join(".git/objects/maintenance.lock");
    std::fs::write(&lock, "").unwrap();
    maintain_repository(&repo, &TASKS).await;
    assert!(lock.exists(), "the engine deleted a lock it does not own");
}

#[test]
fn every_maintenance_run_names_exactly_one_task() {
    for task in TASKS {
        let argv = maintenance_args(task);
        assert_eq!(argv[..2], ["maintenance", "run"], "{argv:?}");
        let tasks: Vec<_> = argv.iter().filter(|a| a.starts_with("--task")).collect();
        assert_eq!(tasks, [&format!("--task={task}")], "{argv:?}");
    }
}
