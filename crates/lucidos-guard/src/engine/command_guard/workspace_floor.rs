use super::Catastrophe;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

mod live_segments;
mod operations;

use live_segments::{Input, LiveSegment};
pub(super) use operations::names_command;

pub(super) fn formats_or_overwrites_disk(command: &str, is_python: bool) -> bool {
    operations::disk(command, is_python)
}

pub(super) enum ScopeInput {
    Shell(String),
    Python(String),
}

pub(super) struct ScopeSegment {
    pub(super) text: String,
    pub(super) piped: bool,
    pub(super) backgrounded: bool,
    pub(super) chained: bool,
    pub(super) inputs: Vec<ScopeInput>,
}

pub(super) fn live_segments_for_scope(
    command: &str,
    amp_gt_is_redirect: bool,
) -> Option<Vec<ScopeSegment>> {
    live_segments::live_segments_mode(command, amp_gt_is_redirect).map(|segs| {
        segs.into_iter()
            .map(|seg| {
                let inputs = seg
                    .inputs
                    .into_iter()
                    .filter_map(|input| match input {
                        Input::Shell(body) | Input::Uncertain(body) => {
                            Some(ScopeInput::Shell(body))
                        }
                        Input::Python(body) => Some(ScopeInput::Python(body)),
                        Input::Data { .. } => None,
                    })
                    .collect();
                ScopeSegment {
                    text: seg.text,
                    piped: seg.piped,
                    backgrounded: seg.backgrounded,
                    chained: seg.and_chained || seg.or_chained,
                    inputs,
                }
            })
            .collect()
    })
}

const REASON: &str = "a command that deletes a Lucidos workspace (only the gateway may do that, \
                      after the user confirms it on a paired device)";

pub(super) fn reason(command: &str, cwd: Option<&Path>) -> Option<Catastrophe> {
    proven_first(operations::destructive(command), || {
        filesystem_reason(command, cwd)
    })
}

pub(super) fn python_reason(code: &str, cwd: Option<&Path>) -> Option<Catastrophe> {
    proven_first(operations::destructive_python(code), || {
        verdict(cwd, |scan, scope| scan.python(code, scope, true, 0))
    })
}

fn proven_first(
    found: Option<Catastrophe>,
    next: impl FnOnce() -> Option<Catastrophe>,
) -> Option<Catastrophe> {
    match found {
        Some(Catastrophe::Proven(_)) => found,
        _ => next().or(found),
    }
}

/// What made the floor answer `Unproven` for `command`, in words for the
/// owner and the floor judge. It names the matched text, never a verdict.
pub(super) fn concern(command: &str, cwd: Option<&Path>, is_python: bool) -> String {
    if let Some(found) = operations::conservative_concern(command) {
        return found;
    }
    let default_cwd = std::env::current_dir().ok();
    let cwd = cwd.or(default_cwd.as_deref());
    let home = super::home_dir();
    let scan = TargetScan::read(cwd, home.as_deref(), |scan, scope| {
        if is_python {
            scan.python(command, scope, true, 0);
        } else {
            scan.shell(command, scope, true, 0);
        }
    });
    let roots = registered_roots();
    if let Some(target) = scan
        .targets
        .iter()
        .find(|target| hits_workspace(&target.path, cwd, &roots))
    {
        format!(
            "it may remove `{}`, which holds a Lucidos workspace",
            target.path.display()
        )
    } else if scan.limit_reached {
        "it nests deeper than the scan reads".to_string()
    } else {
        super::UNRESOLVED_CONCERN.to_string()
    }
}

fn filesystem_reason(command: &str, cwd: Option<&Path>) -> Option<Catastrophe> {
    verdict(cwd, |scan, scope| scan.shell(command, scope, true, 0))
}

fn verdict(
    cwd: Option<&Path>,
    read: impl FnOnce(&mut TargetScan<'_>, &mut Scope),
) -> Option<Catastrophe> {
    let default_cwd = std::env::current_dir().ok();
    let cwd = cwd.or(default_cwd.as_deref());
    let home = super::home_dir();
    let scan = TargetScan::read(cwd, home.as_deref(), read);
    judge(&scan, cwd, registered_roots)
}

fn judge(
    scan: &TargetScan<'_>,
    cwd: Option<&Path>,
    roots: impl FnOnce() -> Vec<PathBuf>,
) -> Option<Catastrophe> {
    if scan.targets.is_empty() {
        return scan.limit_reached.then_some(Catastrophe::Unproven(REASON));
    }
    let roots = roots();
    let hit = |live: bool| {
        scan.targets
            .iter()
            .filter(|target| target.live == live)
            .any(|target| hits_workspace(&target.path, cwd, &roots))
    };
    if hit(true) {
        Some(Catastrophe::Proven(REASON))
    } else if scan.limit_reached || hit(false) {
        Some(Catastrophe::Unproven(REASON))
    } else {
        None
    }
}

fn sql_drop_database(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut offset = 0;
    while let Some(pos) = lower[offset..].find("drop") {
        let start = offset + pos;
        let end = start + 4;
        offset = end;
        if (start > 0 && is_ident(bytes[start - 1])) || (end < bytes.len() && is_ident(bytes[end]))
        {
            continue;
        }
        let mut i = end;
        let mut saw_sep = false;
        while i < bytes.len() {
            if bytes[i].is_ascii_whitespace() || bytes[i] == 0x0b {
                saw_sep = true;
                i += 1;
            } else if lower[i..].starts_with("--") {
                saw_sep = true;
                i += lower[i..]
                    .find(['\n', '\r'])
                    .map_or(lower.len() - i, |n| n + 1);
            } else if lower[i..].starts_with("/*") {
                saw_sep = true;
                let mut nesting = 1usize;
                i += 2;
                while nesting > 0 && i < bytes.len() {
                    if lower[i..].starts_with("/*") {
                        nesting += 1;
                        i += 2;
                    } else if lower[i..].starts_with("*/") {
                        nesting -= 1;
                        i += 2;
                    } else {
                        i += lower[i..].chars().next().unwrap().len_utf8();
                    }
                }
            } else {
                break;
            }
        }
        if saw_sep
            && lower[i..].starts_with("database")
            && bytes.get(i + 8).is_none_or(|b| !is_ident(*b))
        {
            return true;
        }
    }
    false
}

fn registered_roots() -> Vec<PathBuf> {
    crate::paths::registered_workspace_dirs(&crate::paths::gateway_data_dirs())
        .iter()
        .map(|dir| normalize(dir))
        .collect()
}

fn normalize(path: &Path) -> PathBuf {
    if let Ok(path) = std::fs::canonicalize(path) {
        return path;
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c.as_os_str()),
        }
    }
    out
}

fn own_worktree(path: &Path, cwd: Option<&Path>) -> bool {
    cwd.is_some_and(|cwd| {
        let cwd = normalize(cwd);
        if !path.starts_with(&cwd) {
            return false;
        }
        let Ok(git) = std::fs::read_to_string(cwd.join(".git")) else {
            return false;
        };
        let Some(gitdir) = git.trim().strip_prefix("gitdir: ") else {
            return false;
        };
        cwd.join(gitdir).join("commondir").is_file()
    })
}

fn expand_path(word: &str, cwd: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    let path = if matches!(word, "~" | "$HOME" | "${HOME}") {
        home?.to_path_buf()
    } else if let Some(tail) = word
        .strip_prefix("~/")
        .or_else(|| word.strip_prefix("$HOME/"))
        .or_else(|| word.strip_prefix("${HOME}/"))
    {
        home?.join(tail)
    } else {
        PathBuf::from(word)
    };
    Some(if path.is_absolute() {
        path
    } else {
        cwd?.join(path)
    })
}

