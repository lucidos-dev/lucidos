use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use crate::*;

mod launch;
mod private_https;

tokio::task_local! {
    pub(crate) static FETCH_GIT: PathBuf;
}

/// The probe a private fetch starts in place of Git, while a test holds one.
pub(crate) fn fetch_git() -> Option<std::process::Command> {
    FETCH_GIT
        .try_with(|probe| std::process::Command::new(probe))
        .ok()
}

// Pin the listener before cancellation. Another test may reuse its port immediately.
pub(crate) fn queue_connection(address: impl std::net::ToSocketAddrs) -> std::net::TcpStream {
    let queued = std::net::TcpStream::connect(address).unwrap();
    queued
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    queued
}

pub(crate) fn assert_bridge_closed(mut queued: std::net::TcpStream) {
    match std::io::Read::read(&mut queued, &mut [0]) {
        Ok(0) => (),
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => (),
        result => panic!("the bridge did not close its queued connection: {result:?}"),
    }
}

/// Git in the checkout without a sandbox. The confinement tests cover that half.
struct PlainGit(PathBuf);

#[async_trait::async_trait]
impl CheckoutGit for PlainGit {
    async fn git(
        &self,
        args: &[&str],
        stdin: Option<File>,
        stdout: Option<File>,
        _timeout: Duration,
    ) -> Result<Output, String> {
        std::process::Command::new("git")
            .args(args)
            .current_dir(&self.0)
            .stdin(stdin.map_or_else(Stdio::null, Stdio::from))
            .stdout(stdout.map_or_else(Stdio::piped, Stdio::from))
            .stderr(Stdio::piped())
            .spawn()
            .and_then(std::process::Child::wait_with_output)
            .map_err(|e| e.to_string())
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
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

struct Fixture {
    _dir: tempfile::TempDir,
    stores: PathBuf,
    origin: PathBuf,
    checkout: PathBuf,
    git: PlainGit,
    store: SourceStore,
    base: String,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_files(&[]).await
    }

    async fn with_files(files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        let (stores, origin, checkout) =
            (top.join("stores"), top.join("origin.git"), top.join("repo"));
        for folder in [&stores, &origin, &checkout] {
            std::fs::create_dir(folder).unwrap();
        }
        git(&origin, &["init", "-q", "--bare", "-b", "main"]);
        git(&checkout, &["init", "-q", "-b", "main"]);
        std::fs::write(checkout.join("app.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
        for (name, content) in files {
            let path = checkout.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        git(&checkout, &["add", "."]);
        git(&checkout, &["commit", "-qm", "init"]);
        git(
            &checkout,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&checkout, &["push", "-q", "origin", "main"]);
        let base = git(&checkout, &["rev-parse", "main"]);
        let plain = PlainGit(checkout.clone());
        let store = SourceStore::create_in(&stores, &checkout, &plain, &base)
            .await
            .unwrap();
        Self {
            _dir: dir,
            stores,
            origin,
            checkout,
            git: plain,
            store,
            base,
        }
    }

    fn run(&self, args: &[&str]) -> String {
        git(&self.checkout, args)
    }

    /// Commit `content` to `file` on a new branch off `from`. The tree of the
    /// checkout ends on `main` again.
    fn change(&self, branch: &str, from: &str, file: &str, content: &str) -> String {
        self.run(&["checkout", "-q", "-b", branch, from]);
        std::fs::write(self.checkout.join(file), content).unwrap();
        self.run(&["add", "."]);
        self.run(&["commit", "-qm", branch]);
        let commit = self.run(&["rev-parse", "HEAD"]);
        self.run(&["checkout", "-q", "main"]);
        commit
    }

    /// Merge `snapshot` onto `tip` as the lane does, and return the commit.
    fn landing(&self, tip: &str, snapshot: &str) -> String {
        let tree = self.run(&["merge-tree", "--write-tree", "--no-messages", tip, snapshot]);
        self.run(&[
            "commit-tree",
            &tree,
            "-p",
            tip,
            "-p",
            snapshot,
            "-m",
            "land",
        ])
    }

    fn move_main(&self, to: &str) {
        self.run(&["update-ref", "refs/heads/main", to]);
    }

    fn main(&self) -> String {
        self.run(&["rev-parse", "main"])
    }

    fn origin_url(&self) -> String {
        self.run(&["remote", "get-url", "origin"])
    }

    async fn settle(&self) -> Result<Standing, StoreError> {
        let store = SourceStore::open_in(&self.stores, &self.checkout)
            .unwrap()
            .expect("the store was set up");
        store
            .settle(&Checkout {
                git: &self.git,
                main: &self.main(),
                origin: Some(&self.origin_url()),
                cli: None,
            })
            .await
    }

    fn trusted(&self) -> String {
        self.store.record().unwrap().trusted_main
    }

    fn stored(&self, args: &[&str]) -> String {
        git(&self.store.repository(), args)
    }
}

fn snapshots(ids: &[&str]) -> Vec<ApprovedWork> {
    ids.iter()
        .map(|id| ApprovedWork::Snapshot(id.to_string()))
        .collect()
}

fn why(standing: Result<Standing, StoreError>) -> Why {
    match standing.unwrap() {
        Standing::AwaitsOwner(why) => why,
        Standing::Trusted => panic!("an unapproved commit became trusted"),
    }
}

#[tokio::test]
async fn a_checkout_has_no_store_until_the_owner_confirms_a_commit() {
    let fixture = Fixture::new().await;
    let elsewhere = tempfile::tempdir().unwrap();
    assert_eq!(
        SourceStore::open_in(elsewhere.path(), &fixture.checkout).unwrap(),
        None
    );
    assert_eq!(fixture.trusted(), fixture.base);
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
}

#[tokio::test]
async fn a_landing_of_approved_snapshots_is_trusted() {
    let fixture = Fixture::new().await;
    let one = fixture.change("one", "main", "one.txt", "1\n");
    let two = fixture.change("two", "main", "two.txt", "2\n");
    let first = fixture.landing(&fixture.base, &one);
    let tip = fixture.landing(&first, &two);
    let planned = MainMove::new(&fixture.base, &tip, snapshots(&[&one, &two]));
    fixture.store.announce_move(planned).await.unwrap();
    fixture.move_main(&tip);

    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
    assert_eq!(fixture.trusted(), tip);
    assert!(fixture.store.record().unwrap().moves.is_empty());
    assert_eq!(fixture.stored(&["show", &format!("{tip}:two.txt")]), "2");
    fixture.store.tidy().await.unwrap();
}

/// Each step of a landing, cut off by a crash, then settled after a restart.
#[tokio::test]
async fn a_crash_while_main_moves_strands_no_landing() {
    let fixture = Fixture::new().await;
    let one = fixture.change("one", "main", "one.txt", "1\n");
    let tip = fixture.landing(&fixture.base, &one);
    let planned = MainMove::new(&fixture.base, &tip, snapshots(&[&one]));

    fixture.store.announce_move(planned).await.unwrap();
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
    assert_eq!(fixture.trusted(), fixture.base, "main has not moved yet");

    fixture.move_main(&tip);
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
    assert_eq!(fixture.trusted(), tip);
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
}

#[tokio::test]
async fn a_second_landing_before_the_first_settles_is_trusted_too() {
    let fixture = Fixture::new().await;
    let one = fixture.change("one", "main", "one.txt", "1\n");
    let first = fixture.landing(&fixture.base, &one);
    let two = fixture.change("two", "main", "two.txt", "2\n");
    let second = fixture.landing(&first, &two);
    for (from, to, work) in [(&fixture.base, &first, &one), (&first, &second, &two)] {
        let planned = MainMove::new(from, to, snapshots(&[work]));
        fixture.store.announce_move(planned).await.unwrap();
        fixture.move_main(to);
    }
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
    assert_eq!(fixture.trusted(), second);
}

#[tokio::test]
async fn a_withdrawn_landing_and_its_lost_commits_block_nothing() {
    let fixture = Fixture::new().await;
    let lost = "1".repeat(40);
    let gone = MainMove::new(&fixture.base, &lost, snapshots(&[&lost]));
    fixture.store.announce_move(gone.clone()).await.unwrap();
    let one = fixture.change("one", "main", "one.txt", "1\n");
    let tip = fixture.landing(&fixture.base, &one);
    let planned = MainMove::new(&fixture.base, &tip, snapshots(&[&one]));
    fixture.store.announce_move(planned).await.unwrap();
    fixture.move_main(&tip);
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);

    fixture.store.withdraw_move(&gone).await.unwrap();
    assert!(fixture.store.record().unwrap().moves.is_empty());
}

#[tokio::test]
async fn a_main_that_an_agent_moved_waits_for_the_owner() {
    let fixture = Fixture::new().await;
    let planted = fixture.change("planted", "main", "app.txt", "planted\n");
    fixture.move_main(&planted);
    let made = Why::MadeByHand {
        commit: planted.clone(),
    };
    fixture
        .store
        .confirm_origin(&fixture.origin_url())
        .await
        .unwrap();
    assert_eq!(why(fixture.settle().await), made);
    assert_eq!(fixture.trusted(), fixture.base);
    let record = fixture.store.record().unwrap();
    let Some(Finding::Commits { total: 1, newest }) =
        record.review_of(&planted).map(|review| &review.finding)
    else {
        panic!("{record:?}");
    };
    assert_eq!(newest[0].id, planted);
    assert_eq!(record.review_of(&fixture.base), None);
    let log = std::fs::read_to_string(fixture.store.review_log_path()).unwrap();
    assert!(log.contains("    app.txt\n"), "{log}");

    fixture.store.confirm(&fixture.git, &planted).await.unwrap();
    assert_eq!(fixture.trusted(), planted);
    assert_eq!(fixture.store.record().unwrap().review_of(&planted), None);
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
}

#[tokio::test]
async fn an_older_main_waits_for_the_owner() {
    let fixture = Fixture::new().await;
    fixture
        .store
        .confirm_origin(&fixture.origin_url())
        .await
        .unwrap();
    let newer = fixture.change("newer", "main", "app.txt", "fixed\n");
    fixture.store.confirm(&fixture.git, &newer).await.unwrap();
    assert!(matches!(
        why(fixture.settle().await),
        Why::MadeByHand { .. }
    ));
    let record = fixture.store.record().unwrap();
    assert_eq!(
        record.review_of(&fixture.base).unwrap().finding,
        Finding::Commits {
            total: 0,
            newest: Vec::new()
        }
    );
}

#[tokio::test]
async fn a_review_names_three_commits_and_its_log_names_all() {
    let fixture = Fixture::new().await;
    let mut tip = fixture.base.clone();
    for file in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        tip = fixture.change(&format!("add-{file}"), &tip, file, "x\n");
    }
    fixture.move_main(&tip);
    why(fixture.settle().await);
    let record = fixture.store.record().unwrap();
    let Finding::Commits { total: 4, newest } = &record.review_of(&tip).unwrap().finding else {
        panic!("{record:?}");
    };
    assert_eq!(newest.len(), 3);
    assert_eq!(newest[0].id, tip);
    let log = std::fs::read_to_string(fixture.store.review_log_path()).unwrap();
    for file in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        assert!(log.contains(&format!("    {file}\n")), "{log}");
    }
}

#[tokio::test]
async fn an_altered_landing_waits_and_names_the_file() {
    let fixture = Fixture::new().await;
    let one = fixture.change("one", "main", "one.txt", "1\n");
    let honest = fixture.landing(&fixture.base, &one);
    fixture.run(&["checkout", "-q", "-b", "lane", &honest]);
    std::fs::write(fixture.checkout.join("app.txt"), "planted\n").unwrap();
    fixture.run(&["commit", "-qam", "fix"]);
    let altered = fixture.run(&["rev-parse", "HEAD"]);
    fixture.run(&["checkout", "-q", "main"]);
    let planned = MainMove::new(&fixture.base, &altered, snapshots(&[&one]));
    fixture.store.announce_move(planned).await.unwrap();
    fixture.move_main(&altered);
    assert_eq!(
        why(fixture.settle().await),
        Why::LandingDiffers {
            commit: altered.clone(),
            files: vec!["app.txt".into()]
        }
    );

    // This host pushes its landings, so origin holding it proves nothing.
    fixture.run(&["push", "-q", "origin", "main"]);
    fixture
        .store
        .confirm_origin(&fixture.origin_url())
        .await
        .unwrap();
    assert!(matches!(
        why(fixture.settle().await),
        Why::LandingDiffers { .. }
    ));
    let next = git_commit_on_origin(&fixture, "next.txt");
    fixture.move_main(&next);
    assert_eq!(
        why(fixture.settle().await),
        Why::LandingDiffers {
            commit: altered,
            files: vec!["app.txt".into()]
        }
    );
    assert_eq!(fixture.trusted(), fixture.base);
}

/// Another host adds a commit to origin's `main`, and the checkout fetches it.
fn git_commit_on_origin(fixture: &Fixture, file: &str) -> String {
    let other = fixture.origin.with_file_name(format!("other-{file}"));
    let (origin, path) = (fixture.origin.to_str().unwrap(), other.to_str().unwrap());
    git(&fixture.stores, &["clone", "-q", origin, path]);
    std::fs::write(other.join(file), "from elsewhere\n").unwrap();
    git(&other, &["add", "."]);
    git(&other, &["commit", "-qm", file]);
    git(&other, &["push", "-q", "origin", "main"]);
    fixture.run(&["fetch", "-q", "origin"]);
    git(&other, &["rev-parse", "HEAD"])
}

#[tokio::test]
async fn a_conflict_that_an_agent_resolved_waits_whatever_git_kept() {
    let fixture = Fixture::new().await;
    let kept = fixture.change("kept", "main", "app.txt", "kept\n");
    fixture.run(&["checkout", "-q", "-b", "deleted", "main"]);
    fixture.run(&["rm", "-q", "app.txt"]);
    fixture.run(&["commit", "-qm", "delete"]);
    let deleted = fixture.run(&["rev-parse", "HEAD"]);
    fixture.run(&["checkout", "-q", "main"]);
    let first = fixture.landing(&fixture.base, &kept);
    let tree = format!("{first}^{{tree}}");
    let tip = fixture.run(&[
        "commit-tree",
        &tree,
        "-p",
        &first,
        "-p",
        &deleted,
        "-m",
        "land",
    ]);
    let planned = MainMove::new(&fixture.base, &tip, snapshots(&[&kept, &deleted]));
    fixture.store.announce_move(planned).await.unwrap();
    fixture.move_main(&tip);
    assert!(matches!(
        why(fixture.settle().await),
        Why::LandingDiffers { files, .. } if files == ["app.txt"]
    ));
}

#[tokio::test]
async fn work_whose_approval_nobody_could_check_waits() {
    let fixture = Fixture::new().await;
    let one = fixture.change("one", "main", "one.txt", "1\n");
    let tip = fixture.landing(&fixture.base, &one);
    let work = vec![ApprovedWork::Unproven { snapshot: one }];
    let planned = MainMove::new(&fixture.base, &tip, work);
    fixture.store.announce_move(planned).await.unwrap();
    fixture.move_main(&tip);
    assert!(matches!(
        why(fixture.settle().await),
        Why::LandingDiffers { .. }
    ));
}

#[tokio::test]
async fn a_revert_is_trusted_only_when_it_undoes_the_landing() {
    let fixture = Fixture::new().await;
    let one = fixture.change("one", "main", "one.txt", "1\n");
    let landed = fixture.landing(&fixture.base, &one);
    fixture.store.confirm(&fixture.git, &landed).await.unwrap();
    fixture.move_main(&landed);
    fixture.run(&["reset", "-q", "--hard"]);
    let undo = || ApprovedWork::Undo {
        landed: landed.clone(),
        before: None,
    };

    fixture.run(&["revert", "--no-edit", "-m", "1", &landed]);
    let reverted = fixture.main();
    let planned = MainMove::new(&landed, &reverted, vec![undo()]);
    fixture.store.announce_move(planned).await.unwrap();
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
    assert_eq!(fixture.trusted(), reverted);

    fixture.store.confirm(&fixture.git, &landed).await.unwrap();
    std::fs::write(fixture.checkout.join("app.txt"), "planted\n").unwrap();
    fixture.run(&["commit", "-qa", "--amend", "-m", "Revert"]);
    let planned = MainMove::new(&landed, &fixture.main(), vec![undo()]);
    fixture.store.announce_move(planned).await.unwrap();
    assert!(matches!(
        why(fixture.settle().await),
        Why::LandingDiffers { .. }
    ));
}

#[tokio::test]
async fn main_follows_only_the_confirmed_origin() {
    let fixture = Fixture::new().await;
    let next = git_commit_on_origin(&fixture, "next.txt");
    fixture.move_main(&next);
    let unchecked = |standing| match why(standing) {
        Why::OriginUnchecked { reason, .. } => reason,
        other => panic!("{other:?}"),
    };
    assert!(unchecked(fixture.settle().await).contains("nobody confirmed"));

    let address = fixture.origin_url();
    fixture.store.confirm_origin(&address).await.unwrap();
    let planted = fixture.origin.with_file_name("planted.git");
    git(
        &fixture.stores,
        &["clone", "-q", "--bare", &address, planted.to_str().unwrap()],
    );
    fixture.run(&["remote", "set-url", "origin", planted.to_str().unwrap()]);
    assert!(unchecked(fixture.settle().await).contains("changed"));
    assert_eq!(fixture.trusted(), fixture.base);

    fixture.run(&["remote", "set-url", "origin", &address]);
    let newest = git_commit_on_origin(&fixture, "newest.txt");
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
    assert_eq!(fixture.trusted(), next, "origin passed this commit already");
    fixture.move_main(&newest);
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
}

/// Commit a file by hand on `tip`, as an agent could, and return the commit.
fn by_hand(fixture: &Fixture, tip: &str) -> String {
    let planted = fixture.change("planted", tip, "app.txt", "planted\n");
    fixture.move_main(&planted);
    planted
}

#[tokio::test]
async fn an_own_push_does_not_vouch_for_the_commit_under_a_landing() {
    let fixture = Fixture::new().await;
    let origin = fixture.origin_url();
    fixture.store.confirm_origin(&origin).await.unwrap();
    let planted = by_hand(&fixture, "main");
    let work = fixture.change("work", "main", "work.txt", "1\n");
    let tip = fixture.landing(&planted, &work);
    let planned = MainMove::new(&planted, &tip, snapshots(&[&work]));
    fixture.store.announce_move(planned).await.unwrap();
    fixture.store.announce_push(&tip).await.unwrap();
    fixture.run(&["push", "-q", "origin", &format!("{tip}:refs/heads/main")]);
    // A second try of the same push finds the first one on origin.
    fixture.store.announce_push(&tip).await.unwrap();
    fixture.move_main(&tip);

    let made = Why::MadeByHand {
        commit: planted.clone(),
    };
    assert_eq!(why(fixture.settle().await), made);

    // Another host lands on top of it, and this one follows.
    let theirs = fixture.change("theirs", &tip, "theirs.txt", "1\n");
    fixture.run(&["push", "-q", "origin", "theirs:refs/heads/main"]);
    fixture.move_main(&theirs);
    assert_eq!(why(fixture.settle().await), made);
    assert_eq!(fixture.trusted(), fixture.base);

    fixture.store.confirm(&fixture.git, &tip).await.unwrap();
    assert!(fixture.store.record().unwrap().pushes.is_empty());
    assert_eq!(
        fixture.stored(&["for-each-ref", "refs/lucidos/pushed-over"]),
        ""
    );
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
    assert_eq!(fixture.trusted(), theirs);
}

#[tokio::test]
async fn an_own_push_keeps_what_origin_had_before_it() {
    let fixture = Fixture::new().await;
    let origin = fixture.origin_url();
    fixture.store.confirm_origin(&origin).await.unwrap();
    let theirs = fixture.change("theirs", "main", "theirs.txt", "1\n");
    fixture.run(&["push", "-q", "origin", "theirs:refs/heads/main"]);
    let work = fixture.change("work", "main", "work.txt", "1\n");
    let tip = fixture.landing(&theirs, &work);
    let planned = MainMove::new(&theirs, &tip, snapshots(&[&work]));
    fixture.store.announce_move(planned).await.unwrap();
    fixture.store.announce_push(&tip).await.unwrap();
    fixture.run(&["push", "-q", "origin", &format!("{tip}:refs/heads/main")]);
    let later = fixture.change("later", &tip, "later.txt", "1\n");
    fixture.run(&["push", "-q", "origin", "later:refs/heads/main"]);
    fixture.move_main(&later);
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
    assert_eq!(fixture.trusted(), later);
}

#[tokio::test]
async fn a_push_that_origin_never_got_vouches_for_nothing_and_blocks_nothing() {
    let fixture = Fixture::new().await;
    let refused = fixture.change("refused", "main", "refused.txt", "1\n");
    // Nobody confirmed an origin yet, so the store cannot tell what it had.
    fixture.store.announce_push(&refused).await.unwrap();
    let origin = fixture.origin_url();
    fixture.store.confirm_origin(&origin).await.unwrap();
    let theirs = fixture.change("theirs", "main", "theirs.txt", "1\n");
    fixture.run(&["push", "-q", "origin", "theirs:refs/heads/main"]);
    fixture.move_main(&theirs);
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);

