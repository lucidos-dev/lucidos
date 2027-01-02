//! Whether a repository takes its files from a private folder.
//!
//! An agent can write a repository's `.git`, and several entries in it name
//! another folder. Git follows each one, so each one is checked here.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::{effective_paths, overlaps, resolve_path};

pub const REFUSAL: &str =
    "This repository keeps its files in a private folder, so agents can't use it.";

/// No pointer file that git writes comes near this.
const MAX_POINTER_BYTES: u64 = 1024 * 1024;

/// Refuse a repository at `root` that keeps files in a private folder of
/// `workspace`. The error is text for the user.
pub fn require_public(workspace: &Path, root: &Path) -> Result<(), String> {
    match is_private(workspace, root) {
        Ok(false) => Ok(()),
        Ok(true) => Err(REFUSAL.to_string()),
        Err(e) => Err(format!(
            "Could not check this repository for private folders: {e}"
        )),
    }
}

pub fn is_private(workspace: &Path, root: &Path) -> io::Result<bool> {
    reaches(root, &effective_paths(workspace)?.configured)
}

/// Whether the repository at `root` keeps files in one of the `private` paths.
pub fn reaches(root: &Path, private: &[PathBuf]) -> io::Result<bool> {
    if private.is_empty() {
        return Ok(false);
    }
    let kept_in = folders_of(root)?;
    Ok(kept_in
        .iter()
        .any(|folder| private.iter().any(|path| overlaps(path, folder))))
}

/// Every folder git reads for the repository at `root`.
fn folders_of(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut folders = vec![root.to_path_buf()];
    let Some(git_dir) = git_dir_of(root)? else {
        return Ok(folders);
    };
    let common = common_dir_of(&git_dir)?;
    for dir in BTreeSet::from([&git_dir, &common]) {
        folders.push(dir.clone());
        folders.extend(links_in(dir)?);
    }
    let mut stores = vec![common.join("objects")];
    let mut seen = BTreeSet::new();
    while let Some(store) = stores.pop() {
        if !seen.insert(resolve_path(&store)) {
            continue;
        }
        folders.extend(links_in(&store)?);
        folders.extend(links_in(&store.join("pack"))?);
        stores.extend(alternates_of(&store)?);
        folders.push(store);
    }
    Ok(folders)
}

/// The git folder git would find from `root`, looking upward as git does.
fn git_dir_of(root: &Path) -> io::Result<Option<PathBuf>> {
    let mut start = root.to_path_buf();
    if !start.exists() {
        // `git clone path` also tries `path.git`.
        start.as_mut_os_string().push(".git");
    }
    for dir in resolve_path(&start).ancestors() {
        let dot_git = dir.join(".git");
        if let Some(target) = named_in(&dot_git, b"gitdir:")? {
            return Ok(Some(dir.join(target)));
        }
        for candidate in [dot_git, dir.to_path_buf()] {
            if is_git_dir(&candidate)? {
                return Ok(Some(candidate));
            }
        }
    }
    Ok(None)
}

/// Git's own test. Git skips a `.git` that fails it and looks further up.
fn is_git_dir(dir: &Path) -> io::Result<bool> {
    let head = dir.join("HEAD");
    let valid_head = match std::fs::read_link(&head) {
        Ok(target) => target.starts_with("refs"),
        Err(_) => read_pointer(&head)?.is_some_and(|text| {
            let text = text.trim_ascii();
            text.strip_prefix(b"ref:")
                .is_some_and(|name| name.trim_ascii_start().starts_with(b"refs/"))
                || (text.len() >= 40 && text[..40].iter().all(u8::is_ascii_hexdigit))
        }),
    };
    if !valid_head {
        return Ok(false);
    }
    let common = common_dir_of(dir)?;
    Ok(common.join("objects").is_dir() && common.join("refs").is_dir())
}

fn common_dir_of(git_dir: &Path) -> io::Result<PathBuf> {
    let named = named_in(&git_dir.join("commondir"), b"")?;
    Ok(named.map_or_else(|| git_dir.to_path_buf(), |target| git_dir.join(target)))
}

fn alternates_of(store: &Path) -> io::Result<Vec<PathBuf>> {
    let list = store.join("info/alternates");
    let text = read_pointer(&list)?.unwrap_or_default();
    text.split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty() && !line.starts_with(b"#"))
        .map(|line| match line.starts_with(b"\"") {
            true => Err(invalid(
                &list,
                "quotes a path, which this check cannot read",
            )),
            false => Ok(store.join(OsStr::from_bytes(line))),
        })
        .collect()
}

fn links_in(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let Some(entries) = present(std::fs::read_dir(dir))? else {
        return Ok(Vec::new());
    };
    let mut links = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_symlink() {
            links.push(entry.path());
        }
    }
    Ok(links)
}

/// The path that `file` holds after `prefix`.
fn named_in(file: &Path, prefix: &[u8]) -> io::Result<Option<PathBuf>> {
    let text = read_pointer(file)?;
    Ok(text
        .as_deref()
        .and_then(|text| text.strip_prefix(prefix))
        .map(|named| PathBuf::from(OsStr::from_bytes(named.trim_ascii()))))
}

/// The bytes of a small regular file, or `None` when there is none.
fn read_pointer(file: &Path) -> io::Result<Option<Vec<u8>>> {
    // Opening a planted pipe would block, so the type is checked first.
    if !present(std::fs::metadata(file))?.is_some_and(|found| found.is_file()) {
        return Ok(None);
    }
    let Some(open) = present(std::fs::File::open(file))? else {
        return Ok(None);
    };
    let mut text = Vec::new();
    open.take(MAX_POINTER_BYTES + 1).read_to_end(&mut text)?;
    if text.len() as u64 > MAX_POINTER_BYTES {
        return Err(invalid(file, "is too large for a git pointer file"));
    }
    Ok(Some(text))
}

fn present<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(found) => Ok(Some(found)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

fn invalid(file: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{} {why}", file.display()),
    )
}

#[cfg(test)]
#[path = "repository_tests.rs"]
mod tests;
