use super::*;
use std::fs;
use std::os::unix::fs::symlink;

fn skipped(workspace: &Path, pattern: Option<&str>) -> Vec<String> {
    let files = SearchScope::of_data(workspace)
        .unwrap()
        .readable(&FileAccessCheck::for_workspace(workspace));
    let filter = pattern.map(|p| super::super::search::compile_pattern("glob", p).unwrap());
    let mut skipped = files.private_files();
    files.add_left_out(filter.as_deref(), &mut skipped);
    skipped.named.into_iter().filter_map(|s| s.path).collect()
}

fn workspace_with(files: &[&str]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let artifacts = dir.path().join("data/artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    for file in files {
        let path = artifacts.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }
    (dir, artifacts)
}

#[test]
fn a_link_to_searched_files_is_named_only_when_the_pattern_misses_them() {
    let (ws, artifacts) = workspace_with(&["v2/a.md", "v2/b.txt", "v20/c.md"]);
    symlink("v2", artifacts.join("current")).unwrap();
    symlink("v2/a.md", artifacts.join("latest.md")).unwrap();

    assert!(skipped(ws.path(), None).is_empty());
    assert!(skipped(ws.path(), Some("**/*.md")).is_empty());
    assert!(skipped(ws.path(), Some("artifacts/current/*.csv")).is_empty());
    assert_eq!(
        skipped(ws.path(), Some("artifacts/current/*.md")),
        ["artifacts/current"]
    );
    assert_eq!(
        skipped(ws.path(), Some("artifacts/latest.md")),
        ["artifacts/latest.md"]
    );
}

#[test]
fn a_link_to_a_folder_names_what_its_target_left_out() {
    let (ws, artifacts) = workspace_with(&["v2/README.md"]);
    let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    fs::write(outside.path().join("far.md"), "x").unwrap();
    symlink(outside.path(), artifacts.join("v2/assets")).unwrap();
    symlink("v2", artifacts.join("current")).unwrap();

    assert_eq!(
        skipped(ws.path(), Some("artifacts/current/assets/*.md")),
        ["artifacts/current"]
    );
    assert_eq!(
        skipped(ws.path(), Some("artifacts/v2/*.md")),
        ["artifacts/v2/assets"]
    );
    assert!(skipped(ws.path(), Some("apps/**")).is_empty());
}

#[test]
fn a_link_below_a_linked_folder_names_the_folder_whenever_the_pattern_reaches_it() {
    let (ws, artifacts) = workspace_with(&["v2/a.md"]);
    symlink("a.md", artifacts.join("v2/latest.md")).unwrap();
    symlink("v2", artifacts.join("current")).unwrap();

    assert_eq!(skipped(ws.path(), Some("**/*.md")), ["artifacts/current"]);
    assert!(skipped(ws.path(), Some("artifacts/v2/a.md")).is_empty());
}

#[test]
fn a_link_back_up_the_tree_is_named_only_when_the_pattern_reaches_it() {
    let (ws, artifacts) = workspace_with(&["docs/a.md", "src/b.rs"]);
    symlink(".", artifacts.join("docs/back")).unwrap();

    assert!(skipped(ws.path(), Some("artifacts/src/**")).is_empty());
}

#[test]
fn many_links_to_the_same_folders_stay_quick() {
    let (ws, artifacts) = workspace_with(&[]);
    for n in 0..25 {
        fs::create_dir_all(artifacts.join(format!("d{n}"))).unwrap();
        fs::write(artifacts.join(format!("d{n}/f.md")), "x").unwrap();
    }
    for n in 0..24 {
        for link in ["x", "y"] {
            symlink(
                format!("../d{}", n + 1),
                artifacts.join(format!("d{n}/{link}")),
            )
            .unwrap();
        }
    }
    let started = std::time::Instant::now();
    skipped(ws.path(), Some("**/*.csv"));
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn a_link_out_of_the_tree_is_named_when_the_pattern_could_reach_it() {
    let (ws, artifacts) = workspace_with(&[]);
    let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    fs::write(outside.path().join("far.md"), "x").unwrap();
    symlink(outside.path(), artifacts.join("folder")).unwrap();
    symlink(outside.path().join("far.md"), artifacts.join("file.md")).unwrap();

    let both = ["artifacts/file.md", "artifacts/folder"];
    assert_eq!(skipped(ws.path(), None), both);
    assert_eq!(skipped(ws.path(), Some("artifacts/*.md")), both);
    for (pattern, named) in [
        ("artifacts/folder/far.md", "artifacts/folder"),
        ("**/*.csv", "artifacts/folder"),
        ("artifacts/file.md", "artifacts/file.md"),
    ] {
        assert_eq!(skipped(ws.path(), Some(pattern)), [named], "{pattern}");
    }
    assert!(skipped(ws.path(), Some("apps/**")).is_empty());
}

#[test]
fn a_link_loop_and_a_missing_top_folder_are_named() {
    let (ws, artifacts) = workspace_with(&[]);
    symlink("loop", artifacts.join("loop")).unwrap();
    symlink("gone", ws.path().join("data/apps")).unwrap();
    assert_eq!(skipped(ws.path(), None), ["apps", "artifacts/loop"]);
}

#[test]
fn a_link_kept_in_a_private_folder_is_counted_and_not_named() {
    use lucidos_home::private;
    let (ws, artifacts) = workspace_with(&["sealed/a.md"]);
    let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    symlink(outside.path(), artifacts.join("sealed/codename")).unwrap();
    let paths = private::workspace_paths_file(ws.path());
    assert!(private::replace_paths(&paths, &[], &[artifacts.join("sealed")]).unwrap());

    assert!(skipped(ws.path(), None).is_empty());
    let files = SearchScope::of_data(ws.path())
        .unwrap()
        .readable(&FileAccessCheck::for_workspace(ws.path()));
    assert_eq!(files.private_files().total, Some(2));
}

#[test]
fn a_link_through_a_private_folder_never_shows_whether_a_name_exists() {
    use lucidos_home::private;
    let (ws, artifacts) = workspace_with(&["note.md", "sealed/real.md", "sealed/sub/a.md"]);
    symlink("../note.md", artifacts.join("sealed/out")).unwrap();
    let paths = private::workspace_paths_file(ws.path());
    assert!(private::replace_paths(&paths, &[], &[artifacts.join("sealed")]).unwrap());
    let probe = artifacts.join("probe");
    let hop = artifacts.join("hop");
    symlink("probe", &hop).unwrap();

    let absolute = artifacts.join("sealed").to_string_lossy().into_owned();
    for target in [
        "sealed/real.md",
        "sealed/wrong.md",
        "sealed/sub/../../note.md",
        "sealed/wrong/../../note.md",
        "sealed/out",
        "sealed/out/../note.md",
        &format!("{absolute}/real.md"),
        &format!("{absolute}/wrong.md"),
    ] {
        symlink(target, &probe).unwrap();
        for pattern in [None, Some("artifacts/probe"), Some("artifacts/hop")] {
            assert!(
                skipped(ws.path(), pattern).is_empty(),
                "{target} {pattern:?}"
            );
        }
        let files = SearchScope::of_data(ws.path())
            .unwrap()
            .readable(&FileAccessCheck::for_workspace(ws.path()));
        assert_eq!(files.private_files().total, Some(5), "{target}");
        fs::remove_file(&probe).unwrap();
    }

    symlink("wrong.md", &probe).unwrap();
    assert_eq!(
        skipped(ws.path(), None),
        ["artifacts/hop", "artifacts/probe"]
    );
}