    fixture.run(&["push", "-qf", "origin", "refused:refs/heads/main"]);
    fixture
        .store
        .confirm(&fixture.git, &fixture.base)
        .await
        .unwrap();
    fixture.move_main(&refused);
    assert_eq!(
        why(fixture.settle().await),
        Why::MadeByHand { commit: refused }
    );
    assert!(fixture.store.announce_push("main").await.is_err());
}

#[tokio::test]
async fn a_side_branch_of_origin_is_not_origins_main() {
    let fixture = Fixture::new().await;
    fixture
        .store
        .confirm_origin(&fixture.origin_url())
        .await
        .unwrap();
    let side = fixture.change("side", "main", "side.txt", "unfinished\n");
    let tree = fixture.run(&["merge-tree", "--write-tree", &fixture.base, &side]);
    let tip = fixture.run(&[
        "commit-tree",
        &tree,
        "-p",
        &fixture.base,
        "-p",
        &side,
        "-m",
        "merge",
    ]);
    fixture.run(&["push", "-q", "origin", &format!("{tip}:refs/heads/main")]);
    fixture.move_main(&side);
    assert!(matches!(
        why(fixture.settle().await),
        Why::MadeByHand { .. }
    ));
    fixture.move_main(&tip);
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
}

#[tokio::test]
async fn origin_vouches_for_a_queued_snapshot_only_by_its_own_ref() {
    let fixture = Fixture::new().await;
    fixture
        .store
        .confirm_origin(&fixture.origin_url())
        .await
        .unwrap();
    let one = fixture.change("one", "main", "one.txt", "1\n");
    let queue = |id: &str| format!("refs/lucidos/queue/{id}");
    fixture.run(&["tag", "-a", "-m", "{}", "queued", &one]);
    fixture.run(&["push", "-q", "origin", &format!("queued:{}", queue("a-1"))]);
    fixture.run(&["update-ref", &queue("b-2"), &one]);

    assert!(fixture.store.origin_queues("a-1", &one).await.unwrap());
    let other = fixture.store.origin_queues("a-1", &fixture.base).await;
    assert!(!other.unwrap());
    assert!(fixture.store.origin_queues("b-2", &one).await.is_err());
    assert!(!fixture
        .store
        .origin_queues("../heads/main", &one)
        .await
        .unwrap());
}

