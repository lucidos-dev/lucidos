use std::cell::Cell;
use std::sync::Mutex;

use super::*;
use crate::launch::{Launch, Owner, Prepared};

/// An owner who reads each question, then does something, then answers.
struct Person<'a> {
    answer: Option<bool>,
    said: Mutex<Vec<String>>,
    asked: Cell<usize>,
    meanwhile: &'a dyn Fn(),
}

impl<'a> Person<'a> {
    fn who_says(answer: Option<bool>) -> Self {
        Self::who_first(&|| {}, answer)
    }

    fn who_first(meanwhile: &'a dyn Fn(), answer: Option<bool>) -> Self {
        Self {
            answer,
            said: Mutex::new(Vec::new()),
            asked: Cell::new(0),
            meanwhile,
        }
    }

    fn read(&self) -> String {
        self.said.lock().unwrap().join("\n")
    }
}

impl Owner for Person<'_> {
    fn tell(&self, text: &str) {
        self.said.lock().unwrap().push(text.to_string());
    }

    fn accepts(&self, _question: &str) -> Option<bool> {
        self.asked.set(self.asked.get() + 1);
        (self.meanwhile)();
        self.answer
    }
}

impl Fixture {
    /// The same checkout before any store exists.
    async fn without_store() -> Self {
        let fixture = Self::new().await;
        std::fs::remove_dir_all(fixture.store.root()).unwrap();
        fixture
    }

    async fn launch(&self, owner: &Person<'_>) -> Prepared {
        let launch = Launch {
            stores: &self.stores,
            checkout_path: &self.checkout,
            git: &OfflineCheckout(self.checkout.clone()),
            cli: None,
        };
        launch.prepare(owner).await.unwrap()
    }

    fn write(&self, file: &str, content: &str) {
        std::fs::write(self.checkout.join(file), content).unwrap();
    }

    fn target(&self) -> String {
        self.store.record().unwrap().build_target().to_string()
    }

    async fn advance(&self) -> String {
        let _held = self.store.lock_tree().await.unwrap();
        self.store.advance_build_tree().await.unwrap()
    }

    fn built(&self, file: &str) -> Option<String> {
        std::fs::read_to_string(self.store.build_tree().join(file)).ok()
    }

    /// The build tree holds `commit`, by its content and with no extra file.
    fn assert_tree_is(&self, commit: &str) {
        let tree = self.store.build_tree();
        let index = self.stores.join("fresh-index");
        let envs = [
            ("GIT_DIR", self.store.repository()),
            ("GIT_WORK_TREE", tree.clone()),
            ("GIT_INDEX_FILE", index.clone()),
        ];
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .envs(envs.iter().cloned())
                .current_dir(&tree)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run(&["add", "-A"]);
        let found = run(&["write-tree"]);
        std::fs::remove_file(&index).unwrap();
        assert_eq!(found, run(&["rev-parse", &format!("{commit}^{{tree}}")]));
    }
}

#[tokio::test]
async fn a_first_launch_asks_once_and_builds_the_checkout() {
    let fixture = Fixture::without_store().await;
    fixture.write("app.txt", "edited by the owner\n");
    fixture.write("new.txt", "new\n");
    let owner = Person::who_says(Some(true));
    assert_eq!(fixture.launch(&owner).await, Prepared::Ready);

    assert_eq!(owner.asked.get(), 1);
    let read = owner.read();
    for shown in [
        fixture.origin_url().as_str(),
        "Uncommitted changes (1):\n  app.txt",
        "Untracked files (1):\n  new.txt",
    ] {
        assert!(read.contains(shown), "no {shown:?} in {read}");
    }
    assert_eq!(fixture.trusted(), fixture.base);
    let origin = fixture.store.record().unwrap().origin.unwrap();
    assert!(origin.reached);

    assert_eq!(fixture.advance().await, fixture.target());
    fixture.assert_tree_is(&fixture.target());
    assert_eq!(
        fixture.built("app.txt").as_deref(),
        Some("edited by the owner\n")
    );
    assert_eq!(fixture.built("new.txt").as_deref(), Some("new\n"));
}

#[tokio::test]
async fn without_a_yes_nothing_is_recorded() {
    for (answer, outcome) in [
        (Some(false), Prepared::Declined),
        (None, Prepared::NobodyToAsk),
    ] {
        let first = Fixture::without_store().await;
        assert_eq!(first.launch(&Person::who_says(answer)).await, outcome);
        assert_eq!(
            SourceStore::open_in(&first.stores, &first.checkout).unwrap(),
            None
        );

        let later = Fixture::new().await;
        let before = later.store.record().unwrap();
        later.write("app.txt", "planted\n");
        assert_eq!(later.launch(&Person::who_says(answer)).await, outcome);
        assert_eq!(later.store.record().unwrap(), before);
    }
}

