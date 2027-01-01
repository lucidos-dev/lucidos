//! Whether a path with a name the guard cannot read may be a workspace.

use super::words::OUTPUT as UNREAD;
use super::{normalize, own_worktree};
use crate::engine::command_guard as guard;
use std::path::{Component, Path, PathBuf};

/// `target` as text for the owner, each unread part as `…`.
pub(super) fn display(target: &Path) -> String {
    let text = super::arguments::without_names(&target.display().to_string());
    text.replace(UNREAD, "…")
}

/// True when `target` may be a workspace in `roots`, or a folder that holds
/// one. Each unread part of it stands for any part of one name.
///
/// INVARIANT: Only names are compared, never folders on disk. So a large or
/// unreadable folder raises no card.
pub(super) fn may_hold_workspace(target: &Path, cwd: Option<&Path>, roots: &[PathBuf]) -> bool {
    if !target.to_string_lossy().contains(UNREAD) {
        return false;
    }
    let (base, parts) = split_at_first_pattern(target);
    parts.iter().any(|part| part.contains(UNREAD))
        && !own_worktree(&base, cwd)
        && roots
            .iter()
            .filter_map(|root| root.strip_prefix(&base).ok())
            .any(|below| may_reach(&parts, below))
}

/// The folder before the first pattern or unread name of `target`, and the
/// parts from there on. Each `..` takes back the part before it.
fn split_at_first_pattern(target: &Path) -> (PathBuf, Vec<String>) {
    let mut base = PathBuf::new();
    let mut parts: Vec<String> = Vec::new();
    for component in target.components() {
        let text = component.as_os_str().to_string_lossy();
        if parts.is_empty() && !text.contains(['*', '?', '[', UNREAD]) {
            base.push(component);
        } else if component == Component::ParentDir {
            parts.pop();
        } else {
            parts.push(text.into_owned());
        }
    }
    // Deleting all a folder holds counts as deleting the folder.
    while parts.last().is_some_and(|part| part == "*") {
        parts.pop();
    }
    (normalize(&base), parts)
}

/// True when `parts` may name `below` or a folder on the way to it.
fn may_reach(parts: &[String], below: &Path) -> bool {
    let names: Vec<String> = below
        .components()
        .map(|name| guard::folded_name(&name.as_os_str().to_string_lossy()))
        .collect();
    // `reached[n]` holds when the parts so far may name the first `n` names.
    let mut reached = vec![false; names.len() + 1];
    reached[0] = true;
    for part in parts {
        if part == "**" {
            let first = reached.iter().position(|reached| *reached);
            reached[first.unwrap_or(names.len())..].fill(first.is_some());
            continue;
        }
        let pattern = guard::folded_name(&part.replace(UNREAD, "*"));
        for n in (0..names.len()).rev() {
            reached[n + 1] = reached[n] && guard::glob_may_match(&pattern, &names[n]);
        }
        reached[0] = false;
    }
    reached.contains(&true)
}