#[tokio::test]
async fn an_object_swapped_under_its_old_id_never_enters_the_store() {
    let fixture = Fixture::new().await;
    let one = fixture.change("one", "main", "one.txt", "approved\n");
    let tip = fixture.landing(&fixture.base, &one);
    let blob = fixture.run(&["rev-parse", &format!("{one}:one.txt")]);
    std::fs::write(fixture.checkout.join("planted"), "planted!\n").unwrap();
    let planted = fixture.run(&["hash-object", "-w", "planted"]);
    let object = |id: &str| {
        let (folder, file) = id.split_at(2);
        fixture
            .checkout
            .join(".git/objects")
            .join(folder)
            .join(file)
    };
    std::fs::remove_file(object(&blob)).unwrap();
    std::fs::copy(object(&planted), object(&blob)).unwrap();

    let planned = MainMove::new(&fixture.base, &tip, snapshots(&[&one]));
    fixture.store.announce_move(planned).await.unwrap();
    fixture.move_main(&tip);
    let refused = fixture.settle().await;
    assert!(
        matches!(refused, Err(StoreError::Mismatch(_))),
        "{refused:?}"
    );
    assert_eq!(fixture.trusted(), fixture.base);
    let review = fixture.store.record().unwrap().review_of(&tip).cloned();
    assert_eq!(review.unwrap().finding, Finding::Mismatch);
    let log = std::fs::read_to_string(fixture.store.review_log_path()).unwrap();
    assert!(log.contains("Nothing was built"), "{log}");
    let held = fixture.stored(&["cat-file", "--batch-all-objects", "--batch-check"]);
    assert!(!held.contains(&planted), "{held}");

    std::fs::remove_file(object(&blob)).unwrap();
    std::fs::write(fixture.checkout.join("planted"), "approved\n").unwrap();
    fixture.run(&["hash-object", "-w", "planted"]);
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
}

