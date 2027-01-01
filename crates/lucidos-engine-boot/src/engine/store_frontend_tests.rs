use super::super::frontend_snapshot;
use super::*;
use lucidos_source_store::OfflineCheckout;
use std::time::Duration;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A store whose history alternates engine and frontend changes. Its scripts
/// are stand-ins that note each run and answer from a plan.
pub(in crate::engine) struct Fixture {
    _scratch: tempfile::TempDir,
    pub checkout: PathBuf,
    pub frontend: StoreFrontend,
    pub engine_1: String,
    pub client_1: String,
    pub engine_2: String,
    pub client_2: String,
}

impl Fixture {
    pub async fn new() -> Self {
        let scratch = tempfile::tempdir().unwrap();
        let (stores, checkout) = (scratch.path().join("stores"), scratch.path().join("repo"));
        for folder in [&stores, &checkout] {
            std::fs::create_dir(folder).unwrap();
        }
        git(&checkout, &["init", "-q", "-b", "main"]);
        let commit = |path: &str, text: &str| {
            let file = checkout.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
            git(&checkout, &["add", "-A"]);
            git(&checkout, &["commit", "-q", "-m", text]);
            git(&checkout, &["rev-parse", "HEAD"])
        };
        let (engine, client) = (
            "crates/lucidos-engine/src/lib.rs",
            "crates/lucidos-app/src/main.tsx",
        );
        let engine_1 = commit(engine, "engine 1");
        let client_1 = commit(client, "client 1");
        let engine_2 = commit(engine, "engine 2");
        let client_2 = commit(client, "client 2");
        let store = SourceStore::create_in(
            &stores,
            &checkout,
            &OfflineCheckout(checkout.clone()),
            &client_2,
        )
        .await
        .unwrap();
        let fixture = Self {
            _scratch: scratch,
            checkout,
            frontend: store.into(),
            engine_1,
            client_1,
            engine_2,
            client_2,
        };
        fixture.script(
            RELEASE_SCRIPT,
            "answer=$(head -n 1 \"$root/release.plan\" 2>/dev/null)\n\
             sed -i.bak 1d \"$root/release.plan\" 2>/dev/null\n\
             exit \"${answer:-0}\"",
        );
        fixture.script(BUILD_SCRIPT, "[ ! -e \"$root/build.fails\" ]");
        fixture
    }

    fn root(&self) -> &Path {
        self.frontend.store.root()
    }

    fn script(&self, name: &str, body: &str) {
        let path = self.frontend.store.build_tree().join("scripts").join(name);
        self.program(
            &path,
            &format!(
                "root='{}'\necho {name} >> \"$root/runs\"\n\
                 pwd -P >> \"$root/folders\"\n{body}",
                self.root().display()
            ),
        );
    }

    fn program(&self, path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
    }

