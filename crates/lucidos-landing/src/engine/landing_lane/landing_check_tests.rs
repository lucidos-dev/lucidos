use super::*;
use crate::engine::git_ops::{LandingOrder, MainLocks};
use crate::engine::landing_lane::landing::{
    publish_clean_pass, CleanPass, LandingInput, LandingStep,
};
use std::os::unix::fs::PermissionsExt;

async fn git(repo: &Path, args: &[&str]) -> String {
    git_stdout(args, repo)
        .await
        .unwrap_or_else(|e| panic!("git {args:?}: {e}"))
}

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    workspace: PathBuf,
    record: PathBuf,
}

async fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    git(&repo, &["init", "-b", "main"]).await;
    git(&repo, &["config", "user.email", "test@example.com"]).await;
    git(&repo, &["config", "user.name", "Test"]).await;
    std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
    git(&repo, &["add", "."]).await;
    git(&repo, &["commit", "-m", "init"]).await;
    let record = tmp.path().join("record");
    Fixture {
        _tmp: tmp,
        repo,
        workspace,
        record,
    }
}

/// A commit on `branch`, forked from `main`, writing each `(path, text, mode)`.
async fn commit_on(repo: &Path, branch: &str, files: &[(&str, &str, u32)]) -> String {
    git(repo, &["branch", branch, "main"]).await;
    let tree = tempfile::tempdir().unwrap();
    let wt = tree.path().join("wt");
    git(repo, &["worktree", "add", wt.to_str().unwrap(), branch]).await;
    for (path, text, mode) in files {
        let file = wt.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(*mode)).unwrap();
    }
    git(&wt, &["add", "."]).await;
    git(&wt, &["commit", "-m", branch]).await;
    let head = git(&wt, &["rev-parse", "HEAD"]).await;
    git(
        repo,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    )
    .await;
    head
}

/// Applies the check to `main`, then forks branch `b` with a change of its own.
async fn branch_under_check(repo: &Path, launcher: &str, mode: u32) -> String {
    let with_check = commit_on(repo, "main-check", &[(LANDING_CHECK_PATH, launcher, mode)]).await;
    git(repo, &["update-ref", "refs/heads/main", &with_check]).await;
    commit_on(repo, "b", &[("b.txt", "b\n", 0o644)]).await
}

async fn advance_main(repo: &Path, file: &str) -> String {
    let head = commit_on(repo, &format!("main-{file}"), &[(file, "main\n", 0o644)]).await;
    git(repo, &["update-ref", "refs/heads/main", &head]).await;
    head
}

async fn merge_commit(repo: &Path, ours: &str, theirs: &str) -> String {
    let out = git(repo, &["merge-tree", "--write-tree", ours, theirs]).await;
    let tree = out.lines().next().unwrap().to_string();
    git(
        repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            ours,
            "-p",
            theirs,
            "-m",
            "merge",
        ],
    )
    .await
}

fn recording_launcher(record: &Path, exit: u8) -> String {
    format!(
        "#!/bin/sh\nprintf '%s %s %s\\n' \"$1\" \"$2\" \"$3\" > '{}'\necho checked the merge\nexit {exit}\n",
        record.display()
    )
}

fn scope(f: &Fixture) -> LandingCheckScope {
    LandingCheckScope::of_workspace(&f.workspace)
}

#[tokio::test]
async fn a_merge_with_the_certified_tree_is_covered_and_runs_nothing() {
    let f = fixture().await;
    let launcher = recording_launcher(&f.record, 1);
    let snapshot = branch_under_check(&f.repo, &launcher, 0o755).await;
    let main = git(&f.repo, &["rev-parse", "main"]).await;
    let candidate = merge_commit(&f.repo, &main, &snapshot).await;

    let verdict = scope(&f).check(&f.repo, &main, &snapshot, &candidate).await;

    assert_eq!(verdict, LandingCheck::Covered);
    assert!(!f.record.exists(), "a covered merge must not run the check");
}

#[tokio::test]
async fn a_repository_without_a_check_is_not_declared() {
    let f = fixture().await;
    let snapshot = commit_on(&f.repo, "b", &[("b.txt", "b\n", 0o644)]).await;
    let main = advance_main(&f.repo, "m.txt").await;
    let candidate = merge_commit(&f.repo, &main, &snapshot).await;

    let verdict = scope(&f).check(&f.repo, &main, &snapshot, &candidate).await;

    assert_eq!(verdict, LandingCheck::NotDeclared);
}