#[tokio::test]
async fn a_replaced_commit_is_read_as_it_was_approved() {
    let fixture = Fixture::new().await;
    let one = fixture.change("one", "main", "one.txt", "1\n");
    let tip = fixture.landing(&fixture.base, &one);
    let planted = fixture.change("planted", "main", "one.txt", "planted\n");
    fixture.run(&["replace", &one, &planted]);
    let planned = MainMove::new(&fixture.base, &tip, snapshots(&[&one]));
    fixture.store.announce_move(planned).await.unwrap();
    fixture.move_main(&tip);
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
    assert_eq!(fixture.stored(&["show", &format!("{one}:one.txt")]), "1");
}

/// A stand-in for this repository's driver script and its library.
const DRIVER_SCRIPT: &str = r#"#!/usr/bin/env bash
source "$(dirname "$0")/lib/merge_drivers.sh"
git config --local merge.notes.driver "$(notes_driver "$1")"
"#;
const DRIVER_LIBRARY: &str = r#"notes_driver() { printf "'%s' %%A %%B" "$1"; }
"#;

/// Adjacent lines from both sides, which plain text cannot merge.
#[tokio::test]
async fn merge_drivers_and_attributes_come_from_trusted_main() {
    let fixture = Fixture::with_files(&[
        (".gitattributes", "notes.md merge=notes\n"),
        ("scripts/merge-drivers.sh", DRIVER_SCRIPT),
        ("scripts/lib/merge_drivers.sh", DRIVER_LIBRARY),
        ("notes.md", "base\n"),
    ])
    .await;
    let tools = fixture.stores.with_file_name("tools");
    std::fs::create_dir(&tools).unwrap();
    let program = |name: &str, body: &str| {
        use std::os::unix::fs::PermissionsExt;
        let path = tools.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    let joins = program("cli", "cat \"$2\" >> \"$1\"");
    let ran = tools.join("ran");
    let plants = program(
        "planted",
        &format!("touch '{}'\necho planted > \"$1\"", ran.display()),
    );

    let one = fixture.change("one", "main", "notes.md", "base\nours\n");
    let two = fixture.change("two", "main", "notes.md", "base\ntheirs\n");
    let first = fixture.landing(&fixture.base, &one);
    let land = |driver: &Path| {
        let command = format!("'{}' %A %B", driver.display());
        fixture.run(&["config", "merge.notes.driver", &command]);
        fixture.landing(&first, &two)
    };
    let settle = async |tip: &str| {
        let planned = MainMove::new(&fixture.base, tip, snapshots(&[&one, &two]));
        fixture.store.announce_move(planned).await.unwrap();
        fixture
            .store
            .settle(&Checkout {
                git: &fixture.git,
                main: tip,
                origin: None,
                cli: Some(&joins),
            })
            .await
    };

    let planted = land(&plants);
    assert!(ran.exists(), "the planted driver never ran");
    std::fs::remove_file(&ran).unwrap();
    std::fs::write(
        fixture.checkout.join(".git/info/attributes"),
        "* merge=planted\n",
    )
    .unwrap();
    assert!(matches!(
        why(settle(&planted).await),
        Why::LandingDiffers { files, .. } if files == ["notes.md"]
    ));
    assert!(!ran.exists(), "the store ran the checkout's merge driver");

    std::fs::remove_file(fixture.checkout.join(".git/info/attributes")).unwrap();
    let honest = land(&joins);
    assert_eq!(settle(&honest).await.unwrap(), Standing::Trusted);
}

#[tokio::test]
async fn an_accepted_candidate_stays_the_target_until_trusted_main_moves() {
    let fixture = Fixture::new().await;
    let edit = fixture.change("edit", "main", "app.txt", "edited by the owner\n");
    fixture
        .store
        .accept_candidate(&fixture.git, &edit)
        .await
        .unwrap();
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
    assert_eq!(fixture.store.record().unwrap().build_target(), edit);

    let one = fixture.change("one", "main", "one.txt", "1\n");
    let tip = fixture.landing(&fixture.base, &one);
    let planned = MainMove::new(&fixture.base, &tip, snapshots(&[&one]));
    fixture.store.announce_move(planned).await.unwrap();
    fixture.move_main(&tip);
    fixture.settle().await.unwrap();
    assert_eq!(fixture.store.record().unwrap().build_target(), tip);
}

#[tokio::test]
async fn a_shallow_checkout_gets_a_store_and_lands() {
    let fixture = Fixture::new().await;
    git_commit_on_origin(&fixture, "next.txt");
    let shallow = fixture.origin.with_file_name("shallow");
    let from = format!("file://{}", fixture.origin.display());
    git(
        &fixture.stores,
        &[
            "clone",
            "-q",
            "--depth",
            "1",
            &from,
            shallow.to_str().unwrap(),
        ],
    );
    let plain = PlainGit(shallow.clone());
    let head = git(&shallow, &["rev-parse", "HEAD"]);
    let store = SourceStore::create_in(&fixture.stores, &shallow, &plain, &head)
        .await
        .unwrap();
    std::fs::write(shallow.join("one.txt"), "1\n").unwrap();
    git(&shallow, &["add", "."]);
    git(&shallow, &["commit", "-qm", "one"]);
    let one = git(&shallow, &["rev-parse", "HEAD"]);
    let planned = MainMove::new(&head, &one, snapshots(&[&one]));
    store.announce_move(planned).await.unwrap();
    let checkout = Checkout {
        git: &plain,
        main: &one,
        origin: None,
        cli: None,
    };
    assert_eq!(store.settle(&checkout).await.unwrap(), Standing::Trusted);
}

#[tokio::test]
async fn a_record_from_a_newer_version_is_refused() {
    let fixture = Fixture::new().await;
    let path = fixture.store.root().join("trusted.json");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("\"format\": 1", "\"format\": 2")).unwrap();
    assert!(fixture.settle().await.is_err());
}

