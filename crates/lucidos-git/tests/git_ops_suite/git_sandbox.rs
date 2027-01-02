//! The engine's own git paths, run under the *git sandbox*.

use super::common::git_ok;
use super::*;
use crate::core::git::test_support::{enforced_for, with_checkout_policy, PlantedRepo};
use crate::core::git::with_git_sandbox;
use crate::core::repository_lock::held_for_test;
use crate::engine::review_snapshot::{
    create_review_snapshot, remove_review_snapshot, review_snapshot_path,
};
use crate::test_support::{setup_test_db, teardown_test_db};
use std::os::unix::fs::PermissionsExt;
use uuid::Uuid;

fn write_script(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test]
async fn an_origin_that_could_not_be_read_picks_no_base() {
    let planted = PlantedRepo::new().await;
    let refuse_the_probe = |args: &[&str]| match args.contains(&"get-url") {
        true => Err("refused".to_string()),
        false => Ok(crate::core::agent_sandbox::Sandbox::unsandboxed()),
    };
    let base = with_git_sandbox(refuse_the_probe, resolve_worktree_base(&planted.repo, true)).await;
    assert!(base.unwrap_err().contains("origin"));
}

#[tokio::test]
async fn pruning_drops_only_worktrees_that_are_gone() {
    let planted = PlantedRepo::new().await;
    let home = planted.workspace.join(".lucidos/worktrees");
    for name in ["live", "gone", "locked"] {
        let path = home.join(name);
        planted
            .git(&["worktree", "add", "--detach", path.to_str().unwrap()])
            .await;
    }
    let locked = home.join("locked");
    planted
        .git(&["worktree", "lock", locked.to_str().unwrap()])
        .await;
    for name in ["gone", "locked"] {
        std::fs::remove_dir_all(home.join(name)).unwrap();
    }
    let registry = planted.repo.join(".git/worktrees");
    std::fs::create_dir(registry.join("half-made")).unwrap();
    let elsewhere = planted.repo.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, registry.join("linked")).unwrap();

    prune_worktrees(&planted.repo).await;

    let left = |name: &str| registry.join(name).symlink_metadata().is_ok();
    assert!(left("live") && left("locked") && left("linked"));
    assert!(!left("gone") && !left("half-made"));
    assert!(elsewhere.is_dir());
}