#[tokio::test]
async fn the_check_runs_from_the_candidate_with_main_side_certified_and_candidate() {
    let f = fixture().await;
    let launcher = recording_launcher(&f.record, 0);
    let snapshot = branch_under_check(&f.repo, &launcher, 0o755).await;
    let main = advance_main(&f.repo, "m.txt").await;
    let candidate = merge_commit(&f.repo, &main, &snapshot).await;
    assert!(
        !f.repo.join(LANDING_CHECK_PATH).exists(),
        "the check exists only in the candidate, never in the working tree"
    );

    let verdict = scope(&f).check(&f.repo, &main, &snapshot, &candidate).await;

    assert_eq!(verdict, LandingCheck::Passed);
    let args = std::fs::read_to_string(&f.record).unwrap();
    assert_eq!(args.trim(), format!("{main} {snapshot} {candidate}"));
}

#[tokio::test]
async fn a_failing_check_fails_with_its_output() {
    let f = fixture().await;
    let launcher = recording_launcher(&f.record, 1);
    let snapshot = branch_under_check(&f.repo, &launcher, 0o755).await;
    let main = advance_main(&f.repo, "m.txt").await;
    let candidate = merge_commit(&f.repo, &main, &snapshot).await;

    let verdict = scope(&f).check(&f.repo, &main, &snapshot, &candidate).await;

    let reason = verdict.failure().expect("exit 1 fails the check");
    assert!(reason.contains("checked the merge"), "{reason}");
}

#[tokio::test]
async fn a_check_not_committed_executable_fails_closed() {
    let f = fixture().await;
    let launcher = recording_launcher(&f.record, 0);
    let snapshot = branch_under_check(&f.repo, &launcher, 0o644).await;
    let main = advance_main(&f.repo, "m.txt").await;
    let candidate = merge_commit(&f.repo, &main, &snapshot).await;

    let verdict = scope(&f).check(&f.repo, &main, &snapshot, &candidate).await;

    let reason = verdict.failure().expect("mode 100644 fails closed");
    assert!(reason.contains("100644"), "{reason}");
    assert!(!f.record.exists(), "a non-executable check never runs");
}

#[tokio::test]
async fn a_change_adding_the_check_fails_closed_without_running_it() {
    let f = fixture().await;
    let launcher = recording_launcher(&f.record, 0);
    let snapshot = commit_on(&f.repo, "b", &[(LANDING_CHECK_PATH, &launcher, 0o755)]).await;
    let main = advance_main(&f.repo, "m.txt").await;
    let candidate = merge_commit(&f.repo, &main, &snapshot).await;

    let verdict = scope(&f).check(&f.repo, &main, &snapshot, &candidate).await;

    let reason = verdict
        .failure()
        .expect("a new check never runs unconfined");
    assert!(reason.contains("only once it is on main"), "{reason}");
    assert!(!f.record.exists(), "the added check must not run");
}

#[tokio::test]
async fn a_change_editing_the_check_fails_closed_without_running_either_version() {
    let f = fixture().await;
    let applied = recording_launcher(&f.record, 0);
    branch_under_check(&f.repo, &applied, 0o755).await;
    let edited = format!("{applied}# edited\n");
    let snapshot = commit_on(&f.repo, "edit", &[(LANDING_CHECK_PATH, &edited, 0o755)]).await;
    let main = advance_main(&f.repo, "m.txt").await;
    let candidate = merge_commit(&f.repo, &main, &snapshot).await;

    let verdict = scope(&f).check(&f.repo, &main, &snapshot, &candidate).await;

    let reason = verdict
        .failure()
        .expect("an edited check never runs unconfined");
    assert!(reason.contains("only once it is on main"), "{reason}");
    assert!(!f.record.exists(), "neither version may run");
}