    fn runs(&self) -> Vec<String> {
        std::fs::read_to_string(self.root().join("runs"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    pub fn aim_at(&self, commit: &str) {
        let path = self.root().join(lucidos_home::source_builds::RECORD_FILE);
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        record["trusted_main"] = commit.into();
        std::fs::write(path, record.to_string()).unwrap();
    }

    /// `age` orders the folders: a higher one was published earlier.
    pub fn publish(&self, commit: &str, age: u64) -> PathBuf {
        let folder = self.frontend.store.dists().join(commit);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("index.html"), commit).unwrap();
        std::fs::write(folder.join("sw.js"), format!("BUILD_ID = '{commit}'")).unwrap();
        let stamp = folder.join(crate::codegen_inputs::SOURCE_COMMIT_FILE);
        std::fs::write(stamp, commit).unwrap();
        let marker = std::fs::File::create(folder.join(PUBLISHED_MARKER)).unwrap();
        marker
            .set_modified(SystemTime::now() - Duration::from_secs(age))
            .unwrap();
        folder
    }

    /// The checkout's `dist` link: the newest build, whichever engine it needs.
    fn link_newest(&self, commit: &str) -> PathBuf {
        let link = self.frontend.app().join("dist");
        std::fs::create_dir_all(self.frontend.app()).unwrap();
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(self.frontend.store.dists().join(commit), &link).unwrap();
        link
    }

    /// Boot an engine built from `engine`, and say whose frontend it serves.
    async fn boot(&self, engine: &str) -> (PathBuf, String) {
        let choice = self.frontend.boot_choice(engine).await;
        let served = choice.serve(self.frontend.app().join("dist"), &self.workspace());
        let commit = std::fs::read_to_string(served.join("index.html")).unwrap();
        (served, commit)
    }

    fn workspace(&self) -> PathBuf {
        self._scratch.path().join("workspace")
    }

    /// Run `body` while the store's git cannot answer.
    async fn without_git<T>(&self, body: impl std::future::Future<Output = T>) -> T {
        let (repo, away) = (self.frontend.store.repository(), self.root().join("away"));
        std::fs::rename(&repo, &away).unwrap();
        let answer = body.await;
        std::fs::rename(&away, &repo).unwrap();
        answer
    }

    fn record_build(&self, commit: &str, state: &str, error: Option<&str>) {
        let record = serde_json::json!({
            "commit": commit, "state": state, "build_id": "1", "at": "now",
            "stage": null, "error": error,
        });
        std::fs::write(self.root().join(RECORD_FILE), record.to_string()).unwrap();
    }

    fn launch_dir(&self) -> PathBuf {
        self.frontend.store.build_tree().join(".launch/debug/plain")
    }

    fn engine(&self, path: &Path, commit: &str) {
        self.program(path, &format!("echo {}", &commit[..10]));
    }

    fn folder_names(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(self.frontend.store.dists())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    async fn deliver(&self) -> EngineBuildOutcome {
        self.frontend
            .deliver(&self.launch_dir(), &AtomicU32::new(0))
            .await
    }

    fn plan_releases(&self, answers: &str) {
        std::fs::write(self.root().join("release.plan"), answers).unwrap();
    }
}

fn sorted(commits: &[&String]) -> Vec<String> {
    let mut names: Vec<String> = commits.iter().map(|c| c.to_string()).collect();
    names.sort();
    names
}

#[tokio::test]
async fn an_engine_serves_the_target_or_the_newest_folder_that_fits() {
    let f = Fixture::new().await;
    f.publish(&f.engine_1, 30);
    let client_1 = f.publish(&f.client_1, 20);
    let engine_2 = f.publish(&f.engine_2, 10);
    assert_eq!(
        f.frontend.best_folder(&f.engine_1).await.folder,
        Some(client_1)
    );
    assert_eq!(
        f.frontend.best_folder(&f.engine_2[..10]).await.folder,
        Some(engine_2.clone()),
        "a build id holds a short commit"
    );

    let target = f.publish(&f.client_2, 40);
    assert_eq!(
        f.frontend.best_folder(&f.engine_2).await.folder,
        Some(target),
        "the target's folder wins over a newer one"
    );
    assert_eq!(
        f.frontend.best_folder("0123456789").await,
        BestFolder {
            folder: None,
            certain: false
        },
        "nothing fits a commit the store does not know"
    );
}

#[tokio::test]
async fn a_boot_without_an_answer_keeps_what_this_engine_last_served() {
    let f = Fixture::new().await;
    f.publish(&f.engine_1, 30);
    f.publish(&f.client_1, 20);
    f.publish(&f.client_2, 10);
    f.link_newest(&f.client_2);
    let engine = &f.engine_1[..10];
    assert_eq!(f.boot(engine).await.1, f.client_1);

    let (served, commit) = f.without_git(f.boot(engine)).await;
    assert_eq!(commit, f.client_1, "not the newest, which needs engine 2");
    assert_eq!(served, f.workspace().join(".lucidos/served-frontend/0"));
    assert_eq!(
        f.without_git(f.boot(engine)).await.1,
        f.client_1,
        "a second boot without an answer keeps it too"
    );
    assert_eq!(
        f.without_git(f.boot(&f.engine_2[..10])).await.1,
        f.client_2,
        "what another engine served says nothing about this one"
    );
}

#[tokio::test]
async fn a_boot_keeps_the_latest_of_two_snapshots_as_generation_zero() {
    let f = Fixture::new().await;
    f.link_newest(&f.client_2);
    let engine = &f.engine_1[..10];
    for (generation, commit) in [(9, &f.engine_1), (10, &f.client_1)] {
        let folder = f.publish(commit, 0);
        let served = frontend_snapshot::pin_generation(&folder, &f.workspace(), generation);
        frontend_snapshot::mark_fitting(&served.unwrap(), engine);
    }
    let (served, commit) = f.without_git(f.boot(engine)).await;
    assert_eq!(commit, f.client_1);
    let parent = served.parent().unwrap();
    assert_eq!(
        served,
        parent.join("0"),
        "the first advance pins generation 1"
    );
    assert_eq!(std::fs::read_dir(parent).unwrap().count(), 1);
}

#[tokio::test]
async fn an_unproven_frontend_is_corrected_once_git_answers() {
    let f = Fixture::new().await;
    let client_1 = f.publish(&f.client_1, 20);
    let client_2 = f.publish(&f.client_2, 10);
    f.link_newest(&f.client_2);
    let (engine_1, engine_2) = (&f.engine_1[..10], &f.engine_2[..10]);

    let (served, commit) = f.without_git(f.boot(engine_1)).await;
    assert_eq!(commit, f.client_2, "nothing is known to fit yet");
    let next = f.frontend.better_folder(engine_1, &served);
    assert_eq!(f.without_git(next).await, None);
    assert_eq!(
        f.frontend.better_folder(engine_1, &served).await,
        Some(client_1.clone()),
        "an older frontend that fits beats a newer one that does not"
    );

    assert_eq!(f.frontend.better_folder(engine_2, &served).await, None);
    assert!(
        frontend_snapshot::is_known_to_fit(&served, engine_2),
        "the served frontend was right, so it is kept from now on"
    );

    // The build id names only the bundle, not the SDK scripts beside it.
    std::fs::write(client_1.join("sw.js"), format!("BUILD_ID = '{commit}'")).unwrap();
    let (served, _) = f.without_git(f.boot("0123456789")).await;
    assert_eq!(
        f.frontend.better_folder(engine_1, &served).await,
        Some(client_1.clone()),
        "an equal build id does not prove that the frontend fits"
    );
    assert!(!frontend_snapshot::is_known_to_fit(&served, engine_1));
    f.publish(&f.client_1, 20);

    let (served, _) = f.boot(engine_1).await;
    assert_eq!(
        f.frontend.better_folder(engine_1, &served).await,
        None,
        "a proven frontend moves only to a target that fits"
    );
    f.publish(&f.engine_1, 0);
    f.aim_at(&f.engine_1);
    assert!(f.frontend.better_folder(engine_1, &served).await.is_some());

    f.frontend.better_folder(engine_2, &client_2).await;
    assert!(
        !frontend_snapshot::is_known_to_fit(&client_2, engine_2),
        "a published folder never changes"
    );
}

#[tokio::test]
async fn a_failed_target_is_told_from_one_that_waits() {
    let f = Fixture::new().await;
    let target = &f.client_2;
    assert_eq!(f.frontend.of(target), CommitFrontend::Missing);
    f.record_build(target, "building", None);
    assert_eq!(f.frontend.of(target), CommitFrontend::Missing);
    f.record_build(target, "failed", Some("broken import"));
    assert_eq!(
        f.frontend.of(target),
        CommitFrontend::Failed("broken import".into())
    );
    assert_eq!(f.frontend.of(&f.client_1), CommitFrontend::Missing);
    let folder = f.publish(target, 0);
    assert_eq!(f.frontend.of(target), CommitFrontend::Published(folder));
}

#[tokio::test]
async fn a_staged_engine_is_delivered_with_its_frontend() {
    let f = Fixture::new().await;
    assert!(matches!(f.deliver().await, EngineBuildOutcome::Succeeded));
    assert_eq!(f.runs(), [RELEASE_SCRIPT], "a frontend that is there");

    f.plan_releases("3\n0\n");
    assert!(matches!(f.deliver().await, EngineBuildOutcome::Succeeded));
    assert_eq!(
        f.runs()[1..],
        [RELEASE_SCRIPT, BUILD_SCRIPT, RELEASE_SCRIPT]
    );

    let folders = std::fs::read_to_string(f.root().join("folders")).unwrap();
    let tree = f.frontend.store.build_tree().canonicalize().unwrap();
    assert!(
        folders.lines().all(|folder| Path::new(folder) == tree),
        "a script must not start where agents can plant modules: {folders}"
    );

    f.plan_releases("3\n3\n");
    assert!(
        matches!(f.deliver().await, EngineBuildOutcome::Superseded),
        "the target moved past the staged engine"
    );
}

#[tokio::test]
async fn a_failed_frontend_fails_the_delivery_by_name() {
    let f = Fixture::new().await;
    f.plan_releases("3\n");
    std::fs::write(f.root().join("build.fails"), "").unwrap();
    f.record_build(&f.client_2, "failed", Some("broken import"));
    let EngineBuildOutcome::Failed(failure) = f.deliver().await else {
        panic!("a failed frontend was delivered");
    };
    assert_eq!(failure.kind, Some(BuildFailureKind::FrontendFailed));
    assert!(failure.summary.contains("broken import"), "{failure:?}");
    assert!(!failure.needs_owner() && !failure.repeatable, "{failure:?}");

    f.plan_releases("1\n");
    let EngineBuildOutcome::Failed(failure) = f.deliver().await else {
        panic!("a failed publish was delivered");
    };
    assert_eq!(failure.kind, None);
}

#[tokio::test]
async fn a_frontend_that_waits_for_its_engine_is_no_failure() {
    let f = Fixture::new().await;
    f.script(BUILD_SCRIPT, &format!("exit {WAITS_FOR_ENGINE}"));
    f.plan_releases("3\n3\n");
    f.record_build(&f.client_2, "waiting", None);
    assert!(
        matches!(f.deliver().await, EngineBuildOutcome::Superseded),
        "the target needs a newer engine than the staged one"
    );
    assert_eq!(f.frontend.of(&f.client_2), CommitFrontend::WaitsForEngine);
    let runs = f.runs().len();
    f.frontend.build_if_nothing_else_does();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(f.runs().len(), runs, "only an engine build ends the wait");
}

#[tokio::test]
async fn a_staged_engine_spares_a_second_cargo_run_while_it_covers_the_target() {
    let f = Fixture::new().await;
    let dir = f.launch_dir();
    assert!(!f.frontend.staged_covers_target(&dir).await);
    f.engine(&staged_engine(&dir), &f.engine_2);
    assert!(f.frontend.staged_covers_target(&dir).await);
    f.engine(&staged_engine(&dir), &f.engine_1);
    assert!(!f.frontend.staged_covers_target(&dir).await);
}

#[tokio::test]
async fn a_waiting_engine_is_released_once_a_folder_is_there() {
    let f = Fixture::new().await;
    let dir = f.launch_dir();
    f.publish(&f.engine_2, 0);
    f.frontend.release_if_ready(&dir).await;
    assert!(f.runs().is_empty(), "nothing is staged");

    f.engine(&staged_engine(&dir), &f.engine_1);
    f.frontend.release_if_ready(&dir).await;
    assert!(f.runs().is_empty(), "neither folder is there");

    f.publish(&f.engine_1, 0);
    let building = OwnerLock::acquire(&f.frontend.store.tree_lock_path()).unwrap();
    f.frontend.release_if_ready(&dir).await;
    assert!(f.runs().is_empty(), "a build owns the tree");
    drop(building);
    f.frontend.release_if_ready(&dir).await;
    assert_eq!(f.runs(), [RELEASE_SCRIPT]);
}

#[tokio::test]
async fn only_an_unattended_target_starts_a_build() {
    let f = Fixture::new().await;
    f.record_build(&f.client_2, "failed", None);
    f.frontend.build_if_nothing_else_does();
    std::fs::remove_file(f.root().join(RECORD_FILE)).unwrap();
    std::fs::create_dir_all(build_watch::dir(&f.frontend.app())).unwrap();
    let watch = OwnerLock::acquire(&build_watch::watch_lock_path(&f.frontend.app())).unwrap();
    f.frontend.build_if_nothing_else_does();
    drop(watch);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(f.runs().is_empty(), "{:?}", f.runs());

    f.frontend.build_if_nothing_else_does();
    tokio::time::timeout(Duration::from_secs(10), async {
        while f.runs().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the build never started");
    assert_eq!(f.runs(), [BUILD_SCRIPT]);
}

#[tokio::test]
async fn cleanup_keeps_what_an_engine_can_still_need() {
    let f = Fixture::new().await;
    let commits = [&f.engine_1, &f.client_1, &f.engine_2, &f.client_2];
    for (age, commit) in commits.iter().enumerate() {
        f.publish(commit, 100 - age as u64);
    }
    let all = sorted(&commits);
    let published = f.launch_dir().join(ENGINE_BIN);
    let clean = || async { f.frontend.clean_up().await.unwrap() };

    f.program(&published, "exit 1");
    clean().await;
    assert_eq!(
        f.folder_names(),
        all,
        "an unreadable engine keeps everything"
    );

    f.engine(&published, "0123456789");
    clean().await;
    assert_eq!(f.folder_names(), all, "so does one from an unknown commit");

    f.engine(&published, &f.engine_1);
    for lock in [
        f.frontend.store.tree_lock_path(),
        f.frontend.store.frontend_lock_path(),
        f.root().join(FOLDERS_LOCK),
    ] {
        let held = OwnerLock::acquire(&lock).unwrap();
        clean().await;
        assert_eq!(f.folder_names(), all, "{} is taken", lock.display());
        drop(held);
    }

    std::fs::create_dir(f.frontend.store.dists().join("old-leftover")).unwrap();
    clean().await;
    assert_eq!(
        f.folder_names(),
        sorted(&[&f.client_1, &f.client_2]),
        "the target's folder, and the newest that fits the published engine"
    );
}

#[tokio::test]
async fn a_staged_engine_and_the_link_keep_their_folders() {
    let f = Fixture::new().await;
    f.publish(&f.engine_1, 3);
    f.publish(&f.client_1, 2);
    f.publish(&f.engine_2, 1);
    f.aim_at(&f.engine_2);
    f.engine(&staged_engine(&f.launch_dir()), &f.client_1);
    std::fs::create_dir_all(f.frontend.app()).unwrap();
    std::os::unix::fs::symlink(
        f.frontend.store.dists().join(&f.engine_1),
        f.frontend.app().join("dist"),
    )
    .unwrap();
    f.frontend.clean_up().await.unwrap();
    assert_eq!(
        f.folder_names(),
        sorted(&[&f.engine_1, &f.client_1, &f.engine_2])
    );
}

#[tokio::test]
async fn the_log_of_a_failed_frontend_is_the_stores() {
    let f = Fixture::new().await;
    assert_eq!(f.frontend.log_path(), f.root().join("frontend-build.log"));
}
