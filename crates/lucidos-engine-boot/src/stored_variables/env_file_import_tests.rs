use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

use super::*;
use crate::test_support::{setup_test_db, teardown_test_db, MockEventEmitter};
use lucidos_store::engine::event_bus::{BusEvent, SystemEvent};
use lucidos_store::engine::thread_events::notification::SettingsPage;

const SECRET: &str = "s3cret-marker";

struct Workspace {
    pool: PgPool,
    db: String,
    bus: MockEventEmitter,
    dir: tempfile::TempDir,
}

impl Workspace {
    async fn with_env_file(contents: &str) -> Self {
        let (pool, db) = setup_test_db().await;
        let bus = MockEventEmitter::with_pool(pool.clone());
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join(lucidos_store::core::DATA_DIR)).expect("data dir");
        let workspace = Self { pool, db, bus, dir };
        workspace.write_env_file(contents);
        workspace
    }

    fn write_env_file(&self, contents: &str) {
        std::fs::write(self.env_file(), contents).expect("write");
    }

    fn data(&self) -> PathBuf {
        self.dir.path().join(lucidos_store::core::DATA_DIR)
    }

    fn env_file(&self) -> PathBuf {
        self.data().join(".env")
    }

    async fn start(&self) {
        migrate_env_file_to_db(&self.pool, &self.bus, self.dir.path()).await;
    }

    async fn save(&self, name: &str, value: &str) {
        EnvironmentVariableStore::upsert(&self.bus, name, value, None)
            .await
            .expect("save");
    }

    async fn saved(&self, name: &str) -> Option<String> {
        EnvironmentVariableStore::get(&self.pool, name)
            .await
            .expect("get")
            .map(|variable| variable.value)
    }

    fn moved_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<_> = std::fs::read_dir(self.data())
            .expect("read data")
            .map(|entry| entry.expect("entry").path())
            .filter(|path| path != &self.env_file())
            .collect();
        files.sort();
        files
    }

    fn notices(&self) -> Vec<(String, String)> {
        self.bus
            .emitted()
            .into_iter()
            .filter_map(|event| match event {
                BusEvent::System(SystemEvent::NotificationCreated {
                    title,
                    message,
                    tap,
                    ..
                }) => {
                    assert_eq!(
                        serde_json::to_value(tap).unwrap(),
                        serde_json::to_value(SettingsPage::ENVIRONMENT_VARIABLES.tap()).unwrap()
                    );
                    Some((title, message))
                }
                _ => None,
            })
            .collect()
    }

    fn assert_moved_aside_once(&self, contents: &str) -> String {
        assert!(!self.env_file().exists(), "data/.env must be moved");
        let moved = self.moved_files();
        assert_eq!(moved.len(), 1, "the content must stay on disk: {moved:?}");
        assert_eq!(std::fs::read_to_string(&moved[0]).unwrap(), contents);
        assert_eq!(mode(&moved[0]), 0o600);
        let message = self.only_notice("Part of an old settings file was not imported");
        assert!(message.contains(&moved[0].display().to_string()));
        message
    }

    fn only_notice(&self, expected_title: &str) -> String {
        let notices = self.notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        let (title, message) = notices.into_iter().next().unwrap();
        assert_eq!(title, expected_title);
        assert!(!message.contains(SECRET), "{message}");
        message
    }

    async fn end(self) {
        teardown_test_db(&self.db).await;
    }
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

async fn assert_kept(contents: &str, told: &str) {
    let ws = Workspace::with_env_file(contents).await;
    ws.start().await;
    let message = ws.assert_moved_aside_once(contents);
    assert!(message.contains(told), "{message}");
    assert_eq!(ws.saved("MY_FLAG").await.as_deref(), Some("1"));

    ws.start().await;
    ws.assert_moved_aside_once(contents);
    ws.end().await;
}

#[tokio::test]
async fn a_comment_keeps_the_file() {
    assert_kept("# old key: s3cret-marker\nMY_FLAG=1\n", "1 comment").await;
}

#[tokio::test]
async fn a_line_without_an_equals_sign_keeps_the_file() {
    assert_kept("MY_FLAG=1\ns3cret-marker\n", "1 line").await;
}

#[tokio::test]
async fn a_reserved_name_keeps_the_file_and_is_named() {
    assert_kept("MY_FLAG=1\nCRED_OLD=s3cret-marker\n", "`CRED_OLD`").await;
}

