use super::search_scope::{ReadableFiles, SearchScope};
use super::ClampBounds;
use crate::core::pinned_path::PinnedPath;
use crate::engine::file_text::{cap_chars, looks_binary, BINARY_SNIFF_BYTES};
use serde::Serialize;
use std::io::Read as _;
use std::path::Path;

pub(crate) const GLOB_LIMIT: ClampBounds<usize> = ClampBounds {
    default: 200,
    min: 1,
    max: 1000,
};

pub(crate) const GREP_MAX_MATCHES: ClampBounds<usize> = ClampBounds {
    default: 100,
    min: 1,
    max: 500,
};

pub(crate) const GREP_CONTEXT_LINES: ClampBounds<usize> = ClampBounds {
    default: 0,
    min: 0,
    max: 5,
};
pub const GREP_MAX_LINE_CHARS: usize = 300;
pub const GREP_MAX_TOTAL_BYTES: usize = 50 * 1024;
const MAX_BRACE_ALTERNATIVES: usize = 256;
const GREP_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_SKIPPED_NAMED: usize = 20;

pub(super) fn data_scope(workspace_path: &Path) -> Result<SearchScope, String> {
    SearchScope::of_data(workspace_path)
        .map_err(|e| format!("Failed to list workspace files: {}", e))
}

#[derive(Debug, Serialize)]
pub struct GlobResult {
    pub paths: Vec<String>,
    pub truncated: bool,
    #[serde(flatten)]
    pub skipped: SkippedFiles,
}

#[derive(Debug, Serialize)]
pub struct GrepMatch {
    pub path: String,
    pub line_number: usize,
    pub line: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub context_before: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub context_after: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct GrepResult {
    pub matches: Vec<GrepMatch>,
    pub truncated: bool,
    #[serde(flatten)]
    pub skipped: SkippedFiles,
}

/// A file or folder in the search's scope that was not searched.
#[derive(Debug, Serialize)]
pub struct SkippedFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub reason: &'static str,
    /// How many entries an entry with no path stands for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
}

/// The first [`MAX_SKIPPED_NAMED`] skipped files, and how many there were.
#[derive(Debug, Default, Serialize)]
pub struct SkippedFiles {
    #[serde(rename = "skipped", skip_serializing_if = "Vec::is_empty")]
    pub named: Vec<SkippedFile>,
    #[serde(rename = "skipped_total", skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
}

impl SkippedFiles {
    pub(super) fn add(&mut self, path: String, reason: &'static str) {
        *self.total.get_or_insert(0) += 1;
        if self.named.len() < MAX_SKIPPED_NAMED {
            self.named.push(SkippedFile {
                path: Some(path),
                reason,
                count: None,
            });
        }
    }

    pub(super) fn add_unnamed(&mut self, count: usize, reason: &'static str) {
        if count == 0 {
            return;
        }
        *self.total.get_or_insert(0) += count;
        self.named.push(SkippedFile {
            path: None,
            reason,
            count: Some(count),
        });
    }
}

