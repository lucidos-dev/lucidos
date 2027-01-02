use super::*;

const VERSION: &str = "300.6.1+3.6.3";

fn lockfile(version: &str) -> String {
    format!(
        "[[package]]\nname = \"openssl\"\nversion = \"0.10.81\"\n\n\
         [[package]]\nname = \"openssl-src\"\nversion = \"{version}\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n"
    )
}

fn lucidos_tree(root: &Path) -> PathBuf {
    let tree = root.join("worktree");
    std::fs::create_dir_all(tree.join("crates/lucidos-engine")).unwrap();
    std::fs::write(tree.join("crates/lucidos-engine/Cargo.toml"), "[package]\n").unwrap();
    std::fs::write(tree.join("Cargo.lock"), lockfile(VERSION)).unwrap();
    tree
}

fn complete_prebuilt(cache: &Path) -> PathBuf {
    let dir = prebuilt_dir(cache, VERSION);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(PREBUILT_COMPLETE), VERSION).unwrap();
    dir
}

fn pin(tree: &Path, mode: &CompileMode) {
    std::fs::create_dir_all(tree.join("target")).unwrap();
    std::fs::write(tree.join("target").join(PIN_FILE), mode.to_pin()).unwrap();
}

fn prebuilt(dir: &Path) -> CompileMode {
    CompileMode {
        openssl: OpenSslSource::Prebuilt(dir.to_path_buf()),
    }
}

fn vendored_openssl_output(tree: &Path) {
    std::fs::create_dir_all(tree.join("target/debug/build/openssl-sys-0123abcd/out/openssl-build"))
        .unwrap();
}

#[test]
fn the_lockfile_names_the_openssl_src_version() {
    assert_eq!(
        lockfile_openssl_src_version(&lockfile(VERSION)).as_deref(),
        Some(VERSION)
    );
    assert_eq!(
        lockfile_openssl_src_version("[[package]]\nname = \"openssl\"\n"),
        None
    );
}

#[test]
fn a_pin_reads_back_as_the_mode_it_records() {
    let dir = PathBuf::from("/cache/lucidos/openssl/x");
    for mode in [CompileMode::vendored(), prebuilt(&dir)] {
        assert_eq!(CompileMode::from_pin(&mode.to_pin()), Some(mode));
    }
    assert_eq!(CompileMode::from_pin("openssl=sometimes\n"), None);
    assert_eq!(CompileMode::from_pin("openssl=prebuilt\n"), None, "no dir");
}

#[test]
fn the_prebuilt_key_keeps_the_whole_version_and_names_the_host() {
    let dir = prebuilt_dir(Path::new("/c"), VERSION);
    let name = dir.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with(VERSION), "{name}");
    assert!(name.ends_with(std::env::consts::OS), "{name}");
    assert_eq!(
        with_suffix(&dir, ".lock")
            .file_name()
            .unwrap()
            .to_string_lossy(),
        format!("{name}.lock")
    );
}

#[test]
fn a_fresh_worktree_takes_the_prebuilt_when_it_is_complete() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tree = lucidos_tree(tmp.path());
    let dir = complete_prebuilt(&tmp.path().join("cache"));
    let r = resolve(&tree, &tmp.path().join("cache"));
    assert_eq!(r.mode, prebuilt(&dir));
    assert_eq!(r.pin_to_write, Some(prebuilt(&dir).to_pin()));
    assert_eq!(r.seed, None);
}

#[test]
fn a_fresh_worktree_vendors_and_seeds_when_no_prebuilt_exists() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tree = lucidos_tree(tmp.path());
    let cache = tmp.path().join("cache");
    let r = resolve(&tree, &cache);
    assert_eq!(r.mode, CompileMode::vendored());
    assert_eq!(r.pin_to_write, Some(CompileMode::vendored().to_pin()));
    assert_eq!(
        r.seed,
        Some(Seed {
            version: VERSION.to_string(),
            dest: prebuilt_dir(&cache, VERSION),
        })
    );
}

#[test]
fn an_unpinned_target_with_vendored_output_stays_vendored() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tree = lucidos_tree(tmp.path());
    complete_prebuilt(&tmp.path().join("cache"));
    vendored_openssl_output(&tree);
    let r = resolve(&tree, &tmp.path().join("cache"));
    assert_eq!(r.mode, CompileMode::vendored());
    assert_eq!(r.pin_to_write, Some(CompileMode::vendored().to_pin()));
}

#[test]
fn an_unpinned_target_without_vendored_output_takes_the_prebuilt() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tree = lucidos_tree(tmp.path());
    let dir = complete_prebuilt(&tmp.path().join("cache"));
    std::fs::create_dir_all(tree.join("target/debug/build/libgit2-sys-1/out")).unwrap();
    assert_eq!(
        resolve(&tree, &tmp.path().join("cache")).mode,
        prebuilt(&dir)
    );
}