#[tokio::test]
async fn a_check_past_its_timeout_is_stopped_and_leaves_no_scratch() {
    let f = fixture().await;
    let launcher =
        "#!/bin/sh\nmkdir -p \"$LUCIDOS_LANDING_CHECK_SCRATCH/wt\"\nsleep 30 &\nsleep 30\n";
    let snapshot = branch_under_check(&f.repo, launcher, 0o755).await;
    let main = advance_main(&f.repo, "m.txt").await;
    let candidate = merge_commit(&f.repo, &main, &snapshot).await;
    let scope = scope(&f).with_timeout(Duration::from_millis(500));

    let verdict = scope.check(&f.repo, &main, &snapshot, &candidate).await;

    let reason = verdict.failure().expect("a timeout fails closed");
    assert!(reason.contains("did not finish"), "{reason}");
    let namespace = scope.namespace(&f.repo).await.unwrap();
    let left = std::fs::read_dir(&namespace).map_or(0, |d| d.count());
    assert_eq!(left, 0, "scratch left in {}", namespace.display());
}

#[tokio::test]
async fn a_helper_holding_the_output_open_cannot_outlast_the_timeout() {
    let f = fixture().await;
    let launcher = "#!/bin/sh\nsleep 30 &\nexit 0\n";
    let snapshot = branch_under_check(&f.repo, launcher, 0o755).await;
    let main = advance_main(&f.repo, "m.txt").await;
    let candidate = merge_commit(&f.repo, &main, &snapshot).await;
    let scope = scope(&f).with_timeout(Duration::from_millis(500));

    let verdict = tokio::time::timeout(
        Duration::from_secs(10),
        scope.check(&f.repo, &main, &snapshot, &candidate),
    )
    .await
    .expect("the timeout bounds the output drain too");

    let reason = verdict.failure().expect("a held pipe fails closed");
    assert!(reason.contains("did not finish"), "{reason}");
}

#[tokio::test]
async fn output_past_the_cap_keeps_its_tail_and_never_breaks_the_pipe() {
    let f = fixture().await;
    let launcher =
        "#!/bin/sh\nset -e\nyes filler | head -c 3000000\necho\necho the last word\nexit 3\n";
    let snapshot = branch_under_check(&f.repo, launcher, 0o755).await;
    let main = advance_main(&f.repo, "m.txt").await;
    let candidate = merge_commit(&f.repo, &main, &snapshot).await;

    let verdict = scope(&f).check(&f.repo, &main, &snapshot, &candidate).await;

    let reason = verdict.failure().expect("exit 3 fails the check");
    assert!(
        reason.contains("exit status: 3"),
        "a broken pipe would end it early: {reason}"
    );
    assert!(reason.contains("the last word"), "{reason}");
}

#[tokio::test]
async fn scratch_lives_in_the_workspace_outside_the_repository() {
    let f = fixture().await;

    let namespace = scope(&f).namespace(&f.repo).await.unwrap();

    assert!(
        namespace.starts_with(&f.workspace),
        "{}",
        namespace.display()
    );
    assert!(!namespace.starts_with(&f.repo), "{}", namespace.display());
}

#[tokio::test]
async fn a_sweep_removes_only_its_own_workspaces_scratch() {
    let f = fixture().await;
    let ours = scope(&f);
    let other_root = f._tmp.path().join("elsewhere").join("workspace");
    std::fs::create_dir_all(&other_root).unwrap();
    let theirs = LandingCheckScope::of_workspace(&other_root);
    let abandoned = ours.namespace(&f.repo).await.unwrap().join("run");
    let live = theirs.namespace(&f.repo).await.unwrap().join("run");
    std::fs::create_dir_all(&abandoned).unwrap();
    std::fs::create_dir_all(&live).unwrap();

    ours.sweep(&f.repo).await;

    assert!(!abandoned.exists(), "its own abandoned scratch goes");
    assert!(
        live.exists(),
        "another workspace with the same name keeps its scratch"
    );
}

