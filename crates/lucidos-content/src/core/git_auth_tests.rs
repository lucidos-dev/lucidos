use super::*;
use crate::test_support::{seed_credential, setup_test_db, teardown_test_db};

const HTTPS: CredentialType = CredentialType::USER_PASS_PLAINTEXT;

fn credential(auth_type: AuthType, auth_value: &str) -> Credential {
    let mut credential = Credential::fixture("example-git", auth_type, auth_value);
    credential.base_urls = vec!["https://github.com".to_string()];
    credential
}

#[test]
fn a_rotated_reference_changes_the_retry_revision_without_a_row_edit() {
    let row = credential(AuthType::Bearer, "op://example/git/token");
    let revision = |value| {
        StoredGitCredential::entries_from_credential(row.clone(), value)
            .remove(0)
            .revision
    };
    assert_eq!(revision("first-token"), revision("first-token"));
    assert_ne!(revision("first-token"), revision("next-token"));
    assert!(!revision("first-token").contains("first-token"));
}

fn only_entry(credential: Credential) -> Option<StoredGitCredential> {
    let value = credential.stored_value().to_string();
    let mut entries = StoredGitCredential::entries_from_credential(credential, &value);
    assert!(entries.len() <= 1, "the fixture declares one base URL");
    entries.pop()
}

fn stored(base_url: &str, username: Option<&str>, secret: &str) -> StoredGitCredential {
    StoredGitCredential {
        revision: "fixture".into(),
        service_name: "example-git".to_string(),
        base_url: base_url.to_string(),
        username: username.map(str::to_string),
        secret: secret.to_string(),
    }
}

fn resolved(entries: Vec<StoredGitCredential>) -> GitCredentials {
    let mut entries = entries;
    entries.sort_by_key(|e| std::cmp::Reverse(e.base_url.len()));
    GitCredentials { entries }
}

#[test]
fn protected_fetch_uses_only_the_scoped_clone_forms() {
    let token = stored("https://example.org/team", None, "token");
    let pair = stored("https://example.org/team/repo", Some("reader"), "pw");
    let credentials = resolved(vec![token, pair]);
    let forms = |url| {
        credentials
            .for_url(url)
            .map(|row| row.https_forms().collect::<Vec<_>>())
    };
    assert_eq!(
        forms("https://example.org/team/repo"),
        Some(vec![("reader", "pw")])
    );
    assert_eq!(
        forms("https://example.org/team/other"),
        Some(vec![(TOKEN_USERNAME, "token"), ("token", "")])
    );
    assert_eq!(forms("https://example.org/team2"), None);
    assert_eq!(forms("https://example.org:8443/team"), None);
}

#[test]
fn ssh_round_offers_only_the_agent() {
    let plan = credential_plan(CredentialType::SSH_KEY, StoredKind::Token);
    assert_eq!(plan, vec![CredentialSource::SshAgent]);
}

#[test]
fn username_round_is_answered_before_the_key_round() {
    let plan = credential_plan(CredentialType::USERNAME, StoredKind::None);
    assert_eq!(plan, vec![CredentialSource::Username]);
}

#[test]
fn a_stored_token_is_offered_in_both_forms_then_the_helper() {
    let plan = credential_plan(HTTPS, StoredKind::Token);
    assert_eq!(
        plan,
        vec![
            CredentialSource::StoredAsPassword,
            CredentialSource::StoredAsUsername,
            CredentialSource::Helper,
        ]
    );
}

#[test]
fn a_stored_pair_is_offered_only_as_a_password() {
    let plan = credential_plan(HTTPS, StoredKind::UserPass);
    assert_eq!(
        plan,
        vec![CredentialSource::StoredAsPassword, CredentialSource::Helper]
    );
}

#[test]
fn https_round_with_nothing_stored_goes_straight_to_the_helper() {
    let plan = credential_plan(HTTPS, StoredKind::None);
    assert_eq!(plan, vec![CredentialSource::Helper]);
}