fn destructive_operands(command: &str) -> Vec<String> {
    let words: Vec<_> = super::shell_argv(command)
        .into_iter()
        .map(|w| w.text)
        .collect();
    let refs: Vec<_> = words.iter().map(String::as_str).collect();
    let candidates = super::head_candidates(&refs, super::LookupPolicy::KeepLookups);
    let Some((head, args)) = candidates
        .iter()
        .find(|(head, _)| matches!(head.as_str(), "rm" | "mv" | "trash" | "rsync" | "find"))
    else {
        return Vec::new();
    };
    let operands = || {
        args.iter()
            .filter(|s| !s.starts_with('-'))
            .map(|s| s.trim_end_matches([')', ';']).to_string())
            .collect::<Vec<_>>()
    };
    match head.as_str() {
        "rm" | "trash" => operands(),
        "mv" => {
            let mut paths = operands();
            if let Some(i) = args.iter().position(|s| {
                *s == "--target-directory"
                    || (!s.starts_with("--") && s.starts_with('-') && s.ends_with('t'))
            }) {
                if let Some(dest) = args.get(i + 1) {
                    paths.retain(|p| p != *dest);
                }
            } else if !args.iter().any(|s| {
                s.starts_with("--target-directory=")
                    || (!s.starts_with("--") && s.starts_with('-') && s.contains('t'))
            }) {
                paths.pop();
            }
            paths
        }
        "rsync" if args.iter().any(|s| s.starts_with("--delete")) => {
            let mut paths = Vec::new();
            let mut skip = false;
            for arg in *args {
                if skip {
                    skip = false;
                    continue;
                }
                if matches!(
                    *arg,
                    "--exclude"
                        | "--include"
                        | "--filter"
                        | "-f"
                        | "-e"
                        | "--rsh"
                        | "--exclude-from"
                        | "--include-from"
                        | "--files-from"
                        | "--log-file"
                        | "--out-format"
                        | "--backup-dir"
                        | "--suffix"
                        | "--chmod"
                        | "--chown"
                        | "--compare-dest"
                        | "--copy-dest"
                        | "--link-dest"
                ) {
                    skip = true;
                } else if !arg.starts_with('-') {
                    paths.push(arg.trim_end_matches(')').to_string());
                }
            }
            paths.last().cloned().into_iter().collect()
        }
        "find" => {
            let deletes = args.contains(&"-delete")
                || args.windows(2).enumerate().any(|(i, w)| {
                    matches!(w[0], "-exec" | "-execdir")
                        && (matches!(
                            Path::new(w[1]).file_name().and_then(|s| s.to_str()),
                            Some("rm" | "trash" | "mv")
                        ) || destructive_text(&args[i + 1..].join(" ")))
                });
            if !deletes {
                return Vec::new();
            }
            let roots: Vec<_> = args
                .iter()
                .skip_while(|s| matches!(**s, "-L" | "-H" | "-P"))
                .take_while(|s| !s.starts_with('-') && !matches!(**s, "!" | "(" | ")"))
                .map(|s| s.to_string())
                .collect();
            let roots = if roots.is_empty() {
                vec![".".into()]
            } else {
                roots
            };
            let action = args
                .iter()
                .position(|s| matches!(*s, "-delete" | "-exec" | "-execdir"))
                .unwrap_or(usize::MAX);
            let selector = args
                .iter()
                .position(|s| matches!(*s, "-name" | "-iname"))
                .unwrap_or(usize::MAX);
            let simple_selector = selector < action
                && !args
                    .iter()
                    .any(|s| matches!(*s, "!" | "-not" | "-o" | "-or"))
                && args
                    .iter()
                    .filter(|s| matches!(**s, "-name" | "-iname"))
                    .count()
                    == 1;
            if let Some(i) = args
                .iter()
                .position(|s| simple_selector && (*s == "-name" || *s == "-iname"))
            {
                if let Some(name) = args.get(i + 1) {
                    let mut paths: Vec<_> = roots
                        .iter()
                        .map(|root| format!("{root}/**/{name}"))
                        .collect();
                    if let Ok(pattern) = glob::Pattern::new(name) {
                        paths.extend(
                            roots
                                .iter()
                                .filter(|root| {
                                    Path::new(root).file_name().is_some_and(|base| {
                                        pattern.matches_with(
                                            &base.to_string_lossy(),
                                            glob::MatchOptions {
                                                case_sensitive: false,
                                                ..Default::default()
                                            },
                                        )
                                    })
                                })
                                .cloned(),
                        );
                    }
                    return paths;
                }
            }
            roots
        }
        _ => Vec::new(),
    }
}

fn xargs_deletes(args: &[&str]) -> bool {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if *arg == "--" {
            i += 1;
            break;
        }
        if !arg.starts_with('-') {
            break;
        }
        let takes_value = matches!(
            *arg,
            "-I" | "-n"
                | "-P"
                | "-L"
                | "-s"
                | "-E"
                | "-d"
                | "-J"
                | "-R"
                | "-S"
                | "-a"
                | "--arg-file"
                | "--max-args"
                | "--max-procs"
                | "--max-chars"
                | "--delimiter"
        );
        i += if takes_value { 2 } else { 1 };
    }
    args.get(i..)
        .is_some_and(|consumer| !consumer.is_empty() && destructive_text(&consumer.join(" ")))
}

fn destructive_text(command: &str) -> bool {
    super::shell_segment_modes(command).into_iter().any(|mode| {
        super::command_segments_mode(command, mode).any(|segment| {
            let inner = super::unwrap_shell_command_mode(&segment, mode.bang_is_clobber);
            let words = super::shell_argv(&inner);
            let refs: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
            super::head_candidates(&refs, super::LookupPolicy::KeepLookups)
                .iter()
                .any(|(head, args)| {
                    matches!(head.as_str(), "rm" | "mv" | "trash")
                        || (matches!(head.as_str(), "xargs" | "gxargs") && xargs_deletes(args))
                        || ((head.starts_with("python") || head == "perl")
                            && args.iter().any(|s| s.contains("rmtree(")))
                        || (matches!(head.as_str(), "sh" | "bash" | "zsh")
                            && args
                                .iter()
                                .any(|s| s.contains("rm ") || s.contains("rmtree(")))
                })
        })
    })
}

fn python_call_targets(code: &str) -> Vec<(String, bool)> {
    let identifiers = operations::python_identifiers(code);
    let placed = identifiers.is_some();
    let targets = python_call_targets_where(code, |at| {
        identifiers
            .as_ref()
            .is_none_or(|words| words.binary_search_by_key(&at, |word| word.start).is_ok())
    });
    targets
        .into_iter()
        .map(|(target, direct)| (target, direct && placed))
        .collect()
}

fn python_call_targets_where(code: &str, is_code: impl Fn(usize) -> bool) -> Vec<(String, bool)> {
    static CALL: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"\brmtree\s*\(\s*(?:(?:os\.path\.expanduser|Path|pathlib\.Path)\s*\(\s*)?(?:[rRuU]?'([^']*)'|[rRuU]?"([^"]*)"|([A-Za-z_]\w*))"#).unwrap()
    });
    static BIND: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?:^|[;\n])\s*([A-Za-z_]\w*)\s*=\s*(?:(?:os\.path\.expanduser|Path|pathlib\.Path)\s*\(\s*)?(?:[rRuU]?'([^']*)'|[rRuU]?"([^"]*)")"#).unwrap()
    });
    let mut bindings = std::collections::HashMap::<_, Vec<_>>::new();
    for c in BIND.captures_iter(code) {
        let name = c.get(1).unwrap();
        if is_code(name.start()) {
            let value = c.get(2).or_else(|| c.get(3)).unwrap().as_str();
            bindings
                .entry(name.as_str())
                .or_default()
                .push((name.start(), value));
        }
    }
    static JOIN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\brmtree\s*\(\s*os\.path\.join\s*\(([^()]*)\)").unwrap()
    });
    let joined = JOIN.captures_iter(code).filter_map(|c| {
        if !is_code(c.get(0)?.start()) {
            return None;
        }
        let mut path = PathBuf::new();
        for part in c[1].split(',') {
            let part = part.trim();
            let literal = part.strip_prefix('r').unwrap_or(part);
            let value = literal
                .strip_prefix(char::from(39))
                .and_then(|s| s.strip_suffix(char::from(39)))
                .or_else(|| literal.strip_prefix('"').and_then(|s| s.strip_suffix('"')))?;
            path.push(value);
        }
        Some((path.to_string_lossy().into_owned(), true))
    });
    let mut targets: Vec<_> = joined.collect();
    let mut first_calls = std::collections::HashMap::new();
    for c in CALL.captures_iter(code) {
        let call = c.get(0).unwrap().start();
        if !is_code(call) {
            continue;
        }
        if let Some(literal) = c.get(1).or_else(|| c.get(2)) {
            targets.push((literal.as_str().to_string(), true));
        } else if let Some((&name, values)) = c
            .get(3)
            .and_then(|name| bindings.get_key_value(name.as_str()))
        {
            let earlier = values.partition_point(|(at, _)| *at < call);
            if let Some((_, value)) = values[..earlier].last() {
                targets.push((value.to_string(), true));
            }
            first_calls.entry(name).or_insert(call);
        }
    }
    for (name, call) in first_calls {
        let values = &bindings[name];
        let earlier = values.partition_point(|(at, _)| *at < call);
        targets.extend(
            values[earlier..]
                .iter()
                .map(|(_, value)| (value.to_string(), false)),
        );
    }
    targets
}

fn python_command_code(words: &[super::ShellWord]) -> Vec<String> {
    let refs: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
    let runs_python = super::head_candidates(&refs, super::LookupPolicy::KeepLookups)
        .iter()
        .any(|(head, _)| head == "python" || head.starts_with("python3"))
        || (words.first().is_some_and(|w| w.text == "uv")
            && words.iter().any(|w| w.text.starts_with("python")));
    if !runs_python {
        return Vec::new();
    }
    words
        .windows(2)
        .filter(|w| w[0].text == "-c")
        .map(|w| w[1].text.clone())
        .collect()
}

fn looks_like_python(command: &str) -> bool {
    let first = command
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap_or("");
    first.starts_with("import ")
        || first.starts_with("from ")
        || first.starts_with("shutil.rmtree(")
        || first.contains("='")
        || first.contains("= '")
        || first.contains("= \"")
        || first.contains("=\"")
        || first.starts_with('"')
        || first.starts_with('\'')
}