#[tokio::test]
async fn pruning_through_a_linked_registry_deletes_nothing() {
    let planted = PlantedRepo::new().await;
    let git_dir = planted.repo.join(".git");
    std::os::unix::fs::symlink(".", git_dir.join("worktrees")).unwrap();

    prune_worktrees(&planted.repo).await;

    for kept in ["objects", "refs", "hooks"] {
        assert!(git_dir.join(kept).is_dir(), "{kept} is gone");
    }
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn auto_commit_keeps_the_hook_veto_and_confines_every_program() {
    let (pool, db) = setup_test_db().await;
    let planted = PlantedRepo::new().await;
    let sandbox = enforced_for(&planted.workspace);
    let wt = planted.repo.as_path();
    let commit = |subject: &'static str| {
        let (sandbox, pool) = (sandbox.clone(), pool.clone());
        async move {
            with_git_sandbox(
                move |_| Ok(sandbox.clone()),
                auto_commit_for_hook_repair(&pool, wt, wt, "main", subject),
            )
            .await
        }
    };

    let hook = wt.join(".git/hooks/pre-commit");
    write_script(
        &hook,
        &format!(
            "{}\necho 'error: fixture lint failed' >&2\nexit 1",
            planted.command("hook")
        ),
    );
    let head = git_ok(wt, &["rev-parse", "HEAD"]).await;
    std::fs::write(wt.join("seed.txt"), "edit\n").unwrap();
    planted.reset();
    let outcome = commit("fix: edit the file").await;
    assert!(
        matches!(&outcome, AutoCommitOutcome::HookRejected(why) if why.contains("fixture lint failed")),
        "{outcome:?}"
    );
    planted.assert_ran_confined("hook");
    assert_eq!(git_ok(wt, &["rev-parse", "HEAD"]).await, head);

    std::fs::remove_file(&hook).unwrap();
    git_ok(wt, &["config", "commit.gpgsign", "true"]).await;
    let signer = planted.program.with_file_name("signer.sh");
    write_script(
        &signer,
        &format!(
            "{}\ncat > /dev/null\necho '[GNUPG:] SIG_CREATED ' >&2\necho signature",
            planted.command("gpg")
        ),
    );
    git_ok(wt, &["config", "gpg.program", signer.to_str().unwrap()]).await;
    planted.reset();
    let outcome = commit("fix: edit the file").await;
    assert_eq!(outcome, AutoCommitOutcome::Committed);
    planted.assert_ran_confined("gpg");
    pool.close().await;
    teardown_test_db(&db).await;
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn merge_drivers_filters_and_helpers_keep_working() {
    let planted = PlantedRepo::new().await;
    let sandbox = enforced_for(&planted.workspace);
    let repo = planted.repo.as_path();

    let driver = planted.program.with_file_name("driver.sh");
    write_script(
        &driver,
        &format!("{}\ncat \"$2\" >> \"$1\"", planted.command("driver")),
    );
    let driver = format!("{} %A %B", driver.display());
    git_ok(repo, &["config", "merge.union-all.driver", &driver]).await;
    std::fs::write(
        repo.join(".gitattributes"),
        "log.txt merge=union-all\n*.big filter=big\n",
    )
    .unwrap();
    std::fs::write(repo.join("log.txt"), "").unwrap();
    let smudge = planted.program.with_file_name("smudge.sh");
    write_script(
        &smudge,
        &format!(
            "{}\n[ -n \"$GITHUB_TOKEN\" ] || exit 1\nsed s/pointer/content/",
            planted.command("smudge")
        ),
    );
    git_ok(
        repo,
        &["config", "filter.big.smudge", smudge.to_str().unwrap()],
    )
    .await;
    git_ok(repo, &["add", "."]).await;
    git_ok(repo, &["commit", "-m", "attributes"]).await;
    git_ok(repo, &["checkout", "-b", "side"]).await;
    std::fs::write(repo.join("log.txt"), "side\n").unwrap();
    std::fs::write(repo.join("a.big"), "pointer\n").unwrap();
    git_ok(repo, &["add", "."]).await;
    git_ok(repo, &["commit", "-m", "side"]).await;
    git_ok(repo, &["checkout", "main"]).await;
    std::fs::write(repo.join("log.txt"), "main\n").unwrap();
    git_ok(repo, &["commit", "-am", "main"]).await;

    let origin = planted.program.with_file_name("origin.git");
    git_ok(repo, &["init", "--bare", origin.to_str().unwrap()]).await;
    git_ok(repo, &["remote", "add", "origin", origin.to_str().unwrap()]).await;

    planted.reset();
    let token: &[(&str, &OsStr)] = &[("GITHUB_TOKEN", OsStr::new("token"))];
    with_git_sandbox(move |_| Ok(sandbox.clone()), async {
        let merged = git_cmd_env(&["merge", "--no-edit", "side"], repo, token)
            .await
            .unwrap();
        assert!(
            merged.status.success(),
            "{}",
            String::from_utf8_lossy(&merged.stderr)
        );
        git_ran_ok(&["push", "origin", "main"], repo).await.unwrap();
    })
    .await;
    planted.assert_ran_confined("driver");
    planted.assert_ran_confined("smudge");
    let read = |name: &str| std::fs::read_to_string(repo.join(name)).unwrap();
    assert_eq!(read("log.txt"), "main\nside\n");
    assert_eq!(read("a.big"), "content\n");
    assert_eq!(
        git_ok(&origin, &["rev-parse", "main"]).await,
        git_ok(repo, &["rev-parse", "HEAD"]).await
    );
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_credential_helper_runs_confined_and_still_answers() {
    let planted = PlantedRepo::new().await;
    let sandbox = enforced_for(&planted.workspace);
    let repo = planted.repo.as_path();
    let helper = planted.program.with_file_name("helper.sh");
    write_script(
        &helper,
        &format!(
            "{}\necho username=me\necho \"password=$GITHUB_TOKEN\"",
            planted.command("helper")
        ),
    );
    git_ok(repo, &["config", "--add", "credential.helper", ""]).await;
    let helper = helper.to_str().unwrap();
    git_ok(repo, &["config", "--add", "credential.helper", helper]).await;
    let request = "url=https://git.example.com/x";
    git_ok(
        repo,
        &[
            "config",
            "alias.ask",
            &format!("!printf '{request}\\n\\n' | git credential fill"),
        ],
    )
    .await;
    planted.reset();
    let token: &[(&str, &OsStr)] = &[("GITHUB_TOKEN", OsStr::new("host-token"))];
    let filled = with_git_sandbox(
        move |_| Ok(sandbox.clone()),
        git_cmd_env(&["ask"], repo, token),
    )
    .await
    .unwrap();
    planted.assert_ran_confined("helper");
    let answer = String::from_utf8_lossy(&filled.stdout);
    assert!(answer.contains("password=host-token"), "{answer}");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_review_checkout_cannot_change_another_snapshot() {
    let planted = PlantedRepo::new().await;
    let sandbox = enforced_for(&planted.workspace);
    let (repo, ws) = (planted.repo.as_path(), planted.workspace.as_path());
    let head = git_ok(repo, &["rev-parse", "HEAD"]).await;
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    with_git_sandbox(move |_| Ok(sandbox.clone()), async {
        let kept = create_review_snapshot(repo, ws, first, &head)
            .await
            .unwrap();
        assert_eq!(kept, review_snapshot_path(ws, first));
        write_script(
            &repo.join(".git/hooks/post-checkout"),
            &format!(
                "{}\necho changed > '{}'\necho mine > extra.txt",
                planted.command("checkout"),
                kept.join("seed.txt").display()
            ),
        );
        planted.reset();
        let other = create_review_snapshot(repo, ws, second, &head)
            .await
            .unwrap();
        planted.assert_ran_confined("checkout");
        assert!(other.join("extra.txt").is_file());
        assert_eq!(
            std::fs::read_to_string(kept.join("seed.txt")).unwrap(),
            "seed\n"
        );
        for snapshot in [kept, other] {
            remove_review_snapshot(repo, &snapshot).await;
            assert!(!snapshot.exists());
        }
    })
    .await;
    let listed = git_ok(repo, &["worktree", "list", "--porcelain"]).await;
    assert_eq!(listed.matches("worktree ").count(), 1, "{listed}");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_thread_worktree_is_added_checkpointed_and_removed_in_the_sandbox() {
    let planted = PlantedRepo::new().await;
    let sandbox = enforced_for(&planted.workspace).for_engine_git(&planted.workspace);
    let repo = planted.repo.as_path();
    let wt = worktrees_dir(&planted.workspace).join("thread-1");
    with_git_sandbox(move |_| Ok(sandbox.clone()), async {
        let added = worktree_add(repo, &wt, &["-b", "work", "main"])
            .await
            .unwrap();
        assert!(
            added.status.success(),
            "{}",
            String::from_utf8_lossy(&added.stderr)
        );
        std::fs::write(wt.join("new.txt"), "new\n").unwrap();
        create_command_checkpoint(&wt, &Uuid::new_v4().to_string(), Uuid::new_v4(), "Bash")
            .await
            .unwrap();
        git_ran_ok(
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
            repo,
        )
        .await
        .unwrap();
        assert!(!wt.exists());
    })
    .await;
}

/// A repository at the workspace root, where the sandbox lets git add, replace
/// or remove no entry on Linux.
struct RootRepo {
    planted: PlantedRepo,
}

impl RootRepo {
    async fn new() -> Self {
        let planted = PlantedRepo::new().await;
        let root = planted.workspace.as_path();
        git_ok(root, &["init", "-b", "main"]).await;
        git_ok(root, &["config", "user.name", "Test"]).await;
        git_ok(root, &["config", "user.email", "test@example.com"]).await;
        for dir in ["data", "gone", "swap"] {
            std::fs::create_dir(root.join(dir)).unwrap();
        }
        for (name, text) in [
            (".gitignore", "/.lucidos/\n"),
            ("edited.txt", "old\n"),
            ("deleted.txt", "old\n"),
            ("becomes-folder", "old\n"),
            ("data/inner.txt", "old\n"),
            ("gone/only.txt", "old\n"),
            ("swap/inner.txt", "old\n"),
        ] {
            std::fs::write(root.join(name), text).unwrap();
        }
        git_ok(root, &["add", "."]).await;
        git_ok(root, &["commit", "-m", "init"]).await;
        Self { planted }
    }

    fn root(&self) -> &Path {
        &self.planted.workspace
    }

    /// Commit `edit` on a branch, and leave `main` checked out as it was.
    async fn branch_with(&self, edit: impl FnOnce(&Path)) -> (String, String) {
        let root = self.root();
        let old = git_ok(root, &["rev-parse", "main"]).await;
        git_ok(root, &["checkout", "-b", "work"]).await;
        edit(root);
        git_ok(root, &["add", "-A"]).await;
        git_ok(root, &["commit", "-m", "work"]).await;
        let new = git_ok(root, &["rev-parse", "HEAD"]).await;
        git_ok(root, &["checkout", "main"]).await;
        self.planted.reset();
        (old, new)
    }

    async fn confined<T>(&self, work: impl std::future::Future<Output = T>) -> T {
        let sandbox = enforced_for(self.root());
        with_git_sandbox(move |_| Ok(sandbox.clone()), work).await
    }

    async fn land(&self, old: &str, new: &str) -> Result<(), String> {
        self.confined(self.move_main(old, new)).await
    }

    /// [`Self::land`] with git itself unconfined.
    async fn land_unconfined(&self, old: &str, new: &str) -> Result<(), String> {
        with_checkout_policy(self.root(), self.move_main(old, new)).await
    }

    async fn move_main(&self, old: &str, new: &str) -> Result<(), String> {
        let held = lock_workspace_repo().await;
        ff_main_to_locked(&held, self.root(), new, old)
            .await
            .map(drop)
            .map_err(|e| e.to_string())
    }

    async fn assert_clean_at(&self, commit: &str) {
        let root = self.root();
        assert_eq!(git_ok(root, &["rev-parse", "HEAD"]).await, commit);
        assert_eq!(
            git_ok(root, &["symbolic-ref", "HEAD"]).await,
            "refs/heads/main"
        );
        assert_eq!(git_ok(root, &["status", "--porcelain"]).await, "");
    }
}

fn change_every_kind_of_root_entry(root: &Path) {
    std::fs::write(root.join("added.txt"), "new\n").unwrap();
    std::fs::write(root.join("edited.txt"), "new\n").unwrap();
    std::fs::remove_file(root.join("deleted.txt")).unwrap();
    write_script(&root.join("run.sh"), "exit 0");
    std::os::unix::fs::symlink("data/inner.txt", root.join("link")).unwrap();
    std::fs::create_dir_all(root.join("fresh/deep")).unwrap();
    std::fs::write(root.join("fresh/deep/file.txt"), "new\n").unwrap();
    std::fs::remove_file(root.join("becomes-folder")).unwrap();
    std::fs::create_dir(root.join("becomes-folder")).unwrap();
    std::fs::write(root.join("becomes-folder/inner.txt"), "new\n").unwrap();
    std::fs::remove_dir_all(root.join("swap")).unwrap();
    std::fs::write(root.join("swap"), "new\n").unwrap();
    std::fs::remove_dir_all(root.join("gone")).unwrap();
    std::fs::write(root.join("data/inner.txt"), "new\n").unwrap();
    std::fs::write(root.join("a, b — c.txt"), "new\n").unwrap();
}

fn assert_every_kind_landed(root: &Path) {
    let read = |name: &str| std::fs::read_to_string(root.join(name)).unwrap();
    for name in [
        "added.txt",
        "edited.txt",
        "fresh/deep/file.txt",
        "becomes-folder/inner.txt",
        "swap",
        "data/inner.txt",
        "a, b — c.txt",
    ] {
        assert_eq!(read(name), "new\n", "{name}");
    }
    let stands = |name: &str| root.join(name).symlink_metadata().is_ok();
    assert!(!stands("deleted.txt"), "the deleted file is still there");
    assert!(!stands("gone"), "the emptied folder is still there");
    assert_eq!(
        std::fs::read_link(root.join("link")).unwrap(),
        Path::new("data/inner.txt")
    );
    let mode = std::fs::metadata(root.join("run.sh"))
        .unwrap()
        .permissions();
    assert_eq!(mode.mode() & 0o111, 0o111, "the script is not executable");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_change_at_the_workspace_root_lands_whole_and_back() {
    let repo = RootRepo::new().await;
    let (old, new) = repo.branch_with(change_every_kind_of_root_entry).await;
    repo.land(&old, &new).await.unwrap();
    repo.assert_clean_at(&new).await;
    assert_every_kind_landed(repo.root());

    let tree = format!("{old}^{{tree}}");
    let undo = git_ok(
        repo.root(),
        &["commit-tree", &tree, "-p", &new, "-m", "undo"],
    )
    .await;
    repo.land(&new, &undo).await.unwrap();
    repo.assert_clean_at(&undo).await;
    let read = |name: &str| std::fs::read_to_string(repo.root().join(name)).unwrap();
    for name in [
        "edited.txt",
        "deleted.txt",
        "becomes-folder",
        "swap/inner.txt",
    ] {
        assert_eq!(read(name), "old\n", "{name}");
    }
    assert!(!repo.root().join("fresh").exists());
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_filter_the_change_adds_at_the_root_applies_and_stays_confined() {
    let repo = RootRepo::new().await;
    let filter = repo.planted.command("filter");
    git_ok(repo.root(), &["config", "filter.big.smudge", &filter]).await;
    let (old, new) = repo
        .branch_with(|root| {
            std::fs::write(root.join(".gitattributes"), "*.big filter=big\n").unwrap();
            std::fs::write(root.join("a.big"), "content\n").unwrap();
        })
        .await;
    repo.land(&old, &new).await.unwrap();
    repo.assert_clean_at(&new).await;
    repo.planted.assert_ran_confined("filter");
    let landed = std::fs::read_to_string(repo.root().join("a.big")).unwrap();
    assert_eq!(landed, "content\n");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_link_swapped_in_at_the_root_is_replaced_and_never_followed() {
    let repo = RootRepo::new().await;
    let (old, new) = repo.branch_with(change_every_kind_of_root_entry).await;
    let outside = repo.planted.program.with_file_name("outside.txt");
    std::fs::write(&outside, "outside\n").unwrap();
    for name in ["added.txt", "edited.txt"] {
        let (at, target) = (repo.root().join(name), outside.clone());
        crate::core::pinned_path::swap_hook::before_next_use(&at.clone(), move || {
            let _ = std::fs::remove_file(&at);
            std::os::unix::fs::symlink(&target, &at).unwrap();
        });
    }
    repo.land(&old, &new).await.unwrap();
    repo.assert_clean_at(&new).await;
    assert_every_kind_landed(repo.root());
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside\n");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_protected_path_stops_the_landing_before_main_moves() {
    let repo = RootRepo::new().await;
    let root = repo.root();
    let (old, _) = repo
        .branch_with(|root| std::fs::write(root.join("added.txt"), "new\n").unwrap())
        .await;
    let blob = git_ok(root, &["rev-parse", "main:edited.txt"]).await;
    let entry = format!("100644,{blob},.lucidos/protected");
    git_ok(root, &["checkout", "work"]).await;
    git_ok(root, &["update-index", "--add", "--cacheinfo", &entry]).await;
    git_ok(root, &["commit", "-m", "protected"]).await;
    let new = git_ok(root, &["rev-parse", "HEAD"]).await;
    git_ok(root, &["checkout", "-f", "main"]).await;
    repo.planted.reset();

    let why = repo.land(&old, &new).await.unwrap_err();
    assert!(why.contains(".lucidos/protected"), "{why}");
    repo.assert_clean_at(&old).await;
    assert!(!root.join("added.txt").exists());
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn reattaching_main_restores_the_workspace_root() {
    for unmerged in [false, true] {
        let repo = RootRepo::new().await;
        let root = repo.root();
        let (_, new) = repo.branch_with(change_every_kind_of_root_entry).await;
        git_ok(root, &["merge", "--ff-only", "work"]).await;
        if unmerged {
            git_ok(root, &["checkout", "-b", "side", "main~1"]).await;
            std::fs::write(root.join("edited.txt"), "side\n").unwrap();
            git_ok(root, &["commit", "-am", "side"]).await;
            git_ok(root, &["checkout", "--detach"]).await;
            let merge = git_cmd(&["merge", "main"], root).await.unwrap();
            assert!(!merge.status.success());
        } else {
            git_ok(root, &["checkout", "--detach", "main~1"]).await;
            std::fs::write(root.join("edited.txt"), "half\n").unwrap();
            std::fs::remove_file(root.join("becomes-folder")).unwrap();
        }
        repo.confined(ensure_head_on_main(&held_for_test(), root))
            .await;
        repo.assert_clean_at(&new).await;
        assert_every_kind_landed(root);
    }
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn following_origin_brings_in_a_change_at_the_workspace_root() {
    let repo = RootRepo::new().await;
    let root = repo.root();
    let origin = repo.planted.program.with_file_name("origin.git");
    let origin = origin.to_str().unwrap();
    git_ok(root, &["init", "--bare", "-b", "main", origin]).await;
    git_ok(root, &["remote", "add", "origin", origin]).await;
    git_ok(root, &["push", "origin", "main"]).await;
    let (old, new) = repo.branch_with(change_every_kind_of_root_entry).await;
    git_ok(root, &["push", "origin", "work:main"]).await;

    let base = repo.confined(detect_origin_default_branch(root)).await;
    assert_eq!(base.unwrap().as_deref(), Some("origin/main"));
    // INVARIANT: Only Landlock guards the root folder. Seatbelt lets git write every file.
    let guarded = cfg!(target_os = "linux");
    repo.assert_clean_at(if guarded { &old } else { &new })
        .await;

    let locks = MainLocks::private_for_test();
    let followed = repo.confined(follow_origin_main(locks, root)).await;
    assert!(
        match &followed {
            FollowOutcome::Followed { to, .. } => guarded && *to == new,
            FollowOutcome::UpToDate => !guarded,
            _ => false,
        },
        "{followed:?}"
    );
    repo.assert_clean_at(&new).await;
    assert_every_kind_landed(root);
}

/// The filter runs in the sandbox and learns where git stages the files. Here the
/// swap comes from the test, just before the engine reads the staged file.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_link_swapped_in_where_git_stages_is_never_followed() {
    let repo = RootRepo::new().await;
    let program = &repo.planted.program;
    let (smudge, note) = (
        program.with_file_name("smudge.sh"),
        program.with_file_name("notes").join("index"),
    );
    let body = format!("echo \"$GIT_INDEX_FILE\" > '{}'\ncat", note.display());
    write_script(&smudge, &body);
    let smudge = smudge.to_str().unwrap();
    git_ok(repo.root(), &["config", "filter.big.smudge", smudge]).await;
    let (old, new) = repo
        .branch_with(|root| {
            std::fs::write(root.join(".gitattributes"), "*.big filter=big\n").unwrap();
            std::fs::write(root.join("a.big"), "content\n").unwrap();
        })
        .await;
    let private = program.with_file_name("private");
    std::fs::create_dir(&private).unwrap();
    std::fs::write(private.join("a.big"), "private\n").unwrap();
    let landed = repo.root().join("a.big");
    crate::core::pinned_path::swap_hook::before_next_use(&landed, move || {
        let index = std::fs::read_to_string(&note).unwrap();
        let files = Path::new(index.trim_end()).with_file_name("files");
        std::fs::rename(&files, files.with_file_name("moved")).unwrap();
        std::os::unix::fs::symlink(&private, &files).unwrap();
    });

    repo.land_unconfined(&old, &new).await.unwrap();

    assert_eq!(std::fs::read_to_string(&landed).unwrap(), "content\n");
    repo.assert_clean_at(&new).await;
}

#[tokio::test]
async fn landing_what_is_already_staged_keeps_a_later_edit_at_the_root() {
    let repo = RootRepo::new().await;
    let root = repo.root();
    let (old, new) = repo
        .branch_with(|root| std::fs::write(root.join("edited.txt"), "new\n").unwrap())
        .await;
    std::fs::write(root.join("edited.txt"), "new\n").unwrap();
    git_ok(root, &["add", "edited.txt"]).await;
    std::fs::write(root.join("edited.txt"), "new\nmine\n").unwrap();

    repo.land_unconfined(&old, &new).await.unwrap();

    assert_eq!(git_ok(root, &["rev-parse", "HEAD"]).await, new);
    let kept = std::fs::read_to_string(root.join("edited.txt")).unwrap();
    assert_eq!(kept, "new\nmine\n");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_new_folder_is_looked_for_in_the_checkout() {
    let name = "tests";
    assert!(Path::new(name).is_dir(), "this process has no such folder");
    let repo = RootRepo::new().await;
    let (old, new) = repo
        .branch_with(|root| {
            std::fs::create_dir(root.join(name)).unwrap();
            std::fs::write(root.join(name).join("new.txt"), "new\n").unwrap();
        })
        .await;
    let alone = git_alone_cannot_write(repo.root(), &old, &new);
    assert_eq!(with_checkout_policy(repo.root(), alone).await, Ok(true));
}

#[tokio::test]
async fn an_engine_commit_starts_no_automatic_maintenance() {
    let planted = PlantedRepo::new().await;
    let git_dir = planted.repo.join(".git");
    std::os::unix::fs::symlink(".", git_dir.join("worktrees")).unwrap();
    planted.git(&["config", "maintenance.auto", "true"]).await;
    planted.git(&["config", "gc.auto", "1"]).await;
    let trace = planted.repo.parent().unwrap().join("notes/trace2.json");
    std::fs::write(planted.repo.join("next.txt"), "next\n").unwrap();
    planted.git(&["add", "next.txt"]).await;

    let trace_env = trace.as_os_str().to_os_string();
    let out = git_cmd_env(
        &["commit", "-m", "next"],
        &planted.repo,
        &[("GIT_TRACE2_EVENT", trace_env.as_os_str())],
    )
    .await
    .unwrap();

    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let events = std::fs::read_to_string(&trace).unwrap();
    let maintenance = events
        .lines()
        .filter(|line| line.contains("\"event\":\"child_start\""))
        .find(|line| line.contains("\"maintenance\"") || line.contains("\"gc\""));
    assert_eq!(
        maintenance, None,
        "the commit started automatic maintenance"
    );
    for kept in ["objects", "refs", "hooks"] {
        assert!(git_dir.join(kept).is_dir(), "{kept} is gone");
    }
}