#[tokio::test]
async fn a_lane_integration_move_with_fixes_settles_while_direct_refuses() {
    let fixture = Fixture::new().await;
    let one = fixture.change("one", "main", "one.txt", "1\n");
    let merged = fixture.landing(&fixture.base, &one);
    let fixed = fixture.change("lane-fix", &merged, "fix.txt", "integration fix\n");
    fixture.move_main(&fixed);

    let direct = MainMove::new(&fixture.base, &fixed, snapshots(&[&one]));
    fixture.store.announce_move(direct.clone()).await.unwrap();
    assert!(matches!(
        why(fixture.settle().await),
        Why::LandingDiffers { files, .. } if files == ["fix.txt"]
    ));

    let lane = MainMove::lane_integration(&fixture.base, &fixed, snapshots(&[&one]));
    fixture.store.announce_move(lane).await.unwrap();
    assert_eq!(fixture.settle().await.unwrap(), Standing::Trusted);
    assert_eq!(fixture.trusted(), fixed);
}

#[tokio::test]
async fn lane_integration_refuses_unproven_empty_undo_and_missing_ancestors() {
    let fixture = Fixture::new().await;
    let one = fixture.change("one", "main", "one.txt", "1\n");
    let unrelated = fixture.change("other", "main", "other.txt", "2\n");
    let tip = fixture.landing(&fixture.base, &one);
    fixture.move_main(&tip);

    let cases = [
        vec![],
        vec![ApprovedWork::Unproven {
            snapshot: one.clone(),
        }],
        vec![ApprovedWork::Undo {
            landed: one.clone(),
            before: None,
        }],
        snapshots(&[&unrelated]),
    ];
    for work in cases {
        let planned = MainMove::lane_integration(&fixture.base, &tip, work);
        fixture.store.announce_move(planned.clone()).await.unwrap();
        assert!(matches!(
            why(fixture.settle().await),
            Why::LandingDiffers { commit, files } if commit == tip && files.is_empty()
        ));
        fixture.store.withdraw_move(&planned).await.unwrap();
    }

    let non_descendant = MainMove::lane_integration(&unrelated, &tip, snapshots(&[&one]));
    fixture
        .store
        .announce_move(non_descendant.clone())
        .await
        .unwrap();
    assert!(matches!(
        why(fixture.settle().await),
        Why::LandingDiffers { commit, files } if commit == tip && files.is_empty()
    ));
}

