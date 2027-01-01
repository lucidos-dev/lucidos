use super::*;

const SENTINEL: &str = "sentinel";

async fn private_origin(expected: &str) -> (Fixture, tokio::process::Child) {
    let fixture = Fixture::new().await;
    let next = git_commit_on_origin(&fixture, "next.txt");
    fixture.move_main(&next);
    git(
        &fixture.origin,
        &["update-ref", "refs/lucidos/queue/change", &next],
    );
    git(&fixture.origin, &["update-server-info"]);
    let (url, server) = https_fixture::serve(&fixture.store, &fixture.origin, expected).await;
    fixture.run(&["remote", "set-url", "origin", &url]);
    (fixture, server)
}

#[tokio::test]
async fn alternate_cannot_receive_credentials() {
    let (f, _server) = private_origin("reader:sentinel").await;
    let dir = f.origin.parent().unwrap();
    std::fs::write(dir.join("alternate"), "").unwrap();
    let result = f
        .store
        .with_access(
            std::sync::Arc::new(Reader),
            f.store.origin_queues("change", &f.main()),
        )
        .await;
    assert!(result.is_err());
    assert!(
        !dir.join("offered").exists(),
        "no alternate is even asked for"
    );
    assert!(!dir.join("disclosed").exists());
}

#[tokio::test]
async fn redirect_cannot_receive_credentials() {
    let (f, _server) = private_origin("reader:sentinel").await;
    let dir = f.origin.parent().unwrap();
    std::fs::write(dir.join("redirect"), "").unwrap();
    let result = f
        .store
        .with_access(std::sync::Arc::new(Reader), f.settle())
        .await
        .unwrap();
    assert!(matches!(result, Standing::AwaitsOwner(_)));
    assert!(dir.join("attempts").exists());
    assert!(!dir.join("disclosed").exists());
}

#[tokio::test]
async fn queue_and_push_take_fresh_observations_during_backoff() {
    let (f, _server) = private_origin("wrong").await;
    let dir = f.origin.parent().unwrap();
    f.store
        .with_access(std::sync::Arc::new(Reader), async {
            assert!(matches!(
                f.settle().await.unwrap(),
                Standing::AwaitsOwner(_)
            ));
            std::fs::write(dir.join("expected"), "reader:sentinel").unwrap();
            let remote = f.main();
            assert!(f.store.origin_queues("change", &remote).await.unwrap());
            assert!(!f.store.origin_queues("change", &f.base).await.unwrap());
            let tip = f.change("work", "main", "work.txt", "1\n");
            f.store.announce_push(&tip).await.unwrap();
            assert_eq!(
                f.store.record().unwrap().pushes[0].before.as_ref(),
                Some(&remote)
            );
        })
        .await;
}

struct Reader;

#[async_trait::async_trait]
impl OriginAccess for Reader {
    async fn resolve(&self, _: &str) -> Option<OriginCredential> {
        Some(OriginCredential {
            revision: "reader".into(),
            forms: vec![("reader".into(), "sentinel".into())],
        })
    }
}

