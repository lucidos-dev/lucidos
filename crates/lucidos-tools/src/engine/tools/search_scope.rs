//! What a file search covers, and what it leaves out.

use std::path::{Component, Path, PathBuf};

use super::search::SkippedFiles;
use crate::core::agent_sandbox::FileAccessCheck;
use crate::core::pinned_path::PinnedPath;

/// Why an entry in the searched tree is not searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeftOut {
    Link,
    NestedRepository,
    Unreadable,
}

impl LeftOut {
    fn reason(self) -> &'static str {
        match self {
            Self::Link => "a link, not followed",
            Self::NestedRepository => "a nested repository, not searched",
            Self::Unreadable => "could not be read",
        }
    }
}

#[derive(Debug)]
struct LeftOutEntry {
    rel: String,
    path: PathBuf,
    why: LeftOut,
}

/// A tree to search, before the access check.
pub(crate) struct SearchScope {
    root: PathBuf,
    pub(crate) files: Vec<(String, PathBuf)>,
    left_out: Vec<LeftOutEntry>,
}

impl SearchScope {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            files: Vec::new(),
            left_out: Vec::new(),
        }
    }

    pub(super) fn of_data(workspace: &Path) -> std::io::Result<Self> {
        let walk = crate::core::walk_searchable_data(workspace)?;
        let mut scope = Self::new(&workspace.join(crate::core::DATA_DIR));
        scope.files = walk.files;
        for (rel, path) in walk.links {
            scope.leave_out(rel, path, LeftOut::Link);
        }
        Ok(scope)
    }

    pub(crate) fn leave_out(&mut self, rel: String, path: PathBuf, why: LeftOut) {
        self.left_out.push(LeftOutEntry { rel, path, why });
    }

    /// Pin every file the agent may read, and count the private entries.
    pub(super) fn readable(self, access: &FileAccessCheck) -> ReadableFiles {
        let mut out = ReadableFiles {
            root: self.root.canonicalize().unwrap_or(self.root),
            files: Vec::with_capacity(self.files.len()),
            left_out: Vec::new(),
            private: 0,
        };
        for (rel, path) in self.files {
            if access.check_read(&path).is_err() {
                out.private += 1;
                continue;
            }
            match PinnedPath::resolve(&path) {
                Ok(file) if access.check_pinned_read(&file).is_ok() => out.files.push((rel, file)),
                Ok(_) => out.private += 1,
                Err(_) => out.left_out.push(LeftOutEntry {
                    rel,
                    path,
                    why: LeftOut::Unreadable,
                }),
            }
        }
        for entry in self.left_out {
            if is_private(access, &out.root, &entry) {
                out.private += 1;
            } else {
                out.left_out.push(entry);
            }
        }
        out.left_out.sort_by(|a, b| a.rel.cmp(&b.rel));
        out
    }
}

/// INVARIANT: The folder is judged too. A link in a private folder can point out
/// of it, and its name is still private.
fn is_private(access: &FileAccessCheck, root: &Path, entry: &LeftOutEntry) -> bool {
    access.check_read(&entry.path).is_err()
        || entry
            .path
            .parent()
            .is_some_and(|folder| access.check_read(folder).is_err())
        || entry.why == LeftOut::Link && passes_a_private_folder(access, root, &entry.path)
}

/// Linux follows no more links than this in one path, and macOS fewer.
const MAX_LINK_HOPS: usize = 40;

/// INVARIANT: Each step is judged before the walk depends on what stands there.
/// An agent can link to a guessed private name, and a wrong guess must give the
/// same answer as a right one.
fn passes_a_private_folder(access: &FileAccessCheck, root: &Path, link: &Path) -> bool {
    let (Some(folder), Some(name)) = (link.parent(), link.file_name()) else {
        return true;
    };
    let Ok(mut at) = folder.canonicalize() else {
        return true;
    };
    let mut ahead = PathBuf::from(name);
    let mut hops = 0;
    loop {
        let mut steps = ahead.components();
        let Some(step) = steps.next() else {
            return access.check_read(&at).is_err();
        };
        let rest = steps.as_path();
        ahead = match step {
            Component::ParentDir => {
                let holds_the_searched_tree = root.starts_with(&at);
                if !holds_the_searched_tree && access.check_read(&at).is_err() {
                    return true;
                }
                at.pop();
                rest.to_path_buf()
            }
            _ => {
                at.push(step);
                match at.read_link() {
                    Ok(target) => {
                        at.pop();
                        if access.check_read(&at).is_err() {
                            return true;
                        }
                        if hops == MAX_LINK_HOPS {
                            return false;
                        }
                        hops += 1;
                        target.join(rest)
                    }
                    Err(_) => rest.to_path_buf(),
                }
            }
        };
    }
}