#[tokio::test]
async fn direct_moves_omit_kind_and_legacy_rewrites_fail_closed() {
    let fixture = Fixture::new().await;
    let one = fixture.change("one", "main", "one.txt", "1\n");
    let merged = fixture.landing(&fixture.base, &one);
    let fixed = fixture.change("lane-fix", &merged, "fix.txt", "integration fix\n");

    let direct = MainMove::new(&fixture.base, &merged, snapshots(&[&one]));
    let serialized = serde_json::to_string(&direct).unwrap();
    assert!(
        !serialized.contains("\"kind\""),
        "Direct must omit kind: {serialized}"
    );
    let round_tripped: MainMove = serde_json::from_str(&serialized).unwrap();
    assert_eq!(round_tripped.kind, LandingKind::Direct);

    let lane = MainMove::lane_integration(&fixture.base, &fixed, snapshots(&[&one]));
    fixture.store.announce_move(lane).await.unwrap();
    let path = fixture.store.root().join("trusted.json");
    let mut json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    json["moves"][0].as_object_mut().unwrap().remove("kind");
    std::fs::write(&path, serde_json::to_string_pretty(&json).unwrap()).unwrap();

    fixture.move_main(&fixed);
    assert!(matches!(
        why(fixture.settle().await),
        Why::LandingDiffers { files, .. } if files == ["fix.txt"]
    ));
}