struct Token(&'static str);

#[async_trait::async_trait]
impl OriginAccess for Token {
    async fn resolve(&self, _: &str) -> Option<OriginCredential> {
        Some(OriginCredential {
            revision: self.0.into(),
            forms: vec![
                ("reader".into(), "sentinel".into()),
                ("sentinel".into(), String::new()),
            ],
        })
    }
}

#[tokio::test]
async fn rejected_forms_back_off_but_rotation_retries_immediately() {
    let (f, _server) = private_origin("wrong").await;
    let dir = f.origin.parent().unwrap();
    let attempts = || {
        std::fs::read_to_string(dir.join("attempts"))
            .unwrap()
            .lines()
            .count()
    };
    for _ in 0..2 {
        let result = f
            .store
            .with_access(std::sync::Arc::new(Token("old")), f.settle())
            .await
            .unwrap();
        assert!(matches!(result, Standing::AwaitsOwner(_)));
        assert!(!format!("{result:?}").contains("sentinel"));
        assert_eq!(attempts(), 2);
    }
    std::fs::write(dir.join("expected"), "sentinel:").unwrap();
    assert_eq!(
        f.store
            .with_access(std::sync::Arc::new(Token("new")), f.settle())
            .await
            .unwrap(),
        Standing::Trusted
    );
    assert_eq!(attempts(), 5, "both forms, then the fetch itself");
}

#[tokio::test]
async fn access_is_scoped_to_one_operation_and_store() {
    let a = Fixture::new().await;
    let b = Fixture::new().await;
    a.store
        .with_access(std::sync::Arc::new(Reader), async {
            assert!(a.store.access().is_some());
            assert!(b.store.access().is_none());
            let cloned = a.store.clone();
            assert!(tokio::spawn(async move { cloned.access().is_none() })
                .await
                .unwrap());
        })
        .await;
    assert!(a.store.access().is_none());
}

#[tokio::test]
async fn verified_private_origin_clears_review_without_another_apply() {
    let (fixture, _server) = private_origin("reader:sentinel").await;
    let first = fixture.settle().await.unwrap();
    assert!(
        matches!(first, Standing::AwaitsOwner(Why::OriginUnchecked { .. })),
        "{first:?}"
    );
    assert_eq!(fixture.trusted(), fixture.base);
    let checked = fixture
        .store
        .with_access(std::sync::Arc::new(Reader), fixture.settle())
        .await
        .unwrap();
    assert_eq!(checked, Standing::Trusted);
    assert_eq!(fixture.trusted(), fixture.main());
}

async fn finding(fixture: &Fixture, access: impl OriginAccess + 'static) -> Option<AccessFinding> {
    let settled = fixture
        .store
        .with_access(std::sync::Arc::new(access), fixture.settle())
        .await;
    match why(settled) {
        Why::OriginUnchecked { access, reason, .. } => {
            assert!(!reason.contains(SENTINEL), "{reason}");
            access
        }
        other => panic!("{other:?}"),
    }
}

struct Nothing;

#[async_trait::async_trait]
impl OriginAccess for Nothing {
    async fn resolve(&self, _: &str) -> Option<OriginCredential> {
        None
    }
}

fn beside(fixture: &Fixture, name: &str) -> PathBuf {
    fixture.origin.with_file_name(name)
}

#[tokio::test]
async fn a_smart_origin_proves_its_commits_through_the_bridge() {
    let (f, _server) = private_origin("reader:sentinel").await;
    std::fs::write(beside(&f, "smart"), "").unwrap();
    f.store
        .with_access(std::sync::Arc::new(Reader), async {
            assert_eq!(f.settle().await.unwrap(), Standing::Trusted);
            assert!(f.store.origin_queues("change", &f.main()).await.unwrap());
        })
        .await;
    let requests = std::fs::read_to_string(beside(&f, "requests")).unwrap();
    assert!(
        requests.contains("POST /origin.git/git-upload-pack True"),
        "{requests}"
    );
}

#[tokio::test]
async fn the_status_of_the_origin_decides_the_finding() {
    let (f, _server) = private_origin("wrong").await;
    assert_eq!(finding(&f, Nothing).await, Some(AccessFinding::Missing));
    assert_eq!(finding(&f, Reader).await, Some(AccessFinding::Refused));
    std::fs::write(beside(&f, "status-signed-in"), "").unwrap();
    for (status, expected) in [
        ("403", Some(AccessFinding::NoRepository)),
        ("404", Some(AccessFinding::NoRepository)),
        ("500", None),
        ("429", None),
    ] {
        std::fs::write(beside(&f, "status"), status).unwrap();
        assert_eq!(finding(&f, Token(status)).await, expected, "{status}");
    }
    let review = std::fs::read_to_string(f.store.review_log_path()).unwrap();
    assert!(!review.contains(SENTINEL));
}

#[tokio::test]
async fn an_origin_that_does_not_ask_gets_no_credential_and_no_finding() {
    let (f, mut server) = private_origin("wrong").await;
    for status in ["500", "404", "302"] {
        std::fs::write(beside(&f, "status"), status).unwrap();
        assert_eq!(finding(&f, Token(status)).await, None, "{status}");
    }
    assert!(!beside(&f, "attempts").exists());
    std::fs::remove_file(f.store.root().join(crate::origin::TEST_CA)).unwrap();
    std::fs::remove_file(beside(&f, "status")).unwrap();
    assert_eq!(finding(&f, Token("tls")).await, None, "an unknown issuer");
    server.kill().await.unwrap();
    assert_eq!(finding(&f, Token("down")).await, None);
}

#[tokio::test]
async fn a_missing_credential_backs_off_and_a_new_one_is_tried_at_once() {
    let (f, _server) = private_origin("reader:sentinel").await;
    let asked = || {
        std::fs::read_to_string(beside(&f, "requests"))
            .unwrap()
            .lines()
            .count()
    };
    assert_eq!(finding(&f, Nothing).await, Some(AccessFinding::Missing));
    let first = asked();
    assert_eq!(finding(&f, Nothing).await, Some(AccessFinding::Missing));
    assert_eq!(asked() - first, 1, "only the anonymous fetch asks again");
    let settled = f
        .store
        .with_access(std::sync::Arc::new(Reader), f.settle())
        .await;
    assert_eq!(settled.unwrap(), Standing::Trusted);
}

#[tokio::test]
async fn the_owners_check_always_asks_the_confirmed_origin() {
    let (f, _server) = private_origin("reader:sentinel").await;
    let url = f.origin_url();
    let good = [("reader".to_string(), SENTINEL.to_string())];
    let bad = [("reader".to_string(), "old".to_string())];
    std::fs::write(beside(&f, "status"), "503").unwrap();
    assert_eq!(finding(&f, Reader).await, None);
    let check = |forms| f.store.check_access(&url, forms);
    for status in ["503", "200", "404", "302"] {
        std::fs::write(beside(&f, "status"), status).unwrap();
        assert_eq!(check(&good).await, Ok(AccessCheck::Unreachable));
        assert!(!beside(&f, "attempts").exists());
    }
    std::fs::remove_file(beside(&f, "status")).unwrap();
    assert_eq!(check(&good).await, Ok(AccessCheck::Works));
    let refused = Ok(AccessCheck::Denied(AccessFinding::Refused));
    assert_eq!(check(&bad).await, refused);
    assert_eq!(check(&bad).await, refused, "no cached answer");

    let attempts = std::fs::read_to_string(beside(&f, "attempts")).unwrap();
    let moved = format!("{url}/");
    assert_eq!(
        f.store.check_access(&moved, &good).await,
        Ok(AccessCheck::AddressChanged)
    );
    assert_eq!(
        std::fs::read_to_string(beside(&f, "attempts")).unwrap(),
        attempts
    );
    assert_eq!(f.trusted(), f.base, "a check alone trusts nothing");
}

#[tokio::test]
async fn a_working_credential_does_not_trust_a_local_commit() {
    let (f, _server) = private_origin("reader:sentinel").await;
    let origin_main = f.main();
    let local = by_hand(&f, &origin_main);
    let settled = f
        .store
        .with_access(std::sync::Arc::new(Reader), f.settle())
        .await;
    assert_eq!(why(settled), Why::MadeByHand { commit: local });
    assert_eq!(f.trusted(), f.base);
}

/// Observe both exec boundaries even when the sandbox hides process environments.
/// Each probe replaces itself with the real program in the same process group.
fn fetch_probes(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    for name in ["fetch-git", "git-remote-http"] {
        let path = dir.join(name);
        std::fs::write(
            &path,
            r#"#!/bin/sh
set -eu
umask 077
dir=${0%/*}
{ printf '%s\0' "$@"; env; } > "$0.observed"
case "${0##*/}" in
    fetch-git) export GIT_EXEC_PATH="$dir"; exec git "$@" ;;
    git-remote-http) unset GIT_EXEC_PATH; exec "$(git --exec-path)/git-remote-http" "$@" ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir.join("fetch-git")
}

fn processes(config: &Path) -> String {
    let args = if cfg!(target_os = "macos") {
        ["-axww", "-E", "-ocommand="].as_slice()
    } else {
        ["axeww", "-ocommand="].as_slice()
    };
    let ps = |args: &[&str]| {
        std::process::Command::new("ps")
            .args(args)
            .output()
            .unwrap()
    };
    let mut out = ps(args);
    let restricted =
        !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("Lucidos stand-in");
    if restricted {
        out = ps(&["-axww", "-ocommand="]);
    }
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let seen = String::from_utf8_lossy(&out.stdout).into_owned();
    if !restricted {
        assert!(
            seen.contains(config.to_str().unwrap()),
            "no Git environment was seen"
        );
    }
    seen
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .flat_map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files_under(&path)
            } else {
                vec![path]
            }
        })
        .collect()
}