#[tokio::test]
async fn an_unusable_name_keeps_the_file_and_is_only_counted() {
    assert_kept("MY_FLAG=1\ns3cret-marker=x\n", "1 line").await;
}

#[tokio::test]
async fn a_second_value_for_one_name_keeps_the_file() {
    assert_kept("MY_FLAG=1\nMY_FLAG=s3cret-marker\n", "`MY_FLAG`").await;
}

#[tokio::test]
async fn a_value_that_differs_from_the_saved_one_keeps_the_file_and_the_saved_value() {
    let contents = "TOKEN_PATH=s3cret-marker\n";
    let ws = Workspace::with_env_file(contents).await;
    ws.save("TOKEN_PATH", "saved").await;
    ws.start().await;
    let message = ws.assert_moved_aside_once(contents);
    assert!(message.contains("`TOKEN_PATH`"), "{message}");
    assert_eq!(ws.saved("TOKEN_PATH").await.as_deref(), Some("saved"));
    ws.end().await;
}

#[tokio::test]
async fn a_fully_stored_file_is_deleted_without_a_notice() {
    let installer = include_str!("../../../../install.sh");
    let [open, close] = INSTALLER_MARKERS;
    assert!(installer.contains(&format!("printf '{open}\\n%s\\n{close}\\n'")));
    let ws = Workspace::with_env_file(&format!(
        "\nexport MY_FLAG='1'\nSAVED=same\n{open}\nOPENAI_API_KEY=test-key\n{close}\n"
    ))
    .await;
    ws.save("SAVED", "same").await;
    ws.start().await;
    assert!(!ws.env_file().exists());
    assert_eq!(ws.moved_files(), Vec::<PathBuf>::new());
    assert_eq!(ws.notices(), []);
    assert_eq!(ws.saved("MY_FLAG").await.as_deref(), Some("1"));
    assert_eq!(
        ws.saved("OPENAI_API_KEY").await.as_deref(),
        Some("test-key")
    );
    ws.end().await;
}

#[tokio::test]
async fn a_failed_import_is_announced_once_and_the_next_start_retries() {
    let contents = "MY_FLAG=s3cret-marker\nOTHER_FLAG=1\n";
    let ws = Workspace::with_env_file(contents).await;
    sqlx::query(
        "ALTER TABLE environment_variables ADD CONSTRAINT refuse CHECK (name <> 'MY_FLAG')",
    )
    .execute(&ws.pool)
    .await
    .expect("constraint");
    ws.start().await;
    ws.start().await;
    assert_eq!(std::fs::read_to_string(ws.env_file()).unwrap(), contents);
    assert_eq!(ws.moved_files(), Vec::<PathBuf>::new());
    assert_eq!(ws.saved("OTHER_FLAG").await.as_deref(), Some("1"));
    let message = ws.only_notice("Part of an old settings file could not be saved");
    assert!(message.contains("`MY_FLAG`"), "{message}");
    assert!(!message.contains("OTHER_FLAG"), "{message}");

    sqlx::query("ALTER TABLE environment_variables DROP CONSTRAINT refuse")
        .execute(&ws.pool)
        .await
        .expect("drop constraint");
    ws.start().await;
    assert!(!ws.env_file().exists(), "everything is stored now");
    assert_eq!(ws.saved("MY_FLAG").await.as_deref(), Some(SECRET));
    assert_eq!(ws.notices().len(), 1);
    ws.end().await;
}

#[tokio::test]
async fn a_failed_import_does_not_hide_a_name_that_waits_for_the_user() {
    let ws = Workspace::with_env_file("MY_FLAG=1\nBASH_ENV=/tmp/x\n").await;
    sqlx::query(
        "ALTER TABLE environment_variables ADD CONSTRAINT refuse CHECK (name <> 'MY_FLAG')",
    )
    .execute(&ws.pool)
    .await
    .expect("constraint");
    ws.start().await;
    let titles: Vec<_> = ws.notices().into_iter().map(|(title, _)| title).collect();
    assert_eq!(
        titles,
        [
            "Part of an old settings file could not be saved",
            "An old settings file is waiting for you"
        ]
    );
    ws.end().await;
}

