//! Runs a bundled-Postgres test again in a child of the test binary, under a
//! scratch private directory, so its cluster never touches the host's.

const CHILD: &str = "LUCIDOS_TEST_PRIVATE_CHILD";

/// Returns `true` in the child, where the caller runs the test body. In the
/// parent it runs test `name` of `module` (pass `module_path!()`) in the
/// child, asserts that exactly one test passed, and returns `false`.
pub(crate) fn in_private_child(module: &str, name: &str) -> bool {
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    // Under /tmp: a deep temp path overflows the socket path limit.
    let root = tempfile::Builder::new()
        .prefix("private-child-")
        .tempdir_in("/tmp")
        .unwrap();
    let (_crate, module) = module.split_once("::").unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .arg(format!("{module}::{name}"))
        .args(["--exact", "--nocapture"])
        .env(CHILD, "1")
        .env("LUCIDOS_PRIVATE_DIR", root.path().join("private"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}
