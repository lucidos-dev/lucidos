use std::path::Path;

/// The lines of `text` that make a fixture at a literal shared temp path.
fn shared_temp_fixtures(text: &str) -> Vec<usize> {
    let makes = regex::Regex::new(
        r#"\b(tempdir_in|tempfile_in|new_in|create_dir|create_dir_all|fs::write|File::create)\(\s*(Path::new\(\s*)?"(/private)?(/var)?/tmp[/"]"#,
    )
    .expect("a regex");
    makes
        .find_iter(text)
        .map(|hit| text[..hit.start()].lines().count().max(1))
        .collect()
}

/// An agent session cannot write `/tmp`, so such a test fails there alone.
#[test]
fn no_test_makes_a_fixture_in_a_shared_temp_folder() {
    const THE_HELPER: &str = "lucidos-engine-socket/src/lib.rs";
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut stack: Vec<_> = std::fs::read_dir(crates)
        .expect("the crates folder")
        .flatten()
        .filter(|entry| entry.file_name() != "vendor")
        .flat_map(|entry| ["src", "tests"].map(|dir| entry.path().join(dir)))
        .filter(|dir| dir.is_dir())
        .collect();
    let (mut hits, mut helper) = (Vec::new(), 0);
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("a readable dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let rel = path.strip_prefix(crates).unwrap().display().to_string();
                let text = std::fs::read_to_string(&path).expect("a readable source");
                let lines = shared_temp_fixtures(&text);
                if rel == THE_HELPER {
                    helper += lines.len();
                } else {
                    hits.extend(lines.iter().map(|line| format!("{rel}:{line}")));
                }
            }
        }
    }
    assert_eq!(
        helper, 1,
        "only `short_test_dir` in {THE_HELPER} tries `/tmp`"
    );
    assert!(
        hits.is_empty(),
        "an agent session cannot write `/tmp`. Use `tempfile::tempdir()`, or \
         `lucidos_engine_socket::test_support::short_test_dir` for a socket: {hits:#?}"
    );
}

#[test]
fn a_fixture_at_a_literal_shared_temp_path_is_found() {
    for (shared, found) in [
        ("tempfile::tempdir_in(\"{}\")", true),
        ("tempfile::NamedTempFile::new_in(\n    \"{}\")", true),
        ("std::fs::create_dir_all(Path::new(\"{}/x\"))", true),
        ("std::fs::write(\"{}/x\", \"\")", true),
        ("Path::new(\"{}/x\")", false),
        ("tempfile::tempdir_in(\"{}orary\")", false),
    ] {
        for root in ["/tmp", "/var/tmp", "/private/tmp"] {
            let line = shared.replace("{}", root);
            assert_eq!(!shared_temp_fixtures(&line).is_empty(), found, "{line}");
        }
    }
}
