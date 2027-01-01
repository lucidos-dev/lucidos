use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const SHARED: [&str; 2] = ["/tmp", "/var/tmp"];
pub const SHARED_REFUSAL: &str = "Shared temporary directories are read-only. Use $TMPDIR.";

pub fn is_shared(path: &Path) -> bool {
    static NAMES: LazyLock<Vec<PathBuf>> = LazyLock::new(|| {
        let mut names = SHARED.map(PathBuf::from).to_vec();
        names.extend(["/private/tmp", "/private/var/tmp"].map(PathBuf::from));
        names.extend(
            SHARED
                .iter()
                .filter_map(|root| std::fs::canonicalize(root).ok()),
        );
        names
    });
    let under = |path: &Path| NAMES.iter().any(|root| path.starts_with(root));
    // A refusal reads both spellings. An ancestor that resolves elsewhere, such
    // as macOS's automounted `/home`, must not hide a `..` back into `/tmp`.
    under(path)
        || under(&without_parent_steps(path))
        || super::resolve_existing_prefix(path)
            .is_some_and(|resolved| under(&without_parent_steps(&resolved)))
}

fn without_parent_steps(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for part in path.components() {
        if part == std::path::Component::ParentDir {
            clean.pop();
        } else {
            clean.push(part);
        }
    }
    clean
}

fn inherited_is_usable(path: &Path, home: Option<&Path>) -> bool {
    let holds_home = |dir: &Path| home.is_some_and(|home| home.starts_with(dir));
    path.is_absolute()
        && !holds_home(path)
        && !path.canonicalize().is_ok_and(|real| holds_home(&real))
}

fn inherited_tmpdir() -> Option<PathBuf> {
    std::env::var_os("TMPDIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

pub fn inherited_tmpdir_is_scratch() -> bool {
    inherited_tmpdir().is_none_or(|dir| roots().contains(&dir))
}

pub fn roots() -> &'static [PathBuf] {
    static ROOTS: LazyLock<Vec<PathBuf>> = LazyLock::new(|| {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        roots_for(inherited_tmpdir(), home.as_deref())
    });
    &ROOTS
}

fn roots_for(tmpdir: Option<PathBuf>, home: Option<&Path>) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = tmpdir
        .into_iter()
        .filter(|path| inherited_is_usable(path, home))
        .collect();
    paths.extend(["/tmp", "/private/tmp", "/var/tmp"].map(PathBuf::from));
    #[cfg(target_os = "macos")]
    if let Some(path) = user_temp_dir() {
        paths.push(path);
    }
    paths.retain(|path| path.is_absolute() && path.parent().is_some());
    let aliases: Vec<_> = paths.iter().filter_map(|p| p.canonicalize().ok()).collect();
    paths.extend(aliases);
    paths.sort();
    paths.dedup();
    paths
}

#[cfg(target_os = "macos")]
pub(crate) fn user_temp_dir() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    // SAFETY: a null buffer with length zero queries the required size.
    let size = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, std::ptr::null_mut(), 0) };
    if size == 0 {
        return None;
    }
    let mut bytes = vec![0u8; size];
    // SAFETY: the buffer has the queried capacity. A changed size is rejected.
    let written = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            bytes.as_mut_ptr().cast(),
            size,
        )
    };
    if written == 0 || written > size {
        return None;
    }
    bytes.truncate(written - 1);
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_temp_setting_that_holds_the_home_directory_is_no_scratch_root() {
        let home = Path::new("/home/u");
        for bad in ["/home/u", "/home", "/", "relative/tmp"] {
            assert!(!inherited_is_usable(Path::new(bad), Some(home)), "{bad}");
        }
        for good in ["/home/u/.cache/tmp", "/tmp", "/var/folders/ab/T"] {
            assert!(inherited_is_usable(Path::new(good), Some(home)), "{good}");
        }
    }

    #[test]
    fn a_parent_step_back_into_tmp_is_shared_past_a_linked_ancestor() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let elsewhere = dir.path().join("elsewhere/deep");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        let mut path = link.clone();
        for _ in link.components().skip(1) {
            path.push("..");
        }
        path.push("tmp/item");
        assert!(is_shared(&path), "{}", path.display());
    }
}