#[test]
fn default_round_offers_anonymous_last() {
    let plan = credential_plan(HTTPS | CredentialType::DEFAULT, StoredKind::Token);
    assert_eq!(
        plan,
        vec![
            CredentialSource::StoredAsPassword,
            CredentialSource::StoredAsUsername,
            CredentialSource::Helper,
            CredentialSource::Anonymous,
        ]
    );
}

#[test]
fn a_source_the_remote_did_not_ask_for_is_never_offered() {
    let plan = credential_plan(CredentialType::SSH_KEY, StoredKind::Token);
    assert!(!plan.contains(&CredentialSource::StoredAsPassword));
    assert!(!plan.contains(&CredentialSource::StoredAsUsername));
    assert!(!plan.contains(&CredentialSource::Helper));
}

#[test]
fn every_source_is_offered_once_and_then_the_plan_is_spent() {
    let plan = credential_plan(HTTPS | CredentialType::DEFAULT, StoredKind::Token);
    let mut tried = 0u8;
    let offered: Vec<_> = std::iter::from_fn(|| next_untried(&plan, &mut tried)).collect();
    assert_eq!(offered, plan);
    assert_eq!(next_untried(&plan, &mut tried), None);
}

#[test]
fn a_consumer_that_rejects_everything_terminates() {
    let plan = credential_plan(
        HTTPS | CredentialType::SSH_KEY | CredentialType::USERNAME | CredentialType::DEFAULT,
        StoredKind::Token,
    );
    let mut tried = 0u8;
    let mut rounds = 0;
    while rounds < 100 {
        match next_untried(&plan, &mut tried) {
            Some(_) => rounds += 1,
            None => break,
        }
    }
    assert_eq!(rounds, plan.len(), "each source is offered exactly once");
    assert_eq!(next_untried(&plan, &mut tried), None, "and never again");
}

#[test]
fn a_source_that_fails_locally_falls_through_to_the_next() {
    let plan = credential_plan(HTTPS, StoredKind::Token);
    let mut tried = 0u8;
    let mut offered = Vec::new();
    let picked = first_working(&plan, &mut tried, |source| {
        offered.push(source);
        match source {
            CredentialSource::Helper => Ok("helper"),
            _ => Err(()),
        }
    })
    .expect("the helper answers");
    assert_eq!(picked, "helper");
    assert_eq!(offered, plan, "each earlier source was tried first");
}

#[test]
fn every_source_failing_locally_ends_in_one_auth_error() {
    let plan = credential_plan(HTTPS | CredentialType::DEFAULT, StoredKind::Token);
    let mut tried = 0u8;
    let err =
        first_working(&plan, &mut tried, |_| Err::<(), ()>(())).expect_err("nothing can answer");
    assert_eq!(err.code(), git2::ErrorCode::Auth);
    assert!(is_auth_failure(&err), "so the friendly mapping applies");
    assert_eq!(
        next_untried(&plan, &mut tried),
        None,
        "and the plan is spent, so libgit2 cannot loop"
    );
}

#[test]
fn an_empty_plan_is_spent_immediately() {
    let mut tried = 0u8;
    assert_eq!(next_untried(&[], &mut tried), None);
}

#[test]
fn a_bearer_or_api_key_credential_is_a_bare_token() {
    for auth_type in [AuthType::Bearer, AuthType::ApiKey] {
        let entry = only_entry(credential(auth_type, "ghp-secret")).expect("a usable credential");
        assert_eq!(entry.username, None, "{auth_type}");
        assert_eq!(entry.secret, "ghp-secret");
        assert_eq!(entry.kind(), StoredKind::Token);
    }
}