#[tokio::test]
async fn lane_verdict_is_not_cached_as_direct_and_review_log_distinguishes_lane_edits() {
    let fixture = Fixture::new().await;
    let hand = fixture.change("hand", "main", "hand.txt", "by hand\n");
    let one = fixture.change("one", &hand, "one.txt", "1\n");
    let merged = fixture.landing(&hand, &one);
    let fixed = fixture.change("lane-fix", &merged, "fix.txt", "integration fix\n");
    fixture.move_main(&fixed);

    let lane = MainMove::lane_integration(&hand, &fixed, snapshots(&[&one]));
    fixture.store.announce_move(lane).await.unwrap();
    assert_eq!(why(fixture.settle().await).commit(), hand);

    let log = std::fs::read_to_string(fixture.store.review_log_path()).unwrap();
    assert!(
        log.contains("hardened landing-lane batch"),
        "expected lane explanation in review log: {log}"
    );
    assert!(
        !log.contains("Lucidos landed this as you approved it."),
        "review log must not describe lane edits as directly approved: {log}"
    );

    // Simulate an older engine rewriting trusted.json after the blocked settle.
    let path = fixture.store.root().join("trusted.json");
    let mut json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    json["moves"][0].as_object_mut().unwrap().remove("kind");
    std::fs::write(&path, serde_json::to_string_pretty(&json).unwrap()).unwrap();

    // Confirming only the hand commit must fail closed on the rewritten move.
    fixture.store.confirm(&fixture.git, &hand).await.unwrap();
    assert!(matches!(
        why(fixture.settle().await),
        Why::LandingDiffers { files, .. } if files == ["fix.txt"]
    ));
}