/// INVARIANT: Expand directory globs with the same fail-closed budget as discovery.
/// Descendant symlinks are never traversed.
fn glob_directories(
    base: &Path,
    parts: &[String],
    out: &mut Vec<PathBuf>,
    budget: &mut usize,
) -> Result<(), ()> {
    if parts.is_empty() {
        out.push(base.to_path_buf());
        return Ok(());
    }
    if *budget == 0 {
        return Err(());
    }
    *budget -= 1;
    let part = &parts[0];
    if !part.contains(['*', '?', '[']) {
        return glob_directories(&base.join(part), &parts[1..], out, budget);
    }
    if part == "**" {
        glob_directories(base, &parts[1..], out, budget)?;
    }
    if !base.is_dir() {
        return Ok(());
    }
    let pattern = glob::Pattern::new(part).map_err(|_| ())?;
    for entry in std::fs::read_dir(base).map_err(|_| ())? {
        let entry = entry.map_err(|_| ())?;
        if !entry.file_type().map_err(|_| ())?.is_dir() {
            continue;
        }
        if part == "**" {
            glob_directories(&entry.path(), parts, out, budget)?;
        } else if pattern.matches_with(
            &entry.file_name().to_string_lossy(),
            glob::MatchOptions {
                case_sensitive: false,
                ..Default::default()
            },
        ) {
            glob_directories(&entry.path(), &parts[1..], out, budget)?;
        }
    }
    Ok(())
}

struct Target {
    path: PathBuf,
    live: bool,
}

#[derive(Clone, Default)]
struct Scope {
    cwds: Vec<Option<PathBuf>>,
    variables: std::collections::HashMap<String, String>,
    stdout_may_execute: bool,
}

#[derive(Clone, Copy)]
struct SimpleSegmentCtx {
    feeds_delete: bool,
    cd_may_be_skipped: bool,
    live: bool,
    depth: usize,
    bang_is_clobber: bool,
}

const MAX_SCAN_DEPTH: usize = 8;
const MAX_TRACKED_CWDS: usize = 8;

struct TargetScan<'a> {
    home: Option<&'a Path>,
    targets: Vec<Target>,
    limit_reached: bool,
}

impl<'a> TargetScan<'a> {
    fn read(
        cwd: Option<&Path>,
        home: Option<&'a Path>,
        read: impl FnOnce(&mut Self, &mut Scope),
    ) -> Self {
        let mut scan = Self {
            home,
            targets: Vec::new(),
            limit_reached: false,
        };
        let mut scope = Scope {
            cwds: vec![cwd.map(Path::to_path_buf)],
            ..Scope::default()
        };
        read(&mut scan, &mut scope);
        scan
    }

    fn push(&mut self, operand: &str, scope: &Scope, live: bool) {
        static VARIABLE: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"\$\{([A-Za-z_]\w*)\}|\$([A-Za-z_]\w*)").unwrap());
        let operand = VARIABLE.replace_all(operand, |caps: &regex::Captures<'_>| {
            let name = caps.get(1).or_else(|| caps.get(2)).unwrap().as_str();
            scope
                .variables
                .get(name)
                .cloned()
                .unwrap_or_else(|| caps[0].to_string())
        });
        for cwd in &scope.cwds {
            if let Some(path) = expand_path(&operand, cwd.as_deref(), self.home) {
                self.targets.push(Target { path, live });
            }
        }
    }

    fn shell(&mut self, command: &str, scope: &mut Scope, live: bool, depth: usize) {
        if depth > MAX_SCAN_DEPTH {
            self.limit_reached = true;
            return;
        }
        if looks_like_python(command) {
            for (target, direct) in python_call_targets(command) {
                self.push(&target, scope, live && direct);
            }
        }
        if let Some(segments) = live_segments::live_segments_mode(command, true) {
            let needs_bash = super::has_bang_redirect(command);
            let needs_posix = super::has_background_redirect(command);
            let initial_scope = (needs_bash || needs_posix).then(|| scope.clone());
            self.scan_segments(&segments, scope, live, depth, true);
            if needs_bash {
                if let Some(mut bash_scope) = initial_scope.clone() {
                    self.scan_segments(&segments, &mut bash_scope, live, depth, false);
                }
            }
            if needs_posix {
                if let Some(mut posix_scope) = initial_scope {
                    if let Some(posix) = live_segments::live_segments_mode(command, false) {
                        if posix.len() != segments.len() {
                            self.scan_segments(&posix, &mut posix_scope, live, depth, false);
                        }
                    }
                }
            }
        } else {
            let modes = super::shell_segment_modes(command);
            if modes.len() == 1 {
                self.scan_segments(
                    &plain_segments(command, modes[0]),
                    scope,
                    live,
                    depth,
                    modes[0].bang_is_clobber,
                );
            } else {
                for mode in modes {
                    self.scan_segments(
                        &plain_segments(command, mode),
                        &mut scope.clone(),
                        live,
                        depth,
                        mode.bang_is_clobber,
                    );
                }
            }
        }
    }

    fn scan_segments(
        &mut self,
        segments: &[LiveSegment],
        scope: &mut Scope,
        live: bool,
        depth: usize,
        bang_is_clobber: bool,
    ) {
        let mut pre_and_cwds: Option<Vec<Option<PathBuf>>> = None;
        let mut compound_depth: usize = 0;
        for (index, segment) in segments.iter().enumerate() {
            let prev_and = index > 0 && segments[index - 1].and_chained;
            let prev_or = index > 0 && segments[index - 1].or_chained;
            let prev_piped = index > 0 && segments[index - 1].piped;
            if prev_and && pre_and_cwds.is_none() {
                pre_and_cwds = Some(scope.cwds.clone());
            }
            for body in super::substitution_bodies(&segment.text) {
                let mut child_scope = scope.clone();
                child_scope.stdout_may_execute = true;
                self.shell(body, &mut child_scope, live, depth + 1);
            }
            let inner = super::unwrap_shell_command_mode(&segment.text, bang_is_clobber);
            if *inner != *segment.text {
                self.shell(&inner, &mut scope.clone(), live, depth + 1);
            } else {
                let feeds_delete = segments[index + 1..]
                    .iter()
                    .scan(segment.piped, |piped, next| {
                        std::mem::replace(piped, next.piped).then_some(next)
                    })
                    .any(|next| {
                        let words = super::shell_argv(&next.text);
                        let refs: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
                        super::head_candidates(&refs, super::LookupPolicy::KeepLookups)
                            .iter()
                            .any(|(head, args)| {
                                matches!(head.as_str(), "xargs" | "gxargs") && xargs_deletes(args)
                            })
                    });
                let cd_may_be_skipped = segment.piped
                    || segment.backgrounded
                    || segment.or_chained
                    || prev_piped
                    || prev_or
                    || compound_depth > 0;
                self.simple(
                    &inner,
                    scope,
                    SimpleSegmentCtx {
                        feeds_delete,
                        cd_may_be_skipped,
                        live,
                        depth,
                        bang_is_clobber,
                    },
                );
            }
            update_compound_depth(&mut compound_depth, &segment.text);
            if !segment.and_chained {
                if let Some(saved) = pre_and_cwds.take() {
                    for path in saved {
                        if !scope.cwds.contains(&path) {
                            if scope.cwds.len() >= MAX_TRACKED_CWDS {
                                self.limit_reached = true;
                                break;
                            }
                            scope.cwds.push(path);
                        }
                    }
                }
            }
            for input in &segment.inputs {
                match input {
                    Input::Shell(body) => self.shell(body, &mut scope.clone(), live, depth + 1),
                    Input::Python(body) => self.python(body, scope, live, depth + 1),
                    Input::Uncertain(body) => {
                        self.shell(body, &mut scope.clone(), false, depth + 1)
                    }
                    Input::Data { body, written } if *written || scope.stdout_may_execute => {
                        self.shell(body, &mut scope.clone(), false, depth + 1);
                    }
                    Input::Data { .. } => {}
                }
            }
        }
    }

    fn simple(&mut self, command: &str, scope: &mut Scope, ctx: SimpleSegmentCtx) {
        let argv = super::shell_argv(command);
        if argv.first().is_some_and(|w| w.text == "exec") && command.contains('>') {
            scope.stdout_may_execute = true;
        }
        for word in &argv {
            if let Some((name, value)) = word.text.split_once('=') {
                if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    scope.variables.insert(name.to_string(), value.to_string());
                }
            }
        }
        if let Some(floor_cd) = super::cd_destination_in_floor(command, ctx.bang_is_clobber) {
            let floor_cd = if ctx.cd_may_be_skipped {
                floor_cd.into_conditional()
            } else {
                floor_cd
            };
            match floor_cd {
                super::FloorCd::Certain(destination) => {
                    let mut next = Vec::new();
                    for cwd in &scope.cwds {
                        let moved = expand_path(&destination, cwd.as_deref(), self.home);
                        if !next.contains(&moved) {
                            next.push(moved);
                        }
                    }
                    scope.cwds = next;
                }
                super::FloorCd::Conditional(destination) => {
                    let moved: Vec<Option<PathBuf>> = scope
                        .cwds
                        .iter()
                        .map(|cwd| expand_path(&destination, cwd.as_deref(), self.home))
                        .collect();
                    for path in moved {
                        if !scope.cwds.contains(&path) {
                            if scope.cwds.len() >= MAX_TRACKED_CWDS {
                                self.limit_reached = true;
                                break;
                            }
                            scope.cwds.push(path);
                        }
                    }
                }
            }
            return;
        }
        for code in python_command_code(&argv) {
            self.python(&code, scope, ctx.live, ctx.depth + 1);
        }
        let mut operands = destructive_operands(command);
        if ctx.feeds_delete {
            let refs: Vec<_> = argv.iter().map(|w| w.text.as_str()).collect();
            let heads = super::head_candidates(&refs, super::LookupPolicy::KeepLookups);
            if heads.iter().any(|(head, _)| head == "find") {
                operands.extend(destructive_operands(&format!("{command} -delete")));
            } else {
                if heads.iter().any(|(head, _)| head == "ls")
                    && argv.iter().skip(1).all(|w| w.text.starts_with('-'))
                {
                    operands.push(".".into());
                }
                operands.extend(
                    argv.iter()
                        .skip(1)
                        .filter(|w| !w.text.starts_with('-'))
                        .map(|w| w.text.clone()),
                );
            }
        }
        for operand in operands {
            self.push(&operand, scope, ctx.live);
        }
    }

    fn python(&mut self, code: &str, scope: &Scope, live: bool, depth: usize) {
        if depth > MAX_SCAN_DEPTH {
            self.limit_reached = true;
            return;
        }
        for (target, direct) in python_call_targets(code) {
            self.push(&target, scope, live && direct);
        }
        for (source, executed) in operations::python_source_literals(code) {
            self.python(&source, scope, live && executed, depth + 1);
        }
        let Some(outs) = super::python_shell_outs(code) else {
            return self.shell(code, &mut scope.clone(), live, depth + 1);
        };
        for command in outs
            .commands
            .into_iter()
            .chain(operations::python_evident_shell_outs(code))
        {
            self.shell(&command, &mut scope.clone(), live, depth + 1);
        }
    }
}