#[test]
fn a_stored_secret_keeps_the_whitespace_the_user_stored() {
    let entry =
        only_entry(credential(AuthType::Bearer, " pw with ends ")).expect("a usable credential");
    assert_eq!(entry.secret, " pw with ends ");

    let entry = only_entry(credential(AuthType::Basic, "alice: pw with ends "))
        .expect("a usable credential");
    assert_eq!(entry.username.as_deref(), Some("alice"));
    assert_eq!(entry.secret, " pw with ends ");
}

#[test]
fn a_basic_credential_splits_on_the_first_colon() {
    let entry =
        only_entry(credential(AuthType::Basic, "alice:pw:with")).expect("a usable credential");
    assert_eq!(entry.username.as_deref(), Some("alice"));
    assert_eq!(entry.secret, "pw:with", "a colon in the password survives");
    assert_eq!(entry.kind(), StoredKind::UserPass);
}

#[test]
fn a_basic_credential_without_a_colon_reads_as_a_token() {
    let entry = only_entry(credential(AuthType::Basic, "ghp-secret")).expect("a usable credential");
    assert_eq!(entry.username, None);
    assert_eq!(entry.kind(), StoredKind::Token);
}

#[test]
fn a_password_credential_reads_its_json_pair() {
    let entry = only_entry(credential(
        AuthType::Password,
        r#"{"username":"alice","password":"pw"}"#,
    ))
    .expect("a usable credential");
    assert_eq!(entry.username.as_deref(), Some("alice"));
    assert_eq!(entry.secret, "pw");
    assert_eq!(entry.kind(), StoredKind::UserPass);
}

