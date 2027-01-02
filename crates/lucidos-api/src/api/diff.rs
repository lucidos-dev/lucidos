use serde::Serialize;

#[derive(Serialize)]
pub struct RepoDiff {
    pub files: Vec<DiffFile>,
}

#[derive(Serialize)]
pub struct DiffFile {
    pub path: String,
    pub status: String,
    pub hunks: Vec<DiffHunk>,
}

#[derive(Serialize)]
pub struct DiffHunk {
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub lines: Vec<DiffLine>,
}

#[derive(Serialize)]
pub struct DiffLine {
    #[serde(rename = "type")]
    pub line_type: String,
    pub content: String,
}

fn unquote_git_path(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return path.to_string();
    }
    let inner = &bytes[1..bytes.len() - 1];
    let mut out: Vec<u8> = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        let b = inner[i];
        if b == b'\\' && i + 1 < inner.len() {
            let next = inner[i + 1];
            if (b'0'..=b'7').contains(&next) && i + 3 < inner.len() {
                let d2 = inner[i + 2];
                let d3 = inner[i + 3];
                if (b'0'..=b'7').contains(&d2) && (b'0'..=b'7').contains(&d3) {
                    let val = ((next - b'0') << 6) | ((d2 - b'0') << 3) | (d3 - b'0');
                    out.push(val);
                    i += 4;
                    continue;
                }
            }
            let standard = match next {
                b'\\' => Some(b'\\'),
                b'"' => Some(b'"'),
                b'a' => Some(0x07),
                b'b' => Some(0x08),
                b't' => Some(b'\t'),
                b'n' => Some(b'\n'),
                b'v' => Some(0x0B),
                b'f' => Some(0x0C),
                b'r' => Some(b'\r'),
                _ => None,
            };
            if let Some(v) = standard {
                out.push(v);
                i += 2;
                continue;
            }
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Reads the path both halves of a `diff --git` line name. Empty for a rename,
/// whose halves differ: git's `rename to` line carries that path.
fn parse_diff_git_path(line: &str) -> String {
    let Some(rest) = line.strip_prefix("diff --git ") else {
        return String::new();
    };
    let mid = rest.len() / 2;
    let (Some(old), Some(new)) = (rest.get(..mid), rest.get(mid + 1..)) else {
        return String::new();
    };
    let (old, new) = (unquote_git_path(old), unquote_git_path(new));
    match (old.strip_prefix("a/"), new.strip_prefix("b/")) {
        (Some(old), Some(new)) if old == new => new.to_string(),
        _ => String::new(),
    }
}

fn parse_diff_plus_path(line: &str) -> Option<String> {
    let rest = line.strip_prefix("+++ ")?;
    // Git ends a name that holds a space with one tab.
    let name = unquote_git_path(rest.strip_suffix('\t').unwrap_or(rest));
    name.strip_prefix("b/").map(str::to_string)
}

fn read_file_header(file: &mut DiffFile, line: &str) {
    if line.starts_with("new file mode ") {
        file.status = "added".into();
    } else if line.starts_with("deleted file mode ") {
        file.status = "deleted".into();
    } else if let Some(path) = line.strip_prefix("rename to ") {
        file.path = unquote_git_path(path);
    } else if let Some(path) = parse_diff_plus_path(line) {
        file.path = path;
    }
}

pub fn parse_diff_output(output: &str) -> Vec<DiffFile> {
    let mut files: Vec<DiffFile> = Vec::new();
    let mut old_left = 0;
    let mut new_left = 0;

    for line in output.lines() {
        if old_left > 0 || new_left > 0 {
            let (line_type, uses_old, uses_new) = match line.as_bytes().first() {
                Some(b'+') => ("addition", 0, 1),
                Some(b'-') => ("deletion", 1, 0),
                Some(b' ') => ("context", 1, 1),
                _ => continue,
            };
            old_left = u32::saturating_sub(old_left, uses_old);
            new_left = u32::saturating_sub(new_left, uses_new);
            if let Some(hunk) = files.last_mut().and_then(|f| f.hunks.last_mut()) {
                hunk.lines.push(DiffLine {
                    line_type: line_type.into(),
                    content: line[1..].to_string(),
                });
            }
        } else if line.starts_with("diff --git ") {
            files.push(DiffFile {
                path: parse_diff_git_path(line),
                status: "modified".into(),
                hunks: Vec::new(),
            });
        } else if let Some(file) = files.last_mut() {
            if line.starts_with("@@ ") {
                if let Some(hunk) = parse_hunk_header(line) {
                    old_left = hunk.old_count;
                    new_left = hunk.new_count;
                    file.hunks.push(hunk);
                }
            } else if file.hunks.is_empty() {
                read_file_header(file, line);
            }
        }
    }

    files.retain(|f| !crate::engine::worktree_artifacts::is_engine_injected_path(&f.path));
    files
}

fn parse_hunk_header(line: &str) -> Option<DiffHunk> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 3 {
        return None;
    }

    let old = parts[1].trim_start_matches('-');
    let new = parts[2].trim_start_matches('+');

    let (old_start, old_count) = parse_range(old);
    let (new_start, new_count) = parse_range(new);

    Some(DiffHunk {
        old_start,
        old_count,
        new_start,
        new_count,
        lines: Vec::new(),
    })
}

fn parse_range(s: &str) -> (u32, u32) {
    if let Some((start, count)) = s.split_once(',') {
        (start.parse().unwrap_or(0), count.parse().unwrap_or(0))
    } else {
        (s.parse().unwrap_or(0), 1)
    }
}

#[cfg(test)]
#[path = "diff_tests.rs"]
mod tests;