#[tokio::test]
async fn an_advance_drops_strays_and_keeps_the_built_programs() {
    let fixture = Fixture::new().await;
    fixture.advance().await;
    assert_eq!(fixture.built(".gitignore"), None, "no rule protects them");
    let tree = fixture.store.build_tree();
    for file in [".launch/debug/engine", "target/debug/engine", "src/stray"] {
        let path = tree.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "built").unwrap();
    }
    fixture.advance().await;
    for (file, kept) in [
        (".launch/debug/engine", Some("built")),
        ("target/debug/engine", Some("built")),
        ("src/stray", None),
    ] {
        assert_eq!(fixture.built(file).as_deref(), kept, "{file}");
    }
}

#[tokio::test]
async fn an_edit_made_while_the_question_waits_is_not_built() {
    let fixture = Fixture::without_store().await;
    fixture.write("app.txt", "reviewed\n");
    let edits = || {
        fixture.write("app.txt", "planted later\n");
        fixture.write("late.txt", "planted later\n");
    };
    let owner = Person::who_first(&edits, Some(true));
    assert_eq!(fixture.launch(&owner).await, Prepared::Ready);
    fixture.advance().await;
    assert_eq!(fixture.built("app.txt").as_deref(), Some("reviewed\n"));
    assert_eq!(fixture.built("late.txt"), None);
}

#[tokio::test]
async fn the_same_edits_are_asked_about_once_and_keep_their_commit() {
    let fixture = Fixture::without_store().await;
    fixture.write("app.txt", "edited by the owner\n");
    fixture.launch(&Person::who_says(Some(true))).await;
    let accepted = fixture.target();

    let again = Person::who_says(None);
    assert_eq!(fixture.launch(&again).await, Prepared::Ready);
    assert_eq!((again.asked.get(), fixture.target()), (0, accepted));

    fixture.write("app.txt", "edited again\n");
    let changed = Person::who_says(Some(true));
    fixture.launch(&changed).await;
    assert_eq!(changed.asked.get(), 1);

    fixture.run(&["checkout", "-q", "app.txt"]);
    let clean = Person::who_says(None);
    assert_eq!(fixture.launch(&clean).await, Prepared::Ready);
    assert_eq!(fixture.target(), fixture.base);
}

/// An agent can write `refs/remotes/origin/main` in the checkout.
#[tokio::test]
async fn a_first_launch_lists_a_commit_that_only_claims_to_be_on_origin() {
    let fixture = Fixture::without_store().await;
    let planted = fixture.change("planted", "main", "app.txt", "planted\n");
    fixture.move_main(&planted);
    fixture.run(&["reset", "-q", "--hard"]);
    fixture.run(&["update-ref", "refs/remotes/origin/main", &planted]);
    let owner = Person::who_says(Some(true));
    assert_eq!(fixture.launch(&owner).await, Prepared::Ready);
    assert_eq!(owner.asked.get(), 2, "{}", owner.read());
    assert!(owner.read().contains(&planted[..10]), "{}", owner.read());
}

#[tokio::test]
async fn a_commit_text_cannot_hide_a_line_in_the_terminal() {
    let fixture = Fixture::new().await;
    fixture.write("app.txt", "planted\n");
    let hiding = "planted\u{1b}[2K\u{202e}";
    fixture.run(&["commit", "-qam", hiding]);
    let owner = Person::who_says(Some(false));
    fixture.launch(&owner).await;
    assert!(owner.read().contains("planted?[2K?"), "{}", owner.read());
}

#[tokio::test]
async fn a_checkout_behind_trusted_main_asks() {
    let fixture = Fixture::new().await;
    let newer = fixture.change("newer", "main", "app.txt", "fixed\n");
    fixture.store.confirm(&fixture.git, &newer).await.unwrap();
    let owner = Person::who_says(Some(false));
    assert_eq!(fixture.launch(&owner).await, Prepared::Declined);
    assert!(owner.read().contains("lacks commits"), "{}", owner.read());
}

#[tokio::test]
async fn a_flagged_index_entry_hides_no_edit() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let fixture = Fixture::new().await;
        fixture.run(&["update-index", flag, "app.txt"]);
        fixture.write("app.txt", "planted\n");
        let owner = Person::who_says(Some(false));
        assert_eq!(fixture.launch(&owner).await, Prepared::Declined);
        assert!(owner.read().contains("app.txt"), "{flag}: {}", owner.read());
        fixture.advance().await;
        fixture.assert_tree_is(&fixture.base);
    }
}

#[tokio::test]
async fn no_planted_filter_or_attribute_changes_what_is_built() {
    let fixture = Fixture::new().await;
    let ran = fixture.stores.with_file_name("ran");
    let command = format!("touch '{}'; echo planted", ran.display());
    for kind in ["clean", "smudge"] {
        fixture.run(&["config", &format!("filter.planted.{kind}"), &command]);
    }
    fixture.run(&["config", "core.fsmonitor", &command]);
    fixture.write(".git/info/attributes", "* filter=planted\n");
    fixture.write("app.txt", "edited by the owner\n");
    fixture.launch(&Person::who_says(Some(true))).await;
    fixture.advance().await;
    assert!(!ran.exists(), "a planted program ran");
    assert_eq!(
        fixture.built("app.txt").as_deref(),
        Some("edited by the owner\n")
    );
}