#[test]
fn a_credential_carrying_nothing_a_clone_can_present_is_skipped() {
    for (auth_type, auth_value) in [
        (AuthType::OauthClient, r#"{"client_id":"x"}"#),
        (AuthType::EmailPassword, "alice@example.com:pw"),
        (AuthType::Unknown, "whatever"),
        (AuthType::Bearer, "   "),
        (AuthType::Basic, "alice:"),
        (AuthType::Password, "not json"),
        (AuthType::Password, r#"{"username":"alice"}"#),
    ] {
        assert_eq!(
            only_entry(credential(auth_type, auth_value)),
            None,
            "{auth_type} / {auth_value}"
        );
    }
}

#[test]
fn a_credential_declaring_two_hosts_is_offered_at_both_and_no_third() {
    let mut row = credential(AuthType::Bearer, "ghp-secret");
    row.base_urls = vec![
        "https://github.com".to_string(),
        "https://git.example.com".to_string(),
    ];
    let credentials = resolved(StoredGitCredential::entries_from_credential(
        row,
        "ghp-secret",
    ));

    for host in ["https://github.com", "https://git.example.com"] {
        assert_eq!(
            credentials
                .for_url(&format!("{host}/example-org/example-repo.git"))
                .map(|c| c.secret.as_str()),
            Some("ghp-secret"),
            "{host}"
        );
    }
    assert!(credentials
        .for_url("https://git.evil.test/example-org/example-repo.git")
        .is_none());
}

#[test]
fn the_narrowest_scope_wins_when_two_credentials_match() {
    let credentials = resolved(vec![
        stored("https://github.com", None, "host-wide"),
        stored("https://github.com/example-org", None, "org-only"),
    ]);
    assert_eq!(
        credentials
            .for_url("https://github.com/example-org/example-repo.git")
            .map(|c| c.secret.as_str()),
        Some("org-only")
    );
    assert_eq!(
        credentials
            .for_url("https://github.com/other-org/example-repo.git")
            .map(|c| c.secret.as_str()),
        Some("host-wide")
    );
}

#[test]
fn a_redirect_to_another_host_is_offered_no_stored_credential() {
    let credentials = resolved(vec![stored("https://github.com", None, "ghp-secret")]);

    let (plan, entry) = plan_for(
        "https://github.com/example-org/example-repo.git",
        HTTPS,
        &credentials,
    );
    assert_eq!(entry.map(|e| e.secret.as_str()), Some("ghp-secret"));
    assert!(plan.contains(&CredentialSource::StoredAsPassword));

    let (plan, entry) = plan_for(
        "https://redirect-target.example/example-org/example-repo.git",
        HTTPS,
        &credentials,
    );
    assert_eq!(entry, None, "the redirected host was never scoped");
    assert_eq!(plan, vec![CredentialSource::Helper]);
}

#[test]
fn a_stored_credential_is_never_offered_to_another_host() {
    let credentials = resolved(vec![stored("https://github.com", None, "ghp-secret")]);
    for url in [
        "https://gitlab.com/example-org/example-repo.git",
        "https://bitbucket.org/example-org/example-repo.git",
        "https://example-github-mirror.example.com/example-org/example-repo.git",
        "https://notgithub.com/example-org/example-repo.git",
        "http://github.com/example-org/example-repo.git",
        "ssh://git@github.com/example-org/example-repo.git",
        "git@github.com:example-org/example-repo.git",
    ] {
        assert_eq!(credentials.for_url(url), None, "{url}");
    }
}

#[test]
fn no_credential_at_all_matches_nothing() {
    assert_eq!(
        GitCredentials::none().for_url("https://github.com/example-org/example-repo.git"),
        None
    );
}

#[test]
fn the_base_url_hint_keeps_the_host_and_drops_the_rest() {
    for (url, expected) in [
        (
            "https://github.com/example-org/example-repo.git",
            Some("https://github.com"),
        ),
        (
            "https://GitHub.Example.IO:8443/example-org/repo.git",
            Some("https://github.example.io:8443"),
        ),
        (
            "https://x-access-token:secret-value@github.com/example-org/repo.git",
            Some("https://github.com"),
        ),
        ("git@github.com:example-org/example-repo.git", None),
    ] {
        assert_eq!(credential_base_url_hint(url).as_deref(), expected, "{url}");
    }
}

fn auth_error() -> git2::Error {
    git2::Error::new(
        git2::ErrorCode::Auth,
        git2::ErrorClass::Http,
        "remote authentication required but no callback set",
    )
}

#[test]
fn an_auth_failure_names_the_url_and_the_fix() {
    let url = "https://github.com/example-org/example-repo.git";
    let message = describe_clone_failure(url, &auth_error(), None);
    assert!(message.contains(url), "{message}");
    assert!(message.contains("private or internal"), "{message}");
    assert!(message.contains("Settings, Credentials"), "{message}");
    assert!(
        message.contains("Base URL https://github.com"),
        "the exact scope to register: {message}"
    );
    assert!(message.contains("ssh-agent"), "{message}");
    assert!(
        !message.contains("class=Http"),
        "the raw libgit2 text must not survive: {message}"
    );
}

#[test]
fn a_rejected_credential_says_which_one_was_presented() {
    let message = describe_clone_failure(
        "https://github.com/example-org/example-repo.git",
        &auth_error(),
        Some("example-git"),
    );
    assert!(message.contains("example-git"), "{message}");
    assert!(message.contains("rejected"), "{message}");
}

#[test]
fn an_ssh_failure_recommends_ssh_agent_and_no_credential() {
    for url in [
        "git@github.com:example-org/example-repo.git",
        "ssh://git@github.example.io/example-org/example-repo.git",
    ] {
        let message = describe_clone_failure(url, &auth_error(), None);
        assert!(message.contains("ssh-agent"), "{message}");
        assert!(!message.contains("Settings"), "{message}");
    }
}

#[test]
fn an_inline_credential_is_stripped_from_the_failure() {
    let message = describe_clone_failure(
        "https://x-access-token:secret-value@github.com/example-org/example-repo.git",
        &auth_error(),
        None,
    );
    assert!(!message.contains("secret-value"), "{message}");
    assert!(
        message.contains("github.com/example-org/example-repo.git"),
        "the user still has to recognise which repo failed: {message}"
    );
}

#[test]
fn a_url_carrying_no_secret_is_left_alone() {
    for url in [
        "https://github.com/example-org/example-repo.git",
        "git@github.com:example-org/example-repo.git",
        "ssh://git@github.com/example-org/example-repo.git",
        "file:///tmp/example-repo",
    ] {
        assert_eq!(redacted(url), url);
    }
}

/// Nothing listens there, so a clone of it fails at once.
const REFUSING_REMOTE: &str = "http://127.0.0.1:1/example-repo.git";

#[test]
fn a_clone_failure_never_echoes_a_stored_secret() {
    let scratch = tempfile::TempDir::new().unwrap();
    let access = CloneAccess {
        credentials: resolved(vec![stored("http://127.0.0.1:1", None, "secret-value")]),
        ..CloneAccess::unconfined()
    };
    let into = scratch.path().join("clone");
    let Err(message) = shallow_clone(scratch.path(), REFUSING_REMOTE, None, &into, &access) else {
        panic!("cloning from a closed port must fail");
    };
    assert!(!message.contains("secret-value"), "{message}");
}

#[test]
fn a_local_source_is_told_from_a_remote() {
    let local = |url: &str| local_source(url).unwrap();
    for (url, path) in [
        ("file:///srv/repo.git", "/srv/repo.git"),
        ("FILE:///srv/my%20repo", "/srv/my repo"),
        ("file://localhost/srv/repo", "/srv/repo"),
        ("/srv/repo:v2", "/srv/repo:v2"),
    ] {
        assert_eq!(local(url).as_deref(), Some(Path::new(path)), "{url}");
    }
    let relative = local("-repo/.git").unwrap();
    assert!(relative.is_absolute() && relative.ends_with("-repo/.git"));
    for url in [
        "https://github.com/example-org/example-repo.git",
        "git@github.com:example-org/example-repo.git",
        "ssh://git@github.com/example-org/example-repo.git",
        "host:repo",
    ] {
        assert_eq!(local(url), None, "{url}");
    }
}

#[test]
fn a_local_clone_takes_a_branch_and_never_reads_it_as_an_option() {
    let scratch = tempfile::TempDir::new().unwrap();
    let origin = scratch.path().join("my origin");
    seeded_origin(&origin);
    let repo = git2::Repository::open(&origin).unwrap();
    let head = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("side", &head, false).unwrap();
    let clone = |branch: &str, name: &str| {
        shallow_clone(
            scratch.path(),
            &format!("file://{}/my%20origin", scratch.path().display()),
            Some(branch),
            &scratch.path().join(name),
            &CloneAccess::unconfined(),
        )
    };
    let cloned = clone("side", "one").unwrap();
    assert_eq!(cloned.head().unwrap().shorthand().unwrap(), "side");
    let planted = scratch.path().join("planted");
    let option = format!("--upload-pack=touch {}", planted.display());
    assert!(clone(&option, "two").is_err());
    assert!(!planted.exists());
    assert!(clone("missing", "three").is_err());
}

#[test]
fn a_local_clone_fails_where_git_has_no_sandbox() {
    let scratch = tempfile::TempDir::new().unwrap();
    let url = seeded_origin(&scratch.path().join("origin"));
    let access = CloneAccess {
        git: Err("no sandbox on this machine".to_string()),
        ..CloneAccess::unconfined()
    };
    let into = scratch.path().join("clone");
    let refused = shallow_clone(scratch.path(), &url, None, &into, &access).map(drop);
    assert_eq!(refused, Err("no sandbox on this machine".to_string()));
    assert!(!into.exists());
}

/// The clear refusal comes first, so this goes below it. An agent can change a
/// repository between that check and the clone.
#[cfg(unix)]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn confined_clone_reads_no_private_folder() {
    use lucidos_store::core::git::test_support::{enforced_for, PrivateRepos};
    let workspace = tempfile::TempDir::new().unwrap();
    let repos = PrivateRepos::new(workspace.path()).await;
    let git = ResolvedGit::under(enforced_for(workspace.path()));
    let into = workspace.path().join(".lucidos/tmp");
    let limit = Duration::from_secs(30);
    let clone = |source: &Path, branch, name: &str| {
        clone_local(source, branch, &into.join(name), &git, limit).map(drop)
    };
    let unconfined = ResolvedGit::under(crate::core::agent_sandbox::Sandbox::unsandboxed());
    for (shape, repo) in &repos.reaching {
        let leaked = into.join(format!("{shape}-unconfined"));
        clone_local(repo, None, &leaked, &unconfined, limit).unwrap();
        assert!(leaked.join("manifest.toml").exists(), "{shape}");
        assert!(clone(repo, None, shape).is_err(), "{shape}");
        assert!(!into.join(shape).join("manifest.toml").exists(), "{shape}");
    }
    clone(&repos.open, None, "open").unwrap();
    clone(&repos.open, Some("main"), "open-main").unwrap();
    assert!(into.join("open/manifest.toml").is_file());
    assert!(into.join("open-main/manifest.toml").is_file());
}

#[test]
fn a_non_auth_failure_keeps_its_own_text() {
    let err = git2::Error::new(
        git2::ErrorCode::NotFound,
        git2::ErrorClass::Repository,
        "repository 'https://github.com/example-org/nope.git' not found",
    );
    let message = describe_clone_failure(
        "https://github.com/example-org/nope.git",
        &err,
        Some("example-git"),
    );
    assert!(message.contains("not found"), "{message}");
    assert!(
        !message.contains("Authentication required"),
        "a missing repo must not be reported as an auth problem: {message}"
    );
}

#[test]
fn an_ssh_auth_failure_is_recognised_too() {
    let err = git2::Error::new(
        git2::ErrorCode::Auth,
        git2::ErrorClass::Ssh,
        "authentication required",
    );
    let message = describe_clone_failure("git@github.com:example-org/example-repo.git", &err, None);
    assert!(message.contains("Authentication required"), "{message}");
}

fn seeded_origin(dir: &Path) -> String {
    let repo = git2::Repository::init(dir).unwrap();
    std::fs::write(dir.join("README.md"), "hello").unwrap();
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = git2::Signature::now("Lucidos Test", "test@example.com").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "seed", &tree, &[])
        .unwrap();
    format!("file://{}", dir.display())
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_local_clone_stays_deep_and_still_succeeds() {
    let scratch = tempfile::TempDir::new().unwrap();
    let url = seeded_origin(&scratch.path().join("origin"));
    let target = scratch.path().join("clone");
    let cloned = shallow_clone(
        scratch.path(),
        &url,
        None,
        &target,
        &CloneAccess::unconfined(),
    )
    .expect("local clone succeeds");
    drop(cloned);
    assert!(target.join("README.md").is_file());
}

fn silent_remote() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            held.extend(stream);
        }
    });
    format!("http://127.0.0.1:{port}/example-repo.git")
}