#[tokio::test]
async fn a_held_fetch_shows_the_secret_to_no_other_process() {
    use std::os::unix::fs::PermissionsExt;
    let (f, _server) = private_origin("reader:sentinel").await;
    for name in ["smart", "hold"] {
        std::fs::write(beside(&f, name), "").unwrap();
    }
    let bridge = f.store.root().join("bridge");
    std::fs::create_dir(&bridge).unwrap();
    std::fs::write(bridge.join("left-by-a-crash"), "").unwrap();
    let configs = || -> Vec<PathBuf> {
        files_under(&bridge)
            .into_iter()
            .filter(|path| !path.ends_with("lock"))
            .collect()
    };
    let probes = tempfile::tempdir().unwrap();
    let queued = {
        let access = std::sync::Arc::new(Reader);
        let fetch = FETCH_GIT.scope(
            fetch_probes(probes.path()),
            f.store.with_access(access, f.settle()),
        );
        let mut settling = std::pin::pin!(fetch);
        while !beside(&f, "held").exists() {
            let turn = tokio::time::timeout(Duration::from_millis(20), &mut settling);
            assert!(turn.await.is_err(), "the fetch ended before it was held");
        }
        let [config] = configs().try_into().unwrap();
        let mode = std::fs::metadata(&config).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let text = std::fs::read_to_string(&config).unwrap();
        let pass = text.split("x-lucidos-bridge: ").nth(1).unwrap();
        let pass = pass.split('"').next().unwrap();
        assert_eq!(pass.len(), 64);

        let port = text.split("127.0.0.1:").nth(1).unwrap();
        let port = port.split('/').next().unwrap().parse::<u16>().unwrap();
        let here = format!("http://127.0.0.1:{port}/");
        let mut seen = processes(&config);
        assert!(seen.contains(&here), "no live Git transport was seen");
        for (name, argument) in [("fetch-git", "fetch"), ("git-remote-http", here.as_str())] {
            let capture = std::fs::read(probes.path().join(format!("{name}.observed"))).unwrap();
            let capture = String::from_utf8_lossy(&capture);
            assert!(
                capture.contains(&format!("GIT_CONFIG_GLOBAL={}", config.display())),
                "wrong {name} environment"
            );
            assert!(
                capture.split('\0').any(|arg| arg.starts_with(argument)),
                "wrong {name} arguments"
            );
            seen.push_str(&capture);
        }
        assert!(!seen.contains(pass) && !seen.contains(SENTINEL));
        // Git's own form of the pair.
        assert!(!seen.contains("cmVhZGVyOnNlbnRpbmVs"));
        for path in files_under(f.store.root()) {
            let bytes = std::fs::read(&path).unwrap_or_default();
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains(SENTINEL), "{}", path.display());
        }
        queue_connection(("127.0.0.1", port))
    };
    assert_eq!(configs(), Vec::<PathBuf>::new(), "canceled with the fetch");
    assert_bridge_closed(queued);
}
