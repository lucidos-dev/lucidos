//! Which path names open a repository's own `.git`.

use std::ffi::OsStr;
use std::path::Path;

use super::pinned_path::PinnedPath;

pub const GIT_DIR: &str = ".git";

/// `name` as a volume may open it. Case folds, since a case-insensitive
/// volume (the macOS default) opens `.GIT` as `.git`. HFS+ drops some
/// zero-width code points from a name.
pub fn folded_name(name: &str) -> String {
    name.chars()
        .filter(|&c| !is_hfs_ignorable(c))
        .collect::<String>()
        .to_lowercase()
}

/// The code points HFS+ ignores in a name. The list is git's own
/// (`is_hfs_dotgit`), so `.g<U+200C>it` opens `.git` there.
fn is_hfs_ignorable(c: char) -> bool {
    matches!(
        c,
        '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}'
    )
}

/// Refuse a path that opens `.git` or anything in it, as named or once its
/// links are followed. Only the part below one of `roots` is judged, so a root
/// may itself lie inside a `.git`.
///
/// INVARIANT: What git reads there names programs. So a file tool that changed
/// it would run one the next time the owner uses git.
pub fn refuse_git_dir(roots: &[&Path], path: &PinnedPath) -> Result<(), String> {
    refuse(roots, [Some(path.named()), Some(path.real())])
}

/// [`refuse_git_dir`] for a delete, which removes a final link and not its target.
pub fn refuse_git_dir_removal(roots: &[&Path], path: &PinnedPath) -> Result<(), String> {
    refuse(roots, [Some(path.named()), path.entry()])
}

fn refuse(roots: &[&Path], forms: [Option<&Path>; 2]) -> Result<(), String> {
    if forms
        .into_iter()
        .flatten()
        .any(|form| opens_git_dir(roots, form))
    {
        return Err("Files inside .git belong to git. Use git commands instead.".into());
    }
    Ok(())
}

fn opens_git_dir(roots: &[&Path], path: &Path) -> bool {
    let is_git = |name: &OsStr| folded_name(&name.to_string_lossy()) == GIT_DIR;
    let below = roots.iter().find_map(|root| {
        path.strip_prefix(root)
            .ok()
            .or_else(|| path.strip_prefix(root.canonicalize().ok()?).ok())
    });
    below.unwrap_or(path).iter().any(is_git)
}