#[test]
fn a_bounded_clone_of_a_silent_remote_times_out_without_pinning_the_runtime() {
    let url = silent_remote();
    let scratch = tempfile::TempDir::new().unwrap();
    let target = scratch.path().join("clone");
    let (done, outcome) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = rt.block_on(async {
            let ticks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counter = ticks.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            });
            let started = Instant::now();
            let result = shallow_clone_within(
                scratch.path(),
                &url,
                None,
                &target,
                &CloneAccess::unconfined(),
                Duration::from_secs(1),
            )
            .await;
            let ticks = ticks.load(std::sync::atomic::Ordering::Relaxed);
            (result, ticks, started.elapsed())
        });
        rt.shutdown_background();
        let _ = done.send(result);
    });

    let (result, ticks, elapsed) = outcome
        .recv_timeout(Duration::from_secs(20))
        .expect("the clone pinned the runtime past its one-second limit");
    let message = result.expect_err("a silent remote must not produce a clone");
    assert!(message.contains("timed out after 1s"), "{message}");
    assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
    assert!(ticks >= 5, "the runtime made {ticks} ticks while cloning");
}

#[tokio::test]
async fn a_bounded_clone_lands_at_its_target_and_leaves_no_staging_behind() {
    let scratch = tempfile::TempDir::new().unwrap();
    let url = seeded_origin(&scratch.path().join("origin"));
    let target = scratch.path().join("clone");
    let limit = Duration::from_secs(30);
    shallow_clone_within(
        scratch.path(),
        &url,
        None,
        &target,
        &CloneAccess::unconfined(),
        limit,
    )
    .await
    .expect("local clone succeeds");
    assert!(target.join("README.md").is_file());
    assert_eq!(entries(scratch.path()), ["clone", "origin"]);
}