#[test]
fn a_vendored_pin_never_flips_when_a_prebuilt_appears() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tree = lucidos_tree(tmp.path());
    pin(&tree, &CompileMode::vendored());
    complete_prebuilt(&tmp.path().join("cache"));
    let r = resolve(&tree, &tmp.path().join("cache"));
    assert_eq!(r.mode, CompileMode::vendored());
    assert_eq!(r.pin_to_write, None);
}

#[test]
fn a_prebuilt_pin_holds_while_its_library_exists() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tree = lucidos_tree(tmp.path());
    let dir = complete_prebuilt(&tmp.path().join("cache"));
    pin(&tree, &prebuilt(&dir));
    let r = resolve(&tree, &tmp.path().join("cache"));
    assert_eq!(r.mode, prebuilt(&dir));
    assert_eq!(r.pin_to_write, None);
}

#[test]
fn a_prebuilt_pin_whose_library_is_gone_falls_back_to_vendoring() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tree = lucidos_tree(tmp.path());
    pin(&tree, &prebuilt(&tmp.path().join("gone")));
    let r = resolve(&tree, &tmp.path().join("cache"));
    assert_eq!(r.mode, CompileMode::vendored());
    assert_eq!(r.pin_to_write, Some(CompileMode::vendored().to_pin()));
}

#[test]
fn a_prebuilt_pin_follows_the_lockfile_to_a_new_version() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tree = lucidos_tree(tmp.path());
    let cache = tmp.path().join("cache");
    let old = complete_prebuilt(&cache);
    pin(&tree, &prebuilt(&old));
    let next = "300.7.0+3.7.0";
    std::fs::write(tree.join("Cargo.lock"), lockfile(next)).unwrap();

    let r = resolve(&tree, &cache);
    assert_eq!(
        r.mode,
        CompileMode::vendored(),
        "no prebuilt for {next} yet"
    );
    assert_eq!(r.pin_to_write, Some(CompileMode::vendored().to_pin()));

    let new_dir = prebuilt_dir(&cache, next);
    std::fs::create_dir_all(&new_dir).unwrap();
    std::fs::write(new_dir.join(PREBUILT_COMPLETE), next).unwrap();
    pin(&tree, &prebuilt(&old));
    assert_eq!(resolve(&tree, &cache).mode, prebuilt(&new_dir));
}

#[test]
fn the_prebuilt_key_names_the_features_it_was_built_with() {
    let name = prebuilt_dir(Path::new("/c"), VERSION)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(name.contains(&format!("-{PREBUILT_FEATURES}-")), "{name}");
}

#[test]
fn a_seed_is_not_restarted_while_its_last_log_is_fresh() {
    let tmp = tempfile::TempDir::new().unwrap();
    let log = tmp.path().join("v.seed.log");
    assert!(!seed_ran_recently(&log), "no seed has run");
    std::fs::write(&log, "failed").unwrap();
    assert!(seed_ran_recently(&log));
}

#[test]
fn the_prebuilt_mode_links_it_statically_and_vendoring_sets_nothing() {
    let dir = PathBuf::from("/cache/openssl/v");
    assert_eq!(
        prebuilt(&dir).env(),
        vec![
            ("OPENSSL_NO_VENDOR", "1".to_string()),
            ("OPENSSL_DIR", "/cache/openssl/v".to_string()),
            ("OPENSSL_STATIC", "1".to_string()),
        ]
    );
    assert!(CompileMode::vendored().env().is_empty());
}

#[test]
fn a_tree_that_is_not_lucidos_source_gets_no_mode_and_no_pin() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tree = tmp.path().join("other-repo");
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(tree.join("Cargo.lock"), lockfile(VERSION)).unwrap();
    complete_prebuilt(&tmp.path().join("cache"));
    assert!(env_for_worktree(tmp.path(), &tree, Some(&tmp.path().join("cache")), None).is_empty());
    assert!(!tree.join("target").exists());
}

#[test]
fn a_lucidos_tree_with_a_prebuilt_gets_its_variables_and_a_pin() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tree = lucidos_tree(tmp.path());
    let dir = complete_prebuilt(&tmp.path().join("cache"));
    assert_eq!(
        env_for_worktree(tmp.path(), &tree, Some(&tmp.path().join("cache")), None),
        prebuilt(&dir).env()
    );
    assert_eq!(
        std::fs::read_to_string(tree.join("target").join(PIN_FILE)).unwrap(),
        prebuilt(&dir).to_pin()
    );
}

#[test]
fn with_no_cache_root_there_is_no_mode() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tree = lucidos_tree(tmp.path());
    assert!(env_for_worktree(tmp.path(), &tree, None, None).is_empty());
}

mod guard_tests {
    use super::*;

    #[test]
    fn the_seed_script_writes_the_marker_and_lock_this_module_reads() {
        let script = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(SEED_SCRIPT),
        )
        .expect("the seed script");
        for contract in [
            format!("\"$DEST/{PREBUILT_COMPLETE}\""),
            format!("\"$STAGE/{PREBUILT_COMPLETE}\""),
            "LOCK=\"$DEST.lock\"".to_string(),
            "VERSION=\"${1:?$USAGE}\"".to_string(),
            "FEATURES=\"${2?$USAGE}\"".to_string(),
            "DEST=\"${3:?$USAGE}\"".to_string(),
        ] {
            assert!(
                script.contains(&contract),
                "the seed script lost {contract}"
            );
        }
    }
}

