#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn migrate(home: &Path) -> Output {
    migrate_from(home, home)
}

fn migrate_from(home: &Path, worktree: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lucidos"))
        .arg("migrate-claude-profile")
        .current_dir(worktree)
        .env("HOME", home)
        .output()
        .unwrap()
}

#[test]
fn migration_preserves_the_logical_profile_and_session_after_worktree_removal() {
    let home = tempfile::tempdir().unwrap();
    let profile = home.path().join(".claude");
    fs::create_dir(&profile).unwrap();
    fs::write(profile.join(".credentials.json"), "synthetic credentials").unwrap();
    fs::create_dir(profile.join("projects")).unwrap();
    fs::write(profile.join("projects/session.jsonl"), "synthetic session").unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let migrated = migrate_from(home.path(), worktree.path());
    assert!(migrated.status.success(), "{migrated:?}");
    worktree.close().unwrap();

    assert_eq!(
        fs::read_link(&profile).unwrap(),
        Path::new(".claude-state/profile")
    );
    assert_eq!(
        fs::read(profile.join(".credentials.json")).unwrap(),
        b"synthetic credentials"
    );
    assert_eq!(
        fs::read(profile.join("projects/session.jsonl")).unwrap(),
        b"synthetic session"
    );
}

#[test]
fn migration_resumes_a_staged_exchange_and_can_be_repeated() {
    use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt};

    let home = tempfile::tempdir().unwrap();
    let profile = home.path().join(".claude");
    let state = home.path().join(".claude-state");
    fs::create_dir(&profile).unwrap();
    fs::write(profile.join(".credentials.json"), "synthetic credentials").unwrap();
    let before = fs::metadata(&profile).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&state).unwrap();
    symlink(".claude-state/profile", state.join("profile")).unwrap();

    for _ in 0..2 {
        let result = migrate(home.path());
        assert!(result.status.success(), "{result:?}");
        let after = fs::metadata(&profile).unwrap();
        assert_eq!((after.dev(), after.ino()), (before.dev(), before.ino()));
        assert_eq!(
            fs::read(profile.join(".credentials.json")).unwrap(),
            b"synthetic credentials"
        );
    }
    assert_eq!(fs::metadata(&state).unwrap().mode() & 0o777, 0o700);
}

#[test]
fn migration_refuses_conflicting_paths_and_a_concurrent_run() {
    use std::os::unix::fs::{symlink, DirBuilderExt};

    let home = tempfile::tempdir().unwrap();
    let state = home.path().join(".claude-state");
    let profile = home.path().join(".claude");
    symlink("other-profile", &profile).unwrap();
    let result = migrate(home.path());
    assert!(!result.status.success(), "{result:?}");
    assert_eq!(fs::read_link(&profile).unwrap(), Path::new("other-profile"));
    assert!(!state.exists());
    fs::remove_file(&profile).unwrap();

    fs::create_dir(&profile).unwrap();
    fs::write(profile.join(".credentials.json"), "original").unwrap();
    symlink("../.claude/.credentials.json", profile.join("linked")).unwrap();
    let result = migrate(home.path());
    assert!(!result.status.success(), "{result:?}");
    assert!(!state.exists());
    fs::remove_file(profile.join("linked")).unwrap();

    symlink(
        profile.join("../dotfiles/settings.json"),
        profile.join("linked"),
    )
    .unwrap();
    let result = migrate(home.path());
    assert!(!result.status.success(), "{result:?}");
    assert!(!state.exists());
    fs::remove_file(profile.join("linked")).unwrap();

    let lock = fs::File::open(home.path()).unwrap();
    lock.try_lock().unwrap();
    let result = migrate(home.path());
    assert!(!result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("already running"));
    assert!(!state.exists());
    drop(lock);

    fs::DirBuilder::new().mode(0o700).create(&state).unwrap();
    fs::create_dir(state.join("profile")).unwrap();
    fs::write(state.join("profile/.credentials.json"), "conflict").unwrap();
    let result = migrate(home.path());
    assert!(!result.status.success(), "{result:?}");
    assert!(!profile.is_symlink());
    assert_eq!(
        fs::read(profile.join(".credentials.json")).unwrap(),
        b"original"
    );
    assert_eq!(
        fs::read(state.join("profile/.credentials.json")).unwrap(),
        b"conflict"
    );
}
