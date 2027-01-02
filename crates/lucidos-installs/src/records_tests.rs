use super::*;

const STORAGE_ROOT_SH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../scripts/lib/storage_root.sh"
);

fn record(prefix: &str, data: &str) -> InstallRecord {
    InstallRecord {
        prefix: prefix.into(),
        data_dir: data.into(),
    }
}

fn shell(private: &Path, call: &str, args: &[&Path]) {
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!("source \"$1\"; shift; {call} \"$@\""))
        .arg("bash")
        .arg(STORAGE_ROOT_SH)
        .args(args)
        .env(lucidos_home::private::DIR_ENV, private)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn a_record_reads_back_and_a_repeat_adds_no_file() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join(DIR_NAME);
    assert_eq!(read_in(&dir).unwrap(), []);
    let first = record("/srv/lucidos one", "/data/a=b");
    let second = record("/srv/lucidos one", "/data/c");
    for item in [&first, &first, &second, &first] {
        write_in(&dir, item).unwrap();
    }
    let mut found = read_in(&dir).unwrap();
    found.sort_by_key(|item| item.data_dir.clone());
    assert_eq!(found, [first, second]);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
}

#[test]
fn a_path_the_format_cannot_hold_is_refused() {
    let scratch = tempfile::tempdir().unwrap();
    for bad in [record("relative", "/data"), record("/srv", "/a\nprefix=/b")] {
        assert!(write_in(scratch.path(), &bad).is_err());
    }
    assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 0);
}

#[test]
fn a_damaged_record_is_an_error_and_a_staged_one_is_ignored() {
    let scratch = tempfile::tempdir().unwrap();
    std::fs::write(scratch.path().join(".install-1"), "prefix=").unwrap();
    assert_eq!(read_in(scratch.path()).unwrap(), []);
    std::fs::write(scratch.path().join("install-1"), "prefix=/srv\n").unwrap();
    assert!(read_in(scratch.path()).is_err());
}

#[test]
fn the_shell_twin_writes_and_forgets_the_same_records() {
    let scratch = tempfile::tempdir().unwrap();
    let private = scratch.path().canonicalize().unwrap();
    let dir = private.join(DIR_NAME);
    let (prefix, data) = (private.join("o'neil dir"), private.join("moved"));
    std::fs::create_dir_all(&prefix).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let ours = InstallRecord {
        prefix: prefix.clone(),
        data_dir: data.clone(),
    };
    let other = record("/srv/other", "/data/other");
    write_in(&dir, &other).unwrap();
    for _ in 0..2 {
        shell(&private, "lucidos_record_install", &[&prefix, &data]);
    }
    write_in(&dir, &ours).unwrap();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    assert!(read_in(&dir).unwrap().contains(&ours));

    shell(&private, "lucidos_forget_install", &[&prefix]);
    assert_eq!(read_in(&dir).unwrap(), [other]);
}

#[test]
fn only_a_headless_layout_names_a_prefix() {
    let headless = Path::new("/srv/l/runtime/lucidos-0.77.0-aarch64-apple-darwin/lucidos-gateway");
    assert_eq!(headless_prefix(headless), Some("/srv/l".into()));
    for other in [
        "/srv/l/runtime/current/lucidos-gateway",
        "/srv/l/bin/lucidos-0.77.0-aarch64-apple-darwin/lucidos-gateway",
        "/src/lucidos/.launch/dev/b1/lucidos-gateway",
    ] {
        assert_eq!(headless_prefix(Path::new(other)), None, "{other}");
    }
}

#[test]
fn an_installed_program_names_its_folder_and_a_source_build_names_none() {
    for (exe, dir) in [
        (
            "/srv/l/runtime/lucidos-0.77.0-aarch64-apple-darwin/lucidos-engine",
            Some("/srv/l/runtime"),
        ),
        (
            "/Applications/Lucidos.app/Contents/Resources/lucidos-engine",
            Some("/Applications/Lucidos.app"),
        ),
        ("/opt/unpacked/lucidos-engine", Some("/opt/unpacked")),
        ("/src/lucidos/.launch/dev/b1/lucidos-engine", None),
        ("/src/lucidos/target/debug/deps/lucidos_engine-1", None),
    ] {
        assert_eq!(program_dir(Path::new(exe)), dir.map(PathBuf::from), "{exe}");
    }
}