#[tokio::test]
async fn a_failed_bounded_clone_leaves_nothing_behind() {
    let scratch = tempfile::TempDir::new().unwrap();
    let url = format!("file://{}", scratch.path().join("no-such-repo").display());
    let target = scratch.path().join("clone");
    let limit = Duration::from_secs(30);
    let result = shallow_clone_within(
        scratch.path(),
        &url,
        None,
        &target,
        &CloneAccess::unconfined(),
        limit,
    )
    .await;
    assert!(result.is_err());
    assert!(
        entries(scratch.path()).is_empty(),
        "{:?}",
        entries(scratch.path())
    );
}

#[tokio::test]
async fn a_bounded_clone_never_replaces_or_removes_an_existing_target() {
    let scratch = tempfile::TempDir::new().unwrap();
    let url = seeded_origin(&scratch.path().join("origin"));
    let existing = scratch.path().join("existing");
    std::fs::create_dir_all(&existing).unwrap();
    std::fs::write(existing.join("keep.txt"), "user data").unwrap();
    let limit = Duration::from_secs(30);
    let result = shallow_clone_within(
        scratch.path(),
        &url,
        None,
        &existing,
        &CloneAccess::unconfined(),
        limit,
    )
    .await;
    assert!(result.is_err());
    assert_eq!(entries(&existing), ["keep.txt"]);
    assert_eq!(entries(scratch.path()), ["existing", "origin"]);
}

