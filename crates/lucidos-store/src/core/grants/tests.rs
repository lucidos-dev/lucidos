use super::*;

#[test]
fn write_raw_uses_a_process_unique_temp_name() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = grants_dir(tmp.path());
    let file = GrantFile::ALL[0];
    let path = file.path_in(&dir);

    let scratch = scratch_path(&path);
    assert_ne!(
        scratch,
        path.with_extension("tmp"),
        "a fixed `.tmp` name is shared by every process on this workspace"
    );
    assert!(
        scratch
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e == format!("tmp{}", std::process::id())),
        "the scratch name carries this pid: {}",
        scratch.display()
    );

    write_raw(&dir, file, "Bash\n").unwrap();
    assert_eq!(patterns(&dir, file), vec!["Bash".to_string()]);
    assert!(!scratch.exists(), "the temp file is renamed away");
}