#[test]
fn a_lockfile_version_that_is_a_path_names_no_prebuilt() {
    for planted in ["../../escape", "/etc", "300.6.1/../x", "", "1.0"] {
        assert_eq!(
            lockfile_openssl_src_version(&lockfile(planted)),
            None,
            "{planted}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_planted_link_never_carries_the_pin_out_of_the_worktree() {
    let tmp = tempfile::TempDir::new().unwrap();
    let tree = lucidos_tree(tmp.path());
    let cache = tmp.path().join("cache");
    complete_prebuilt(&cache);
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let kept = outside.join(PIN_FILE);
    std::fs::write(&kept, "kept").unwrap();

    std::os::unix::fs::symlink(&outside, tree.join("target")).unwrap();
    env_for_worktree(tmp.path(), &tree, Some(&cache), None);
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "kept", "folder");

    std::fs::remove_file(tree.join("target")).unwrap();
    std::fs::create_dir(tree.join("target")).unwrap();
    std::os::unix::fs::symlink(&kept, tree.join("target").join(PIN_FILE)).unwrap();
    env_for_worktree(tmp.path(), &tree, Some(&cache), None);
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "kept", "file");

    std::fs::remove_file(tree.join("target").join(PIN_FILE)).unwrap();
    std::fs::hard_link(&kept, tree.join("target").join(PIN_FILE)).unwrap();
    env_for_worktree(tmp.path(), &tree, Some(&cache), None);
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "kept", "hard link");
}

#[cfg(unix)]
fn seed_script(tree: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let script = tree.join(SEED_SCRIPT);
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
fn wait_for(file: &Path) -> bool {
    (0..200).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        file.is_file()
    })
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "confinement test: ./scripts/confinement-tests.sh runs it"]
async fn confined_seed_fills_the_cache_and_cannot_write_a_protected_file() {
    use lucidos_store::core::git::test_support::{enforced_for, PlantedRepo};
    let planted = PlantedRepo::new().await;
    let sandbox = enforced_for(&planted.workspace);
    let tree = lucidos_tree(&planted.repo);
    let cache = planted.repo.join("cache");
    seed_script(
        &tree,
        &format!(
            "{}\nmkdir -p \"$3\"\necho \"$1\" > \"$3/.complete\"\n",
            planted.command("seed")
        ),
    );
    env_for_worktree(&planted.workspace, &tree, Some(&cache), Some(&sandbox));
    assert!(
        wait_for(&prebuilt_dir(&cache, VERSION).join(PREBUILT_COMPLETE)),
        "the seed filled no cache"
    );
    planted.assert_ran_confined("seed");

    let narrow = sandbox.writes_only_under(std::slice::from_ref(&planted.repo));
    planted.reset();
    let other = planted.repo.join("other-cache");
    env_for_worktree(&planted.workspace, &tree, Some(&other), Some(&narrow));
    assert!(!other.exists(), "an agent that cannot write the cache");
}

#[cfg(unix)]
#[test]
fn only_an_agents_own_writable_sandbox_starts_a_seed() {
    let started_in = |seed_in: Option<&Sandbox>| {
        let tmp = tempfile::TempDir::new().unwrap();
        let tree = lucidos_tree(tmp.path());
        let cache = tmp.path().join("cache");
        seed_script(&tree, "exit 0\n");
        env_for_worktree(tmp.path(), &tree, Some(&cache), seed_in);
        cache.join(PREBUILT_ROOT).exists()
    };
    assert!(started_in(Some(&Sandbox::unsandboxed())), "opted out");
    assert!(!started_in(None), "a strict review");
}

#[cfg(unix)]
#[test]
fn a_seed_sees_no_inherited_secret() {
    const ENV_CHILD: &str = "LUCIDOS_TEST_SEED_ROOT";
    if let Some(root) = std::env::var_os(ENV_CHILD) {
        let root = Path::new(&root);
        let sandbox = Sandbox::unsandboxed();
        let cache = root.join("cache");
        env_for_worktree(root, &root.join("worktree"), Some(&cache), Some(&sandbox));
        return;
    }
    let tmp = tempfile::TempDir::new().unwrap();
    let tree = lucidos_tree(tmp.path());
    seed_script(&tree, "env > partial\nmv partial seen\n");
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture"])
        .arg("runtime::compile_mode::tests::a_seed_sees_no_inherited_secret")
        .env(ENV_CHILD, tmp.path())
        .env("OPENAI_API_KEY", "inherited-provider-key")
        .env("DATABASE_URL", "postgres://engine:secret@h/d")
        .output()
        .unwrap();
    assert!(child.status.success(), "{child:?}");
    assert!(wait_for(&tree.join("seen")), "the seed never ran");
    let seen = std::fs::read_to_string(tree.join("seen")).unwrap();
    for secret in ["inherited-provider-key", "engine:secret"] {
        assert!(!seen.contains(secret), "{secret} reached the seed");
    }
}
