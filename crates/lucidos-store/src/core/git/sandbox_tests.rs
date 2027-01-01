use super::test_support::{enforced_for, PlantedRepo};
use super::*;
use crate::core::agent_sandbox::{GitSandbox, Sandbox};

#[tokio::test]
async fn a_process_without_a_git_sandbox_refuses_git() {
    let refused = sandbox::installed(None).await.unwrap_err();
    assert!(refused.contains("no git sandbox"), "{refused}");
}

#[tokio::test]
async fn a_refused_sandbox_is_an_error_and_starts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let refused = with_git_sandbox(
        |_| Err("no sandbox on this machine".to_string()),
        git_cmd(&["init"], dir.path()),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("no sandbox on this machine"), "{refused}");
    assert!(!dir.path().join(".git").exists());
}

#[test]
fn git_keeps_host_tokens_and_loses_every_other_inherited_secret() {
    let inherited = [
        "GITHUB_TOKEN",
        "OPENAI_API_KEY",
        "gitlab_token",
        "AWS_SECRET",
    ];
    let withheld: Vec<_> = sandbox::without_host_tokens(inherited.into_iter()).collect();
    assert_eq!(withheld, ["OPENAI_API_KEY", "AWS_SECRET",]);
}

const ENV_CHILD: &str = "LUCIDOS_TEST_GIT_ENV_REPO";

#[tokio::test]
async fn a_program_git_starts_sees_no_inherited_secret() {
    if let Some(repo) = std::env::var_os(ENV_CHILD) {
        crate::core::inherited_secret_env();
        std::env::set_var("REPLACED_API_KEY", "the-users-saved-value");
        git_cmd(&["status"], Path::new(&repo)).await.unwrap();
        return;
    }
    let planted = PlantedRepo::new().await;
    let record = planted.repo.join(".git/environment");
    std::fs::write(
        &planted.program,
        format!("#!/bin/sh\nenv > '{}'\n", record.display()),
    )
    .unwrap();
    planted
        .git(&["config", "core.fsmonitor", &planted.command("fsmonitor")])
        .await;
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture"])
        .arg("core::git::sandbox_tests::a_program_git_starts_sees_no_inherited_secret")
        .env(ENV_CHILD, &planted.repo)
        .env("OPENAI_API_KEY", "inherited-provider-key")
        .env("REPLACED_API_KEY", "inherited-value")
        .env("GITHUB_TOKEN", "inherited-host-token")
        .env("DATABASE_URL", "postgres://engine:secret@h/d")
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stdout)
    );
    let seen = std::fs::read_to_string(&record).unwrap();
    assert!(!seen.contains("inherited-provider-key"), "{seen}");
    assert!(!seen.contains("engine:secret"), "{seen}");
    assert!(seen.contains("GITHUB_TOKEN=inherited-host-token"), "{seen}");
    assert!(
        seen.contains("REPLACED_API_KEY=the-users-saved-value"),
        "{seen}"
    );
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn programs_a_repository_names_run_inside_the_sandbox() {
    let planted = PlantedRepo::new().await;
    let sandbox = enforced_for(&planted.workspace);
    let repo = &planted.repo;
    let run = |args: &'static [&'static str]| {
        let sandbox = sandbox.clone();
        async move {
            with_git_sandbox(move |_| Ok(sandbox.clone()), git_ran_ok(args, repo))
                .await
                .unwrap_or_else(|e| panic!("git {args:?}: {e}"))
        }
    };

    let monitor = planted.command("fsmonitor");
    planted.git(&["config", "core.fsmonitor", &monitor]).await;
    planted.reset();
    run(&["status"]).await;
    planted.assert_ran_confined("fsmonitor");
    planted.git(&["config", "--unset", "core.fsmonitor"]).await;

    let filter = planted.command("filter");
    planted
        .git(&["config", "filter.planted.clean", &filter])
        .await;
    planted
        .git(&["config", "filter.planted.smudge", &filter])
        .await;
    std::fs::write(repo.join(".gitattributes"), "*.bin filter=planted\n").unwrap();
    std::fs::write(repo.join("a.bin"), "payload\n").unwrap();
    planted.reset();
    run(&["add", "."]).await;
    planted.assert_ran_confined("filter");
    assert_eq!(
        String::from_utf8(git_cmd(&["show", ":a.bin"], repo).await.unwrap().stdout).unwrap(),
        "payload\n",
        "the filter's output is what git stored"
    );

    let hook = repo.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        format!("#!/bin/sh\nexec {}\n", planted.command("hook")),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    planted.reset();
    run(&["commit", "-m", "with a hook"]).await;
    planted.assert_ran_confined("hook");
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn a_call_writes_beyond_the_policy_only_where_it_opens() {
    let planted = PlantedRepo::new().await;
    let sandbox = enforced_for(&planted.workspace);
    let snapshots = planted.workspace.join(".lucidos/review-snapshots");
    let (one, two) = (snapshots.join("one"), snapshots.join("two"));
    for dir in [&one, &two] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let add = |target: PathBuf, opened: Option<PathBuf>| {
        let sandbox = sandbox.clone();
        let repo = planted.repo.clone();
        async move {
            let target = target.to_string_lossy().into_owned();
            let call = GitCall {
                opening: opened
                    .as_deref()
                    .map_or(Opening::Nothing, Opening::Writable),
                ..GitCall::default()
            };
            let args = ["worktree", "add", "--detach", &target, "HEAD"];
            with_git_sandbox(
                move |_| Ok(sandbox.clone()),
                git_cmd_call(&args, &repo, call),
            )
            .await
            .unwrap()
        }
    };
    let opened = add(one.clone(), Some(one.clone())).await;
    assert!(
        opened.status.success(),
        "{}",
        String::from_utf8_lossy(&opened.stderr)
    );
    assert!(one.join("seed.txt").is_file());
    assert!(!add(two.clone(), Some(one)).await.status.success());
    assert!(!two.join("seed.txt").exists());
}