/// The files of a [`SearchScope`] the agent may read, sorted by path.
pub struct ReadableFiles {
    root: PathBuf,
    pub(super) files: Vec<(String, PinnedPath)>,
    left_out: Vec<LeftOutEntry>,
    private: usize,
}

impl ReadableFiles {
    /// INVARIANT: The count ignores the caller's pattern. A count that followed
    /// it would let an agent find a private name by trying patterns.
    pub(super) fn private_files(&self) -> SkippedFiles {
        let mut skipped = SkippedFiles::default();
        skipped.add_unnamed(
            self.private,
            "private, anywhere in the searched tree; names withheld",
        );
        skipped
    }

    /// Name what was left out and `filter` could have reached.
    pub(super) fn add_left_out(
        &self,
        filter: Option<&[glob::Pattern]>,
        skipped: &mut SkippedFiles,
    ) {
        for entry in &self.left_out {
            if self.hides_a_result(entry, filter) {
                skipped.add(entry.rel.clone(), entry.why.reason());
            }
        }
    }

    /// INVARIANT: A linked folder is named when the filter can reach anything
    /// its target left out, at that path through the link. This may name a link
    /// whose gap another path covered, but it never hides one (ADR 0846).
    fn hides_a_result(&self, entry: &LeftOutEntry, filter: Option<&[glob::Pattern]>) -> bool {
        let target = (entry.why == LeftOut::Link)
            .then(|| entry.path.canonicalize().ok())
            .flatten();
        let searched = target.as_deref().map_or(&[][..], |t| self.files_at(t));
        let Some(filter) = filter else {
            return searched.is_empty();
        };
        let matches = |rel: &str| filter.iter().any(|p| p.matches(rel));
        let reached = |rel: &str| matches(rel) || filter.iter().any(|p| may_match_below(p, rel));
        if searched.is_empty() {
            let is_file = target.is_some_and(|t| t.is_file());
            return matches(&entry.rel) || !is_file && reached(&entry.rel);
        }
        let target = target.as_deref().unwrap_or(&self.root);
        if self
            .left_out_below(target)
            .any(|below| reached(&format!("{}/{below}", entry.rel)))
        {
            return true;
        }
        searched.iter().any(|(rel, file)| {
            let through_link = match file.real().strip_prefix(target) {
                Ok(below) if below != Path::new("") => {
                    format!("{}/{}", entry.rel, below.to_string_lossy())
                }
                _ => entry.rel.clone(),
            };
            matches(&through_link) && !matches(rel)
        })
    }

    /// What was left out below `real`, each as its path relative to `real`.
    fn left_out_below<'a>(&'a self, real: &Path) -> impl Iterator<Item = &'a str> + 'a {
        let folder = real.strip_prefix(&self.root).ok().map(|rel| {
            let rel = rel.to_string_lossy();
            if rel.is_empty() {
                String::new()
            } else {
                format!("{rel}/")
            }
        });
        self.left_out
            .iter()
            .filter_map(move |other| other.rel.strip_prefix(folder.as_deref()?))
    }

    /// The searched files at `real`: the file itself, or all files below it.
    fn files_at(&self, real: &Path) -> &[(String, PinnedPath)] {
        let Ok(rel) = real.strip_prefix(&self.root) else {
            return &[];
        };
        let rel = rel.to_string_lossy();
        if rel.is_empty() {
            return &self.files;
        }
        if let Ok(at) = self.files.binary_search_by(|(f, _)| f.as_str().cmp(&rel)) {
            return &self.files[at..=at];
        }
        let below = format!("{rel}/");
        let from = self.files.partition_point(|(f, _)| *f < below);
        let len = self.files[from..].partition_point(|(f, _)| f.starts_with(&below));
        &self.files[from..from + len]
    }
}

/// Whether `pattern` could match a path below `folder`. A `*` crosses `/`, so
/// only the text before the first wildcard can rule that out.
fn may_match_below(pattern: &glob::Pattern, folder: &str) -> bool {
    let text = pattern.as_str();
    let below = format!("{folder}/");
    match text.find(['*', '?', '[']) {
        Some(at) => below.starts_with(&text[..at]) || text[..at].starts_with(&below),
        None => text.starts_with(&below),
    }
}

#[cfg(test)]
#[path = "search_scope_tests.rs"]
mod tests;