#[test]
fn a_cancelled_bounded_clone_never_lands() {
    let scratch = tempfile::TempDir::new().unwrap();
    let url = seeded_origin(&scratch.path().join("origin"));
    let target = scratch.path().join("clone");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    rt.block_on(async {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || held.recv().unwrap());
        let (access, limit) = (CloneAccess::unconfined(), Duration::from_secs(30));
        let clone = shallow_clone_within(scratch.path(), &url, None, &target, &access, limit);
        let polled = tokio::time::timeout(Duration::ZERO, clone).await;
        assert!(
            polled.is_err(),
            "the clone is queued behind the blocker and cannot finish"
        );
        release.send(()).unwrap();
        blocker.await.unwrap();
        tokio::task::spawn_blocking(|| ()).await.unwrap();
    });
    drop(rt);
    assert_eq!(entries(scratch.path()), ["origin"]);
}

#[test]
fn a_clone_bounds_how_long_a_socket_may_stay_silent() {
    let scratch = tempfile::TempDir::new().unwrap();
    drop(shallow_clone(
        scratch.path(),
        REFUSING_REMOTE,
        None,
        &scratch.path().join("clone"),
        &CloneAccess::unconfined(),
    ));
    // SAFETY: a read of the global `bound_idle_sockets` wrote once.
    let timeout = unsafe { git2::opts::get_server_timeout_in_milliseconds() }.unwrap();
    assert_eq!(timeout, SERVER_IDLE_TIMEOUT_MS);
}