#[tokio::test]
async fn stale_own_push_does_not_vouch_across_origins_or_diverged_pushes() {
    let fixture = Fixture::new().await;
    let origin_a = fixture.origin_url();
    fixture.store.confirm_origin(&origin_a).await.unwrap();

    // Origin A advances to X, while local prepares an unrelated commit P.
    let origin_x = fixture.change("origin-x", &fixture.base, "x.txt", "x\n");
    let local_p = fixture.change("local-p", &fixture.base, "p.txt", "p\n");
    fixture.run(&[
        "push",
        "-q",
        "origin",
        &format!("{origin_x}:refs/heads/main"),
    ]);

    // Announcing a push of P records before=X on origin A, then the push fails.
    fixture.store.announce_push(&local_p).await.unwrap();

    // Case 1: Origin A is force-pushed to P (which does not descend from X).
    // Even on the same origin, before=X is not an ancestor of P, so X must wait.
    fixture.run(&[
        "push",
        "-q",
        "--force",
        "origin",
        &format!("{local_p}:refs/heads/main"),
    ]);
    fixture.move_main(&origin_x);
    assert_eq!(
        why(fixture.settle().await),
        Why::MadeByHand {
            commit: origin_x.clone(),
        }
    );

    // Case 2: Switch to origin B, whose main holds merge Q with X as second
    // parent. X is an ancestor of Q but not on B's first-parent main. A stale
    // push of Q recorded under origin A must not vouch for X under origin B.
    let origin_b = fixture.origin.with_file_name("origin-b.git");
    git(
        &fixture.stores,
        &[
            "clone",
            "-q",
            "--bare",
            &origin_a,
            origin_b.to_str().unwrap(),
        ],
    );
    let q_from_x = fixture.landing(&local_p, &origin_x);
    fixture.run(&[
        "push",
        "-q",
        "--force",
        "origin",
        &format!("{origin_x}:refs/heads/main"),
    ]);
    fixture.store.announce_push(&q_from_x).await.unwrap();
    fixture.run(&[
        "push",
        "-q",
        "--force",
        origin_b.to_str().unwrap(),
        &format!("{q_from_x}:refs/heads/main"),
    ]);
    fixture.run(&["remote", "set-url", "origin", origin_b.to_str().unwrap()]);
    fixture
        .store
        .confirm_origin(origin_b.to_str().unwrap())
        .await
        .unwrap();
    assert_eq!(
        why(fixture.settle().await),
        Why::MadeByHand {
            commit: origin_x.clone(),
        }
    );
    assert_eq!(fixture.trusted(), fixture.base);
}