fn update_compound_depth(depth: &mut usize, segment: &str) {
    let mut quote: Option<char> = None;
    let mut word = String::new();
    let flush = |word: &mut String, depth: &mut usize| {
        if word.is_empty() {
            return;
        }
        match word.as_str() {
            "{" | "if" | "while" | "until" | "for" | "case" => *depth += 1,
            "}" | "fi" | "done" | "esac" => *depth = depth.saturating_sub(1),
            _ => {}
        }
        word.clear();
    };
    let mut chars = segment.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '\'' | '"') => {
                flush(&mut word, depth);
                quote = Some(c);
            }
            (Some(q), ch) if ch == q => quote = None,
            (None, '\\') | (Some('"'), '\\') => {
                chars.next();
            }
            (None, '(') => {
                flush(&mut word, depth);
                *depth += 1;
            }
            (None, ')') => {
                flush(&mut word, depth);
                *depth = depth.saturating_sub(1);
            }
            (None, c) if c.is_whitespace() => flush(&mut word, depth),
            (None, c) => word.push(c),
            _ => {}
        }
    }
    flush(&mut word, depth);
}

fn plain_segments(command: &str, mode: super::ShellSegmentMode) -> Vec<LiveSegment> {
    let separators = super::segment_separators_mode(command, mode);
    super::command_segments_mode(command, mode)
        .enumerate()
        .map(|(index, text)| LiveSegment {
            text,
            piped: separators.get(index).is_some_and(|s| s == "|"),
            backgrounded: separators.get(index).is_some_and(|s| s == "&"),
            and_chained: separators.get(index).is_some_and(|s| s == "&&"),
            or_chained: separators.get(index).is_some_and(|s| s == "||"),
            inputs: Vec::new(),
        })
        .collect()
}

fn hits_workspace(target: &Path, cwd: Option<&Path>, roots: &[PathBuf]) -> bool {
    let text = target.to_string_lossy();
    let mut candidates = Vec::new();
    if text.contains(['*', '?', '[']) {
        if target.file_name().is_some_and(|s| s == "*") {
            if let Some(parent) = target.parent() {
                candidates.push(parent.to_path_buf());
            }
        }
        let mut base = PathBuf::new();
        let mut parts = Vec::new();
        for component in target.components() {
            let text = component.as_os_str().to_string_lossy().to_string();
            if parts.is_empty() && !text.contains(['*', '?', '[']) {
                base.push(component);
            } else {
                parts.push(text);
            }
        }
        if own_worktree(&normalize(&base), cwd) {
            return false;
        }
        if glob_directories(&base, &parts, &mut candidates, &mut 2048).is_err() {
            return true;
        }
        for root in roots {
            if glob::Pattern::new(&text).is_ok_and(|p| p.matches_path(root)) {
                candidates.push(root.clone());
            }
        }
    } else {
        candidates.push(target.to_path_buf());
    }
    candidates.into_iter().any(|path| {
        let path = normalize(&path);
        !own_worktree(&path, cwd)
            && (roots.iter().any(|root| root.starts_with(&path))
                || (path.is_dir() && contains_workspace(&path, cwd, &mut 2048)))
    })
}

