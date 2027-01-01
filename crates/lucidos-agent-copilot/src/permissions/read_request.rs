//! What a Copilot file read or search names, and whether it stays in the
//! worktree.
//!
//! Copilot does not document the arguments of its search tools. Its changelog
//! says they take one folder, a list, or a list written as text. INVARIANT: a
//! folder this module cannot read is never treated as absent, and an argument
//! it does not know is judged as a file pattern.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::fixed_parts::fixed_parts;
use super::{canonical_fingerprint, path_is_protected_marker, place_path, stays_inside};
use super::{FILE_PATH_KEYS, UNKNOWN_FOLDER_REFUSAL};

const FOLDER_KEYS: [&str; 5] = ["paths", "dir", "directory", "directories", "folder"];

/// Names for a file filter beside the text to find. Only the card needs them:
/// an argument with any other name asks too when it can leave the folder.
const FILTER_KEYS: [&str; 4] = ["glob", "globs", "include", "includes"];

/// Names for what a search looks for. `glob` puts a file pattern in `pattern`,
/// and `grep` puts the text to find there.
const LOOKUP_KEYS: [&str; 3] = ["pattern", "query", "regex"];

/// Text for the reader, where `...` is only punctuation.
const PROSE_KEY: &str = "description";

pub(super) struct ReadRequest {
    places: Vec<PathBuf>,
    /// Folders as the call wrote them, where the text could mean several.
    unreadable: Vec<String>,
    file_patterns: Vec<String>,
}

impl ReadRequest {
    /// `None` when the call names no file or folder.
    pub(super) fn read(args: &Value, folder: Option<&Path>) -> Result<Option<Self>, &'static str> {
        Self::parse(args, folder, |_, _| false)
    }

    /// The second callback names no tool, so its `pattern` may be either kind.
    /// Its other fields are Copilot's own, such as `resolvedPath`.
    pub(super) fn callback(
        args: &Value,
        folder: Option<&Path>,
    ) -> Result<Option<Self>, &'static str> {
        let mut request = Self::read(args, folder)?;
        if let Some(request) = &mut request {
            request.file_patterns = file_patterns(&pattern_args(args), &[], &FILTER_KEYS);
        }
        Ok(request)
    }

    /// `grep`: the text to find never counts as a file pattern.
    pub(super) fn text_search(args: &Value, folder: Option<&Path>) -> Result<Self, &'static str> {
        let patterns = file_patterns(args, &LOOKUP_KEYS, &FILTER_KEYS);
        Self::search(args, folder, patterns)
    }

    /// `glob` and folder listings: every pattern names files.
    pub(super) fn file_search(args: &Value, folder: Option<&Path>) -> Result<Self, &'static str> {
        let named = [&FILTER_KEYS[..], &LOOKUP_KEYS[..]].concat();
        Self::search(args, folder, file_patterns(args, &[], &named))
    }

    /// A search that names no folder searches the one it runs in.
    fn search(
        args: &Value,
        folder: Option<&Path>,
        file_patterns: Vec<String>,
    ) -> Result<Self, &'static str> {
        if let Some(request) = Self::parse(args, folder, may_be_a_list)? {
            return Ok(Self {
                file_patterns,
                ..request
            });
        }
        Ok(Self {
            places: vec![folder.ok_or(UNKNOWN_FOLDER_REFUSAL)?.to_path_buf()],
            unreadable: Vec::new(),
            file_patterns,
        })
    }

    fn parse(
        args: &Value,
        folder: Option<&Path>,
        unclear: impl Fn(&str, &Path) -> bool,
    ) -> Result<Option<Self>, &'static str> {
        let mut request = Self {
            places: Vec::new(),
            unreadable: Vec::new(),
            file_patterns: Vec::new(),
        };
        for key in FILE_PATH_KEYS.iter().chain(&FOLDER_KEYS) {
            match args.get(key).map(names_in) {
                None => {}
                Some(Some(names)) => {
                    for name in names {
                        let place = place_path(&name, folder)?;
                        if unclear(&name, &place) {
                            request.unreadable.push(name);
                        } else {
                            request.places.push(place);
                        }
                    }
                }
                Some(None) => request.unreadable.push(args[key].to_string()),
            }
        }
        let names_nothing = request.places.is_empty() && request.unreadable.is_empty();
        Ok((!names_nothing).then_some(request))
    }

    pub(super) fn stays_in(&self, worktree: &Path) -> bool {
        self.unreadable.is_empty()
            && !self.file_patterns.iter().any(|p| can_leave_folder(p))
            && self.places.iter().all(|place| is_open(place, worktree))
            && self
                .file_patterns
                .iter()
                .all(|pattern| self.starts_in(pattern, worktree))
    }

    /// True when the fixed first part of `pattern` is open to read, in every
    /// folder searched. A link reached only through a wildcard passes.
    fn starts_in(&self, pattern: &str, worktree: &Path) -> bool {
        fixed_parts(pattern).is_some_and(|parts| {
            parts.iter().all(|part| {
                !part.starts_with('~')
                    && self
                        .places
                        .iter()
                        .all(|place| is_open(&place.join(part), worktree))
            })
        })
    }

    pub(super) fn fingerprint(&self) -> String {
        let places = self.places.iter().map(|place| canonical_fingerprint(place));
        let all: Vec<_> = places.chain(self.unreadable.iter().cloned()).collect();
        all.join("\0")
    }

    /// The text the card and the secret path check read. INVARIANT: a relative
    /// pattern is joined to its folder, or the check misses a secret path that
    /// the two name together.
    pub(super) fn shown(&self) -> String {
        let places = self.places.iter().map(|p| p.to_string_lossy().into_owned());
        let places = places.chain(self.unreadable.iter().cloned());
        if self.file_patterns.is_empty() {
            return places.collect::<Vec<_>>().join(", ");
        }
        let searches = places.flat_map(|place| {
            self.file_patterns.iter().map(move |pattern| {
                let absolute = pattern.trim_start().starts_with(['/', '~']);
                let between = if absolute { ": " } else { "/" };
                format!("{}{between}{pattern}", place.trim_end_matches('/'))
            })
        });
        searches.collect::<Vec<_>>().join(", ")
    }
}

