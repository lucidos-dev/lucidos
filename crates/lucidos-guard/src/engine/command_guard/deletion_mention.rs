//! Asks when one command holds a delete word and a registered workspace, the
//! home folder or the whole disk.
//!
//! INVARIANT: This check never grows. The agent sandbox and the history copy
//! protect workspaces. A form this check misses is no bug in it.

use crate::lucidos_gateway_constants::workspace_database_name;
use crate::paths::RegisteredWorkspace;
use std::path::Path;

pub(super) const DELETE_WORDS: [&str; 8] = [
    "rm", "rmdir", "unlink", "shred", "trash", "rmtree", "-delete", "--delete",
];
pub(super) const DROP_PROGRAM: &str = "dropdb";
pub(super) const DROP_STATEMENT: [&str; 2] = ["DROP", "DATABASE"];
pub(super) const HOME_WORDS: [&str; 3] = ["~", "$HOME", "${HOME}"];

const COMMAND_ENDS: [char; 4] = [';', '|', '&', '\n'];
const QUOTES: [char; 2] = ['"', '\''];

/// What `text` may delete, in the words of the card. It reads the registry only
/// when `text` holds a delete word.
pub(super) fn deletion_target(
    text: &str,
    home: Option<&Path>,
    registered: impl FnOnce() -> Vec<RegisteredWorkspace>,
) -> Option<String> {
    let text = text.replace("\\\n", " ").replace('\\', "");
    let commands: Vec<_> = text
        .split(COMMAND_ENDS)
        .map(Command::read)
        .filter(|command| command.deletes_files || command.drops_database)
        .collect();
    if commands.is_empty() {
        return None;
    }
    let any = |names: &dyn Fn(&Command) -> bool| commands.iter().any(names);
    let workspaces = registered();
    if let Some(found) = workspaces.iter().find(|w| any(&|c| c.names_workspace(w))) {
        return Some(format!("the workspace “{}”", found.name));
    }
    let deletes = |path: &str| any(&|c| c.deletes_files && c.names_path(path));
    let home = home.filter(|home| home.is_absolute());
    if HOME_WORDS.into_iter().any(deletes) || home.is_some_and(|h| deletes(&h.to_string_lossy())) {
        return Some("your home folder".into());
    }
    deletes("/").then(|| "the whole disk".into())
}

struct Command<'t> {
    text: &'t str,
    words: Vec<&'t str>,
    deletes_files: bool,
    drops_database: bool,
}

impl<'t> Command<'t> {
    fn read(text: &'t str) -> Self {
        let between = |c: char| c.is_whitespace() || "'\"`(){}[]<>,=:?$".contains(c);
        let words: Vec<_> = text.split(between).filter(|w| !w.is_empty()).collect();
        let program = |word: &str| word.rsplit(['/', '.']).next().map(str::to_owned);
        let is_statement = |pair: &[&str]| {
            let mut both = pair.iter().zip(DROP_STATEMENT);
            both.all(|(word, expected)| word.eq_ignore_ascii_case(expected))
        };
        let mut programs = words.iter().filter_map(|word| program(word));
        Self {
            text,
            deletes_files: programs.any(|p| DELETE_WORDS.contains(&p.as_str())),
            drops_database: words
                .iter()
                .any(|w| program(w).as_deref() == Some(DROP_PROGRAM))
                || words.windows(DROP_STATEMENT.len()).any(is_statement),
            words,
        }
    }

    fn names_workspace(&self, workspace: &RegisteredWorkspace) -> bool {
        let real = workspace.dir.canonicalize().ok();
        let mut folders = std::iter::once(&workspace.dir).chain(&real);
        self.deletes_files && folders.any(|dir| self.names_path(&dir.to_string_lossy()))
            || self.drops_database && self.names_database(workspace)
    }

    /// True for `path` itself and for everything directly in it, as in `path/*`.
    /// A `/` before another word joins two paths in Python, as in `root / name`.
    fn names_path(&self, path: &str) -> bool {
        self.text.match_indices(path).any(|(at, _)| {
            let before = &self.text[..at];
            let before = before.strip_suffix(QUOTES).unwrap_or(before);
            let after = &self.text[at + path.len()..];
            let after = after.trim_start_matches(['/', '*', '.', '"', '\'']);
            let starts = |c: char| c.is_whitespace() || "([{,=:<>$`".contains(c);
            let ends = |c: char| c.is_whitespace() || ")]},:<>`".contains(c);
            let next = after.trim_start().chars().next();
            let joins = path == "/" && !next.is_none_or(|c| c == '-' || ends(c));
            let bounded = before.chars().next_back().is_none_or(starts);
            bounded && !joins && after.chars().next().is_none_or(ends)
        })
    }

    fn names_database(&self, workspace: &RegisteredWorkspace) -> bool {
        workspace_database_name(&workspace.id).is_ok_and(|database| {
            self.words.iter().any(|word| {
                let name = word.rsplit('/').next().unwrap_or_default();
                name.eq_ignore_ascii_case(&database)
            })
        })
    }
}