/// What one file gave the search.
enum Searchable {
    Text(String),
    /// Not a file, or a binary: never listed, as the tool documents.
    NotText,
    Skipped(&'static str),
}

/// INVARIANT: Checks the first bytes before the size, so a large binary is not
/// reported as skipped text. A file over the cap is never read whole.
fn read_searchable(path: &PinnedPath) -> Searchable {
    const UNREADABLE: Searchable = Searchable::Skipped("could not be read");
    let Ok(mut file) = path.open() else {
        return UNREADABLE;
    };
    let Ok(meta) = file.metadata() else {
        return UNREADABLE;
    };
    if !meta.is_file() {
        return Searchable::NotText;
    }
    let mut bytes = Vec::new();
    let head = file
        .by_ref()
        .take(BINARY_SNIFF_BYTES as u64)
        .read_to_end(&mut bytes);
    if head.is_err() {
        return UNREADABLE;
    }
    if bytes.starts_with(b"\xff\xfe") || bytes.starts_with(b"\xfe\xff") {
        return Searchable::Skipped("UTF-16 text is not searched");
    }
    if looks_binary(&bytes) {
        return Searchable::NotText;
    }
    if meta.len() > GREP_MAX_FILE_BYTES {
        return Searchable::Skipped("over 10 MB");
    }
    if file.read_to_end(&mut bytes).is_err() {
        return UNREADABLE;
    }
    Searchable::Text(match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

fn validate_pattern(label: &str, pattern: &str) -> Result<(), String> {
    if crate::core::is_path_traversal(pattern) {
        Err(format!(
            "{} must be relative under data/ — '..', leading '/' and leading '\\' are rejected",
            label
        ))
    } else {
        Ok(())
    }
}

fn class_end(chars: &[char], start: usize) -> Option<usize> {
    let mut i = start + 1;
    if chars.get(i) == Some(&'!') {
        i += 1;
    }
    i += 1;
    chars[i.min(chars.len())..]
        .iter()
        .position(|c| *c == ']')
        .map(|offset| i + offset)
}

fn parse_group(chars: &[char], open: usize) -> Option<(Vec<String>, usize)> {
    let mut alternatives: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut depth = 1usize;
    let mut saw_comma = false;
    let mut i = open + 1;
    while i < chars.len() {
        match chars[i] {
            '[' => {
                let end = class_end(chars, i).unwrap_or(i);
                current.extend(&chars[i..=end]);
                i = end + 1;
                continue;
            }
            '{' => {
                depth += 1;
                current.push('{');
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    alternatives.push(current);
                    return saw_comma.then_some((alternatives, i));
                }
                current.push('}');
            }
            ',' if depth == 1 => {
                saw_comma = true;
                alternatives.push(std::mem::take(&mut current));
            }
            c => current.push(c),
        }
        i += 1;
    }
    None
}

fn split_first_group(pattern: &str) -> Option<(String, Vec<String>, String)> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '[' => i = class_end(&chars, i).map_or(i + 1, |end| end + 1),
            '{' => {
                if let Some((alternatives, close)) = parse_group(&chars, i) {
                    return Some((
                        chars[..i].iter().collect(),
                        alternatives,
                        chars[close + 1..].iter().collect(),
                    ));
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn expand_braces(pattern: &str) -> Result<Vec<String>, String> {
    let mut expanded = Vec::new();
    let mut pending = std::collections::VecDeque::from([pattern.to_string()]);
    while let Some(candidate) = pending.pop_front() {
        match split_first_group(&candidate) {
            None => expanded.push(candidate),
            Some((prefix, alternatives, suffix)) => {
                for alternative in alternatives {
                    pending.push_back(format!("{}{}{}", prefix, alternative, suffix));
                }
            }
        }
        if expanded.len() + pending.len() > MAX_BRACE_ALTERNATIVES {
            return Err(format!(
                "expands past {} alternatives: narrow the braces, or search in more than one call",
                MAX_BRACE_ALTERNATIVES
            ));
        }
    }
    Ok(expanded)
}

pub(super) fn compile_pattern(label: &str, pattern: &str) -> Result<Vec<glob::Pattern>, String> {
    validate_pattern(label, pattern)?;
    let expanded = expand_braces(pattern).map_err(|e| format!("{} '{}' {}", label, pattern, e))?;
    expanded
        .iter()
        .map(|alternative| {
            validate_pattern(label, alternative)?;
            glob::Pattern::new(alternative)
                .map_err(|e| format!("Invalid {} '{}': {}", label, alternative, e))
        })
        .collect()
}

#[cfg(test)]
use crate::core::agent_sandbox::FileAccessCheck;

#[cfg(test)]
fn glob_files(
    workspace_path: &Path,
    pattern: &str,
    limit: Option<usize>,
) -> Result<GlobResult, String> {
    let access = FileAccessCheck::for_workspace(workspace_path);
    let files = data_scope(workspace_path)?.readable(&access);
    glob_entries(files, pattern, limit)
}

pub fn glob_entries(
    entries: ReadableFiles,
    pattern: &str,
    limit: Option<usize>,
) -> Result<GlobResult, String> {
    let limit = GLOB_LIMIT.apply(limit);
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return Err("pattern is required".to_string());
    }
    let compiled = compile_pattern("glob pattern", pattern)?;

    let mut matches = Vec::new();
    let mut truncated = false;
    for (rel, _) in &entries.files {
        if compiled.iter().any(|p| p.matches(rel)) {
            if matches.len() >= limit {
                truncated = true;
                break;
            }
            matches.push(rel.clone());
        }
    }
    let mut skipped = entries.private_files();
    entries.add_left_out(Some(&compiled), &mut skipped);

    Ok(GlobResult {
        paths: matches,
        truncated,
        skipped,
    })
}

#[cfg(test)]
fn grep_files(
    workspace_path: &Path,
    pattern: &str,
    path_glob: Option<&str>,
    case_insensitive: bool,
    max_matches: Option<usize>,
    context_lines: Option<usize>,
) -> Result<GrepResult, String> {
    let access = FileAccessCheck::for_workspace(workspace_path);
    grep_entries(
        data_scope(workspace_path)?.readable(&access),
        pattern,
        path_glob,
        case_insensitive,
        max_matches,
        context_lines,
    )
}

pub fn grep_entries(
    entries: ReadableFiles,
    pattern: &str,
    path_glob: Option<&str>,
    case_insensitive: bool,
    max_matches: Option<usize>,
    context_lines: Option<usize>,
) -> Result<GrepResult, String> {
    let max_matches = GREP_MAX_MATCHES.apply(max_matches);
    let context_lines = GREP_CONTEXT_LINES.apply(context_lines);
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return Err("pattern is required".to_string());
    }

    let regex = regex::RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .build()
        .map_err(|e| format!("Invalid regex '{}': {}", pattern, e))?;

    let path_filter = path_glob
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(|g| compile_pattern("path_glob", g))
        .transpose()?;

    let mut matches = Vec::new();
    let mut truncated = false;
    let mut total_bytes: usize = 0;
    let mut skipped = entries.private_files();

    'outer: for (rel, abs) in &entries.files {
        if let Some(ref patterns) = path_filter {
            if !patterns.iter().any(|p| p.matches(rel)) {
                continue;
            }
        }

        let content = match read_searchable(abs) {
            Searchable::Text(content) => content,
            Searchable::NotText => continue,
            Searchable::Skipped(reason) => {
                skipped.add(rel.clone(), reason);
                continue;
            }
        };

        let lines: Vec<&str> = content.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            if regex.is_match(line) {
                if matches.len() >= max_matches {
                    truncated = true;
                    break 'outer;
                }
                let before_start = idx.saturating_sub(context_lines);
                let after_end = (idx + 1 + context_lines).min(lines.len());
                let capped_line = cap_chars(line, GREP_MAX_LINE_CHARS);
                let context_before: Vec<String> = lines[before_start..idx]
                    .iter()
                    .map(|s| cap_chars(s, GREP_MAX_LINE_CHARS))
                    .collect();
                let context_after: Vec<String> = lines[idx + 1..after_end]
                    .iter()
                    .map(|s| cap_chars(s, GREP_MAX_LINE_CHARS))
                    .collect();
                let match_bytes = capped_line.len()
                    + context_before.iter().map(|s| s.len()).sum::<usize>()
                    + context_after.iter().map(|s| s.len()).sum::<usize>();
                matches.push(GrepMatch {
                    path: rel.clone(),
                    line_number: idx + 1,
                    line: capped_line,
                    context_before,
                    context_after,
                });
                total_bytes += match_bytes;
                if total_bytes >= GREP_MAX_TOTAL_BYTES {
                    truncated = true;
                    break 'outer;
                }
            }
        }
    }