#[test]
fn no_secret_is_read_from_the_process_environment() {
    let source = include_str!("git_auth.rs");
    assert!(
        !source.contains("std::env::var") && !source.contains("env::var("),
        "core/git_auth.rs must resolve secrets through the credential store alone"
    );
}

#[tokio::test]
async fn a_stored_credential_is_resolved_for_the_url_it_scopes() {
    let (pool, db) = setup_test_db().await;
    seed_credential(
        &pool,
        "example-git",
        "https://github.com",
        AuthType::Bearer,
        "ghp-secret",
    )
    .await;

    let credentials =
        GitCredentials::resolve(&pool, &["https://github.com/example-org/example-repo.git"]).await;
    let entry = credentials
        .for_url("https://github.com/example-org/example-repo.git")
        .expect("the seeded credential");
    assert_eq!(entry.service_name, "example-git");
    assert_eq!(entry.secret, "ghp-secret");
    assert_eq!(entry.kind(), StoredKind::Token);

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_url_no_credential_scopes_resolves_to_nothing() {
    let (pool, db) = setup_test_db().await;
    seed_credential(
        &pool,
        "example-git",
        "https://github.com",
        AuthType::Bearer,
        "ghp-secret",
    )
    .await;

    let credentials =
        GitCredentials::resolve(&pool, &["https://gitlab.com/example-org/example-repo.git"]).await;
    assert_eq!(credentials, GitCredentials::none());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn many_urls_resolve_once_per_credential() {
    let (pool, db) = setup_test_db().await;
    seed_credential(
        &pool,
        "example-git",
        "https://github.com",
        AuthType::Bearer,
        "ghp-secret",
    )
    .await;
    seed_credential(
        &pool,
        "example-internal",
        "https://github.example.io",
        AuthType::Bearer,
        "internal-secret",
    )
    .await;

    let credentials = GitCredentials::resolve(
        &pool,
        &[
            "https://github.com/example-org/one.git",
            "https://github.com/example-org/two.git",
            "https://github.example.io/example-org/three.git",
            "https://gitlab.com/example-org/four.git",
        ],
    )
    .await;

    assert_eq!(credentials.entries.len(), 2, "one per matching credential");
    assert_eq!(
        credentials
            .for_url("https://github.example.io/example-org/three.git")
            .map(|e| e.service_name.as_str()),
        Some("example-internal")
    );
    assert_eq!(
        credentials.for_url("https://gitlab.com/example-org/four.git"),
        None
    );

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn an_oauth_client_credential_is_never_resolved_for_a_clone() {
    let (pool, db) = setup_test_db().await;
    seed_credential(
        &pool,
        "example-oauth",
        "https://github.com",
        AuthType::OauthClient,
        r#"{"client_id":"abc","client_secret":"shh"}"#,
    )
    .await;

    let credentials =
        GitCredentials::resolve(&pool, &["https://github.com/example-org/example-repo.git"]).await;
    assert_eq!(credentials, GitCredentials::none());

    teardown_test_db(&db).await;
}

#[tokio::test]
async fn a_type_that_is_never_sent_does_not_hide_a_clone_credential() {
    for auth_type in [AuthType::Secret, AuthType::EmailPassword] {
        let (pool, db) = setup_test_db().await;
        seed_credential(
            &pool,
            "narrow",
            "https://github.com/example-org",
            auth_type,
            "never-sent",
        )
        .await;
        seed_credential(
            &pool,
            "wide",
            "https://github.com",
            AuthType::Bearer,
            "ghp-secret",
        )
        .await;

        let url = "https://github.com/example-org/example-repo.git";
        let credentials = GitCredentials::resolve(&pool, &[url]).await;
        assert_eq!(
            credentials.for_url(url).map(|e| e.secret.as_str()),
            Some("ghp-secret"),
            "a {auth_type} credential hid the token"
        );

        teardown_test_db(&db).await;
    }
}