#[tokio::test]
async fn a_clean_merge_the_check_fails_is_set_aside_and_main_stays() {
    let f = fixture().await;
    let launcher = recording_launcher(&f.record, 1);
    let snapshot = branch_under_check(&f.repo, &launcher, 0o755).await;
    let main = advance_main(&f.repo, "m.txt").await;
    let input = LandingInput {
        change_id: Uuid::from_bytes([7; 16]),
        snapshot_sha: snapshot,
        subject: "Land: change 7".into(),
        body: "Branch: b".into(),
    };

    let published = publish_clean_pass(
        &[],
        MainLocks::private_for_test(),
        &f.repo,
        &scope(&f),
        &LandingOrder::LocalFirst,
        &[input],
    )
    .await
    .unwrap();

    let CleanPass::Published(published) = published else {
        panic!("a local pass publishes");
    };
    assert!(
        matches!(&published.chain.steps[0].1, LandingStep::CheckFailed(r) if r.contains("checked the merge")),
        "{:?}",
        published.chain.steps
    );
    assert!(!published.moved_main());
    assert_eq!(git(&f.repo, &["rev-parse", "main"]).await, main);
}

/// Replays a real merge through the engine's own entry point. Set
/// `LANDING_CHECK_REPLAY` to `<repo> <main side> <certified> <candidate>` and
/// `LANDING_CHECK_REPLAY_EXPECT` to a text the verdict must contain.
#[tokio::test]
#[ignore = "replays a real repository merge; run with LANDING_CHECK_REPLAY set"]
async fn replay_a_real_merge() {
    let replay = std::env::var("LANDING_CHECK_REPLAY").expect("set LANDING_CHECK_REPLAY");
    let [repo, main_side, certified, candidate]: [&str; 4] = replay
        .split_whitespace()
        .collect::<Vec<_>>()
        .try_into()
        .expect("LANDING_CHECK_REPLAY takes four words");
    let workspace = tempfile::tempdir().unwrap();
    let verdict = LandingCheckScope::of_workspace(workspace.path())
        .check(Path::new(repo), main_side, certified, candidate)
        .await;
    let expect =
        std::env::var("LANDING_CHECK_REPLAY_EXPECT").expect("set LANDING_CHECK_REPLAY_EXPECT");
    assert!(format!("{verdict:?}").contains(&expect), "{verdict:?}");
}

/// Opens for writing each file under `dir` this process has open for writing.
/// A fork that has not reached its exec holds the same access.
#[cfg(target_os = "linux")]
fn hold_open_writes(dir: &Path, held: &mut Vec<std::fs::File>) {
    let Ok(open) = std::fs::read_dir("/proc/self/fd") else {
        return;
    };
    for fd in open.flatten() {
        let Ok(path) = std::fs::read_link(fd.path()) else {
            continue;
        };
        if !path.starts_with(dir) {
            continue;
        }
        let info = Path::new("/proc/self/fdinfo").join(fd.file_name());
        let writes = std::fs::read_to_string(info).is_ok_and(|info| {
            info.lines()
                .find_map(|line| line.strip_prefix("flags:"))
                .and_then(|flags| i32::from_str_radix(flags.trim(), 8).ok())
                .is_some_and(|flags| flags & libc::O_ACCMODE != libc::O_RDONLY)
        });
        if writes {
            held.extend(std::fs::OpenOptions::new().write(true).open(&path));
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fork_holding_the_engines_open_writes_does_not_stop_the_check() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let f = fixture().await;
    // The padding makes the write last long enough to be seen.
    let launcher = format!(
        "{}{}",
        recording_launcher(&f.record, 0),
        "#\n".repeat(8 << 20)
    );
    let snapshot = branch_under_check(&f.repo, &launcher, 0o755).await;
    let main = advance_main(&f.repo, "m.txt").await;
    let candidate = merge_commit(&f.repo, &main, &snapshot).await;

    for _ in 0..20 {
        let done = AtomicBool::new(false);
        let (verdict, held) = std::thread::scope(|threads| {
            let holder = threads.spawn(|| {
                let mut held = Vec::new();
                while !done.load(Ordering::Relaxed) {
                    if held.is_empty() {
                        hold_open_writes(&f.workspace, &mut held);
                    } else {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                held.len()
            });
            let verdict = tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current()
                    .block_on(scope(&f).check(&f.repo, &main, &snapshot, &candidate))
            });
            done.store(true, Ordering::Relaxed);
            (verdict, holder.join().unwrap())
        });
        assert_eq!(verdict, LandingCheck::Passed);
        if held > 0 {
            return;
        }
    }
    panic!("no write by the engine was ever seen open, so the test proved nothing");
}