/// True for a place in the worktree that is not a protected folder.
fn is_open(place: &Path, worktree: &Path) -> bool {
    stays_inside(place, worktree) && !path_is_protected_marker(place)
}

/// The arguments that say what a search looks for.
pub(super) fn pattern_args(args: &Value) -> Value {
    FILTER_KEYS
        .iter()
        .chain(&LOOKUP_KEYS)
        .filter_map(|key| Some((key.to_string(), args.get(key)?.clone())))
        .collect()
}

/// True when every pattern in `asked` is the approved one. A callback that
/// names no pattern matches, since Copilot does not promise to send one.
pub(super) fn same_patterns(asked: &Value, approved: &Value) -> bool {
    asked
        .as_object()
        .is_none_or(|asked| asked.iter().all(|(k, v)| approved.get(k) == Some(v)))
}

/// The file patterns in `args`: everything under a `named` key, and any other
/// text that reads as a path or can leave the folder. `skip` lists keys that
/// hold no pattern.
fn file_patterns(args: &Value, skip: &[&str], named: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    for (key, value) in args.as_object().into_iter().flatten() {
        let key = key.as_str();
        let holds_paths = FILE_PATH_KEYS.contains(&key) || FOLDER_KEYS.contains(&key);
        if holds_paths || key == PROSE_KEY || skip.contains(&key) {
            continue;
        }
        let mut texts = Vec::new();
        collect_texts(value, &mut texts);
        found.extend(
            texts.into_iter().filter(|text| {
                named.contains(&key) || text.contains('/') || can_leave_folder(text)
            }),
        );
    }
    found
}

fn collect_texts(value: &Value, texts: &mut Vec<String>) {
    match value {
        Value::String(text) if !text.trim().is_empty() => texts.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| collect_texts(item, texts)),
        Value::Object(fields) => fields.values().for_each(|item| collect_texts(item, texts)),
        _ => {}
    }
}

/// True when a file pattern could match outside the folder it searches: one of
/// its alternatives starts at `/` or `~`, or it contains `..`.
fn can_leave_folder(pattern: &str) -> bool {
    let plain = pattern.replace(['\\', '"', '\''], "");
    let splits = |c: char| c.is_whitespace() || "{,(|![".contains(c);
    plain.contains("..") || plain.split(splits).any(|part| part.starts_with(['/', '~']))
}

/// The names in one argument: text, a list, or a list written as JSON text.
/// `None` when it holds anything else.
fn names_in(value: &Value) -> Option<Vec<String>> {
    match value {
        Value::Null => Some(Vec::new()),
        Value::String(text) if text.trim().is_empty() => Some(Vec::new()),
        Value::String(text) => match serde_json::from_str(text) {
            Ok(list @ Value::Array(_)) => names_in(&list),
            _ => Some(vec![text.clone()]),
        },
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string))
            .collect(),
        _ => None,
    }
}

/// True for a character that can separate the names in a list written as text.
pub(super) fn separates_names(c: char) -> bool {
    c.is_whitespace() || matches!(c, ',' | ';' | ':' | '"' | '\'')
}

/// True when no such folder exists and the text could be several names.
fn may_be_a_list(name: &str, place: &Path) -> bool {
    name.contains(separates_names) && std::fs::symlink_metadata(place).is_err()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The engine finds a secret path only as one unbroken piece of this text.
    #[test]
    fn a_relative_pattern_is_shown_as_one_path_with_its_folder() {
        for (pattern, shown) in [
            ("private/x/../*", "/home/u/.lucidos/private/x/../*"),
            ("private/**, /tmp/x", "/home/u/.lucidos/private/**, /tmp/x"),
            ("/tmp/x", "/home/u/.lucidos: /tmp/x"),
            ("~/x", "/home/u/.lucidos: ~/x"),
        ] {
            let args = json!({ "path": "/home/u/.lucidos", "pattern": pattern });
            let request = ReadRequest::file_search(&args, None).unwrap();
            assert_eq!(request.shown(), shown);
        }
    }

    #[test]
    fn a_callback_shows_its_patterns_but_no_other_field() {
        let args = json!({
            "path": "/etc/hosts",
            "resolvedPath": "/etc/hosts",
            "requestSandboxBypassReason": "Read /etc/hosts...",
        });
        let shown = |args: &Value| ReadRequest::callback(args, None).unwrap().unwrap().shown();
        assert_eq!(shown(&args), "/etc/hosts");
        let args = json!({ "path": "/wt", "pattern": "/etc/*", "resolvedPath": "/wt" });
        assert_eq!(shown(&args), "/wt: /etc/*");
    }
}
