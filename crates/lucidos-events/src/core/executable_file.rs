use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;

/// Writes `body` to `path` with mode 0755, ready to start at once.
///
/// INVARIANT: A child `cp` writes `path`, so this process never holds it open
/// for writing. A parallel fork inherits every open handle until it execs, and
/// Linux refuses to start a file open that way ("Text file busy").
pub fn write_executable(path: &Path, body: &[u8]) -> io::Result<()> {
    let mut source_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?
        .to_os_string();
    source_name.push(".src");
    let source = path.with_file_name(source_name);
    std::fs::write(&source, body)?;
    let copied = lucidos_home::programs::system("cp")
        .and_then(|mut cp| cp.arg(&source).arg(path).stdin(Stdio::null()).output());
    std::fs::remove_file(&source)?;
    let copied = copied.map_err(|e| io::Error::new(e.kind(), format!("could not run cp: {e}")))?;
    if !copied.status.success() {
        return Err(io::Error::other(format!(
            "cp failed with {}: {}",
            copied.status,
            String::from_utf8_lossy(&copied.stderr).trim()
        )));
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn the_file_holds_the_body_is_executable_and_stands_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool");

        write_executable(&path, b"#!/bin/sh\nexit 7\n").unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"#!/bin/sh\nexit 7\n");
        assert_eq!(Command::new(&path).status().unwrap().code(), Some(7));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_failed_copy_is_an_error_naming_the_cause() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool");
        std::fs::create_dir_all(path.join("tool.src")).unwrap();

        let error = write_executable(&path, b"#!/bin/sh\n").unwrap_err();

        assert!(error.to_string().contains("cp failed"), "{error}");
    }
}