#[tokio::test]
async fn a_file_that_is_not_text_stays_and_is_announced_once() {
    let contents = b"MY_FLAG=s3cret-marker\xff\n";
    let ws = Workspace::with_env_file("").await;
    std::fs::write(ws.env_file(), contents).unwrap();
    ws.start().await;
    ws.start().await;
    assert_eq!(std::fs::read(ws.env_file()).unwrap(), contents);
    assert_eq!(ws.moved_files(), Vec::<PathBuf>::new());
    assert_eq!(ws.saved("MY_FLAG").await, None);
    let message = ws.only_notice("An old settings file could not be read");
    assert!(message.contains("not UTF-8 text"), "{message}");
    assert!(message.contains(&ws.env_file().display().to_string()));
    ws.end().await;
}

#[tokio::test]
async fn a_file_that_cannot_be_opened_stays_and_is_announced_once() {
    let ws = Workspace::with_env_file("").await;
    std::fs::remove_file(ws.env_file()).unwrap();
    std::fs::create_dir(ws.env_file()).unwrap();
    ws.start().await;
    ws.start().await;
    assert!(ws.env_file().is_dir());
    let message = ws.only_notice("An old settings file could not be read");
    assert!(message.contains("could not open it"), "{message}");
    ws.end().await;
}

#[tokio::test]
async fn a_link_to_nothing_is_not_announced() {
    let ws = Workspace::with_env_file("").await;
    std::fs::remove_file(ws.env_file()).unwrap();
    symlink("nowhere", ws.env_file()).unwrap();
    ws.start().await;
    assert!(ws.env_file().is_symlink());
    assert_eq!(ws.notices(), []);
    ws.end().await;
}

#[tokio::test]
async fn a_name_only_the_user_may_set_holds_the_file_and_is_announced_once() {
    let contents = "BASH_ENV=s3cret-marker\nCHROME=/tmp/chrome\nMY_FLAG=1\n";
    let ws = Workspace::with_env_file(contents).await;
    ws.start().await;
    assert_eq!(ws.saved("BASH_ENV").await, None);
    assert_eq!(ws.saved("CHROME").await, None);
    assert_eq!(ws.saved("MY_FLAG").await.as_deref(), Some("1"));
    assert_eq!(std::fs::read_to_string(ws.env_file()).unwrap(), contents);
    let notices = ws.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "An old settings file is waiting for you");
    assert!(notices[0].1.contains("`BASH_ENV`") && notices[0].1.contains("`CHROME`"));
    assert!(!notices[0].1.contains(SECRET));

    ws.save("CHROME", "/tmp/chrome").await;
    ws.start().await;
    assert!(ws.env_file().exists());
    assert_eq!(ws.notices().len(), 1, "a partly settled file is not new");

    ws.save("BASH_ENV", SECRET).await;
    ws.start().await;
    assert!(!ws.env_file().exists(), "nothing is left to import");
    assert_eq!(ws.moved_files(), Vec::<PathBuf>::new());

    ws.write_env_file("LD_PRELOAD=/tmp/x.so\n");
    ws.start().await;
    assert_eq!(ws.notices().len(), 2, "a later file gets its own notice");
    ws.end().await;
}

#[tokio::test]
async fn a_moved_file_with_no_notice_is_announced_at_the_next_start() {
    let ws = Workspace::with_env_file("").await;
    let unannounced = ".env.not-imported-20260101T000001Z";
    for (name, contents) in [
        (".env.not-imported-20260101T000000Z", ""),
        (unannounced, "# note\n"),
        (".env.not-imported-[x](y)", "# note\n"),
    ] {
        std::fs::write(ws.data().join(name), contents).unwrap();
    }
    ws.start().await;
    ws.start().await;
    let notices = ws.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].1.contains(unannounced));
    ws.end().await;
}

#[tokio::test]
async fn an_unwritable_gitignore_keeps_the_file_and_is_announced_once() {
    let ws = Workspace::with_env_file("# s3cret-marker\n").await;
    std::fs::create_dir(ws.dir.path().join(".gitignore")).unwrap();
    ws.start().await;
    ws.start().await;
    assert!(ws.env_file().exists());
    assert_eq!(ws.moved_files(), Vec::<PathBuf>::new());
    let notices = ws.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].1.contains("could not move"));
    assert!(!notices[0].1.contains(SECRET));
    ws.end().await;
}