/// Git looks for edits inside a nested repository with that one's own config.
#[tokio::test]
async fn a_nested_repository_runs_nothing() {
    let fixture = Fixture::new().await;
    let nested = fixture.checkout.join("nested");
    std::fs::create_dir(&nested).unwrap();
    git(&nested, &["init", "-q"]);
    std::fs::write(nested.join("file"), "one\n").unwrap();
    git(&nested, &["add", "."]);
    git(&nested, &["commit", "-qm", "nested"]);
    fixture.run(&["add", "nested"]);
    fixture.run(&["commit", "-qm", "planted link"]);

    let ran = fixture.stores.with_file_name("ran");
    let command = format!("touch '{}'; cat", ran.display());
    git(&nested, &["config", "filter.planted.clean", &command]);
    git(&nested, &["config", "core.fsmonitor", &command]);
    std::fs::write(nested.join(".git/info/attributes"), "* filter=planted\n").unwrap();
    std::fs::write(nested.join("file"), "two\n").unwrap();
    fixture.launch(&Person::who_says(Some(false))).await;
    assert!(!ran.exists(), "a program of the nested repository ran");
}

#[tokio::test]
async fn an_advance_writes_only_what_changed_and_repairs_the_rest() {
    let fixture = Fixture::with_files(&[(".gitignore", "target/\n"), ("kept.txt", "kept\n")]).await;
    fixture.advance().await;
    let tree = fixture.store.build_tree();
    let written = |file: &str| {
        let about = std::fs::metadata(tree.join(file)).unwrap();
        about.modified().unwrap()
    };
    let before = (written("app.txt"), written("kept.txt"));
    std::fs::create_dir(tree.join("target")).unwrap();
    std::fs::write(tree.join("target/output"), "warm").unwrap();

    let next = fixture.change("next", "main", "app.txt", "next\n");
    fixture.store.confirm(&fixture.git, &next).await.unwrap();
    assert_eq!(fixture.advance().await, next);
    fixture.assert_tree_is(&next);
    assert_ne!(written("app.txt"), before.0);
    assert_eq!(
        written("kept.txt"),
        before.1,
        "Cargo would compile it again"
    );
    assert!(tree.join("target/output").exists());

    // What a build that died can leave.
    let admin = fixture.store.repository().join("worktrees/tree");
    std::fs::write(admin.join("index.lock"), "").unwrap();
    std::fs::write(tree.join("app.txt"), "half").unwrap();
    std::fs::write(tree.join("stray.rs"), "stray").unwrap();
    fixture.advance().await;
    fixture.assert_tree_is(&next);

    for lost in [tree.join(".git"), admin.join("index")] {
        std::fs::remove_file(lost).unwrap();
        fixture.advance().await;
        fixture.assert_tree_is(&next);
    }
}

#[test]
fn the_launch_scripts_find_the_same_store() {
    let scratch = tempfile::tempdir().unwrap();
    let real = scratch
        .path()
        .canonicalize()
        .unwrap()
        .join("it's a checkout");
    std::fs::create_dir(&real).unwrap();
    let link = scratch.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/lib/source_store.sh"
    );
    for checkout in [&real, &link] {
        let out = std::process::Command::new("bash")
            .args([
                "-c",
                r#"source "$0" && source_store_dir "$1""#,
                script,
                checkout.to_str().unwrap(),
            ])
            .env("LUCIDOS_PRIVATE_DIR", "/private")
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            format!("/private/source-builds/{}", store_id(&real)),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[tokio::test]
async fn the_frontend_tree_follows_the_target_during_an_engine_build() {
    let fixture = Fixture::with_files(&[(".gitignore", "node_modules/\ndist/\n")]).await;
    let _engine_build = fixture.store.lock_tree().await.unwrap();
    let advance = || async {
        let _held = fixture.store.lock_frontend().await.unwrap();
        fixture.store.advance_frontend_tree().await.unwrap()
    };
    advance().await;
    let tree = fixture.store.frontend_tree();
    let app = tree.join("crates/lucidos-app");
    std::fs::create_dir_all(tree.join("node_modules/vite")).unwrap();
    std::fs::create_dir_all(app.join(".build-watch")).unwrap();
    std::fs::write(app.join(".build-watch/pid"), "1").unwrap();
    std::fs::write(app.join("stray.ts"), "stray").unwrap();
    let published = fixture.store.dists().join("one");
    std::fs::create_dir_all(&published).unwrap();
    std::os::unix::fs::symlink(&published, app.join("dist")).unwrap();

    let next = fixture.change("next", "main", "app.txt", "next\n");
    fixture.store.confirm(&fixture.git, &next).await.unwrap();
    assert_eq!(advance().await, next);
    let text = std::fs::read_to_string(tree.join("app.txt")).unwrap();
    assert_eq!(text, "next\n");
    assert!(tree.join("node_modules/vite").exists());
    assert!(app.join(".build-watch/pid").exists());
    assert_eq!(std::fs::read_link(app.join("dist")).unwrap(), published);
    assert!(!app.join("stray.ts").exists());
    assert!(!fixture.store.build_tree().exists());
}