    entries.add_left_out(path_filter.as_deref(), &mut skipped);

    Ok(GrepResult {
        matches,
        truncated,
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn make_workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let data = dir.path().join("data");
        for sub in ["artifacts", "apps", "knowhow", "triggers", "postgres"] {
            fs::create_dir_all(data.join(sub)).unwrap();
        }
        fs::create_dir_all(dir.path().join(".lucidos/exhaust")).unwrap();
        fs::write(dir.path().join(".lucidos/exhaust/cache.txt"), "secret").unwrap();
        fs::write(data.join("postgres/pg_stuff.txt"), "secret pg").unwrap();
        dir
    }

    fn write(workspace: &Path, rel: &str, content: &str) {
        let full = workspace.join("data").join(rel);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, content).unwrap();
    }

    #[test]
    fn glob_matches_simple_pattern() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/notes.md", "x");
        write(ws.path(), "artifacts/todo.md", "y");
        write(ws.path(), "artifacts/data.csv", "z");

        let r = glob_files(ws.path(), "artifacts/*.md", Some(200)).unwrap();
        assert_eq!(
            r.paths,
            vec![
                "artifacts/notes.md".to_string(),
                "artifacts/todo.md".to_string()
            ]
        );
        assert!(!r.truncated);
    }

    fn write_bytes(workspace: &Path, rel: &str, content: &[u8]) {
        fs::write(workspace.join("data").join(rel), content).unwrap();
    }

    fn grep_json(workspace: &Path, pattern: &str) -> serde_json::Value {
        let found = grep_files(workspace, pattern, None, false, None, None).unwrap();
        serde_json::to_value(found).unwrap()
    }

    #[test]
    fn a_star_matches_into_subfolders_and_the_tools_say_so() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/notes.md", "x");
        write(ws.path(), "artifacts/2026/july.md", "x");
        let r = glob_files(ws.path(), "artifacts/*.md", None).unwrap();
        assert_eq!(r.paths, ["artifacts/2026/july.md", "artifacts/notes.md"]);

        let tools =
            crate::llm::tools::get_default_tools(&crate::llm::tools::ToolCapabilities::all_open());
        for (name, argument) in [("glob_files", "pattern"), ("grep_files", "path_glob")] {
            let tool = tools.iter().find(|t| t.name == name).unwrap();
            let text = tool.parameters["properties"][argument]["description"]
                .as_str()
                .unwrap();
            assert!(text.contains("subfolders"), "{name}: {text}");
        }
    }

    #[test]
    fn grep_searches_a_text_file_that_is_not_utf8() {
        let ws = make_workspace();
        write_bytes(ws.path(), "artifacts/old.csv", b"caf\xe9;invoice 7\n");
        let r = grep_json(ws.path(), "invoice");
        assert_eq!(r["matches"][0]["path"], "artifacts/old.csv");
        assert!(r.get("skipped").is_none(), "{r}");
        assert!(r.get("skipped_total").is_none(), "{r}");
    }

    #[test]
    fn grep_names_the_text_files_it_could_not_search_and_no_binary() {
        let ws = make_workspace();
        let past_the_cap = GREP_MAX_FILE_BYTES as usize + 1;
        write_bytes(ws.path(), "artifacts/big.log", &vec![b'a'; past_the_cap]);
        write_bytes(ws.path(), "artifacts/clip.mp4", &vec![0; past_the_cap]);
        write_bytes(ws.path(), "artifacts/icon.png", b"\x89PNG\0\0invoice");
        write_bytes(ws.path(), "artifacts/export.txt", b"\xff\xfei\0n\0v\0");
        let r = grep_json(ws.path(), "invoice");
        assert_eq!(r["matches"], serde_json::json!([]));
        let skipped = r["skipped"].as_array().expect("a skipped list");
        let paths: Vec<_> = skipped.iter().map(|s| s["path"].clone()).collect();
        assert_eq!(paths, ["artifacts/big.log", "artifacts/export.txt"]);
        assert!(skipped[0]["reason"].as_str().unwrap().contains("10 MB"));
        assert!(skipped[1]["reason"].as_str().unwrap().contains("UTF-16"));
        assert_eq!(r["skipped_total"], 2);
    }

    #[test]
    fn grep_caps_the_skipped_list_and_counts_the_rest() {
        let ws = make_workspace();
        for n in 0..25 {
            write_bytes(ws.path(), &format!("artifacts/{n}.txt"), b"\xfe\xff\0a");
        }
        let r = grep_json(ws.path(), "a");
        assert_eq!(r["skipped"].as_array().expect("a skipped list").len(), 20);
        assert_eq!(r["skipped_total"], 25);
    }

    #[test]
    fn glob_matches_recursive_double_star() {
        let ws = make_workspace();
        write(ws.path(), "apps/foo/index.html", "x");
        write(ws.path(), "apps/foo/sub/index.html", "y");
        write(ws.path(), "apps/bar/main.html", "z");

        let r = glob_files(ws.path(), "apps/**/index.html", Some(200)).unwrap();
        assert_eq!(
            r.paths,
            vec![
                "apps/foo/index.html".to_string(),
                "apps/foo/sub/index.html".to_string(),
            ]
        );
    }

    #[test]
    fn glob_matches_all_md_anywhere() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/a.md", "x");
        write(ws.path(), "knowhow/b.md", "y");
        write(ws.path(), "triggers/sub/c.md", "z");
        write(ws.path(), "apps/x/notes.md", "w");

        let r = glob_files(ws.path(), "**/*.md", Some(200)).unwrap();
        assert_eq!(r.paths.len(), 4);
        assert!(r.paths.contains(&"artifacts/a.md".to_string()));
        assert!(r.paths.contains(&"knowhow/b.md".to_string()));
        assert!(r.paths.contains(&"triggers/sub/c.md".to_string()));
        assert!(r.paths.contains(&"apps/x/notes.md".to_string()));
    }

    #[test]
    fn glob_skips_postgres_and_lucidos() {
        let ws = make_workspace();
        let r = glob_files(ws.path(), "**/*.txt", Some(200)).unwrap();
        assert!(
            r.paths.is_empty(),
            "should not find files in postgres/ or .lucidos/, got {:?}",
            r.paths
        );
    }

    #[test]
    fn glob_truncates_at_limit() {
        let ws = make_workspace();
        for i in 0..10 {
            write(ws.path(), &format!("artifacts/f{:02}.md", i), "x");
        }
        let r = glob_files(ws.path(), "artifacts/*.md", Some(3)).unwrap();
        assert_eq!(r.paths.len(), 3);
        assert!(r.truncated);
        assert_eq!(r.paths[0], "artifacts/f00.md");
        assert_eq!(r.paths[2], "artifacts/f02.md");
    }

    #[test]
    fn glob_clamps_limit_above_max() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/a.md", "x");
        let r = glob_files(ws.path(), "**/*.md", Some(GLOB_LIMIT.max * 5)).unwrap();
        assert_eq!(r.paths, vec!["artifacts/a.md".to_string()]);
    }

    #[test]
    fn glob_rejects_path_traversal() {
        let ws = make_workspace();
        for bad in ["../../etc/passwd", "/etc/passwd", "\\windows\\system32"] {
            let err = glob_files(ws.path(), bad, Some(200)).unwrap_err();
            assert!(
                err.contains("rejected"),
                "expected traversal rejection for '{}', got: {}",
                bad,
                err
            );
        }
    }

    #[test]
    fn grep_rejects_path_traversal_in_pattern_glob() {
        let ws = make_workspace();
        let err =
            grep_files(ws.path(), "x", Some("../../*"), false, Some(100), Some(0)).unwrap_err();
        assert!(err.contains("rejected"), "got: {}", err);
    }

    #[test]
    fn glob_skips_symlinks_to_outside() {
        #[cfg(unix)]
        {
            let ws = make_workspace();
            let outside = tempfile::tempdir().unwrap();
            fs::write(outside.path().join("secret.md"), "leaked").unwrap();
            std::os::unix::fs::symlink(outside.path(), ws.path().join("data/artifacts/escape"))
                .unwrap();

            let r = glob_files(ws.path(), "**/*.md", Some(200)).unwrap();
            assert!(
                r.paths.is_empty(),
                "should not follow symlink out of data/, got {:?}",
                r.paths
            );
        }
    }

    #[test]
    fn glob_invalid_pattern_returns_error() {
        let ws = make_workspace();
        let err = glob_files(ws.path(), "artifacts/[unclosed", Some(200)).unwrap_err();
        assert!(err.contains("Invalid glob"));
    }

    #[test]
    fn glob_empty_pattern_returns_error() {
        let ws = make_workspace();
        let err = glob_files(ws.path(), "  ", Some(200)).unwrap_err();
        assert!(err.contains("required"));
    }

    #[test]
    fn glob_results_are_sorted() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/zebra.md", "x");
        write(ws.path(), "artifacts/apple.md", "y");
        write(ws.path(), "artifacts/middle.md", "z");
        let r = glob_files(ws.path(), "artifacts/*.md", Some(200)).unwrap();
        assert_eq!(
            r.paths,
            vec![
                "artifacts/apple.md".to_string(),
                "artifacts/middle.md".to_string(),
                "artifacts/zebra.md".to_string(),
            ]
        );
    }

    #[test]
    fn glob_expands_braces_to_the_union_of_the_arms() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/data-analysis/report.md", "x");
        write(ws.path(), "artifacts/data-analysis/sub/notes.md", "y");
        write(ws.path(), "artifacts/ticket-workflow/queue.md", "z");
        write(ws.path(), "artifacts/backoffice/ledger.md", "w");

        let braced = glob_files(
            ws.path(),
            "artifacts/{data-analysis,ticket-workflow}/**",
            Some(200),
        )
        .unwrap();
        let first = glob_files(ws.path(), "artifacts/data-analysis/**", Some(200)).unwrap();
        let second = glob_files(ws.path(), "artifacts/ticket-workflow/**", Some(200)).unwrap();

        assert_eq!(braced.paths, [first.paths, second.paths].concat());
        assert_eq!(braced.paths.len(), 3);
        assert!(!braced
            .paths
            .contains(&"artifacts/backoffice/ledger.md".to_string()));
    }

    #[test]
    fn glob_expands_nested_braces() {
        let ws = make_workspace();
        for dir in ["one", "two", "three", "four"] {
            write(ws.path(), &format!("artifacts/{}/x.md", dir), "x");
        }
        let r = glob_files(ws.path(), "artifacts/{one,{two,three}}/x.md", Some(200)).unwrap();
        assert_eq!(
            r.paths,
            vec![
                "artifacts/one/x.md".to_string(),
                "artifacts/three/x.md".to_string(),
                "artifacts/two/x.md".to_string(),
            ]
        );
    }

    #[test]
    fn glob_brace_empty_alternative_matches_the_bare_prefix() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/notes", "x");
        write(ws.path(), "artifacts/notes.md", "y");
        write(ws.path(), "artifacts/notes.txt", "z");
        let r = glob_files(ws.path(), "artifacts/notes{,.md}", Some(200)).unwrap();
        assert_eq!(
            r.paths,
            vec![
                "artifacts/notes".to_string(),
                "artifacts/notes.md".to_string()
            ]
        );
    }

    #[test]
    fn glob_brace_group_without_a_comma_stays_literal() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/{one}.md", "x");
        write(ws.path(), "artifacts/one.md", "y");
        let r = glob_files(ws.path(), "artifacts/{one}.md", Some(200)).unwrap();
        assert_eq!(r.paths, vec!["artifacts/{one}.md".to_string()]);
    }

    #[test]
    fn glob_unbalanced_brace_stays_literal() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/{unclosed.md", "x");
        write(ws.path(), "artifacts/close}.md", "y");
        write(ws.path(), "artifacts/unclosed.md", "z");

        let opened = glob_files(ws.path(), "artifacts/{unclosed.md", Some(200)).unwrap();
        assert_eq!(opened.paths, vec!["artifacts/{unclosed.md".to_string()]);

        let closed = glob_files(ws.path(), "artifacts/close}.md", Some(200)).unwrap();
        assert_eq!(closed.paths, vec!["artifacts/close}.md".to_string()]);
    }

    #[test]
    fn glob_character_class_hides_braces_and_commas() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/{a,b}.md", "x");
        write(ws.path(), "artifacts/a,b.md", "y");
        write(ws.path(), "artifacts/c.md", "z");

        let escaped = glob_files(ws.path(), "artifacts/[{]a,b[}].md", Some(200)).unwrap();
        assert_eq!(escaped.paths, vec!["artifacts/{a,b}.md".to_string()]);

        let inside = glob_files(ws.path(), "artifacts/{a[,]b,c}.md", Some(200)).unwrap();
        assert_eq!(
            inside.paths,
            vec!["artifacts/a,b.md".to_string(), "artifacts/c.md".to_string()]
        );
    }

    #[test]
    fn glob_rejects_expansion_past_the_alternative_cap() {
        let ws = make_workspace();
        let pattern = format!("artifacts/{}.md", "{a,b}".repeat(9));
        let err = glob_files(ws.path(), &pattern, Some(200)).unwrap_err();
        assert!(
            err.contains("alternatives"),
            "expected an alternative-cap error, got: {}",
            err
        );
    }

    #[test]
    fn glob_brace_alternative_cannot_escape_data() {
        let ws = make_workspace();
        let err = glob_files(ws.path(), "{/etc,artifacts}/**", Some(200)).unwrap_err();
        assert!(err.contains("rejected"), "got: {}", err);
    }

    #[test]
    fn grep_finds_simple_match() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/a.md", "hello world\nsecond line");
        write(ws.path(), "artifacts/b.md", "no match here");

        let r = grep_files(ws.path(), "world", None, false, Some(100), Some(0)).unwrap();
        assert_eq!(r.matches.len(), 1);
        assert_eq!(r.matches[0].path, "artifacts/a.md");
        assert_eq!(r.matches[0].line_number, 1);
        assert_eq!(r.matches[0].line, "hello world");
        assert!(r.matches[0].context_before.is_empty());
        assert!(r.matches[0].context_after.is_empty());
        assert!(!r.truncated);
    }

    #[test]
    fn grep_case_sensitive_by_default() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/a.md", "HELLO\nhello");
        let r = grep_files(ws.path(), "hello", None, false, Some(100), Some(0)).unwrap();
        assert_eq!(r.matches.len(), 1);
        assert_eq!(r.matches[0].line, "hello");
    }

    #[test]
    fn grep_case_insensitive_flag_works() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/a.md", "HELLO\nhello\nWORLD");
        let r = grep_files(ws.path(), "hello", None, true, Some(100), Some(0)).unwrap();
        assert_eq!(r.matches.len(), 2);
    }

    #[test]
    fn grep_supports_regex_syntax() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/a.md", "TODO: x\nDONE: y\nTODO: z");
        let r = grep_files(ws.path(), r"^TODO:", None, false, Some(100), Some(0)).unwrap();
        assert_eq!(r.matches.len(), 2);
        assert_eq!(r.matches[0].line_number, 1);
        assert_eq!(r.matches[1].line_number, 3);
    }

    #[test]
    fn grep_path_glob_filters_files() {
        let ws = make_workspace();
        write(ws.path(), "apps/foo/index.html", "<h1>Hello</h1>");
        write(ws.path(), "apps/bar/page.md", "Hello there");
        write(ws.path(), "artifacts/notes.md", "Hello world");

        let r = grep_files(
            ws.path(),
            "Hello",
            Some("apps/**/*.html"),
            false,
            Some(100),
            Some(0),
        )
        .unwrap();
        assert_eq!(r.matches.len(), 1);
        assert_eq!(r.matches[0].path, "apps/foo/index.html");
    }

    #[test]
    fn grep_path_glob_expands_braces() {
        let ws = make_workspace();
        write(ws.path(), "apps/one/x.md", "Hello");
        write(ws.path(), "knowhow/two/y.md", "Hello");
        write(ws.path(), "artifacts/three/z.md", "Hello");

        let r = grep_files(
            ws.path(),
            "Hello",
            Some("{apps,knowhow}/**/*.md"),
            false,
            Some(100),
            Some(0),
        )
        .unwrap();
        let paths: Vec<&str> = r.matches.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(paths, vec!["apps/one/x.md", "knowhow/two/y.md"]);
    }

    #[test]
    fn grep_skips_files_over_max_bytes() {
        let ws = make_workspace();
        let big = "X".repeat((GREP_MAX_FILE_BYTES + 1) as usize);
        write(ws.path(), "artifacts/huge.log", &big);
        write(ws.path(), "artifacts/small.md", "X");
        let r = grep_files(ws.path(), "X", None, false, Some(100), Some(0)).unwrap();
        assert_eq!(r.matches.len(), 1);
        assert_eq!(r.matches[0].path, "artifacts/small.md");
    }

    #[test]
    fn grep_skips_binary_files() {
        let ws = make_workspace();
        let mut binary: Vec<u8> = b"hello before".to_vec();
        binary.push(0);
        binary.extend_from_slice(b"hello after");
        let bin_path = ws.path().join("data/artifacts/blob.bin");
        std::fs::write(&bin_path, &binary).unwrap();
        write(ws.path(), "artifacts/text.md", "hello text");

        let r = grep_files(ws.path(), "hello", None, false, Some(100), Some(0)).unwrap();
        assert_eq!(r.matches.len(), 1);
        assert_eq!(r.matches[0].path, "artifacts/text.md");
    }

    #[test]
    fn grep_truncates_at_max_matches() {
        let ws = make_workspace();
        let mut content = String::new();
        for _ in 0..10 {
            content.push_str("hit\n");
        }
        write(ws.path(), "artifacts/a.md", &content);
        let r = grep_files(ws.path(), "hit", None, false, Some(3), Some(0)).unwrap();
        assert_eq!(r.matches.len(), 3);
        assert!(r.truncated);
    }

    #[test]
    fn grep_clamps_max_matches_above_limit() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/a.md", "x");
        let r = grep_files(
            ws.path(),
            "x",
            None,
            false,
            Some(GREP_MAX_MATCHES.max * 10),
            Some(0),
        )
        .unwrap();
        assert_eq!(r.matches.len(), 1);
    }

    #[test]
    fn grep_context_lines_before_and_after() {
        let ws = make_workspace();
        write(
            ws.path(),
            "artifacts/a.md",
            "line1\nline2\nline3 MATCH\nline4\nline5",
        );
        let r = grep_files(ws.path(), "MATCH", None, false, Some(100), Some(2)).unwrap();
        assert_eq!(r.matches.len(), 1);
        let m = &r.matches[0];
        assert_eq!(m.line_number, 3);
        assert_eq!(m.line, "line3 MATCH");
        assert_eq!(
            m.context_before,
            vec!["line1".to_string(), "line2".to_string()]
        );
        assert_eq!(
            m.context_after,
            vec!["line4".to_string(), "line5".to_string()]
        );
    }

    #[test]
    fn grep_context_clamps_at_file_boundaries() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/a.md", "MATCH\nafter");
        let r = grep_files(ws.path(), "MATCH", None, false, Some(100), Some(5)).unwrap();
        let m = &r.matches[0];
        assert!(m.context_before.is_empty(), "no lines before line 1");
        assert_eq!(m.context_after, vec!["after".to_string()]);
    }

    #[test]
    fn grep_context_lines_clamped_at_max() {
        let ws = make_workspace();
        let mut content = String::new();
        for i in 0..20 {
            content.push_str(&format!("filler{}\n", i));
        }
        content.push_str("MATCH\n");
        for i in 0..20 {
            content.push_str(&format!("after{}\n", i));
        }
        write(ws.path(), "artifacts/a.md", &content);
        let r = grep_files(ws.path(), "MATCH", None, false, Some(100), Some(50)).unwrap();
        let m = &r.matches[0];
        assert_eq!(m.context_before.len(), GREP_CONTEXT_LINES.max);
        assert_eq!(m.context_after.len(), GREP_CONTEXT_LINES.max);
    }

    #[test]
    fn grep_skips_postgres_and_lucidos_dirs() {
        let ws = make_workspace();
        let r = grep_files(ws.path(), "secret", None, false, Some(100), Some(0)).unwrap();
        assert!(
            r.matches.is_empty(),
            "must not search postgres/ or .lucidos/"
        );
    }

    #[test]
    fn grep_invalid_regex_returns_error() {
        let ws = make_workspace();
        let err = grep_files(ws.path(), "[unclosed", None, false, Some(100), Some(0)).unwrap_err();
        assert!(err.contains("Invalid regex"));
    }

    #[test]
    fn grep_empty_pattern_returns_error() {
        let ws = make_workspace();
        let err = grep_files(ws.path(), "  ", None, false, Some(100), Some(0)).unwrap_err();
        assert!(err.contains("required"));
    }

    #[test]
    fn grep_invalid_path_glob_returns_error() {
        let ws = make_workspace();
        let err = grep_files(
            ws.path(),
            "x",
            Some("apps/[unclosed"),
            false,
            Some(100),
            Some(0),
        )
        .unwrap_err();
        assert!(err.contains("Invalid path_glob"));
    }

    #[test]
    fn grep_empty_path_glob_treated_as_none() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/a.md", "hello");
        let r = grep_files(ws.path(), "hello", Some(""), false, Some(100), Some(0)).unwrap();
        assert_eq!(r.matches.len(), 1);
    }

    #[test]
    fn grep_truncates_long_match_line() {
        let ws = make_workspace();
        let prefix = "x".repeat(GREP_MAX_LINE_CHARS + 500);
        let line = format!("{}MATCH{}", prefix, "y".repeat(500));
        write(ws.path(), "artifacts/a.md", &line);
        let r = grep_files(ws.path(), "MATCH", None, false, Some(100), Some(0)).unwrap();
        assert_eq!(r.matches.len(), 1);
        let returned = &r.matches[0].line;
        assert!(
            returned.chars().count() <= GREP_MAX_LINE_CHARS + 1,
            "expected <= {} chars, got {}",
            GREP_MAX_LINE_CHARS + 1,
            returned.chars().count()
        );
        assert!(
            returned.ends_with('…'),
            "expected ellipsis marker, got: {}",
            returned
        );
    }

    #[test]
    fn grep_truncates_long_context_lines() {
        let ws = make_workspace();
        let big = "z".repeat(GREP_MAX_LINE_CHARS + 200);
        let content = format!("{}\nMATCH\n{}", big, big);
        write(ws.path(), "artifacts/a.md", &content);
        let r = grep_files(ws.path(), "MATCH", None, false, Some(100), Some(1)).unwrap();
        assert_eq!(r.matches.len(), 1);
        let m = &r.matches[0];
        assert_eq!(m.context_before.len(), 1);
        assert_eq!(m.context_after.len(), 1);
        for ctx in [&m.context_before[0], &m.context_after[0]] {
            assert!(
                ctx.chars().count() <= GREP_MAX_LINE_CHARS + 1,
                "context line too long: {} chars",
                ctx.chars().count()
            );
            assert!(ctx.ends_with('…'), "context missing ellipsis: {}", ctx);
        }
    }

    #[test]
    fn grep_short_lines_not_truncated() {
        let ws = make_workspace();
        write(
            ws.path(),
            "artifacts/a.md",
            "short MATCH line\nbefore\nMATCH again",
        );
        let r = grep_files(ws.path(), "MATCH", None, false, Some(100), Some(1)).unwrap();
        for m in &r.matches {
            assert!(
                !m.line.ends_with('…'),
                "short line should not be truncated: {}",
                m.line
            );
            for c in m.context_before.iter().chain(m.context_after.iter()) {
                assert!(
                    !c.ends_with('…'),
                    "short context should not be truncated: {}",
                    c
                );
            }
        }
    }

    #[test]
    fn grep_stops_at_total_bytes_cap() {
        let ws = make_workspace();
        let mut content = String::new();
        for _ in 0..1000 {
            content.push_str("MATCH ");
            content.push_str(&"q".repeat(250));
            content.push('\n');
        }
        write(ws.path(), "artifacts/a.md", &content);
        let r = grep_files(ws.path(), "MATCH", None, false, Some(500), Some(0)).unwrap();
        assert!(r.truncated, "expected total-bytes cap to trip");
        let total_bytes: usize = r
            .matches
            .iter()
            .map(|m| {
                m.line.len()
                    + m.context_before.iter().map(|s| s.len()).sum::<usize>()
                    + m.context_after.iter().map(|s| s.len()).sum::<usize>()
            })
            .sum();
        assert!(
            total_bytes <= GREP_MAX_TOTAL_BYTES * 2,
            "total bytes {} should be near the cap of {}",
            total_bytes,
            GREP_MAX_TOTAL_BYTES
        );
        assert!(
            r.matches.len() < 500,
            "should have stopped well before max_matches=500, got {}",
            r.matches.len()
        );
    }

    #[test]
    fn grep_total_bytes_cap_always_returns_first_match() {
        let ws = make_workspace();
        let line = format!("{} MATCH", "p".repeat(GREP_MAX_LINE_CHARS - 10));
        write(ws.path(), "artifacts/a.md", &line);
        let r = grep_files(ws.path(), "MATCH", None, false, Some(100), Some(0)).unwrap();
        assert_eq!(r.matches.len(), 1, "first match must always be returned");
    }

    #[test]
    fn grep_truncation_handles_multibyte_chars() {
        let ws = make_workspace();
        let prefix = "ñ".repeat(GREP_MAX_LINE_CHARS + 100);
        let line = format!("{}MATCH", prefix);
        write(ws.path(), "artifacts/a.md", &line);
        let r = grep_files(ws.path(), "MATCH", None, false, Some(100), Some(0)).unwrap();
        assert_eq!(r.matches.len(), 1);
        let returned = &r.matches[0].line;
        assert!(returned.ends_with('…'));
        assert!(
            returned.chars().count() <= GREP_MAX_LINE_CHARS + 1,
            "char-aware truncation should respect codepoint boundaries"
        );
    }

    #[test]
    fn glob_none_limit_resolves_to_default() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/a.md", "x");
        write(ws.path(), "artifacts/b.md", "y");
        let none = glob_files(ws.path(), "artifacts/*.md", None).unwrap();
        let default = glob_files(ws.path(), "artifacts/*.md", Some(GLOB_LIMIT.default)).unwrap();
        assert_eq!(none.paths, default.paths);
        assert_eq!(none.paths.len(), 2);
        assert!(!none.truncated);
    }

    #[test]
    fn grep_none_args_resolve_to_defaults() {
        let ws = make_workspace();
        write(ws.path(), "artifacts/a.md", "before\nMATCH\nafter");
        let none = grep_files(ws.path(), "MATCH", None, false, None, None).unwrap();
        let default = grep_files(
            ws.path(),
            "MATCH",
            None,
            false,
            Some(GREP_MAX_MATCHES.default),
            Some(GREP_CONTEXT_LINES.default),
        )
        .unwrap();
        assert_eq!(none.matches.len(), 1);
        assert_eq!(none.matches.len(), default.matches.len());
        assert!(none.matches[0].context_before.is_empty());
        assert!(none.matches[0].context_after.is_empty());
    }
}