#[tokio::test]
async fn a_linked_file_moves_the_link_and_leaves_its_target_alone() {
    let ws = Workspace::with_env_file("").await;
    std::fs::remove_file(ws.env_file()).unwrap();
    let target = ws.dir.path().join("shared-env");
    std::fs::write(&target, "# note\n").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
    symlink("../shared-env", ws.env_file()).unwrap();
    ws.start().await;
    let moved = ws.moved_files();
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert!(moved[0].is_symlink());
    assert_eq!(std::fs::read_to_string(&moved[0]).unwrap(), "# note\n");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "# note\n");
    assert_eq!(mode(&target), 0o644);
    assert_eq!(ws.notices().len(), 1);
    ws.end().await;
}

#[test]
fn a_moved_file_never_replaces_another() {
    let dir = tempfile::tempdir().unwrap();
    let env_file = dir.path().join(".env");
    let taken = dir.path().join(".env.not-imported-20260101T000000Z");
    std::fs::write(&env_file, "new").unwrap();
    std::fs::write(&taken, "old").unwrap();
    let (_, moved) = reserve_free_name(&env_file, "20260101T000000Z").unwrap();
    assert!(is_moved_name(moved.file_name().unwrap().to_str().unwrap()));
    assert_ne!(moved, taken);
    assert_eq!(std::fs::read_to_string(&taken).unwrap(), "old");
    assert_eq!(mode(&moved), 0o600);
}

#[tokio::test]
async fn a_hard_linked_file_moves_and_leaves_its_other_name_alone() {
    let ws = Workspace::with_env_file("").await;
    std::fs::remove_file(ws.env_file()).unwrap();
    let other = ws.dir.path().join("shared-env");
    std::fs::write(&other, "# note\n").unwrap();
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::hard_link(&other, ws.env_file()).unwrap();
    ws.start().await;
    let moved = ws.moved_files();
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert_eq!(std::fs::read_to_string(&moved[0]).unwrap(), "# note\n");
    assert_eq!(mode(&moved[0]), 0o600);
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "# note\n");
    assert_eq!(mode(&other), 0o644);
    ws.end().await;
}

#[test]
fn a_file_replaced_after_the_read_is_not_moved() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join(lucidos_store::core::DATA_DIR);
    std::fs::create_dir_all(&data).unwrap();
    let env_file = data.join(".env");
    std::fs::write(&env_file, "NEW_NAME=value\n").unwrap();
    move_aside(
        &lucidos_store::core::repository_lock::held_for_test(),
        dir.path(),
        &env_file,
        "# note\n",
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&env_file).unwrap(),
        "NEW_NAME=value\n"
    );
    assert_eq!(std::fs::read_dir(&data).unwrap().count(), 1);
}

#[test]
fn a_capture_the_import_never_read_goes_back() {
    let dir = tempfile::tempdir().unwrap();
    let env_file = dir.path().join(".env");
    let moved = dir.path().join(".env.not-imported-20260101T000000Z");
    std::fs::write(&moved, "NEW_NAME=value\n").unwrap();
    settle_capture(&env_file, &moved, "# note\n", "20260101T000000Z").unwrap();
    assert_eq!(
        std::fs::read_to_string(&env_file).unwrap(),
        "NEW_NAME=value\n"
    );
    assert!(!moved.exists());
}

#[test]
fn a_capture_never_replaces_a_newer_data_env() {
    let dir = tempfile::tempdir().unwrap();
    let env_file = dir.path().join(".env");
    let moved = dir.path().join(".env.not-imported-20260101T000000Z");
    std::fs::write(&moved, "NEW_NAME=value\n").unwrap();
    std::fs::write(&env_file, "NEWER=value\n").unwrap();
    settle_capture(&env_file, &moved, "# note\n", "20260101T000000Z").unwrap();
    assert_eq!(std::fs::read_to_string(&env_file).unwrap(), "NEWER=value\n");
    assert_eq!(std::fs::read_to_string(&moved).unwrap(), "NEW_NAME=value\n");
}

#[test]
fn a_capture_that_cannot_be_copied_goes_back() {
    let dir = tempfile::tempdir().unwrap();
    let env_file = dir.path().join(".env");
    let moved = dir.path().join(".env.not-imported-20260101T000000Z");
    std::fs::write(&moved, "# note\n").unwrap();
    let unreachable_stamp = "missing/20260101T000000Z";
    assert!(settle_or_put_back(&env_file, &moved, "# note\n", unreachable_stamp).is_err());
    assert_eq!(std::fs::read_to_string(&env_file).unwrap(), "# note\n");
    assert!(!moved.exists());
}