#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn git_writes_its_output_to_a_file_the_sandbox_hides() {
    let planted = PlantedRepo::new().await;
    let hidden = planted.workspace.join("hidden");
    std::fs::create_dir(&hidden).unwrap();
    let mut policy = crate::core::agent_sandbox::policy_for(&planted.workspace);
    policy.hidden.push(hidden.clone());
    enforced_for(&planted.workspace);
    let sandbox = Sandbox::enforced_for_test(policy);
    let bundle = hidden.join("0.bundle");
    let call = GitCall {
        stdout: Some(std::fs::File::create(&bundle).unwrap()),
        ..GitCall::default()
    };
    let args = ["bundle", "create", "-", "refs/heads/main"];
    let out = with_git_sandbox(
        move |_| Ok(sandbox.clone()),
        git_cmd_call(&args, &planted.repo, call),
    )
    .await
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    git_ran_ok(
        &["bundle", "verify", bundle.to_str().unwrap()],
        &planted.repo,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn an_unmanaged_database_socket_refuses_git() {
    let pool = sqlx::PgPool::connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap();
    pool.close().await;
    let sandbox = GitSandbox::new(
        pool,
        PathBuf::from("/nonexistent"),
        "postgres://u@/d?host=/tmp/elsewhere".to_string(),
        false,
    );
    let refused = sandbox.resolve().await.unwrap_err().to_string();
    assert!(refused.contains("gateway-managed"), "{refused}");
}

/// libgit2 cannot open this repository, so the `git` program writes it.
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn shared_knowhow_the_git_program_writes_stays_inside_the_sandbox() {
    use crate::core::agent_sandbox::{policy_from, PolicyInputs};
    let planted = PlantedRepo::new().await;
    enforced_for(&planted.workspace);
    let user_dir = planted.workspace.parent().unwrap().join("user");
    std::fs::create_dir_all(user_dir.join("knowhow")).unwrap();
    std::fs::create_dir(user_dir.join("private")).unwrap();
    std::fs::write(user_dir.join("knowhow/a.md"), "edit").unwrap();
    let filter = planted.command("filter");
    for args in [
        &["init", "-q", "--object-format=sha256"][..],
        &["config", "filter.planted.clean", &filter],
    ] {
        git_ran_ok(args, &user_dir).await.unwrap();
    }
    std::fs::write(user_dir.join(".git/info/attributes"), "*.md filter=planted").unwrap();
    planted.reset();
    let sandbox = Sandbox::enforced_for_test(policy_from(&PolicyInputs {
        lucidos_home: Some(user_dir.clone()),
        data_dirs: Vec::new(),
        workspaces: vec![planted.workspace.clone()],
    }));
    let held = crate::core::repository_lock::lock_workspace_repo().await;
    let target = crate::core::contained_path::pin_contained(&user_dir, "knowhow/a.md").unwrap();

    let commit = crate::core::user_dir::commit_change(&user_dir, &held, &target, "add");
    with_git_sandbox(move |_| Ok(sandbox.clone()), commit)
        .await
        .unwrap();

    planted.assert_ran_confined("filter");
    let stored = git_cmd(&["show", "HEAD:knowhow/a.md"], &user_dir).await;
    assert_eq!(stored.unwrap().stdout, b"edit");
}
