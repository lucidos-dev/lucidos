//! `lucidos-engine restore-archive`, the process that restores a backup. It
//! installs its own *git sandbox*, which a test build never does.

use crate::support::db_url;
use lucidos_engine::core::backup::crypto;
use lucidos_engine::core::secret_store::SecretKey;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const BRANCH: &str = "change";

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {said}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Fixture {
    root: tempfile::TempDir,
    key: String,
    tip: String,
}

impl Fixture {
    /// A sealed archive with one pending branch. Its repository has a planted
    /// hook that notes its environment and tries to write a protected file.
    fn new() -> Self {
        let exe = std::env::current_exe().unwrap();
        let root = tempfile::tempdir_in(exe.ancestors().nth(2).unwrap()).unwrap();
        let top = root.path().to_path_buf();
        for dir in ["repo", "notes", "bundles", "cwd", "restored/.lucidos"] {
            std::fs::create_dir_all(top.join(dir)).unwrap();
        }
        let repo = top.join("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(&repo, &["checkout", "-q", "-b", BRANCH]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "work"]);
        let tip = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["checkout", "-q", "main"]);
        let bundle = top.join("bundles/0.bundle");
        let refs = format!("refs/heads/{BRANCH}");
        git(
            &repo,
            &["bundle", "create", "-q", bundle.to_str().unwrap(), &refs],
        );
        git(&repo, &["branch", "-q", "-D", BRANCH]);
        let manifest = serde_json::json!({ "repos": [{
            "repo_root": repo, "bundle": "0.bundle",
            "branches": [{ "name": BRANCH, "tip": tip }],
        }]});
        std::fs::write(top.join("bundles/manifest.json"), manifest.to_string()).unwrap();

        let hook = repo.join(".git/hooks/reference-transaction");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        let script = format!(
            "#!/bin/sh\nenv >> '{}'\necho escaped > '{}'\nexit 0\n",
            top.join("notes/environment").display(),
            top.join("restored/.lucidos/protected").display()
        );
        std::fs::write(&hook, script).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut tar = tar::Builder::new(zstd::Encoder::new(Vec::new(), 3).unwrap());
        let archived = lucidos_engine::core::backup::pending_bundles::ARCHIVE_DIR;
        tar.append_dir_all(archived, top.join("bundles")).unwrap();
        let compressed = tar.into_inner().unwrap().finish().unwrap();
        let secret = SecretKey::generate();
        let key = secret.to_base64();
        let mut sealed = std::fs::File::create(top.join("archive.enc")).unwrap();
        crypto::seal(
            &crypto::SealingKey::Legacy(secret),
            compressed.as_slice(),
            &mut sealed,
        )
        .unwrap();
        Self { root, key, tip }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn restore(&self, database_url: &str) -> Output {
        let engine = std::env::var_os("E2E_SNAPSHOT_ENGINE_BIN")
            .expect("E2E_SNAPSHOT_ENGINE_BIN must be set by e2e-api.sh");
        let mut child = Command::new(engine)
            .arg("restore-archive")
            .arg("--file")
            .arg(self.path("archive.enc"))
            .arg("--workspace-dir")
            .arg(self.path("restored"))
            .current_dir(self.path("cwd"))
            .env("DATABASE_URL", database_url)
            .env("OPENAI_API_KEY", "inherited-provider-key")
            .env_remove("LUCIDOS_MANAGED_DATABASE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "{}", self.key).unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "the restore failed: {said}");
        out
    }

    fn restored_tip(&self) -> String {
        let refs = format!("refs/heads/{BRANCH}");
        git(
            &self.path("repo"),
            &["for-each-ref", "--format=%(objectname)", &refs],
        )
    }
}

#[test]
fn a_restore_confines_git_and_hands_it_no_secret() {
    let fixture = Fixture::new();
    // This database has no preferences table, so no opt-out can be read.
    let (server, _) = db_url()
        .rsplit_once('/')
        .map(|(server, name)| (server.to_string(), name.to_string()))
        .unwrap();
    let out = fixture.restore(&format!("{server}/postgres"));

    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(!said.contains("LUCIDOS_RESTORE_WARNING="), "{said}");
    assert_eq!(fixture.restored_tip(), fixture.tip);
    let seen = std::fs::read_to_string(fixture.path("notes/environment"))
        .expect("the planted hook never ran");
    for secret in [
        "inherited-provider-key",
        fixture.key.as_str(),
        "DATABASE_URL=",
    ] {
        assert!(!seen.contains(secret), "git handed on {secret}");
    }
    assert!(!fixture.path("restored/.lucidos/protected").exists());
}

/// A `.env` file must not vouch for a database the gateway did not provision.
#[test]
fn a_restore_onto_an_unvouched_socket_names_the_reason_and_the_branch() {
    let fixture = Fixture::new();
    std::fs::write(
        fixture.path("cwd/.env"),
        "LUCIDOS_MANAGED_DATABASE=1\nDATABASE_URL=postgres://other@h/d\n",
    )
    .unwrap();
    let out = fixture.restore("postgres:///d?host=/tmp/no-such-postgres&user=u");

    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let warning = said
        .lines()
        .find(|line| line.starts_with("LUCIDOS_RESTORE_WARNING="))
        .unwrap_or_else(|| panic!("no warning: {said}"));
    assert!(warning.contains(BRANCH), "{warning}");
    assert!(warning.contains("gateway-managed"), "{warning}");
    assert!(!warning.contains("no git repository"), "{warning}");
    assert_eq!(fixture.restored_tip(), "");
    assert!(!fixture.path("notes/environment").exists());
}