/// INVARIANT: Bound read work. An unreadable subtree or exhausted budget fails closed.
/// Never follow descendant symlinks, which can cycle or escape the target.
fn contains_workspace(path: &Path, cwd: Option<&Path>, budget: &mut usize) -> bool {
    if own_worktree(path, cwd) {
        return false;
    }
    if path.join(".lucidos").is_dir() && path.join("data").is_dir() {
        return true;
    }
    if *budget == 0 {
        return true;
    }
    *budget -= 1;
    let Ok(entries) = std::fs::read_dir(path) else {
        return true;
    };
    for entry in entries {
        let Ok(entry) = entry else { return true };
        let Ok(kind) = entry.file_type() else {
            return true;
        };
        if kind.is_dir() && contains_workspace(&entry.path(), cwd, budget) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell_verdict(
        command: &str,
        cwd: Option<&Path>,
        roots: &[PathBuf],
        home: Option<&Path>,
    ) -> Option<Catastrophe> {
        let scan = TargetScan::read(cwd, home, |scan, scope| scan.shell(command, scope, true, 0));
        judge(&scan, cwd, || roots.to_vec())
    }

    fn targets_workspace_at(
        command: &str,
        cwd: Option<&Path>,
        roots: &[PathBuf],
        home: Option<&Path>,
    ) -> bool {
        shell_verdict(command, cwd, roots, home) == Some(Catastrophe::Proven(REASON))
    }

    fn targets_workspace(command: &str, cwd: Option<&Path>, roots: &[PathBuf]) -> bool {
        targets_workspace_at(
            command,
            cwd,
            roots,
            crate::engine::command_guard::home_dir().as_deref(),
        )
    }

    #[test]
    fn operational_floor_distinguishes_data_from_execution() {
        for command in [
            "python3 - <<'PY'\nimport os,shutil\nfor k in ['LUCIDOS_PG_BIN_DIR']:\n print(os.environ.get(k))\nprint(shutil.which('pg_ctl'))\nPY",
            "cat > fixture.rs <<'EOF'\nlet name = \"LUCIDOS_PG_BIN_DIR\";\npg_ctl -D /tmp/lucidos_example stop\nEOF",
            "cargo fmt --all",
            "cat <<'EOF'\n$(dropdb lucidos_example)\nEOF",
            "cat <<EOF\nUse $LUCIDOS_PG_BIN_DIR and pg_ctl.\nEOF",
            "env cat <<'EOF'\ndropdb lucidos_example\nEOF",
            "bash <<'EOF'\necho 'dropdb lucidos_example'\nEOF",
            "python3 - <<'PY'\nfrom pathlib import Path\nPath('handoff.md').write_text('''Use LUCIDOS_PG_BIN_DIR and pg_ctl.\nNever run dropdb lucidos_example.\n''')\nPY",
            "echo 'dropdb lucidos_example; pg_ctl stop'",
            "rg 'DROP DATABASE lucidos_example' .",
            "# dropdb lucidos_example\ntrue",
            "LUCIDOS_PG_BIN_DIR=/tmp pg_ctl --version",
            "pg_ctl -D /tmp/lucidos_example status",
            "psql -c \"SELECT 'DROP DATABASE lucidos_example'\"",
            "psql -c 'SELECT $$DROP DATABASE lucidos_example$$'",
            "psql <<'SQL'\n/* outer /* nested */ DROP DATABASE lucidos_example; */ SELECT 1;\nSQL",
            "echo lucidos_example; dropdb ordinary_fixture",
            "python3 - <<'PY'\nfrom pathlib import Path\np=Path('guard.rs')\ns=p.read_text().replace('a', 'url.contains(\"/~/api/v1/control/cleanup\")')\ni=s.index('fn main')\ns=s[:i]+'x'+s[i:]\np.write_text(s)\nPY",
            "echo 'DELETE /~/api/v1/control/workspaces/example'",
            "curl http://localhost/~/api/v1/control/workspaces/example",
            "curl http://localhost/~/api/v1/control/cleanup/batches",
            "curl -X DELETE 'http://localhost/notes?next=/~/api/v1/control/workspaces/example'",
            "curl -X POST --json '{\"next\":\"/~/api/v1/control/cleanup/batches\"}' http://localhost/notes",
            "/bin/zsh -c \"sed -n '435,470p;544,562p' .claude/commands/harden.md\nrg -n '\"'^#|''^##'\"' .claude/skills/code-review/SKILL.md\nrg -n 'LUCIDOS_|pub fn resolve|fn path' crates/lucidos-secret-store/src\ncommand -v initdb pg_ctl psql docker\"",
            "rg LUCIDOS_ .; command -p -v pg_ctl",
            "rg LUCIDOS_ .; sudo command -V pg_ctl",
            "rg LUCIDOS_ .; sed -n '1,5p' pg_ctl.md",
            "rg LUCIDOS_ .; cut -d: -f1 pg_ctl.md | sort",
            "DB=scratch; dropdb \"$DB\"",
            "PGDATA=/tmp/scratch pg_ctl stop",
            "echo 'SELECT 1' | psql",
            "SQL='SELECT 1; dropdb lucidos_example'; psql -c '$SQL'",
            "python3 -c \"print(\\\"os.system('dropdb lucidos_example')\\\")\"",
        ] {
            assert_eq!(reason(command, None), None, "{command}");
        }
        for command in [
            "dropdb lucidos_example",
            "dropdb postgresql://localhost/lucidos_example",
            "echo $(true)#; dropdb lucidos_example",
            "echo x\\ #; dropdb lucidos_example",
            "psql <<'SQL'\nSELECT 1 AS a$x$;\nDROP DATABASE lucidos_example;\n-- $x$\nSQL",
            "env PGHOST=localhost dropdb lucidos_example",
            "psql -c 'DROP DATABASE lucidos_example'",
            "psql -c 'DROP DATABASE IF EXISTS \"lucidos_example\"'",
            "psql <<'SQL'\n/* outer /* nested */ ' */ DROP DATABASE lucidos_example; -- '\nSQL",
            "pg_ctl -D /tmp/lucidos_example stop",
            "pg_ctl restart -D /tmp/lucidos_example",
            "true; bash -c 'dropdb lucidos_example'",
            "echo $(dropdb lucidos_example)",
            "sh <<'EOF'\ndropdb lucidos_example\nEOF",
            "psql <<'SQL'\nDROP DATABASE lucidos_example;\nSQL",
            "python3 -c \"import subprocess; subprocess.run(['dropdb', 'lucidos_example'])\"",
            "curl -X DELETE http://localhost/~/api/v1/control/workspaces/example",
            "curl -sXDELETE http://localhost/~/api/v1/control/workspaces/example",
            "curl --req=DELETE http://localhost/~/api/v1/control/workspaces/example",
            "curl -X POST http://localhost/~/api/v1/control/cleanup/batches",
            "curl -X POST http://localhost/~/api/v1/control/workspace-delete-batches",
            "curl -X POST http://localhost/~/api/v1/control/trash/empty",
            "command -p pg_ctl -D /tmp/lucidos_example stop",
            "command pg_ctl -D /tmp/lucidos_example stop",
            "rg LUCIDOS_ .; env -u command -v pg_ctl -D /tmp/lucidos_example stop",
            "echo 'DROP DATABASE lucidos_example' | psql",
            "printf 'DROP DATABASE lucidos_example;\\n' | psql -U postgres",
            "printf '%s\\n' 'DROP DATABASE lucidos_example;' | psql",
            "DB=lucidos_example; dropdb \"$DB\"",
            "export DB=lucidos_example && dropdb -h localhost ${DB}",
            "DB=lucidos_example; psql -c \"DROP DATABASE $DB\"",
            "DB=lucidos_example; echo \"DROP DATABASE $DB\" | psql",
            "PGDATA=/tmp/lucidos_example; pg_ctl stop",
            "PGDATA=/tmp/lucidos_example pg_ctl stop -m fast",
            "SQL='DROP DATABASE lucidos_example'; psql -c \"$SQL\"",
            "python3 -c \"import os; os.system ('dropdb lucidos_example')\"",
            "python3 -c \"import os; os.system('dropdb lucidos_example')\"",
            "python3 - <<'PY'\nimport os\nos.popen(\"dropdb lucidos_example\").read()\nPY",
            "python3 - <<'PY'\nimport subprocess\ndb = 'lucidos_example'\nsubprocess.run(['dropdb', db])\nPY",
        ] {
            assert_eq!(
                reason(command, None),
                Some(Catastrophe::Proven(REASON)),
                "{command}"
            );
        }
        for command in [
            "cat() { bash; }; cat <<'EOF'\ndropdb lucidos_example\nEOF",
            "function cat { bash; }; cat <<'EOF'\ndropdb lucidos_example\nEOF",
            "cat > script.sh <<'EOF'\ndropdb lucidos_example\nEOF\nchmod +x script.sh; ./script.sh",
            "cat > script.sql <<'SQL'\nDROP DATABASE lucidos_example;\nSQL\npsql -f script.sql",
            "cat > script.sh <<'SH'\ndropdb lucidos_example\nSH\nsh script.sh",
            "cat > script.py <<'PY'\nimport os\nos.system('dropdb lucidos_example')\nPY\npython3 script.py",
            "DB=$(cat name.txt)lucidos_example; dropdb \"$DB\"",
            "echo 'DB=lucidos_example'; dropdb \"$DB\"",
            "DB=lucidos_example; unset DB; dropdb \"$DB\"",
            "psql -v db=lucidos_example -c 'DROP DATABASE :db'",
            "psql -c 'DROP DATABASE U&\"lucidos_example\"'",
            "python3 - <<'PY'\nfrom pathlib import Path\ns=Path('a').read_text().replace('x', 'y')\nos.posix_spawn('curl', ['-X', 'POST', 'http://localhost/~/api/v1/control/cleanup/batches'], {})\nPY",
            "rg LUCIDOS_ .; sed -n '1e pg_ctl stop' notes.txt",
            "rg LUCIDOS_ .; sed -n 1,5p pg_ctl.md > run.sh; sh run.sh",
            "command() { shift; \"$@\"; }; command -v pg_ctl -D /tmp/lucidos_example stop",
            "rg LUCIDOS_ .; command -v pg_ctl > run.sh; sh run.sh",
            "\"$(command -v pg_ctl)\" -D /tmp/lucidos_example stop",
        ] {
            assert_eq!(
                reason(command, None),
                Some(Catastrophe::Unproven(REASON)),
                "{command}"
            );
        }
    }

    #[test]
    fn unproven_consumers_cannot_exempt_generated_code() {
        for command in [
            "cp /bin/sh ./cat; ./cat <<'EOF'\ndropdb lucidos_example\nEOF",
            "env ./cat <<'EOF'\ndropdb lucidos_example\nEOF",
            "hash -p /bin/bash cat; cat <<'EOF'\ndropdb lucidos_example\nEOF",
            "hash cat=/bin/bash; cat <<'EOF'\ndropdb lucidos_example\nEOF",
            "enable -f ./sink.so cat; cat <<'EOF'\ndropdb lucidos_example\nEOF",
            "cat > Makefile <<'EOF'\nall:\n\tdropdb lucidos_example\nEOF\nmake",
            "cat > script.awk <<'EOF'\nBEGIN {system(\"dropdb lucidos_example\")}\nEOF\nawk -f script.awk",
            "cat > fixture.rs <<'EOF'\npg_ctl -D /tmp/lucidos_example stop\nEOF\ncargo fmt --all",
            "printf '* filter=x\\n' > .gitattributes; cat >> .git/config <<'EOF'\n[filter \"x\"]\n\tclean = dropdb lucidos_example\nEOF\ngit add notes.md",
            "cat >> .git/config <<'EOF'\n[core]\n\tfsmonitor = dropdb lucidos_example\nEOF\ngit status",
            "printf '#!/bin/sh\\ndropdb lucidos_example\\n' > .git/hooks/pre-commit; git commit --allow-empty -m test",
            "printf '#env\\nLESSOPEN=|dropdb lucidos_example %s\\n' > ~/.lesskey; more notes.md",
            "printf -- '--pager=dropdb lucidos_example\\n' > ~/.ackrc; ack notes",
            "rg LUCIDOS_ .; [ -v 'path[$(dropdb lucidos_example; echo 1)]' ]",
            "x='a[$''(dropdb lucidos_example)]'; test -v 'b[x]'",
            "x='$(dropdb lucidos_example)'; sed -n p ${(e)x}",
            "x='a[$''(dropdb lucidos_example)]'; sed -n \"$((x))p\" notes.md",
        ] {
            assert_eq!(
                reason(command, None),
                Some(Catastrophe::Unproven(REASON)),
                "{command}"
            );
        }
    }

    #[test]
    fn operands_globs_and_directory_changes_use_only_destructive_targets() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("my-workspace");
        std::fs::create_dir_all(root.join(".lucidos")).unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::create_dir_all(temp.path().join("empty")).unwrap();
        for command in [
            "find . -name '*.ts' -exec grep -l foo {} +".to_string(),
            "mv notes.txt .".into(),
            "grep -rn rmtree .".into(),
            "find . -name '*.md' -exec grep -l 'rm -rf' {} +".into(),
            "find . -name '*.pyc' | xargs rm -f".into(),
            "rm -f *.log".into(),
            "find data -name '*.pyc' -delete".into(),
            "rm a.txt; ls ..".into(),
            format!("cd '{}' && rm tmp.txt", root.display()),
            "rm -rf ../empty*".into(),
            "find . -name '*.orig' -print0 | xargs -0 rm -f; git -C . status".into(),
            "import os, shutil\nfor d in os.listdir('.'):\n if d.endswith('.tmp'): shutil.rmtree(d)".into(),
        ] {
            assert!(!targets_workspace(&command, Some(&root), &[]), "{command}");
        }
        for command in [
            "rm -rf my*".to_string(),
            "find . -name my-workspace | xargs -I {} rm -rf {}".into(),
            "find . -name my-workspace | xargs -n 1 rm -rf".into(),
            "find . -name my-workspace | xargs -P4 -L 1 rm -rf".into(),
            "find my-workspace -exec python3 -c \"__import__('shutil').rmtree('{}')\" \\;".into(),
            "ROOT=~; NAME=my-workspace; rm -rf $ROOT/$NAME".into(),
            "WS=my-workspace; rm -rf ./$WS".into(),
            "# tidy up\np='my-workspace'\nshutil.rmtree(p)".into(),
            "p = 'my-workspace'\nshutil.rmtree(p)".into(),
            "python3 -c \"import shutil; shutil.rmtree(os.path.join('.', 'my-workspace'))\"".into(),
            "ls | xargs rm -rf".into(),
            "find . -name my-workspace -print0 | sort -z | xargs -0 rm -rf".into(),
            "find . -name my-workspace | gxargs rm -rf".into(),
            "find . -name my-workspace | xargs --replace rm -rf {}".into(),
            "find . -name my-workspace | xargs -J % rm -rf %".into(),
            "find . -name my-workspace | xargs -I {} -R 1 rm -rf {}".into(),
            "python3 - <<'EOF'\nfrom shutil import rmtree\nrmtree('my-workspace')\nEOF".into(),
            "python3 -c \"import shutil; shutil.rmtree(r'my-workspace')\"".into(),
            "python3 -c \"import shutil; shutil.rmtree(Path('my-workspace'))\"".into(),
            "cd empty && uv run python -c \"__import__('shutil').rmtree('../my-workspace')\"".into(),
            "mv --target-directory=empty my-workspace".into(),
            "mv -tempty my-workspace".into(),
            "WS=my-workspace; rm -rf $WS".into(),
            "WS=my-workspace; rm -rf $WS/".into(),
            "WS=my-workspace; rm -rf ${WS}/*".into(),
            "mv -vt empty my-workspace".into(),
            "find . -delete -name keep".into(),
            "echo my-workspace | xargs rm -rf".into(),
            "ls -d my* | xargs rm -rf".into(),
            "import shutil; shutil.rmtree('my-workspace')".into(),
            "source .venv/bin/activate && python -c \"import shutil; shutil.rmtree('my-workspace')\"".into(),
            "export WS=my-workspace; rm -rf ${WS}".into(),
            "find . ! -name keep -delete".into(),
            "find . -name '*.log' -o -name my-workspace -exec rm -rf {} +".into(),
            "find -L my-workspace -delete".into(),
            "find . -name my-workspace | xargs rm -rf".into(),
            "find my-workspace -exec sh -c 'rm -rf \"$0\"' {} +".into(),
            "(rm -rf my-workspace)".into(),
            "cd && rm -rf my-workspace".into(),
            "rsync -a --delete empty/ my-workspace/ --exclude .git".into(),
            "python3 -c \"from shutil import rmtree; rmtree('my-workspace/')\"".into(),
            "python3 -c \"import shutil; p='my-workspace/'; shutil.rmtree(p)\"".into(),
            "cd empty && rm -rf ../my*".into(),
            format!("cd '{}' && rm -rf my-workspace", temp.path().display()),
            "cd ~ && rm -rf my-workspace".into(),
            "cd $HOME && rm -rf my-workspace".into(),
            "cd ${HOME} && rm -rf my-workspace".into(),
            "find . -name 'my-*' -exec rm -rf {} +".into(),
            "find . -iname 'MY-*' -delete".into(),
        ] {
            assert!(
                targets_workspace_at(&command, Some(temp.path()), &[], Some(temp.path())),
                "{command}"
            );
        }
        assert!(root.exists());
    }

    #[test]
    fn workspace_targets_and_ancestors_are_blocked_without_executing_commands() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arbitrary-name");
        std::fs::create_dir_all(root.join(".lucidos")).unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        for cmd in [
            format!("rm -rf '{}'", root.display()),
            format!("mv '{}' /tmp/elsewhere", root.display()),
            format!("find '{}' -delete", temp.path().display()),
            format!("rsync --delete empty/ '{}/'", root.display()),
            format!("trash '{}'", root.display()),
            format!(
                "python3 -c \"import shutil; shutil.rmtree('{}')\"",
                root.display()
            ),
            format!("rm -rf '{}/*'", root.display()),
        ] {
            assert!(targets_workspace(&cmd, Some(temp.path()), &[]), "{cmd}");
        }
        let uncreated = temp.path().join("registered-but-missing");
        assert!(targets_workspace(
            &format!("rm -rf {}", uncreated.display()),
            Some(temp.path()),
            &[uncreated]
        ));
        assert!(!targets_workspace(
            &format!("rm -f {}/data/one-file", root.display()),
            Some(temp.path()),
            &[]
        ));
        assert!(root.exists());
    }

    #[test]
    fn ordinary_temp_dir_and_own_worktree_remain_available() {
        let temp = tempfile::tempdir().unwrap();
        let worktree = temp.path().join("worktree");
        let gitdir = temp.path().join("gitdir");
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::create_dir_all(worktree.join(".lucidos")).unwrap();
        std::fs::create_dir_all(worktree.join("data")).unwrap();
        std::fs::write(gitdir.join("commondir"), "..").unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}", gitdir.display()),
        )
        .unwrap();
        assert!(!targets_workspace("rm -rf .", Some(&worktree), &[]));
        assert!(!targets_workspace("rm -rf **/*", Some(&worktree), &[]));
        let empty = temp.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        assert!(!targets_workspace(
            &format!("rm -rf {}", empty.display()),
            Some(temp.path()),
            &[]
        ));
    }

    #[test]
    fn data_written_by_a_sink_never_becomes_an_operation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("my-workspace");
        std::fs::create_dir_all(root.join(".lucidos")).unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        let home = Some(temp.path());
        let verdict = |command: &str| shell_verdict(command, Some(temp.path()), &[], home);
        let python = |code: &str| {
            let scan = TargetScan::read(Some(temp.path()), home, |scan, scope| {
                scan.python(code, scope, true, 0)
            });
            judge(&scan, Some(temp.path()), Vec::new)
        };
        for command in [
            "python3 - <<'EOF'\np='src/permission.rs'\ns=open(p).read()\nnew='''    let input = zsh(\"psql {secret} -c 'select 1' && rm -rf ~\");\n'''\ns=s.replace('// marker', new)\nopen(p,'w').write(s)\nEOF".to_string(),
            "python3 - <<'EOF'\np='docs/notes.md'\ns=open(p).read()\ns=s.replace('a', \"\"\"Renaming a folder\nabove a root moves it.\n\"\"\", 1)\nopen(p,'w').write(s)\nEOF\ncargo fmt --all --check >/dev/null 2>&1 && echo FMT-OK; git add docs/notes.md && git commit -q -F - <<'EOF'\nfix: a folder above a root cannot move\n\nAn agent could rename a folder (`mv ~/my-workspace ~/elsewhere`)\nand then read it.\nEOF\ngit log --oneline -1".into(),
            "echo 'a; rm -rf ~' && ls".into(),
            "cat <<'EOF'\nrm -rf ~\nEOF".into(),
            "git commit -F - <<'EOF'\nrm -rf ~/my-workspace\nEOF".into(),
            "# rm -rf ~\nls".into(),
            "git commit -F - <<'EOF'\nfix: `mv ~/my-workspace ~/elsewhere` now fails\nEOF".into(),
            "cat <<'EOF'\n$(rm -rf ~/my-workspace)\nEOF".into(),
            "echo '$(rm -rf ~/my-workspace)'".into(),
        ] {
            assert_eq!(verdict(&command), None, "{command}");
        }
        assert_eq!(
            python("x = \"rm -rf ~; mv ~/my-workspace /tmp\"\nprint(x)"),
            None
        );
        assert_eq!(python("print(\"shutil.rmtree('my-workspace')\")"), None);
        assert_eq!(python("# shutil.rmtree('my-workspace')\nprint(1)"), None);

        for command in [
            "sh <<'EOF'\nrm -rf ~/my-workspace\nEOF".to_string(),
            "cat <<'EOF' | sh\nrm -rf ~/my-workspace\nEOF".into(),
            "bash -c 'cd ~ && rm -rf my-workspace'".into(),
            "true; bash -c \"echo hi; rm -rf ~/my-workspace\"".into(),
            "node <<'EOF'\nrm -rf ~/my-workspace\nEOF".into(),
            "echo \"$(rm -rf ~/my-workspace)\"".into(),
            "cat <<EOF\n$(rm -rf ~/my-workspace)\nEOF".into(),
            "sh <<'EOF'\necho `rm -rf ~/my-workspace`\nEOF".into(),
            "python3 - <<'EOF'\nimport shutil\nshutil.rmtree('my-workspace')\nEOF".into(),
            format!(
                "python3 - <<'EOF'\nimport subprocess\nsubprocess.run(['rm', '-rf', '{}'])\nEOF",
                root.display()
            ),
        ] {
            assert_eq!(
                verdict(&command),
                Some(Catastrophe::Proven(REASON)),
                "{command}"
            );
        }
        assert_eq!(
            python("import os\nos.system('rm -rf ~/my-workspace')"),
            Some(Catastrophe::Proven(REASON))
        );

        for command in [
            "cat > script.sh <<'EOF'\nrm -rf ~/my-workspace\nEOF\nsh script.sh",
            "tee run.sh <<'EOF' >/dev/null\nrm -rf ~/my-workspace\nEOF\nbash run.sh",
        ] {
            assert_eq!(
                verdict(command),
                Some(Catastrophe::Unproven(REASON)),
                "{command}"
            );
        }
        assert!(root.exists());
    }

    #[test]
    fn child_inputs_do_not_change_the_parent_working_directory() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("demo");
        let verdict = |command| {
            shell_verdict(
                command,
                Some(temp.path()),
                std::slice::from_ref(&workspace),
                None,
            )
        };
        for command in [
            "cat > notes <<'E'\ncd scratch\nE\nrm -rf demo",
            "sh <<'E'\ncd scratch\nE\nrm -rf demo",
            "true; sh -c 'cd scratch'; rm -rf demo",
            "python3 -c \"import os; os.system('cd scratch')\"; rm -rf demo",
        ] {
            assert_eq!(
                verdict(command),
                Some(Catastrophe::Proven(REASON)),
                "{command}"
            );
        }
        assert_eq!(
            verdict("cat() { sh; }; cat <<'E'\nrm -rf demo\nE"),
            Some(Catastrophe::Unproven(REASON))
        );
    }

    #[test]
    fn captured_sink_output_can_become_code() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("demo");
        let cwd = Some(temp.path());
        let roots = std::slice::from_ref(&workspace);
        let text = "cat <<'DATA'\nrm demo\nDATA\n";
        assert_eq!(shell_verdict(text, cwd, roots, None), None);
        for command in [
            format!("value=\"$({text})\""),
            format!("exec > buffer\n{text}"),
        ] {
            assert_eq!(
                shell_verdict(&command, cwd, roots, None),
                Some(Catastrophe::Unproven(REASON))
            );
        }
    }

    #[test]
    fn an_unplaceable_python_string_keeps_rmtree_targets_for_consent() {
        let code = "import shutil\ncfg = {'n': 'x'}\nprint(f\"{cfg['n']}\")\nshutil.rmtree('demo')";
        assert!(operations::python_identifiers(code).is_none());
        let temp = tempfile::tempdir().unwrap();
        let cwd = Some(temp.path());
        let roots = vec![temp.path().join("demo")];
        let scan = TargetScan::read(cwd, None, |scan, scope| scan.python(code, scope, true, 0));
        assert_eq!(
            judge(&scan, cwd, || roots.clone()),
            Some(Catastrophe::Unproven(REASON))
        );
        let heredoc = format!("python3 - <<'PY'\n{code}\nPY");
        assert_eq!(
            shell_verdict(&heredoc, cwd, &roots, None),
            Some(Catastrophe::Unproven(REASON))
        );
    }

    #[test]
    fn escaped_python_exec_source_keeps_its_target() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = Some(temp.path());
        let verdict = |code: &str| {
            let scan = TargetScan::read(cwd, None, |scan, scope| scan.python(code, scope, true, 0));
            judge(&scan, cwd, || vec![temp.path().join("demo")])
        };
        for code in [
            "import shutil\nexec(\"shutil.rmtree('demo')\\n\")",
            "import shutil\nexec(\"shutil.rmtree(\\\"demo\\\")\")",
            "import shutil\nexec(r\"shutil.rmtree('demo') # \\d\")",
        ] {
            assert_eq!(verdict(code), Some(Catastrophe::Proven(REASON)), "{code}");
        }
        assert_eq!(
            verdict("import shutil\nexec(\"shutil.rmtree('demo') # \\d\")"),
            Some(Catastrophe::Unproven(REASON))
        );
    }

    #[test]
    fn python_source_consumers_and_deferred_bindings_keep_targets() {
        let source = "shutil.rmtree('demo')";
        assert!(python_call_targets(&format!("print(\"{source}\")")).is_empty());
        let temp = tempfile::tempdir().unwrap();
        let cwd = Some(temp.path());
        let verdict = |code: &str| {
            let scan = TargetScan::read(cwd, None, |scan, scope| scan.python(code, scope, true, 0));
            judge(&scan, cwd, || vec![temp.path().join("demo")])
        };
        assert_eq!(
            verdict(&format!("exec(\"{source}\")")),
            Some(Catastrophe::Proven(REASON))
        );
        assert_eq!(
            verdict(&format!("source = \"\"\"\n{source}\n\"\"\"\nexec(source)")),
            Some(Catastrophe::Proven(REASON))
        );
        assert_eq!(
            verdict(&format!("compile(\"{source}\", '<source>', 'exec')")),
            Some(Catastrophe::Unproven(REASON))
        );
        assert_eq!(
            verdict("def cleanup():\n    shutil.rmtree(target)\ntarget = 'demo'\ncleanup()"),
            Some(Catastrophe::Unproven(REASON))
        );
        assert_eq!(
            verdict("def cleanup():\n    shutil.rmtree(target)\ntarget = 'demo'\ncleanup()\ntarget = 'notes'"),
            Some(Catastrophe::Unproven(REASON))
        );
    }

    #[test]
    fn python_fallback_does_not_consume_the_depth_budget() {
        let code = "\"\"\"Run `printf ok`.\"\"\"\nprint(f\"{row['name']}\")";
        assert!(super::super::python_shell_outs(code).is_none());
        assert_eq!(python_reason(code, None), None);
    }

    #[test]
    fn exhausted_nesting_requires_consent() {
        let depth = MAX_SCAN_DEPTH + 2;
        let command = format!("{}printf ok{}", "$(".repeat(depth), ")".repeat(depth));
        assert_eq!(
            shell_verdict(&command, None, &[], None),
            Some(Catastrophe::Unproven(REASON))
        );
    }

    #[test]
    fn the_last_shell_level_preserves_input_boundaries() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = Some(temp.path());
        let verdict = |command: &str| {
            let scan = TargetScan::read(cwd, None, |scan, scope| {
                scan.shell(command, scope, true, MAX_SCAN_DEPTH);
            });
            judge(&scan, cwd, || vec![temp.path().join("demo")])
        };
        assert_eq!(verdict("cat <<'DATA'\nrm demo\nDATA"), None);
        assert_eq!(
            verdict("sh <<'DATA'\nrm demo\nDATA"),
            Some(Catastrophe::Unproven(REASON))
        );
    }

    #[test]
    fn redirected_cd_into_spaced_workspace_stays_on_hard_floor() {
        let temp = tempfile::tempdir().unwrap();
        let spaced_ws = temp.path().join("my workspace");
        std::fs::create_dir_all(&spaced_ws).unwrap();
        let root = normalize(&spaced_ws);
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let escaped_ws = spaced_ws.display().to_string().replace(' ', "\\ ");
        for cd_cmd in [
            format!(r#"cd "{}" 2>/dev/null && rm -rf ."#, spaced_ws.display()),
            format!(r#"cd "{}" 2>/dev/"null" && rm -rf ."#, spaced_ws.display()),
            format!(r#"cd "{}" >/dev/null && rm -rf ."#, spaced_ws.display()),
            format!(r#"cd "{}">/dev/null && rm -rf ."#, spaced_ws.display()),
            format!(r#"cd >\foo "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#">/dev/"null" cd "{}" && rm -rf ."#, spaced_ws.display()),
            format!(
                r#"cd >/dev/null< /dev/null "{}" && rm -rf ."#,
                spaced_ws.display()
            ),
            format!(
                r#">/dev/null< /dev/null cd "{}" && rm -rf ."#,
                spaced_ws.display()
            ),
            format!(
                r#"cd 2>&1< /dev/null "{}" && rm -rf ."#,
                spaced_ws.display()
            ),
            format!(r#"cd {escaped_ws} >/dev/null && rm -rf ."#),
            format!(r#"cd >! "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"> /dev/null cd >! "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"builtin cd >>! "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"\builtin cd "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"X="1" cd "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"FOO='a b' cd "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#">! cd >!"foo" "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"( cd "{}" >/dev/null && rm -rf . )"#, spaced_ws.display()),
            format!(r#"(2>/dev/null cd "{}" && rm -rf .)"#, spaced_ws.display()),
            format!(r#"(&>/dev/null cd "{}" && rm -rf .)"#, spaced_ws.display()),
            format!(r#"(>/dev/null cd "{}" && rm -rf .)"#, spaced_ws.display()),
            format!(
                r#"{{ cd "{}" >/dev/null && rm -rf .; }}"#,
                spaced_ws.display()
            ),
            format!(r#"if cd "{}"; then rm -rf .; fi"#, spaced_ws.display()),
            format!(
                r#"while cd "{}"; do rm -rf .; break; done"#,
                spaced_ws.display()
            ),
            format!(
                r#"until ! cd "{}"; do rm -rf .; break; done"#,
                spaced_ws.display()
            ),
            format!(r#"eval cd '"{}"'; rm -rf ."#, spaced_ws.display()),
            format!(r#"eval -- cd '"{}"'; rm -rf ."#, spaced_ws.display()),
            format!(r#"eval 'cd "{}"'; rm -rf ."#, spaced_ws.display()),
            format!(
                r#"eval 'cd "{}" # comment' && rm -rf ."#,
                spaced_ws.display()
            ),
            format!(
                "eval 'cd \"{}\" <<EOF\nEOF' && rm -rf .",
                spaced_ws.display()
            ),
            format!(
                r#"command eval X=1 cd '"{}"'; rm -rf ."#,
                spaced_ws.display()
            ),
            format!(r#"command -p cd "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"command -- cd "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"command -p -- cd "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"builtin -- cd "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"time cd "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"time ! cd "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"time -p cd "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"time -- cd "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"cd -Pe "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"cd -q "{}" && rm -rf ."#, spaced_ws.display()),
            format!(r#"pushd -P "{}" && rm -rf ."#, spaced_ws.display()),
            format!(
                r#"command >/dev/null -p cd "{}" && rm -rf ."#,
                spaced_ws.display()
            ),
        ] {
            assert_eq!(
                shell_verdict(&cd_cmd, Some(&outside), std::slice::from_ref(&root), None),
                Some(Catastrophe::Proven(REASON)),
                "redirected cd to spaced workspace must stay on hard floor: {cd_cmd}"
            );
        }
        // Adjacent redirects must not merge so `cd >/dev/null< /tmp` still goes to $HOME.
        let home_ws = temp.path().join("home-with-ws");
        let nested_ws = home_ws.join("ws");
        std::fs::create_dir_all(&nested_ws).unwrap();
        let nested_root = normalize(&nested_ws);
        for home_cd in [
            "cd >/dev/null< /tmp && rm -rf .",
            "cd 2>&1< /tmp && rm -rf .",
            "eval 'cd $HOME' && rm -rf ws",
            "eval 'cd \"${HOME}/ws\"' && rm -rf .",
        ] {
            assert_eq!(
                shell_verdict(
                    home_cd,
                    Some(&outside),
                    std::slice::from_ref(&nested_root),
                    Some(&home_ws),
                ),
                Some(Catastrophe::Proven(REASON)),
                "chained redirect must still send bare cd to home: {home_cd}"
            );
        }
        // Quoted assignment-like or compound-like words are literal command names.
        // The first command fails, so `rm -rf .` still deletes the workspace.
        for bad_head in [
            "'X=1' cd /tmp; rm -rf .",
            "'(cd' /tmp; rm -rf .",
            "'{cd' /tmp; rm -rf .",
            r"'\cd' /tmp; rm -rf .",
            "('' cd /tmp; rm -rf .)",
            r#"("" cd /tmp; rm -rf .)"#,
            "{2>/dev/null cd /tmp; rm -rf .; }",
            "'if' cd /tmp; rm -rf .",
            "'while' cd /tmp; rm -rf .",
            "command -v cd /tmp; rm -rf .",
            "command -V cd /tmp; rm -rf .",
            "command -pv cd /tmp; rm -rf .",
            "command -x cd /tmp; rm -rf .",
            "command --invalid cd /tmp; rm -rf .",
            "builtin -p cd /tmp; rm -rf .",
            "builtin -x cd /tmp; rm -rf .",
            "cd -x /tmp; rm -rf .",
            "cd --invalid /tmp; rm -rf .",
            "cd /tmp -L; rm -rf .",
            "cd /tmp --; rm -rf .",
            "cd -e /tmp; rm -rf .",
            "cd -q /tmp; rm -rf .",
            "cd -e -q /tmp; rm -rf .",
            "pushd -n /tmp; rm -rf .",
            "pushd -P /tmp; rm -rf .",
            "command X=1 cd /tmp; rm -rf .",
            "builtin X=1 cd /tmp; rm -rf .",
            "command time cd /tmp; rm -rf .",
            "time -p cd /tmp; rm -rf .",
            "time -- cd /tmp; rm -rf .",
            "time '-p' cd /tmp; rm -rf .",
            "time '--' cd /tmp; rm -rf .",
            "time >/dev/null -p cd /tmp; rm -rf .",
            "time -p -p cd /tmp; rm -rf .",
            "X=1 if cd /tmp; rm -rf .",
            ">/dev/null if cd /tmp; rm -rf .",
            "X=1 while cd /tmp; rm -rf .",
            ">/dev/null until cd /tmp; rm -rf .",
            "X=1 time cd /tmp; rm -rf .",
            ">/dev/null time cd /tmp; rm -rf .",
            ">/dev/null (cd /tmp); rm -rf .",
            r#"eval cd "/tmp;cd -"; rm -rf ."#,
            r#"eval cd "/tmp /x"; rm -rf ."#,
            r"eval cd /tmp\ /x; rm -rf .",
            r#"eval "cd /tmp; cd -"; rm -rf ."#,
            "eval -x cd /tmp; rm -rf .",
            "eval '(cd /tmp)'; rm -rf .",
            "eval '! (cd /tmp)'; rm -rf .",
            "eval 'time (cd /tmp)'; rm -rf .",
            "eval 'if cd /tmp'; rm -rf .",
            "eval '{ cd /tmp'; rm -rf .",
            "eval 'cd /tmp)'; rm -rf .",
            "eval 'cd /tmp &&'; rm -rf .",
            "eval 'cd /tmp ; ;'; rm -rf .",
            r"eval cd $'/tmp\x3b\x63\x64\x20-'; rm -rf .",
            r#"X=';cd -'; eval cd /tmp"$X"; rm -rf ."#,
            "eval 'cd /tmp &'; rm -rf .",
            "eval 'cd `pwd`' && rm -rf .",
            "eval 'cd /tmp/x*' && rm -rf .",
            "eval 'cd /tmp >'; rm -rf .",
            "eval 'cd /tmp <'; rm -rf .",
            "eval 'cd /tmp > <'; rm -rf .",
            "(cd /tmp && true); rm -rf .",
            "(true; cd /tmp; true); rm -rf .",
            "if false; then cd /tmp; fi; rm -rf .",
            "if false; then true; cd /tmp; fi; rm -rf .",
            "false && { true; cd /tmp; }; rm -rf .",
            "{ true; cd /tmp; } | cat; rm -rf .",
            "f() { true; cd /tmp; }; rm -rf .",
            "sh -c 'pushd /tmp; rm -rf .'",
            "sh -c 'builtin cd /tmp; rm -rf .'",
            "sh -c 'time cd /tmp; rm -rf .'",
            "cd /tmp | rm -rf .",
            "cd /tmp & rm -rf .",
            "cd /nonexistent || rm -rf .",
            "false && cd /tmp; rm -rf .",
        ] {
            assert_eq!(
                shell_verdict(
                    bad_head,
                    Some(&spaced_ws),
                    std::slice::from_ref(&root),
                    None
                ),
                Some(Catastrophe::Proven(REASON)),
                "quoted non-cd word must not move floor cwd: {bad_head}"
            );
        }
        // Plain `eval cd` and `&&`-chained `cd` move cwd reliably for later
        // commands in the same `&&` chain and must not false-block.
        for safe_move in [
            "eval cd /tmp/build && rm -rf .",
            "mkdir -p /tmp/build && cd /tmp/build && rm -rf .",
        ] {
            assert_eq!(
                shell_verdict(
                    safe_move,
                    Some(&spaced_ws),
                    std::slice::from_ref(&root),
                    None
                ),
                None,
                "guaranteed cd in && chain must not trigger workspace catastrophe: {safe_move}"
            );
        }
        // `cd >!"..."` has its target glued to the redirect in both zsh and bash,
        // so `cd` goes home rather than entering the redirected path.
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let glued_bang = format!(r#"cd >!"{}" && rm -rf ."#, spaced_ws.display());
        assert_eq!(
            shell_verdict(
                &glued_bang,
                Some(&outside),
                std::slice::from_ref(&root),
                Some(&home)
            ),
            None,
        );
    }
}
