use super::Catastrophe;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::LazyLock;

mod arguments;
mod braces;
mod changes;
mod commands;
mod conditions;
mod flow;
mod folder;
mod given;
mod guesses;
mod handed;
mod later;
mod live_segments;
mod loops;
mod operations;
mod outline;
mod parts;
mod passed;
mod python_blocks;
mod python_targets;
mod repeats;
mod rsync;
mod shifts;
mod unread;
mod variables;
mod words;
mod worlds;
mod wrapped;

use arguments::{Arguments, View};
pub(super) use braces::expanded_word as brace_expanded_word;
use conditions::{Conditions, Runs};
use flow::{Decisions, Flow, Outcome, Status};
use later::{Feeds, Script};
use live_segments::{Input, LiveSegment};
pub(super) use operations::names_command;
use outline::{Function, Outline};
use parts::{Change, Changes, Lead, Part};
use shifts::{Plan, Planned};
use variables::older::{self, Choice};
use variables::Variables;
pub(super) use words::{with_unread_as_words, OUTPUT as HELD_OUTPUT};
use worlds::{Outcomes, Worlds};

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

pub const REASON: &str =
    "a command that deletes a Lucidos workspace (only the gateway may do that, \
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
    concern_of(&scan, cwd, &registered_roots())
}

fn concern_of(scan: &TargetScan<'_>, cwd: Option<&Path>, roots: &[PathBuf]) -> String {
    if let Some(target) = scan
        .targets
        .iter()
        .find(|target| target.hits_workspace(cwd, roots))
    {
        format!(
            "it may remove `{}`, which holds a Lucidos workspace",
            unread::display(&target.path)
        )
    } else if let Some(target) = scan
        .targets
        .iter()
        .find(|target| unread::may_hold_workspace(&target.path, cwd, roots))
    {
        format!(
            "it deletes `{}`, a name the guard cannot read, beside a Lucidos workspace",
            unread::display(&target.path)
        )
    } else if scan.limit_reached {
        "it nests deeper or grows larger than the scan reads".to_string()
    } else {
        super::UNRESOLVED_CONCERN.to_string()
    }
}

/// The floor's verdict on a shell command, for the tests in `tests/`. They give
/// the registered workspaces and the home folder.
#[doc(hidden)]
pub fn floor_shell_verdict(
    command: &str,
    cwd: Option<&Path>,
    roots: &[PathBuf],
    home: Option<&Path>,
) -> Option<Catastrophe> {
    let scan = TargetScan::read(cwd, home, |scan, scope| scan.shell(command, scope, true, 0));
    judge(&scan, cwd, || roots.to_vec())
}

/// What [`concern`] says of a shell command, for the same tests.
#[doc(hidden)]
pub fn floor_shell_concern(
    command: &str,
    cwd: Option<&Path>,
    roots: &[PathBuf],
    home: Option<&Path>,
) -> String {
    let scan = TargetScan::read(cwd, home, |scan, scope| scan.shell(command, scope, true, 0));
    concern_of(&scan, cwd, roots)
}

/// The floor's verdict on Python code, for the same tests.
#[doc(hidden)]
pub fn floor_python_verdict(
    code: &str,
    cwd: Option<&Path>,
    roots: &[PathBuf],
    home: Option<&Path>,
) -> Option<Catastrophe> {
    let scan = TargetScan::read(cwd, home, |scan, scope| scan.python(code, scope, true, 0));
    judge(&scan, cwd, || roots.to_vec())
}

fn filesystem_reason(command: &str, cwd: Option<&Path>) -> Option<Catastrophe> {
    verdict(cwd, |scan, scope| scan.shell(command, scope, true, 0))
}

fn verdict(
    cwd: Option<&Path>,
    read: impl Fn(&mut TargetScan<'_>, &mut Scope),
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
            .any(|target| target.hits_workspace(cwd, &roots))
    };
    let unread = || {
        let mut targets = scan.targets.iter();
        targets.any(|target| unread::may_hold_workspace(&target.path, cwd, &roots))
    };
    if hit(true) {
        Some(Catastrophe::Proven(REASON))
    } else if scan.limit_reached || hit(false) || unread() {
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

/// A `$NAME` or `${NAME}`, with the name in group 1 or 2.
static VARIABLE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\$\{([A-Za-z_]\w*)\}|\$([A-Za-z_]\w*)").unwrap());

fn variable_name<'t>(found: &regex::Captures<'t>) -> &'t str {
    let name = found.get(1).or_else(|| found.get(2));
    name.map_or("", |name| name.as_str())
}

/// `command` with each `<(...)` and `>(...)` as the one path word the shell
/// passes for it. The path names no file, so it never matches a real folder.
fn with_process_substitutions_as_paths(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut copied = 0;
    for span in super::substitution_spans(command) {
        if span.splices || span.ambiguous || span.quoted {
            continue;
        }
        out.push_str(&command[copied..span.whole.start]);
        out.push_str("/dev/fd/process-substitution");
        copied = span.whole.end;
    }
    out.push_str(&command[copied..]);
    out
}

/// The words of `command`, with each brace list in them spelled out.
fn floor_argv(command: &str, bang_is_clobber: bool) -> Vec<super::ShellWord> {
    let words = super::argv_without_syntax(&super::shell_argv(command), bang_is_clobber);
    braces::expanded_words(words)
}

/// The words of `command`, in two readings when it holds a command output.
/// The first splits the text of each output into words, so it finds a folder
/// that text names. The second holds each output in one word, so it keeps each
/// path whole.
fn argv_readings(command: &str, bang_is_clobber: bool) -> Vec<Vec<super::ShellWord>> {
    let held = words::with_unread_as_words(command);
    let second = (held != command).then(|| floor_argv(&held, bang_is_clobber));
    std::iter::once(floor_argv(command, bang_is_clobber))
        .chain(second)
        .collect()
}

/// The paths a command with these `words` deletes or moves away.
/// [`rsync::targets`] reads rsync.
fn destructive_operands(
    words: &[super::ShellWord],
    names_nothing: impl Fn(&str) -> bool,
) -> Vec<String> {
    let refs: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
    let Some((head, args)) = removing_command(&refs) else {
        return Vec::new();
    };
    operands_of(&head, args)
        .into_iter()
        .filter(|(_, at)| at.is_none_or(|at| !names_nothing(args[at])))
        .map(|(path, _)| path)
        .collect()
}

/// The `rm`, `mv`, `trash` or `find` that `words` run, with its arguments.
fn removing_command<'a>(words: &'a [&'a str]) -> Option<(String, &'a [&'a str])> {
    super::head_candidates(words, super::LookupPolicy::KeepLookups)
        .into_iter()
        .find(|(head, _)| matches!(head.as_str(), "rm" | "mv" | "trash" | "find"))
}

/// The paths `head` deletes or moves away when it gets `args`, each with the
/// index of the argument that named it. A `find` without a folder names none.
fn operands_of(head: &str, args: &[&str]) -> Vec<(String, Option<usize>)> {
    let operands = || {
        args.iter()
            .enumerate()
            .filter(|(_, s)| !s.starts_with('-'))
            .map(|(at, s)| (s.to_string(), Some(at)))
            .collect::<Vec<_>>()
    };
    match head {
        "rm" | "trash" => operands(),
        "mv" => {
            let mut paths = operands();
            if let Some(i) = args.iter().position(|s| {
                *s == "--target-directory"
                    || (!s.starts_with("--") && s.starts_with('-') && s.ends_with('t'))
            }) {
                if let Some(dest) = args.get(i + 1) {
                    paths.retain(|(p, _)| p != *dest);
                }
            } else if !args.iter().any(|s| {
                s.starts_with("--target-directory=")
                    || (!s.starts_with("--") && s.starts_with('-') && s.contains('t'))
            }) {
                paths.pop();
            }
            paths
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
                .enumerate()
                .skip_while(|(_, s)| matches!(**s, "-L" | "-H" | "-P"))
                .take_while(|(_, s)| !s.starts_with('-') && !matches!(**s, "!" | "(" | ")"))
                .map(|(at, s)| (s.to_string(), Some(at)))
                .collect();
            let roots = if roots.is_empty() {
                vec![(".".into(), None)]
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
                        .map(|(root, at)| (format!("{root}/**/{name}"), *at))
                        .collect();
                    if let Ok(pattern) = glob::Pattern::new(name) {
                        paths.extend(
                            roots
                                .iter()
                                .filter(|(root, _)| {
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

/// Where the command that `xargs` runs stands in its `args`.
fn xargs_consumer(args: &[&str]) -> usize {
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
    i
}

fn xargs_deletes(args: &[&str]) -> bool {
    args.get(xargs_consumer(args)..)
        .is_some_and(|consumer| !consumer.is_empty() && destructive_text(&consumer.join(" ")))
}

fn destructive_text(command: &str) -> bool {
    super::shell_segment_modes(command).into_iter().any(|mode| {
        super::command_segments_mode(command, mode).any(|segment| {
            let inner = super::unwrap_shell_command_mode(&segment, mode.bang_is_clobber);
            // The caller spelled out its own braces and dropped the quotes, so
            // only the script of a nested shell still holds live ones.
            let words = if *inner == *segment {
                super::shell_argv(&inner)
            } else {
                floor_argv(&inner, mode.bang_is_clobber)
            };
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

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Target {
    path: PathBuf,
    live: bool,
    /// True when only an extra reading or a new form of Python names it, and it
    /// does not hold the home folder.
    extra: bool,
}

impl Target {
    /// INVARIANT: An extra reading reads folders that ordinary commands name.
    /// So a large folder it found is no hit until the search finds a workspace.
    fn hits_workspace(&self, cwd: Option<&Path>, roots: &[PathBuf]) -> bool {
        match search(&self.path, cwd, roots) {
            Search::Found => true,
            Search::Unfinished => !self.extra,
            Search::Nothing => false,
        }
    }
}

/// How much of a command one pass over it follows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// Variables, lists and loops, as far as their values are plain.
    Plain,
    /// Also list indexes, braces inside a list, and commands in a variable or
    /// handed to a shell as in [`handed`].
    Spelled,
    /// All of that, and the text of a `${…}` with a default or a changed value.
    /// INVARIANT: The shell may use other text, so nothing found here is live.
    Guessed,
    /// All of that, and the older value of each variable where the script may
    /// have skipped the last assignment. INVARIANT: Nothing found here is live.
    Older,
}

impl Pass {
    fn guesses(self) -> bool {
        matches!(self, Pass::Guessed | Pass::Older)
    }
}

/// Above the number of every call, so arguments a `set` gave have names of
/// their own.
const FIRST_GIVEN: usize = 1000;

/// The most tests of the arguments a scan keeps. Past it a folder that names an
/// argument may ask, though a test rules that out.
const MAX_ARGUMENT_TESTS: usize = 32;

/// Which folders a scan follows past a `cd` that the arguments of a function
/// spell, as in `run cd DIR`. The function may run that `cd` or only print it.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Folders {
    /// It moves nothing. A delete that is spelled the same way asks here.
    #[default]
    Kept,
    /// It counts as the plain `cd`. A plain delete asks here. INVARIANT: The
    /// number of these folders never makes a delete ask, so some are left out.
    SpelledOut,
}

#[derive(Clone, Default)]
struct Scope {
    folders: Folders,
    cwds: Vec<Option<PathBuf>>,
    /// The folders after the last `cd` that the arguments of the function
    /// spelled, when it was in this shell.
    cwds_after_wrapped: Option<Vec<Option<PathBuf>>>,
    /// True once a guess added a folder, so a relative delete only asks.
    guessed: bool,
    /// True once `cwds` had no room for a folder the shell may be in.
    cwds_cut: bool,
    variables: Variables,
    /// True while `PWD` surely holds what the script set it to.
    sets_folder: bool,
    /// Each body the script has given a function name so far.
    functions: Rc<BTreeMap<String, Vec<Rc<Function>>>>,
    /// The scripts the shell runs when it ends or gets a signal.
    traps: Rc<Vec<Script>>,
    /// The variables those scripts and the functions read.
    later_names: Rc<BTreeSet<String>>,
    /// The arguments this shell starts with, when it runs in a function.
    arguments: Option<View>,
    /// True in a function where an empty word surely was an empty argument.
    empties_are_arguments: bool,
    stdout_may_execute: bool,
    /// The worlds this shell runs in, for [`Pass::Older`].
    world: Worlds,
    /// True for a script that no other script started.
    is_outermost: bool,
}

impl Scope {
    /// Adds `cwds` to the folders the shell may be in. INVARIANT: Past the limit
    /// only a delete of a relative path asks, since no other depends on them.
    /// [`Rounds::AnyFolder`] leaves out the rest.
    fn add_cwds(&mut self, cwds: Vec<Option<PathBuf>>, rounds: Rounds) {
        for cwd in cwds {
            if self.cwds.contains(&cwd) {
                continue;
            }
            if self.cwds.len() >= MAX_CWDS {
                self.cwds_cut |= rounds != Rounds::AnyFolder && self.folders == Folders::Kept;
                return;
            }
            self.cwds.push(cwd);
        }
    }

    /// For a shell or a function that gets arguments of its own.
    fn forget_arguments(&mut self) {
        self.arguments = None;
        self.variables.forget_current_arguments();
    }

    fn define(&mut self, function: &Rc<Function>) {
        let bodies = self.functions.get(&function.name);
        if !bodies.is_some_and(|bodies| bodies.contains(function)) {
            let functions = Rc::make_mut(&mut self.functions);
            let bodies = functions.entry(function.name.clone()).or_default();
            bodies.push(Rc::clone(function));
            self.name_later(function.body.iter().map(|segment| segment.text.as_str()));
        }
    }

    fn name_later<'t>(&mut self, texts: impl Iterator<Item = &'t str>) {
        for name in texts.flat_map(later::variable_names) {
            if !self.later_names.contains(name) {
                Rc::make_mut(&mut self.later_names).insert(name.to_string());
            }
        }
    }
}

/// One way to read the segments of a script.
struct Reading<'o> {
    outline: &'o Outline,
    /// For each segment, whether its output is a list of paths to delete.
    into_delete: Vec<bool>,
    /// For each segment, how its output reaches a shell that runs it.
    into_shell: Vec<Option<Feeds>>,
    /// How the caller reads its loops, when this is a function body.
    called_in: Option<Rounds>,
    depth: usize,
    bang_is_clobber: bool,
    /// For each segment, the earlier test it surely comes out like.
    repeats: repeats::Leaders,
    /// True for a script that no other script started.
    is_outermost: bool,
}

impl<'o> Reading<'o> {
    /// INVARIANT: This reads each segment once, from the last to the first, so
    /// a long pipe stays cheap.
    fn new(outline: &'o Outline, depth: usize, bang_is_clobber: bool) -> Self {
        let segments = &outline.segments;
        let mut into_delete = vec![false; segments.len()];
        let mut into_shell = vec![None; segments.len()];
        for index in (1..segments.len()).rev() {
            if !segments[index - 1].piped {
                continue;
            }
            let words = floor_argv(&segments[index].text, bang_is_clobber);
            let refs: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
            let deletes = super::head_candidates(&refs, super::LookupPolicy::KeepLookups)
                .iter()
                .any(|(head, args)| {
                    matches!(head.as_str(), "xargs" | "gxargs") && xargs_deletes(args)
                });
            into_delete[index - 1] = deletes || into_delete[index];
            into_shell[index - 1] = if later::reads_script(&refs) {
                Some(Feeds::AsWritten)
            } else {
                into_shell[index].and_then(|feeds| later::hands_on(&refs, feeds))
            };
        }
        Self {
            outline,
            into_delete,
            into_shell,
            called_in: None,
            depth,
            bang_is_clobber,
            repeats: repeats::Leaders::new(),
            is_outermost: false,
        }
    }
}

/// How the output of a command reaches a deletion, the surest last.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FeedsDelete {
    Unsure,
    /// The arguments of a function surely spell the deletion.
    Spelled,
    Surely,
}

#[derive(Clone, Copy)]
struct SimpleSegmentCtx {
    feeds_delete: bool,
    feeds_shell: Option<Feeds>,
    cd_is_sure: bool,
    cd_may_be_skipped: bool,
    /// True when the shell itself does not run the command, but a child does.
    in_child: bool,
    /// True for the last command of a pipe, which only zsh runs in the shell.
    may_be_in_child: bool,
    /// How surely the shell runs it, in this shell or a child.
    runs: Runs,
    /// How the scope keeps its folders.
    keeps: Rounds,
    live: bool,
    depth: usize,
    bang_is_clobber: bool,
}

const MAX_SCAN_DEPTH: usize = 8;
/// The most folders a shell may be in at once. See [`Scope::add_cwds`].
const MAX_CWDS: usize = 32;
/// The most variable text one scope holds. The parser reads no longer script.
const MAX_FILL_BYTES: usize = super::shell_syntax::MAX_SCRIPT_BYTES;
/// The most filled text one command's words hold: each stored value once,
/// plus the script.
const MAX_READ_BYTES: usize = 2 * MAX_FILL_BYTES;

struct TargetScan<'a> {
    pass: Pass,
    /// The arguments each number in [`arguments::CURRENT`] stands for.
    views: Vec<View>,
    /// How many arguments no call gave.
    given_count: usize,
    home: Option<&'a Path>,
    /// True when the command has a form that only [`Pass::Spelled`] follows.
    needs_spelling: bool,
    /// The same for [`Pass::Guessed`].
    needs_guessing: bool,
    /// The same for [`Pass::Older`].
    needs_older: bool,
    decisions: Decisions,
    /// The worlds where a `cd` led to each folder, for [`Pass::Older`]. A folder
    /// that is not here counts in every world. INVARIANT: An entry only grows,
    /// so a folder that the shell may be in is never lost.
    folder_worlds: HashMap<PathBuf, Worlds>,
    /// The function whose repeated tests count, and those tests.
    repeats: Option<(String, repeats::Leaders)>,
    /// True once a script holds a `;&`, `;;&` or `;|`.
    falls_through: bool,
    /// How each test of the arguments comes out in a script that got none.
    without_arguments: Vec<Outcomes>,
    /// A set, since a loop deletes the same path once per word.
    targets: BTreeSet<Target>,
    limit_reached: bool,
    /// True when a command was left unread, so nothing is known about it.
    skipped_command: bool,
    /// The bytes variables may still add to the operands of this scan. Each
    /// operand keeps its own text, so a literal is never cut.
    fill_room: usize,
    /// The bytes that loops, calls and later scripts may still read.
    loop_room: usize,
    /// The functions whose bodies are being read, and their arguments.
    calls: Vec<(Rc<Function>, Option<Rc<Arguments>>)>,
    /// The bytes the arguments [`passed::folders`] reads may still take. They
    /// never spend `fill_room`, so they never cut what [`TargetScan::push`] fills.
    passed_room: usize,
    /// True while the scan reads a command that arguments spell.
    in_wrapped: bool,
    found_wrapped: bool,
    /// True once a pipe fed a deletion that arguments spell.
    feeds_spelled: bool,
    /// The bytes the commands [`commands`] fills may still take.
    command_room: usize,
    /// The bytes the text [`guesses`] works out may still take.
    guess_room: usize,
}

/// One step through the segments of a script, with its loops unrolled.
enum Step {
    Run {
        index: usize,
        /// True in each round of a loop after its first.
        repeats: bool,
    },
    /// Gives a loop variable its next value.
    Bind {
        name: String,
        value: String,
        /// True when the value is empty because an argument is.
        is_empty_argument: bool,
        /// How surely the shell runs the loop, and this round of it.
        runs: Runs,
        /// The value where each uncertain assignment ran, if that differs.
        added: Option<String>,
        /// The folders the round starts in, unless it goes on where the last
        /// one ended.
        cwds: Option<Rc<Vec<Option<PathBuf>>>>,
        /// Where these rounds start, and where the shell runs others instead.
        /// Only the first round for one choice of values holds it.
        group: Option<Rc<(Worlds, Worlds)>>,
    },
}

/// One segment as [`TargetScan::texts`] reads it.
#[derive(Clone, Copy)]
struct SegmentText<'s> {
    /// Its text, with [`folder::NAME`] for the current folder.
    text: &'s str,
    /// The arguments it sees, when the guard knows them.
    arguments: Option<&'s View>,
    /// What it does to those that the scan follows.
    step: Option<Planned>,
    in_function: bool,
    /// What stands after a pattern or a function header.
    after_lead: Option<&'s str>,
    ctx: SimpleSegmentCtx,
    rounds: Rounds,
    /// How it feeds a deletion, if it does.
    feeds: Option<FeedsDelete>,
    repeats: bool,
    /// True when it is all of the outermost script.
    is_whole_script: bool,
}

/// What reading the text of a segment found.
#[derive(Default)]
struct TextRead {
    /// The loop it opens.
    rounds: Option<loops::Rounds>,
    moves: bool,
    trap_input_changed: bool,
    /// The folders a `cd` left in [`Rounds::AnyFolder`].
    gone: Vec<Option<PathBuf>>,
}

/// What is known of a command before [`TargetScan::outcome`] reads it.
#[derive(Clone, Copy)]
struct Known<'r> {
    decision: u32,
    /// How a test of the arguments comes out.
    result: Option<bool>,
    /// True for a `set` or a `shift`, which changes the shell itself.
    sets_arguments: bool,
    rounds: Option<&'r loops::Rounds>,
    in_function: bool,
    /// True when a pipe feeds it, so an `exit` may end only a child shell.
    is_fed: bool,
}

/// The rounds of a loop for one choice of values.
struct Group {
    rounds: loops::Rounds,
    worlds: Option<Rc<(Worlds, Worlds)>>,
}

/// The folders [`Rounds::AnyFolder`] left at a `cd` that surely ran: one entry
/// for the script itself, then one for each part of it that is still open. They
/// come back once that is no longer sure.
struct LeftFolders(Vec<Left>);

#[derive(Default)]
struct Left {
    in_part: Vec<Option<PathBuf>>,
    in_and_chain: Vec<Option<PathBuf>>,
}

impl Left {
    fn add(&mut self, folders: impl Iterator<Item = Option<PathBuf>>, in_and_chain: bool) {
        let list = if in_and_chain {
            &mut self.in_and_chain
        } else {
            &mut self.in_part
        };
        for folder in folders {
            if list.len() < MAX_CWDS && !list.contains(&folder) {
                list.push(folder);
            }
        }
    }

    fn take_all(&mut self) -> Vec<Option<PathBuf>> {
        let mut all = std::mem::take(&mut self.in_part);
        all.append(&mut self.in_and_chain);
        all
    }

    fn all(mut self) -> Vec<Option<PathBuf>> {
        self.take_all()
    }
}

impl LeftFolders {
    fn new() -> Self {
        Self(vec![Left::default()])
    }

    /// The folders that come back at `changes`.
    fn returning(&mut self, changes: &[Change]) -> Vec<Option<PathBuf>> {
        let mut back = Vec::new();
        for change in changes {
            match change {
                Change::Opened(_) => self.0.push(Left::default()),
                Change::Closed(_) => back.extend(self.0.pop().map(Left::all)),
                Change::NextBranch => back.extend(self.0.last_mut().map(Left::take_all)),
            }
        }
        back.into_iter().flatten().collect()
    }
}

/// How a loop reads the `cd` steps of its body.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rounds {
    /// Each round starts in the folders the loop started in. A `cd` in it may
    /// be skipped.
    Apart,
    /// Each round starts where the one before it ended, and each `cd` runs.
    InTurn,
    /// Each round starts in every folder an earlier one may have reached. Any
    /// `cd` may fail or be skipped, so what this finds proves nothing. A `cd`
    /// that surely ran leaves the old folders until [`LeftFolders`] returns them.
    AnyFolder,
}

impl<'a> TargetScan<'a> {
    /// The plain reading of a command, with what each extra reading adds. A
    /// function that runs its arguments gets one more plain reading.
    fn read(
        cwd: Option<&Path>,
        home: Option<&'a Path>,
        read: impl Fn(&mut Self, &mut Scope),
    ) -> Self {
        let mut scan = Self::read_once(Pass::Plain, Folders::Kept, cwd, home, &read);
        if scan.found_wrapped {
            let mut spelled = Self::read_once(Pass::Plain, Folders::SpelledOut, cwd, home, &read);
            scan.limit_reached |= spelled.limit_reached;
            scan.needs_spelling |= spelled.needs_spelling;
            scan.needs_guessing |= spelled.needs_guessing;
            scan.needs_older |= spelled.needs_older;
            scan.targets.append(&mut spelled.targets);
        }
        if scan.needs_spelling {
            let spelled = Self::read_once(Pass::Spelled, Folders::Kept, cwd, home, &read);
            // Only this reading knows the command that a `set` gave.
            let is_new = spelled.found_wrapped && (!scan.found_wrapped || spelled.feeds_spelled);
            scan.add_extra(spelled);
            if is_new {
                let folders = Folders::SpelledOut;
                scan.add_extra(Self::read_once(Pass::Spelled, folders, cwd, home, &read));
            }
        }
        if scan.needs_guessing {
            scan.add_extra(Self::read_once(
                Pass::Guessed,
                Folders::Kept,
                cwd,
                home,
                &read,
            ));
        }
        if scan.needs_older {
            scan.add_extra(Self::read_once(
                Pass::Older,
                Folders::Kept,
                cwd,
                home,
                &read,
            ));
        }
        scan
    }

    /// INVARIANT: An extra reading only adds folders. The limit on its values
    /// counts only when it found a deletion, so a long value given to `echo`
    /// stays clear. A command it left unread always counts.
    fn add_extra(&mut self, extra: Self) {
        self.needs_guessing |= extra.needs_guessing;
        self.needs_older |= extra.needs_older;
        let found_any = !extra.targets.is_empty();
        self.limit_reached |= extra.skipped_command || extra.limit_reached && found_any;
        for mut target in extra.targets {
            let is_known = [target.live, true].into_iter().any(|live| {
                let plain = Target {
                    path: target.path.clone(),
                    live,
                    extra: false,
                };
                self.targets.contains(&plain)
            });
            if !is_known {
                target.extra = self.may_be_ordinary(&target.path);
                self.targets.insert(target);
            }
        }
    }

    fn read_once(
        pass: Pass,
        folders: Folders,
        cwd: Option<&Path>,
        home: Option<&'a Path>,
        read: impl Fn(&mut Self, &mut Scope),
    ) -> Self {
        let mut scan = Self {
            pass,
            views: Vec::new(),
            given_count: 0,
            home,
            needs_spelling: false,
            needs_guessing: false,
            needs_older: false,
            decisions: Decisions::default(),
            folder_worlds: HashMap::new(),
            repeats: None,
            falls_through: false,
            without_arguments: Vec::new(),
            targets: BTreeSet::new(),
            limit_reached: false,
            skipped_command: false,
            fill_room: MAX_READ_BYTES,
            loop_room: loops::MAX_LOOP_BYTES,
            calls: Vec::new(),
            passed_room: MAX_READ_BYTES,
            in_wrapped: false,
            found_wrapped: false,
            feeds_spelled: false,
            command_room: commands::MAX_COMMAND_BYTES,
            guess_room: guesses::MAX_GUESS_BYTES,
        };
        let variables = Variables::new(pass != Pass::Plain);
        let mut scope = Scope {
            folders,
            cwds: vec![cwd.map(Path::to_path_buf)],
            variables: match pass {
                Pass::Older => variables.with_older(),
                _ => variables,
            },
            is_outermost: true,
            ..Scope::default()
        };
        if let Some(cwd) = cwd {
            scan.note_folder(cwd, &Worlds::always());
        }
        read(&mut scan, &mut scope);
        scan
    }

    /// Notes that a `cd` leads to `folder` in `worlds`. A function gives its
    /// caller the plain form of a folder, so that one counts there too.
    fn note_folder(&mut self, folder: &Path, worlds: &Worlds) {
        if self.pass != Pass::Older {
            return;
        }
        for folder in BTreeSet::from([folder.to_path_buf(), normalize(folder)]) {
            let known = self.folder_worlds.entry(folder);
            known.or_insert_with(Worlds::never).extend(worlds);
        }
    }

    /// The worlds where the shell may be in `cwd`.
    fn worlds_of(&self, cwd: Option<&Path>) -> Worlds {
        let known = cwd.and_then(|cwd| self.folder_worlds.get(cwd));
        known.cloned().unwrap_or_default()
    }

    /// True when `word` is empty because an argument is, so `rm`, `mv`, `trash`
    /// and `find` refuse it. INVARIANT: Any other empty variable still reads as
    /// the current folder, since a branch may have skipped what emptied it.
    fn names_nothing(&self, word: &str, scope: &Scope) -> bool {
        if word.is_empty() {
            return scope.empties_are_arguments;
        }
        let fill = || words::fill_variables(word, &scope.variables, false, 0, false);
        scope.variables.names_empty_argument(word) && fill().text.is_empty()
    }

    fn push(&mut self, operand: &str, scope: &Scope, live: bool) {
        self.push_read(operand, scope, live, false);
    }

    /// `is_new_reading` is true for a folder that needs a real find.
    fn push_read(&mut self, operand: &str, scope: &Scope, live: bool, is_new_reading: bool) {
        if let Some(path) = folder::relative(operand, folder::NAME) {
            return self.push_read(&path, scope, live, is_new_reading);
        }
        if scope.variables.is_set("PWD") && !scope.sets_folder {
            if let Some(path) = folder::relative(operand, "PWD") {
                self.push_read(&path, scope, live, is_new_reading);
            }
        }
        let room = operand.len() + self.fill_room;
        let limit = room + words::CUT_MARK_BYTES;
        let fill = words::fill_variables(operand, &scope.variables, false, limit, false);
        self.limit_reached |= fill.cut || words::may_be_any_path(&fill.text);
        self.fill_room = room.saturating_sub(fill.text.len().max(operand.len()));
        if fill.text.is_empty() && arguments::is_internal(operand) {
            return;
        }
        let operand = words::with_unread_marked(&fill.text);
        self.push_filled(&operand, scope, live, is_new_reading);
    }

    /// True unless `path` holds the home folder. No ordinary command removes
    /// the folders around that one.
    fn may_be_ordinary(&self, path: &Path) -> bool {
        self.home
            .is_none_or(|home| !normalize(home).starts_with(normalize(path)))
    }

    fn push_filled(&mut self, operand: &str, scope: &Scope, live: bool, is_new_reading: bool) {
        let live = live && !self.pass.guesses();
        let is_relative = || expand_path(operand, None, self.home).is_none();
        self.limit_reached |= scope.cwds_cut && is_relative();
        let live = live
            && self.in_wrapped == (scope.folders == Folders::SpelledOut)
            && !(scope.guessed && is_relative());
        for cwd in &scope.cwds {
            if self.worlds_of(cwd.as_deref()).and(&scope.world).is_never() {
                continue;
            }
            if let Some(path) = expand_path(operand, cwd.as_deref(), self.home) {
                let extra = is_new_reading && self.may_be_ordinary(&path);
                self.targets.insert(Target { path, live, extra });
            }
        }
    }

    /// Reads `command` as the script of a shell of its own, which inherits no
    /// trap.
    fn shell(&mut self, command: &str, scope: &mut Scope, live: bool, depth: usize) {
        if depth > MAX_SCAN_DEPTH {
            self.limit_reached = true;
            self.skipped_command = true;
            return;
        }
        scope.traps = Rc::default();
        self.falls_through |= command.contains(";&") || command.contains(";|");
        if looks_like_python(command) {
            self.python_calls(command, scope, live);
        }
        if let Some(segments) = live_segments::live_segments_mode(command, true) {
            let needs_bash = super::has_bang_redirect(command);
            let needs_posix = super::has_background_redirect(command);
            let initial_scope = (needs_bash || needs_posix).then(|| scope.clone());
            let count = segments.len();
            let outline = self.outline(segments, scope);
            self.scan_script(Reading::new(&outline, depth, true), scope, live);
            if needs_bash {
                if let Some(mut bash_scope) = initial_scope.clone() {
                    self.scan_script(Reading::new(&outline, depth, false), &mut bash_scope, live);
                }
            }
            if needs_posix {
                if let Some(mut posix_scope) = initial_scope {
                    if let Some(posix) = live_segments::live_segments_mode(command, false) {
                        if posix.len() != count {
                            let posix = self.outline(posix, &mut posix_scope);
                            self.scan_script(
                                Reading::new(&posix, depth, false),
                                &mut posix_scope,
                                live,
                            );
                        }
                    }
                }
            }
        } else {
            let modes = super::shell_segment_modes(command);
            for mode in &modes {
                let mut own_scope = (modes.len() > 1).then(|| scope.clone());
                let scope = own_scope.as_mut().unwrap_or(&mut *scope);
                let outline = self.outline(plain_segments(command, *mode), scope);
                self.scan_script(
                    Reading::new(&outline, depth, mode.bang_is_clobber),
                    scope,
                    live,
                );
            }
        }
    }

    /// The outline of `segments`, with each argument of the function they run in
    /// as a variable that `scope` gets.
    fn outline(&mut self, segments: Vec<LiveSegment>, scope: &mut Scope) -> Outline {
        let mut outline = Outline::new(segments);
        if self.pass == Pass::Older {
            outline = outline.without_pattern_pipes();
        }
        let plan = Plan::new(&outline);
        if self.pass == Pass::Plain {
            self.needs_spelling |= plan.replaces();
        } else {
            let is_followed = scope.variables.is_set(arguments::CURRENT);
            if !is_followed && plan.replaces() {
                let view = scope.arguments.clone();
                self.make_current(view, scope);
            }
            if is_followed || plan.replaces() {
                outline.arguments = Some(plan);
                return outline;
            }
        }
        let Some(start) = scope.arguments.clone() else {
            return outline;
        };
        let (outline, cut) =
            arguments::fill(outline, &start, &mut scope.variables, &mut self.loop_room);
        self.limit_reached |= cut;
        outline
    }

    /// Notes that the shell of `scope` has the arguments of `view` from here on.
    /// `None` when the guard does not know them, so they read as typed.
    fn make_current(&mut self, view: Option<View>, scope: &mut Scope) {
        let number = match view {
            Some(view) => {
                self.views.push(view);
                (self.views.len() - 1).to_string()
            }
            None => String::new(),
        };
        let variables = &mut scope.variables;
        self.limit_reached |= variables.bind(arguments::CURRENT, number, None, MAX_FILL_BYTES);
    }

    /// The arguments that `current` stands for, a value of [`arguments::CURRENT`].
    /// `None` in the list stands for those the guard does not know.
    fn views_of(&mut self, current: Option<&variables::Value>) -> Vec<Option<View>> {
        let Some(variables::Value::Text(numbers)) = current else {
            return vec![None];
        };
        if numbers.is_empty() {
            return vec![None];
        }
        let numbers = numbers.split(' ').map(|number| number.parse().ok());
        let known = numbers.map(|at: Option<usize>| self.views.get(at?).cloned());
        let known: Option<Vec<View>> = known.collect();
        // Too many `set` commands may have run to follow each.
        let known = known.unwrap_or_else(|| {
            let any = Arguments::of_any_path(self.next_number());
            vec![View::new(Rc::new(any)).unsure()]
        });
        known.into_iter().map(Some).collect()
    }

    /// A number for arguments that no call gave.
    fn next_number(&mut self) -> usize {
        self.given_count += 1;
        FIRST_GIVEN + self.given_count
    }

    /// Follows what `step` in the command `text` does to the arguments.
    fn change_arguments(&mut self, text: &str, step: Planned, scope: &mut Scope, bang: bool) {
        if step.step != shifts::Step::Replace {
            let Some(view) = scope.arguments.clone() else {
                return;
            };
            if let Some(shifted) = view.clone().after(step.step, step.is_sure) {
                if shifted != view {
                    self.make_current(Some(shifted), scope);
                }
            }
            return;
        }
        if self.pass != Pass::Older && !step.is_sure {
            self.needs_older = true;
            if !step.follows_cd {
                return self.make_current(None, scope);
            }
        }
        let mut calls = arguments::calls(text, bang).into_iter();
        let given = calls.find(|call| call.name == "set");
        let Some((given, may_be_option)) = given.and_then(arguments::Call::given_by_set) else {
            return self.make_current(None, scope);
        };
        let readings = given.readings(0, &scope.variables, &mut self.passed_room);
        self.limit_reached |= readings.is_none();
        let mut readings = readings.unwrap_or_default();
        if self.pass != Pass::Older && readings.len() > 1 {
            self.needs_older = true;
            readings.truncate(1);
        }
        let mut current = Vec::new();
        for (given, _) in readings {
            let (starts, may_keep) = if may_be_option && given.may_start_with_option() {
                given.after_options()
            } else {
                (vec![given], false)
            };
            if self.pass != Pass::Older {
                self.needs_older |= may_keep || starts.len() > 1;
                if starts.len() > 1 {
                    continue;
                }
            } else if let (true, Some(variables::Value::Text(kept))) =
                (may_keep, scope.variables.get(arguments::CURRENT, false))
            {
                current.extend(kept.split_whitespace().map(String::from));
            }
            for given in starts {
                let (given, cut) = given.kept_as(self.next_number(), &mut scope.variables);
                self.limit_reached |= cut;
                self.views.push(View::new(Rc::new(given)));
                current.push((self.views.len() - 1).to_string());
            }
        }
        let current = current.join(" ");
        let variables = &mut scope.variables;
        self.limit_reached |= variables.bind(arguments::CURRENT, current, None, MAX_FILL_BYTES);
    }

    /// Reads a whole script, then its traps as they run when it ends.
    fn scan_script(&mut self, mut reading: Reading<'_>, scope: &mut Scope, live: bool) {
        if std::mem::take(&mut scope.is_outermost) && self.pass == Pass::Older {
            let found = repeats::find(reading.outline);
            reading.repeats = found.script;
            reading.is_outermost = true;
            self.repeats = found.function;
        }
        for (end, live) in self.scan_segments(&reading, scope, live) {
            self.run_traps(&end, live, reading.depth);
        }
        self.run_traps(scope, live, reading.depth);
    }

    /// Reads the segments of a script, and in two more ways when a loop in them
    /// may move on to another folder in each round. Gives the scope each of
    /// those ways ends in, and whether it is live.
    fn scan_segments(
        &mut self,
        reading: &Reading<'_>,
        scope: &mut Scope,
        live: bool,
    ) -> Vec<(Scope, bool)> {
        let before = scope.clone();
        let mut ends = Vec::new();
        if self.scan_rounds(reading, scope, live, Rounds::Apart) {
            for (rounds, live) in [(Rounds::InTurn, live), (Rounds::AnyFolder, false)] {
                let mut scope = before.clone();
                self.scan_rounds(reading, &mut scope, live, rounds);
                ends.push((scope, live));
            }
        }
        ends
    }

    /// Reads the traps set so far with the folders and variables of `scope`.
    fn run_traps(&mut self, scope: &Scope, live: bool, depth: usize) {
        for trap in scope.traps.iter() {
            if loops::text_cost(&trap.text) > self.loop_room {
                self.limit_reached = true;
            } else {
                self.later_script(trap, scope.clone(), live, depth);
            }
        }
    }

    /// Reads `script` in `scope`, and gives the scope it ends in. `None` when it
    /// did not fit. INVARIANT: Its text comes from the budget of the loops, so
    /// many such scripts stay bounded.
    fn later_script(
        &mut self,
        script: &Script,
        mut scope: Scope,
        live: bool,
        depth: usize,
    ) -> Option<Scope> {
        let cost = loops::text_cost(&script.text);
        let Some(room) = self.loop_room.checked_sub(cost) else {
            self.limit_reached = true;
            return None;
        };
        self.loop_room = room;
        let live = live && script.certain;
        if !script.in_same_shell {
            scope.forget_arguments();
        }
        scope.empties_are_arguments &= script.empties_are_sure;
        let outer = std::mem::replace(&mut self.in_wrapped, script.wrapped);
        self.shell(&script.text, &mut scope, live, depth + 1);
        self.in_wrapped = outer;
        Some(scope)
    }

    /// Reads the text `command` gives an `eval` or a shell, and notes the traps
    /// it sets. Where it `carries`, the shell gets the variables an `eval` sets.
    /// Returns their names, or `None` when it read no such text.
    fn later(
        &mut self,
        command: &str,
        scope: &mut Scope,
        ctx: SimpleSegmentCtx,
        carries: bool,
    ) -> Option<BTreeSet<String>> {
        let bang = ctx.bang_is_clobber;
        let room = self.loop_room.min(MAX_READ_BYTES);
        let found = later::scripts(command, ctx.feeds_shell, bang, &scope.variables, room);
        self.limit_reached |= found.cut;
        let mut carried = None;
        for (nth, mut script) in found.scripts.into_iter().enumerate() {
            script.wrapped = self.in_wrapped;
            if script.in_same_shell && self.pass != Pass::Older {
                let may_set = script.text.contains('=') || script.text.contains("for ");
                self.needs_spelling |= may_set;
                self.needs_older |= may_set;
            }
            let carries = carries
                && script.in_same_shell
                && (self.pass == Pass::Older || script.certain && carried.is_none());
            let mut inner = scope.clone();
            if carries {
                inner.variables.enter_eval();
            }
            let Some(mut end) = self.later_script(&script, inner, ctx.live, ctx.depth) else {
                continue;
            };
            if !carries {
                continue;
            }
            let names = if self.pass == Pass::Older {
                let names = end.variables.leave_eval(nth, &scope.world);
                scope.variables = end.variables;
                names
            } else {
                let surely = ctx.runs == Runs::Surely;
                scope.variables.take_new(end.variables, surely)
            };
            if names.contains("PWD") {
                scope.sets_folder = end.sets_folder;
            }
            carried.get_or_insert_with(BTreeSet::new).extend(names);
        }
        let found = later::trap(command, bang, &scope.variables, room);
        self.limit_reached |= found.cut;
        for mut trap in found.scripts {
            trap.wrapped = self.in_wrapped;
            self.later_script(&trap, scope.clone(), false, ctx.depth);
            if !scope.traps.contains(&trap) {
                scope.name_later(std::iter::once(trap.text.as_str()));
                Rc::make_mut(&mut scope.traps).push(trap);
            }
        }
        carried
    }

    /// True when a later round of a loop holds a `cd`.
    fn scan_rounds(
        &mut self,
        reading: &Reading<'_>,
        scope: &mut Scope,
        live: bool,
        rounds: Rounds,
    ) -> bool {
        let Reading {
            outline,
            depth,
            bang_is_clobber,
            ..
        } = *reading;
        let segments = &outline.segments;
        let plan = outline.arguments.as_ref();
        let empties_are_arguments = scope.empties_are_arguments;
        let keeps = match reading.called_in {
            Some(Rounds::AnyFolder) => Rounds::AnyFolder,
            _ => rounds,
        };
        let follows_subshells = scope.folders == Folders::SpelledOut
            || match rounds {
                Rounds::Apart => reading.called_in.is_some(),
                Rounds::InTurn => true,
                Rounds::AnyFolder => false,
            };
        let mut moves = false;
        let mut subshells = Vec::new();
        let mut outside_values = Vec::new();
        let mut pre_and_cwds: Option<Vec<Option<PathBuf>>> = None;
        let mut left = LeftFolders::new();
        let into_delete = reading.into_delete.iter();
        let surely = Some(FeedsDelete::Surely);
        let mut feeds_delete: Vec<_> = into_delete.map(|feeds| surely.filter(|_| *feeds)).collect();
        let mut feeds_in = vec![Worlds::always(); segments.len()];
        let run = |index| Step::Run {
            index,
            repeats: false,
        };
        let mut steps: Vec<Step> = (0..segments.len()).rev().map(run).collect();
        let takes_arguments =
            plan.is_some() || segments.iter().any(|segment| segment.arguments.is_some());
        let conditions = takes_arguments.then(|| Conditions::new(outline));
        let conditions = conditions.unwrap_or_default();
        let mut results = vec![None; segments.len()];
        let around = scope.world.clone();
        let is_called = reading.called_in.is_some();
        let mut flow = (self.pass == Pass::Older)
            .then(|| Flow::new(outline, &around, &self.decisions, self.falls_through));
        // The decision of the last run of each segment.
        let mut decided = vec![0; if flow.is_some() { segments.len() } else { 0 }];
        while let Some(step) = steps.pop() {
            let (index, repeats) = match step {
                Step::Run { index, repeats } => (index, repeats),
                Step::Bind {
                    name,
                    value,
                    is_empty_argument,
                    runs,
                    added,
                    cwds,
                    group,
                } => {
                    let place = flow.as_mut().map(|flow| flow.bind_round(group.as_deref()));
                    if let Some(place) = &place {
                        scope.world.clone_from(&place.runs);
                    }
                    let runs = place.as_ref().map_or(runs, |_| Runs::Surely);
                    let choices = scope.variables.split("", &scope.world);
                    let variables = &mut scope.variables;
                    self.limit_reached |= if is_empty_argument {
                        variables.bind_empty_argument(&name, runs, MAX_FILL_BYTES)
                    } else {
                        variables.bind(&name, value, added, MAX_FILL_BYTES)
                    };
                    if let Some(place) = &place {
                        variables.collect(0, &place.runs, &Worlds::never());
                        variables.join(&choices, &place.skip);
                    }
                    if let Some(cwds) = cwds {
                        scope.cwds.clone_from(&cwds);
                    }
                    let back = left.returning(&[Change::NextBranch]);
                    scope.add_cwds(back, keeps);
                    if scope.later_names.contains(&name) {
                        self.run_traps(scope, false, depth);
                    }
                    continue;
                }
            };
            let segment = &segments[index];
            let before = follows_subshells.then(|| ShellFolders::of(scope));
            let trap_cwds = (!scope.traps.is_empty()).then(|| scope.cwds.clone());
            let mut trap_input_changed = false;
            // An `eval` here sees the arguments as they are now.
            scope.arguments.clone_from(&segments[index].arguments);
            results[index] = conditions::result(outline, index, &scope.variables);
            let prev_and = index > 0 && segments[index - 1].and_chained;
            let prev_or = index > 0 && segments[index - 1].or_chained;
            let prev_piped = index > 0 && segments[index - 1].piped;
            let mark = &outline.marks[index];
            let place = flow.as_mut().map(|flow| flow.enter(outline, index));
            if let Some(place) = &place {
                scope.world.clone_from(&place.runs);
            }
            let is_unreached = place.as_ref().is_some_and(|place| place.runs.is_never());
            let changes = &mark.changes;
            let values_before = self.values_to_restore(changes, scope);
            if let Some(function) = &mark.defines {
                scope.define(function);
            }
            // A name in the body of a function calls nothing where it stands.
            let child_scope = |scope: &Scope| {
                let mut child = scope.clone();
                child.forget_arguments();
                if mark.in_function {
                    child.functions = Rc::default();
                }
                child
            };
            let arguments = &segment.arguments;
            scope.add_cwds(left.returning(&changes.before), keeps);
            if rounds == Rounds::Apart && prev_and && pre_and_cwds.is_none() {
                pre_and_cwds = Some(scope.cwds.clone());
            }
            let runs_in_doubt = segment.piped
                || segment.backgrounded
                || prev_piped
                || prev_or
                || mark.open_at_command > 0;
            if segment.piped && !is_unreached {
                if self.pass == Pass::Plain {
                    let next = segments.get(index + 1);
                    let names_xargs = next.is_some_and(|next| next.text.contains("xargs"));
                    self.needs_spelling |= names_xargs && !scope.functions.is_empty();
                } else if !prev_piped {
                    let mut ahead = child_scope(scope);
                    ahead.variables = scope.variables.clone();
                    self.pipe_feeds(reading, index, &ahead, &mut feeds_delete, &mut feeds_in);
                }
            }
            let feeds = feeds_delete[index];
            let bodies = super::substitution_bodies(&segment.text);
            for body in bodies.into_iter().filter(|_| !is_unreached) {
                let mut child = child_scope(scope);
                if plan.is_some() && !mark.in_function {
                    child.variables = scope.variables.clone();
                }
                child.stdout_may_execute = true;
                child.arguments.clone_from(arguments);
                self.shell(body, &mut child, live, depth + 1);
            }
            let next = segments.get(index + 1);
            let opens = |change: &Change| matches!(change, Change::Opened(_));
            let joins_last = !changes.before.iter().any(opens);
            let in_and_chain = segment.and_chained || joins_last && prev_and;
            let joins_other =
                segment.piped || segment.backgrounded || prev_and || prev_or || prev_piped;
            let cd_may_not_run = changes.negated
                || segment.piped
                || segment.backgrounded
                || joins_last && (prev_or || prev_piped);
            let cd_is_sure = match rounds {
                Rounds::Apart => false,
                Rounds::InTurn => true,
                Rounds::AnyFolder if cd_may_not_run => false,
                Rounds::AnyFolder if segment.or_chained => next.is_some_and(ends_round),
                Rounds::AnyFolder => in_and_chain,
            };
            let cd_may_be_skipped =
                rounds == Rounds::AnyFolder || segment.or_chained || runs_in_doubt;
            let runs = if self.pass == Pass::Older {
                // Its worlds say where it runs.
                Runs::Surely
            } else if conditions.rule_out(index, &results) {
                Runs::Never
            } else if joins_other || mark.open_at_command > 0 {
                Runs::Maybe
            } else {
                Runs::Surely
            };
            let ctx = SimpleSegmentCtx {
                feeds_delete: feeds.is_some(),
                feeds_shell: reading.into_shell[index],
                cd_is_sure,
                cd_may_be_skipped,
                in_child: segment.piped || segment.backgrounded,
                may_be_in_child: joins_last && prev_piped,
                runs,
                keeps,
                live,
                depth,
                bang_is_clobber,
            };
            let after_lead = match &changes.lead {
                Lead::Until(at) if !mark.in_function => Some(&segment.text[*at..]),
                _ => None,
            };
            let written = feeds.and_then(|_| folder::written(&segment.text));
            let named = self.with_folder_named(written.unwrap_or(&segment.text), scope);
            let named_lead = after_lead.and_then(|text| self.with_folder_named(text, scope));
            let segment_text = named.as_deref().unwrap_or(&segment.text);
            let after_lead = named_lead.as_deref().or(after_lead);
            let step = plan.and_then(|plan| plan.steps[index]);
            let follows_arguments = plan.is_some()
                && !mark.in_function
                && (step.is_some_and(|step| step.step != shifts::Step::Replace)
                    || arguments::may_be_read_in(segment_text));
            let choice_text = if follows_arguments {
                Cow::Owned(format!("{segment_text} ${}", arguments::CURRENT))
            } else {
                Cow::Borrowed(segment_text)
            };
            let choices = match &place {
                Some(_) if is_unreached => Vec::new(),
                // Only a call runs a body, so where it stands only the newest
                // values count there.
                Some(place) if mark.in_function => scope.variables.split("", &place.runs),
                Some(place) => scope.variables.split(&choice_text, &place.runs),
                None => vec![Choice::only(Worlds::always())],
            };
            let mut ways = Vec::with_capacity(choices.len());
            for (at, choice) in choices.iter().enumerate() {
                if !follows_arguments {
                    ways.push((at, choice, None));
                    continue;
                }
                let current = choice.picked(arguments::CURRENT);
                let current = current.or_else(|| scope.variables.get(arguments::CURRENT, false));
                let views = self.views_of(current);
                ways.extend(views.into_iter().map(|view| (at, choice, view)));
            }
            let is_shifting = plan.is_some_and(|plan| plan.in_shifting_loop[index]);
            let cwds_before = (ways.len() > 1).then(|| scope.cwds.clone());
            let mut cwds_after = Vec::new();
            let mut outcome = None;
            let mut groups = Vec::new();
            if place.is_some() {
                let leader = reading.repeats.get(index).copied().flatten();
                decided[index] = leader.map_or_else(|| self.decisions.next(), |at| decided[at]);
            }
            let is_only_way = ways.len() == 1;
            for (at, choice, view) in ways {
                if place.is_some() {
                    scope.variables.choose(choice);
                    scope.world.clone_from(&choice.world);
                }
                let view = view.map(|view| if is_shifting { view.unsure() } else { view });
                let mut filled = None;
                let mut filled_lead = None;
                let mut result = results[index];
                if follows_arguments {
                    scope.arguments.clone_from(&view);
                    scope.empties_are_arguments = view
                        .as_ref()
                        .map_or(empties_are_arguments, View::empties_are_sure);
                }
                if let Some(view) = &view {
                    let mut fill = |text: &str| {
                        let (text, cut) = arguments::named(text, view, &mut scope.variables);
                        self.limit_reached |= cut;
                        text
                    };
                    filled = Some(fill(segment_text));
                    filled_lead = after_lead.map(fill);
                    let text = filled.as_deref().unwrap_or(segment_text);
                    result = conditions::result_with(outline, index, text, view, &scope.variables);
                    if is_only_way {
                        results[index] = result;
                    }
                }
                let feeds = feeds.filter(|_| !choice.world.and(&feeds_in[index]).is_never());
                let ctx = SimpleSegmentCtx {
                    feeds_delete: feeds.is_some(),
                    ..ctx
                };
                let text = SegmentText {
                    text: filled.as_deref().unwrap_or(segment_text),
                    arguments: view.as_ref().or(segment.arguments.as_ref()),
                    step,
                    in_function: mark.in_function,
                    after_lead: filled_lead.as_deref().or(after_lead),
                    ctx,
                    rounds,
                    feeds,
                    repeats,
                    is_whole_script: reading.is_outermost && segments.len() == 1,
                };
                if let Some(cwds) = &cwds_before {
                    scope.cwds.clone_from(cwds);
                }
                let read = self.texts(text, scope);
                moves |= read.moves;
                trap_input_changed |= read.trap_input_changed;
                if let Some(left) = left.0.last_mut() {
                    left.add(read.gone.into_iter(), in_and_chain);
                }
                let mut group = read.rounds.map(|rounds| Group {
                    rounds,
                    worlds: None,
                });
                if place.is_some() {
                    let command = flow::command_of(outline, index);
                    let command = command.map(|text| match &view {
                        Some(view) => {
                            Cow::Owned(arguments::named(text, view, &mut scope.variables).0)
                        }
                        None => Cow::Borrowed(text),
                    });
                    let known = Known {
                        decision: decided[index],
                        result,
                        sets_arguments: step.is_some(),
                        rounds: group.as_ref().map(|group| &group.rounds),
                        in_function: is_called || mark.in_function,
                        is_fed: prev_piped,
                    };
                    let came = command.map(|text| self.outcome(&text, scope, choice, known));
                    let failed = match &came {
                        Some((_, stays)) if ctx.in_child || ctx.may_be_in_child => {
                            stays.clone().or(&choice.world)
                        }
                        Some((_, stays)) => stays.clone(),
                        None => Worlds::never(),
                    };
                    scope.variables.collect(at, &choice.world, &failed);
                    let came = came.map(|(came, _)| came);
                    if let (Some(group), Some(Outcome::Ran(status))) = (&mut group, &came) {
                        group.worlds = Some(Rc::new((status.passed.clone(), Worlds::never())));
                    }
                    outcome = match (outcome, came) {
                        (Some(Outcome::Ran(all)), Some(Outcome::Ran(came))) => {
                            Some(Outcome::Ran(all.or(&came)))
                        }
                        (_, came) => came,
                    };
                }
                groups.extend(group);
                if cwds_before.is_some() {
                    cwds_after.append(&mut scope.cwds);
                }
            }
            if cwds_before.is_some() {
                scope.add_cwds(cwds_after, keeps);
            }
            scope.empties_are_arguments = empties_are_arguments;
            if let (Some(flow), Some(place)) = (&mut flow, &place) {
                scope.variables.join(&choices, &place.skip);
                scope.world.clone_from(&place.runs);
                if is_unreached {
                    outcome =
                        flow::command_of(outline, index).map(|_| Outcome::Ran(Status::never()));
                }
                self.tie_test(outline, index, decided[index], scope);
                flow.leave(outline, index, outcome);
            }
            scope.add_cwds(left.returning(&changes.after), keeps);
            if !segment.and_chained {
                scope.add_cwds(pre_and_cwds.clone().unwrap_or_default(), keeps);
                if let Some(left) = left.0.last_mut() {
                    scope.add_cwds(std::mem::take(&mut left.in_and_chain), keeps);
                }
            }
            for input in segment.inputs.iter().filter(|_| !is_unreached) {
                match input {
                    Input::Shell(body) => {
                        self.shell(body, &mut child_scope(scope), live, depth + 1)
                    }
                    Input::Python(body) => self.python(body, scope, live, depth + 1),
                    Input::Uncertain(body) => {
                        self.shell(body, &mut child_scope(scope), false, depth + 1)
                    }
                    Input::Data { body, written } if *written || scope.stdout_may_execute => {
                        self.shell(body, &mut child_scope(scope), false, depth + 1);
                    }
                    Input::Data { .. } => {}
                }
            }
            if let Some(before) = before {
                // Zsh runs the last command of a pipe in the shell itself, and a
                // part it opens goes on. So `Apart` keeps the folder.
                let in_child = rounds == Rounds::InTurn
                    && (segment.piped || segment.backgrounded || prev_piped);
                if in_child {
                    before.clone().give_back(scope);
                }
                leave_subshells(
                    changes.all(),
                    before,
                    scope,
                    &mut pre_and_cwds,
                    &mut subshells,
                );
            }
            restore_values(changes.all(), values_before, scope, &mut outside_values);
            if !segment.and_chained {
                scope.add_cwds(pre_and_cwds.take().unwrap_or_default(), keeps);
            }
            trap_input_changed |= trap_cwds.is_some_and(|cwds| cwds != scope.cwds);
            if trap_input_changed {
                self.run_traps(scope, false, depth);
            }
            if !groups.is_empty() {
                let cwds = (rounds == Rounds::Apart).then(|| Rc::new(scope.cwds.clone()));
                let at = (index, repeats);
                let opens_only_it =
                    mark.open_at_command == 1 && changes.before == [Change::Opened(Part::Loop)];
                let runs = match runs {
                    Runs::Maybe if !joins_other && opens_only_it => Runs::Surely,
                    runs => runs,
                };
                self.unroll(groups, at, (cwds, runs), outline, &mut steps);
            }
        }
        scope.world = around;
        moves
    }

    /// `text` with [`folder::NAME`] for the current folder, and that name set to
    /// it. `None` when it does not name the folder.
    fn with_folder_named(&mut self, text: &str, scope: &mut Scope) -> Option<String> {
        let runs_program = !scope.functions.contains_key("pwd");
        // Past a `cd`, what the script set `PWD` to still counts beside the folder.
        let is_set = scope.variables.is_set("PWD");
        self.needs_older |= is_set && !scope.sets_folder && text.contains("PWD");
        let reads_variable = !is_set || self.pass == Pass::Older && !scope.sets_folder;
        let named = folder::named(text, runs_program, reads_variable)?;
        let mut folders: Vec<(String, Worlds)> = Vec::new();
        for cwd in &scope.cwds {
            let worlds = self.worlds_of(cwd.as_deref());
            let cwd = cwd.as_ref().map(|cwd| normalize(cwd).display().to_string());
            let cwd = cwd.unwrap_or_else(|| words::ANY_NAME.to_string());
            match folders.iter_mut().find(|(known, _)| *known == cwd) {
                Some((_, known)) => known.extend(&worlds),
                None => folders.push((cwd, worlds)),
            }
        }
        if scope.cwds_cut {
            folders = vec![(words::ANY_PATH.to_string(), Worlds::always())];
        } else if folders.len() != 1 && self.pass != Pass::Older {
            self.needs_older = true;
            folders = vec![(words::ANY_NAME.to_string(), Worlds::always())];
        }
        scope.variables.hold_folders(folder::NAME, folders);
        Some(named)
    }

    /// Reads the text of one segment, with each variable as it is now.
    fn texts(&mut self, read: SegmentText<'_>, scope: &mut Scope) -> TextRead {
        let SegmentText {
            text: whole,
            arguments,
            step,
            in_function,
            after_lead,
            ctx,
            rounds,
            feeds,
            repeats,
            is_whole_script,
        } = read;
        let starts_script = is_whole_script && starts_with_shell(whole);
        let SimpleSegmentCtx {
            live,
            depth,
            bang_is_clobber,
            cd_is_sure,
            ..
        } = ctx;
        // A name in the body of a function calls nothing where it stands.
        let child_scope = |scope: &Scope| {
            let mut child = scope.clone();
            child.forget_arguments();
            if in_function {
                child.functions = Rc::default();
            }
            child
        };
        let last = after_lead.unwrap_or(whole);
        let carries = self.pass != Pass::Plain
            && !in_function
            && last.contains("eval")
            && !(wrapped::runs_arguments(last, bang_is_clobber) && starts_surely(scope));
        let mut found = TextRead::default();
        let guesses_before = scope.variables.guesses().len();
        let mut header = None;
        for (text, is_whole) in
            std::iter::once((whole, true)).chain(after_lead.map(|text| (text, false)))
        {
            let given = scope.variables.arguments().filter(|_| arguments.is_none());
            let typed = given::with_arguments_named(text, given);
            let typed = self.as_run(&typed, bang_is_clobber);
            let text = &*self.with_guesses(&typed, scope, ctx.runs);
            let inner = self.script_in(text, bang_is_clobber);
            let list = arguments.map(View::list_name);
            header = header.or_else(|| loops::header(&inner, bang_is_clobber, list.as_deref()));
            if *inner != *text {
                let mut child = child_scope(scope);
                child.is_outermost = starts_script;
                if !self.wrapped_scripts(text, &child, ctx) {
                    child.variables = child.variables.with_arguments(None);
                    self.shell(&inner, &mut child, live, depth + 1);
                }
                continue;
            }
            if in_function {
                self.filled_commands(text, &child_scope(scope), ctx);
            } else {
                self.filled_commands(text, scope, ctx);
            }
            if is_whole {
                let words = if carries {
                    AssignedIn::BeforeEval
                } else {
                    AssignedIn::Command
                };
                found.trap_input_changed |= self.assign(text, scope, ctx.runs, words);
            }
            let here = (rounds == Rounds::AnyFolder && cd_is_sure).then(|| scope.cwds.clone());
            found.moves |=
                repeats && super::cd_destination_in_floor(text, bang_is_clobber).is_some();
            // A doubt about what reads the pipe is no doubt about `text`.
            let live = live && feeds != Some(FeedsDelete::Unsure);
            let outer = self.in_wrapped;
            self.in_wrapped |= feeds == Some(FeedsDelete::Spelled);
            self.simple(text, scope, SimpleSegmentCtx { live, ..ctx });
            self.in_wrapped = outer;
            if !in_function && is_whole == after_lead.is_none() {
                if let Some(step) = step.filter(|_| ctx.runs != Runs::Never) {
                    self.change_arguments(text, step, scope, bang_is_clobber);
                }
                let is_wrapped = wrapped::runs_arguments(text, bang_is_clobber);
                let mut moved = false;
                // INVARIANT: Where no written-out command is certain, the text
                // as typed counts too, so an `eval` keeps what it deletes itself.
                if !is_wrapped || !starts_surely(scope) {
                    let carried = self.later(text, scope, ctx, carries);
                    let mut names = carried.iter().flatten();
                    found.trap_input_changed |= names.any(|name| scope.later_names.contains(name));
                    if carries && (carried.is_none() || self.pass != Pass::Older) {
                        let words = AssignedIn::Eval(&carried.unwrap_or_default());
                        found.trap_input_changed |= self.assign(text, scope, ctx.runs, words);
                    }
                    moved |= self.call(text, scope, ctx);
                }
                if is_wrapped {
                    moved |= self.wrapped(text, scope, ctx);
                }
                found.moves |= moved && repeats;
            }
            if let Some(here) = here {
                let gone = here.into_iter().filter(|cwd| !scope.cwds.contains(cwd));
                found.gone.extend(gone);
            }
        }
        let made = header.map(|header| header.rounds(&scope.variables, MAX_READ_BYTES));
        found.rounds = made.map(|rounds| loops::Rounds {
            empties_are_sure: rounds.empties_are_sure && scope.empties_are_arguments,
            ..rounds
        });
        self.needs_older |= found.rounds.as_ref().is_some_and(|rounds| !rounds.surely);
        scope.variables.forget_guesses(guesses_before);
        found
    }

    /// How `command` came out where `choice` ran it, and where it ran but may
    /// have left the older value of what it sets.
    fn outcome(
        &self,
        command: &str,
        scope: &mut Scope,
        choice: &Choice,
        known: Known<'_>,
    ) -> (Outcome, Worlds) {
        let runs = &choice.world;
        let words = super::shell_argv(&with_unread_as_words(command));
        let unsure = Status::of(known.decision, runs);
        let may_fail = older::may_fail(&words, known.in_function);
        let refuses = may_fail || scope.variables.set_readonly();
        scope.variables.note_readonly(&words);
        let brought = older::is_eval(&words) && scope.variables.has_brought();
        let sets = older::sets_for_the_shell(&words) || known.sets_arguments || brought;
        let stays = if !sets {
            runs.clone()
        } else if refuses {
            unsure.failed.clone()
        } else {
            Worlds::never()
        };
        let surely = |passes: bool| {
            let status = Status::surely(runs.clone());
            if passes {
                return status;
            }
            Status {
                passed: status.failed,
                failed: status.passed,
            }
        };
        let texts: Vec<&str> = words.iter().map(|word| word.text.as_str()).collect();
        let head = texts.first().copied().unwrap_or("");
        let count = || {
            texts
                .get(1)
                .and_then(|count| count.parse().ok())
                .unwrap_or(1)
        };
        let is_own = !known.is_fed && !may_fail && !scope.functions.contains_key(head);
        let outcome = match head {
            _ if known.rounds.is_some_and(|rounds| rounds.surely) => Outcome::Ran(surely(true)),
            _ if !is_own => Outcome::Ran(unsure),
            "exit" => Outcome::Leaves,
            "return" if known.in_function => Outcome::Leaves,
            "break" | "continue" => Outcome::LeavesRound {
                loops: count(),
                ends_loop: head == "break",
            },
            "true" | ":" => Outcome::Ran(surely(true)),
            "false" => Outcome::Ran(surely(false)),
            _ if !refuses && older::surely_passes(&words) => Outcome::Ran(surely(true)),
            _ => {
                let result = known.result.or_else(|| {
                    let arguments = scope.variables.arguments();
                    conditions::result_of_arguments(command, arguments, &scope.variables)
                });
                Outcome::Ran(result.map_or(unsure, surely))
            }
        };
        (outcome, stays)
    }

    /// Notes what the test in segment `index` says of the variable it reads.
    fn tie_test(&mut self, outline: &Outline, index: usize, decision: u32, scope: &mut Scope) {
        let Some(command) = flow::command_of(outline, index) else {
            return;
        };
        if !command.starts_with('[') && !command.starts_with("test ") {
            return;
        }
        // A test that does not run fails whatever its text says.
        if flow::redirect_may_fail(command) {
            return;
        }
        // Past a `set` the script has other arguments than it got.
        let has_own = scope.variables.is_set(arguments::CURRENT);
        if !has_own && self.without_arguments.len() < MAX_ARGUMENT_TESTS {
            let result = conditions::result_without_arguments(command);
            let outcomes = result.map(|passes| match passes {
                true => Outcomes::passed(decision),
                false => Outcomes::failed(decision),
            });
            self.without_arguments.extend(outcomes);
        }
        let words = floor_argv(&with_unread_as_words(command), true);
        let Some(name) = conditions::tested_name(&words) else {
            return;
        };
        scope.variables.tie(name, decision, |variables| {
            conditions::known_result(&words, variables)
        });
    }

    /// The variables a subshell that opens in `changes` gives back when it
    /// closes. The plain reading keeps what the subshell set.
    fn values_to_restore(&mut self, changes: &Changes, scope: &Scope) -> Option<Rc<Variables>> {
        let opens = |change| change == Change::Opened(Part::Subshell);
        if !changes.all().any(opens) {
            return None;
        }
        self.needs_spelling |= scope.variables.any_set();
        (self.pass != Pass::Plain).then(|| Rc::new(scope.variables.clone()))
    }

    /// `command` in the form the shell runs it. As typed when this pass does not
    /// follow the forms in [`handed`].
    fn as_run<'t>(&mut self, command: &'t str, bang_is_clobber: bool) -> Cow<'t, str> {
        let apart = handed::with_brackets_apart(command);
        let run = match handed::shell_with_script(&apart, bang_is_clobber) {
            Some(run) => Cow::Owned(run),
            None => apart,
        };
        if self.pass == Pass::Plain {
            let script = super::split_shell_wrapper(&run, bang_is_clobber);
            let hides_script = script.is_some() && *self.script_in(&run, bang_is_clobber) == *run;
            self.needs_spelling |= *run != *command || hides_script;
            return Cow::Borrowed(command);
        }
        run
    }

    /// The script `command` gives to a shell with `-c`, or `command` itself.
    fn script_in<'t>(&self, command: &'t str, bang_is_clobber: bool) -> Cow<'t, str> {
        if self.pass == Pass::Plain {
            return super::unwrap_shell_command_mode(command, bang_is_clobber);
        }
        // A segment holds one command, so all after the script is its arguments.
        match super::split_shell_wrapper(command, bang_is_clobber) {
            // An output glued to the script would cut it short.
            Some((_, _, tail)) if tail.starts_with(['$', '`']) => {
                let held = with_unread_as_words(command);
                let script = super::split_shell_wrapper(&held, bang_is_clobber);
                script.map_or(Cow::Borrowed(command), |(_, script, _)| {
                    Cow::Owned(script.into_owned())
                })
            }
            Some((_, script, _)) => script,
            None => Cow::Borrowed(command),
        }
    }

    /// `command` with the text each `${…}` in it may stand for, or as typed when
    /// this reading does not follow those.
    fn with_guesses<'t>(
        &mut self,
        command: &'t str,
        scope: &mut Scope,
        runs: Runs,
    ) -> Cow<'t, str> {
        if !self.pass.guesses() {
            let has_guess = guesses::any_in(command);
            self.needs_guessing |= has_guess;
            self.needs_older |= has_guess && runs != Runs::Surely && command.contains('=');
            return Cow::Borrowed(command);
        }
        let room = &mut self.guess_room;
        let guessed = guesses::replaced(command, &mut scope.variables, self.home, runs, room);
        self.limit_reached |= guessed.cut;
        guessed.text
    }

    /// Reads each script `command` gives to a shell with `-c`, with the
    /// variables in it filled, and with what [`given`] adds for it. False when
    /// the guard knows none of those.
    fn wrapped_scripts(&mut self, command: &str, scope: &Scope, ctx: SimpleSegmentCtx) -> bool {
        let (home, room) = (self.home, &mut self.command_room);
        let variables = &scope.variables;
        let given = given::scripts(
            command,
            ctx.bang_is_clobber,
            variables,
            home,
            ctx.depth,
            room,
        );
        let found_any = given.as_ref().is_none_or(|given| !given.is_empty());
        if self.pass == Pass::Plain {
            self.needs_spelling |= found_any;
            return false;
        }
        self.skipped_command |= given.is_none();
        for given in given.into_iter().flatten() {
            self.limit_reached |= given.cut;
            let child = Scope {
                variables: given.variables,
                ..scope.clone()
            };
            self.read_filled(Some(given.scripts), &child, ctx);
        }
        found_any
    }

    /// Reads `command` with the variables in its command word filled, and the
    /// text it gives to `eval`.
    fn filled_commands(&mut self, command: &str, scope: &Scope, ctx: SimpleSegmentCtx) {
        if self.pass == Pass::Plain && self.needs_spelling {
            return;
        }
        let drops_empty = self.pass.guesses();
        let room = &mut self.command_room;
        let filled = commands::filled(
            command,
            ctx.bang_is_clobber,
            &scope.variables,
            drops_empty,
            room,
        );
        // A command that the arguments spell counts only where its `cd` does.
        let outer = self.in_wrapped;
        self.in_wrapped |= wrapped::runs_arguments(command, ctx.bang_is_clobber);
        self.read_filled(filled, scope, ctx);
        self.in_wrapped = outer;
    }

    /// Reads each of `filled`, or notes that an extra reading must. True when
    /// this reading follows them.
    fn read_filled(
        &mut self,
        filled: Option<Vec<Script>>,
        scope: &Scope,
        ctx: SimpleSegmentCtx,
    ) -> bool {
        if self.pass == Pass::Plain {
            self.needs_spelling |= filled.is_none_or(|filled| !filled.is_empty());
            return false;
        }
        self.skipped_command |= filled.is_none();
        for Script { text, certain, .. } in filled.into_iter().flatten() {
            let live = ctx.live && certain;
            self.shell(&text, &mut scope.clone(), live, ctx.depth + 1);
        }
        true
    }

    /// Whether each command of the pipe that starts at `first` feeds a deletion,
    /// as [`TargetScan::feeds_delete`] says, and in which worlds. INVARIANT: It
    /// reads each command once, from the last to the first, so a long pipe stays
    /// cheap.
    fn pipe_feeds(
        &mut self,
        reading: &Reading<'_>,
        first: usize,
        scope: &Scope,
        feeds: &mut [Option<FeedsDelete>],
        feeds_in: &mut [Worlds],
    ) {
        let segments = &reading.outline.segments;
        let piped = segments[first..].iter().take_while(|next| next.piped);
        let last = (first + piped.count()).min(segments.len() - 1);
        let mut later = None;
        let mut worlds = Worlds::never();
        for index in (first + 1..=last).rev() {
            let text = &segments[index].text;
            let mut scope = scope.clone();
            let choices = if self.pass == Pass::Older {
                let read = format!("{text} ${}", arguments::CURRENT);
                scope.variables.split(&read, &scope.world)
            } else {
                vec![Choice::only(Worlds::always())]
            };
            for choice in &choices {
                let mut scope = scope.clone();
                if self.pass == Pass::Older {
                    scope.variables.choose(choice);
                    scope.world.clone_from(&choice.world);
                }
                for view in self.views_of(scope.variables.get(arguments::CURRENT, false)) {
                    let mut ahead = scope.clone();
                    let filled = match &view {
                        Some(view) => arguments::named(text, view, &mut ahead.variables).0,
                        None => text.clone(),
                    };
                    let next = given::with_arguments_named(&filled, scope.variables.arguments());
                    let next = self.with_guesses(&next, &mut ahead, Runs::Maybe);
                    let found = self.feeds_delete(&next, &ahead, reading.bang_is_clobber);
                    if found.is_some() {
                        worlds.extend(&choice.world);
                    }
                    later = later.max(found);
                }
            }
            feeds[index - 1] = later;
            feeds_in[index - 1].clone_from(&worlds);
        }
    }

    /// How `command` deletes the paths a pipe gives it, if it does.
    fn feeds_delete(
        &mut self,
        command: &str,
        scope: &Scope,
        bang_is_clobber: bool,
    ) -> Option<FeedsDelete> {
        let mut found = None;
        let mut scope = Cow::Borrowed(scope);
        let mut unread = vec![(command.to_string(), FeedsDelete::Surely, 0)];
        while let Some((command, feeds, depth)) = unread.pop() {
            let words = floor_argv(&command, bang_is_clobber);
            let refs: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
            let candidates = super::head_candidates(&refs, super::LookupPolicy::KeepLookups);
            let deletes = candidates.iter().any(|(head, args)| {
                matches!(head.as_str(), "xargs" | "gxargs") && xargs_deletes(args)
            });
            if deletes {
                found = found.max(Some(feeds));
                self.feeds_spelled |= feeds == FeedsDelete::Spelled;
                continue;
            }
            if self.pass == Pass::Plain || depth >= MAX_SCAN_DEPTH {
                continue;
            }
            let least = |certain: bool, most: FeedsDelete| match certain {
                true => feeds.min(most),
                false => FeedsDelete::Unsure,
            };
            let drops_empty = self.pass.guesses();
            let room = &mut self.command_room;
            let variables = &scope.variables;
            let filled = commands::filled(&command, bang_is_clobber, variables, drops_empty, room);
            self.skipped_command |= filled.is_none();
            let filled = filled.into_iter().flatten();
            let filled = filled.map(|next| (next.text, least(next.certain, feeds), depth + 1));
            unread.extend(filled);
            let calls_function = candidates
                .iter()
                .any(|(head, _)| scope.functions.contains_key(head));
            if calls_function && (depth > 0 || command.contains("xargs")) {
                let scope = scope.to_mut();
                for (text, certain) in self.called(&command, scope, bang_is_clobber) {
                    unread.push((text, least(certain, FeedsDelete::Spelled), depth + 1));
                }
            }
        }
        found
    }

    /// The commands in each function that `command` calls which run its
    /// arguments or pass them on, written out, and whether each is certain.
    /// `scope` gets the variables they name.
    fn called(
        &mut self,
        command: &str,
        scope: &mut Scope,
        bang_is_clobber: bool,
    ) -> Vec<(String, bool)> {
        let mut found = Vec::new();
        let calls = arguments::calls(command, bang_is_clobber);
        let functions = Rc::clone(&scope.functions);
        for (name, function) in functions
            .iter()
            .flat_map(|(name, bodies)| bodies.iter().map(move |body| (name, body)))
            .filter(|(name, _)| calls.iter().any(|call| call.name == **name))
        {
            // Each call here binds names of its own in the one scope.
            let number = self.next_number();
            let readings = self.argument_readings(&calls, name, function, number, scope);
            for (arguments, is_reading_sure) in readings {
                let Some(arguments) = arguments else {
                    continue;
                };
                let cost = loops::cost(&function.body) + arguments.cost();
                let Some(room) = self.loop_room.checked_sub(cost) else {
                    self.limit_reached = true;
                    return found;
                };
                self.loop_room = room;
                scope.forget_arguments();
                scope.arguments = Some(View::new(arguments));
                let outline = self.outline(function.body.clone(), scope);
                for segment in &outline.segments {
                    let Some(view) = &segment.arguments else {
                        continue;
                    };
                    if !wrapped::runs_arguments(&segment.text, bang_is_clobber) {
                        found.push((segment.text.clone(), is_reading_sure));
                        continue;
                    }
                    let (variables, room) = (&mut scope.variables, &mut self.loop_room);
                    let (spelled, cut) = wrapped::spelled_out(&segment.text, view, variables, room);
                    self.limit_reached |= cut;
                    let spelled = spelled.into_iter();
                    found.extend(spelled.map(|one| (one.text, one.certain && is_reading_sure)));
                }
            }
        }
        found
    }

    /// Puts the body of the loop segment `index` opens on `steps` once per word
    /// of its list, for each of `groups`. INVARIANT: The rounds take their text
    /// from one budget. Past it the body is read once, with a variable the guard
    /// cannot read.
    fn unroll(
        &mut self,
        mut groups: Vec<Group>,
        (index, repeats): (usize, bool),
        (cwds, runs): (Option<Rc<Vec<Option<PathBuf>>>>, Runs),
        outline: &Outline,
        steps: &mut Vec<Step>,
    ) {
        self.limit_reached |= groups.iter().any(|group| group.rounds.cut);
        groups.retain(|group| !group.rounds.values.is_empty());
        let count: usize = groups.iter().map(|group| group.rounds.values.len()).sum();
        if count == 0 {
            return;
        }
        let first = index + 1;
        let mut end = first;
        let body_end = outline.loop_end(index);
        while end < body_end
            && matches!(steps.last(), Some(Step::Run { index, .. }) if *index == end)
        {
            steps.pop();
            end += 1;
        }
        let cost = loops::cost(&outline.segments[first..end]);
        match self.loop_room.checked_sub(cost.saturating_mul(count)) {
            Some(left) => self.loop_room = left,
            None => {
                let mut values = groups.iter().flat_map(|group| &group.rounds.values);
                let plain = values.all(|round| braces::is_plain_name(&round.value));
                let value = if plain {
                    words::ANY_NAME
                } else {
                    words::ANY_PATH
                };
                let starts = groups.iter().filter_map(|group| group.worlds.as_deref());
                let starts = starts.map(|(start, _)| start.clone());
                let start = starts.reduce(|all, start| all.or(&start));
                groups.truncate(1);
                groups[0].worlds = start.map(|start| Rc::new((start, Worlds::never())));
                groups[0].rounds.values = vec![loops::Round {
                    value: value.to_string(),
                    added: None,
                }];
            }
        }
        let starts: Vec<_> = groups.iter().map(|group| group.worlds.clone()).collect();
        for (nth, Group { rounds, worlds }) in groups.into_iter().enumerate().rev() {
            let others = starts.iter().enumerate().filter(|(other, _)| *other != nth);
            let others = others.filter_map(|(_, worlds)| worlds.as_deref());
            let others = others.fold(Worlds::never(), |all, (start, _)| all.or(start));
            let mut group = worlds.map(|worlds| Rc::new((worlds.0.clone(), others)));
            for (at, round) in rounds.values.into_iter().enumerate().rev() {
                let repeats = repeats || at > 0;
                let run = |index| Step::Run { index, repeats };
                steps.extend((first..end).rev().map(run));
                steps.push(Step::Bind {
                    name: rounds.name.clone(),
                    is_empty_argument: round.value.is_empty() && rounds.empties_are_sure,
                    runs: match runs {
                        Runs::Surely if !rounds.is_quoted => Runs::Maybe,
                        runs => runs,
                    },
                    value: round.value,
                    added: round.added,
                    cwds: cwds.clone(),
                    group: group.take_if(|_| at == 0),
                });
            }
        }
    }

    /// Reads `command` with the arguments of its function written out. True when
    /// it changed the folders. INVARIANT: The [`Folders::Kept`] never change
    /// here, so a wrapper that only prints a `cd` hides no delete.
    fn wrapped(&mut self, command: &str, scope: &mut Scope, ctx: SimpleSegmentCtx) -> bool {
        let Some(view) = scope.arguments.clone() else {
            return false;
        };
        self.found_wrapped = true;
        let room = &mut self.loop_room;
        let (commands, cut) = wrapped::spelled_out(command, &view, &mut scope.variables, room);
        self.limit_reached |= cut;
        let before = ShellFolders::of(scope);
        let cwds_cut = scope.cwds_cut;
        let mut surely = Vec::new();
        let mut guessed = Vec::new();
        let mut guess_moved = false;
        let mut after_wrapped = None;
        let outer = std::mem::replace(&mut self.in_wrapped, true);
        for spelled in commands {
            before.clone().give_back(scope);
            let is_sure = spelled.certain && !ctx.may_be_in_child;
            let ctx = SimpleSegmentCtx {
                live: ctx.live && spelled.certain,
                cd_is_sure: is_sure,
                cd_may_be_skipped: !is_sure,
                ..ctx
            };
            self.spelled(&spelled.text, scope, ctx);
            if spelled.certain {
                surely.append(&mut scope.cwds);
                after_wrapped = after_wrapped.or(scope.cwds_after_wrapped.take());
            } else {
                guess_moved |= scope.cwds != before.cwds;
                guessed.append(&mut scope.cwds);
            }
        }
        self.in_wrapped = outer;
        if ctx.in_child || scope.folders == Folders::Kept {
            before.give_back(scope);
            scope.cwds_cut = cwds_cut;
            return false;
        }
        scope.cwds.clear();
        if surely.is_empty() {
            surely.clone_from(&before.cwds);
        }
        scope.add_cwds(surely, ctx.keeps);
        scope.cwds_after_wrapped = match after_wrapped {
            Some(_) => Some(scope.cwds.clone()),
            None => before.after_wrapped,
        };
        scope.guessed |= guess_moved;
        scope.add_cwds(guessed, ctx.keeps);
        scope.cwds != before.cwds
    }

    /// Reads one command that arguments spelled.
    fn spelled(&mut self, command: &str, scope: &mut Scope, ctx: SimpleSegmentCtx) {
        let inner = super::unwrap_shell_command_mode(command, ctx.bang_is_clobber);
        if *inner != *command {
            let mut child = scope.clone();
            child.forget_arguments();
            return self.shell(&inner, &mut child, ctx.live, ctx.depth + 1);
        }
        let changes_folder = super::cd_destination_in_floor(command, ctx.bang_is_clobber).is_some();
        self.filled_commands(command, scope, ctx);
        self.simple(command, scope, ctx);
        if changes_folder {
            scope.cwds_after_wrapped = Some(scope.cwds.clone());
            return;
        }
        self.later(command, scope, ctx, false);
        self.call(command, scope, ctx);
    }

    /// Reads the body of each function that `command` calls, with the folders
    /// and variables of the call. INVARIANT: After it the caller keeps both, so
    /// a call never hides a delete. A `cd` in the body only adds a folder, but
    /// one that the arguments spell counts as a `cd` of the caller. True when
    /// the folders changed.
    fn call(&mut self, command: &str, scope: &mut Scope, ctx: SimpleSegmentCtx) -> bool {
        if scope.functions.is_empty() {
            return false;
        }
        let mut calls = arguments::calls(command, ctx.bang_is_clobber);
        calls.retain(|call| scope.functions.contains_key(&call.name));
        let words = floor_argv(command, ctx.bang_is_clobber);
        let refs: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
        let heads: BTreeSet<String> =
            super::head_candidates(&refs, super::LookupPolicy::KeepLookups)
                .into_iter()
                .map(|(head, _)| head)
                .chain(calls.iter().map(|call| call.name.clone()))
                .collect();
        let functions = Rc::clone(&scope.functions);
        let folders = scope.cwds.len();
        let mut after_wrapped = Vec::new();
        'bodies: for (name, function) in heads
            .iter()
            .filter_map(|name| functions.get(name).map(|bodies| (name, bodies)))
            .flat_map(|(name, bodies)| bodies.iter().map(move |body| (name, body)))
        {
            let depth = self.calls.len();
            let readings = self.argument_readings(&calls, name, function, depth, scope);
            for (arguments, certain) in readings {
                let live = ctx.live && certain;
                let ctx = SimpleSegmentCtx { live, ..ctx };
                if !self.call_body(function, arguments, scope, ctx, &mut after_wrapped) {
                    break 'bodies;
                }
            }
        }
        if after_wrapped.is_empty() {
            let moved = scope.cwds.len() > folders;
            scope.sets_folder &= !moved;
            return moved;
        }
        scope.sets_folder = false;
        let added = scope.cwds.split_off(folders);
        if ctx.cd_is_sure || !ctx.cd_may_be_skipped {
            scope.cwds.clear();
        }
        scope.add_cwds(after_wrapped, ctx.keeps);
        scope.add_cwds(added, ctx.keeps);
        scope.cwds_after_wrapped = Some(scope.cwds.clone());
        true
    }

    /// Each reading of the arguments that `calls` pass to `function`, and
    /// whether it is certain. A body that names none is read once, without any.
    fn argument_readings(
        &mut self,
        calls: &[arguments::Call],
        name: &str,
        function: &Function,
        depth: usize,
        scope: &Scope,
    ) -> Vec<(Option<Rc<Arguments>>, bool)> {
        let mut readings: Vec<(Option<Rc<Arguments>>, bool)> = Vec::new();
        if function.names_arguments {
            for call in calls.iter().filter(|call| call.name == name) {
                let Some(found) = call.readings(depth, &scope.variables, &mut self.passed_room)
                else {
                    self.limit_reached = true;
                    continue;
                };
                for (arguments, certain) in found {
                    let arguments = Some(Rc::new(arguments));
                    if !readings.contains(&(arguments.clone(), certain)) {
                        readings.push((arguments, certain));
                    }
                }
            }
        }
        if readings.is_empty() {
            readings.push((None, true));
        }
        readings
    }

    /// True when the body of `function` with `arguments` is being read. A
    /// function may call itself once more with other arguments.
    fn is_open(&self, function: &Rc<Function>, arguments: Option<&Arguments>) -> bool {
        let mut open = self
            .calls
            .iter()
            .filter(|(call, _)| Rc::ptr_eq(call, function));
        match (open.next(), open.next(), arguments) {
            (None, ..) => false,
            (Some((_, Some(outer))), None, Some(inner)) => outer.pass_the_same(inner),
            _ => true,
        }
    }

    /// Reads one body for [`TargetScan::call`]. Adds the folders after a `cd`
    /// that its arguments spell to `after_wrapped`. False when the scan reached
    /// its limit there.
    fn call_body(
        &mut self,
        function: &Rc<Function>,
        arguments: Option<Rc<Arguments>>,
        scope: &mut Scope,
        ctx: SimpleSegmentCtx,
        after_wrapped: &mut Vec<Option<PathBuf>>,
    ) -> bool {
        if self.is_open(function, arguments.as_deref()) {
            return true;
        }
        let cost = loops::cost(&function.body)
            + arguments.as_ref().map_or(0, |arguments| arguments.cost())
            + scope.arguments.as_ref().map_or(0, View::cost);
        let room = self.loop_room.checked_sub(cost);
        let Some(room) = room.filter(|_| ctx.depth < MAX_SCAN_DEPTH) else {
            self.limit_reached = true;
            return false;
        };
        self.loop_room = room;
        let mut body_scope = scope.clone();
        body_scope.empties_are_arguments = arguments
            .as_ref()
            .is_some_and(|arguments| arguments.empties_are_sure());
        body_scope.forget_arguments();
        body_scope.arguments = arguments.clone().map(View::new);
        body_scope.cwds_after_wrapped = None;
        let outline = self.outline(function.body.clone(), &mut body_scope);
        self.calls.push((Rc::clone(function), arguments));
        let repeats = self.repeats.iter().find(|(name, _)| *name == function.name);
        let repeats = repeats.map(|(_, leaders)| leaders.clone());
        let is_same = |leaders: &repeats::Leaders| leaders.len() == outline.segments.len();
        let reading = Reading {
            called_in: Some(ctx.keeps),
            repeats: repeats.filter(is_same).unwrap_or_default(),
            ..Reading::new(&outline, ctx.depth + 1, ctx.bang_is_clobber)
        };
        self.scan_segments(&reading, &mut body_scope, ctx.live);
        self.calls.pop();
        scope.functions = body_scope.functions;
        scope.traps = body_scope.traps;
        scope.later_names = body_scope.later_names;
        scope.cwds_cut |= body_scope.cwds_cut;
        scope.guessed |= body_scope.guessed;
        after_wrapped.extend(body_scope.cwds_after_wrapped.into_iter().flatten());
        // A `cd "$X"` leads nowhere the guard can name. A folder counts as
        // the one it is, so repeated calls that come back add none.
        let moved = body_scope.cwds.into_iter().flatten();
        let moved: Vec<_> = moved
            .filter(|cwd| !cwd.to_string_lossy().contains(['$', '`']))
            .map(|cwd| Some(normalize(&cwd)))
            .filter(|cwd| {
                !scope
                    .cwds
                    .iter()
                    .flatten()
                    .any(|had| Some(normalize(had)) == *cwd)
            })
            .collect();
        scope.add_cwds(moved, ctx.keeps);
        true
    }

    /// Takes in the variables that the words `of` a `command` set. True when a
    /// trap or a function reads one of them.
    fn assign(&mut self, command: &str, scope: &mut Scope, runs: Runs, of: AssignedIn<'_>) -> bool {
        // A plain word split would cut `NAME=$(a b)` at its first space.
        let literal = words::with_literal_dollars(command);
        let marked = words::with_split_references(&words::with_unread_as_words(&literal));
        let mut words = super::shell_argv(&marked);
        of.select(&mut words);
        let mut cut = false;
        let assigned = scope.variables.read(
            &words,
            MAX_FILL_BYTES,
            runs,
            &mut |value, variables, with_added, room, list_word| {
                words::filled_for_storage(value, variables, with_added, room, list_word, &mut cut)
            },
        );
        self.limit_reached |= cut || assigned.overflowed;
        self.needs_spelling |= assigned.needs_spelling;
        let may_stay = |words| {
            runs != Runs::Surely
                || older::may_fail(words, false)
                || !older::sets_for_the_shell(words)
        };
        self.needs_older |= assigned.any() && may_stay(&words) || older::makes_readonly(&words);
        let mut names = words
            .iter()
            .filter_map(|word| word.text.split_once('='))
            .map(|(name, _)| name.strip_suffix('+').unwrap_or(name));
        if names.clone().any(|name| name == "PWD") {
            scope.sets_folder |= runs == Runs::Surely
                && older::sets_for_the_shell(&words)
                && !older::may_fail(&words, false);
        }
        names.any(|name| scope.later_names.contains(name))
    }

    fn simple(&mut self, command: &str, scope: &mut Scope, ctx: SimpleSegmentCtx) {
        let argv = super::shell_argv(command);
        if argv.first().is_some_and(|w| w.text == "exec") && command.contains('>') {
            scope.stdout_may_execute = true;
        }
        let typed = if self.pass == Pass::Plain {
            Cow::Borrowed(command)
        } else {
            Cow::Owned(words::with_literal_dollars(command))
        };
        if let Some(floor_cd) = super::cd_destination_in_floor(&typed, ctx.bang_is_clobber) {
            let floor_cd = if ctx.cd_is_sure {
                floor_cd.into_certain()
            } else if ctx.cd_may_be_skipped {
                floor_cd.into_conditional()
            } else {
                floor_cd
            };
            let (destination, certain) = match &floor_cd {
                super::FloorCd::Certain(destination) => (destination, true),
                super::FloorCd::Conditional(destination) => (destination, false),
            };
            let destination = &*self.filled_folder(destination, scope);
            let mut moved = Vec::with_capacity(scope.cwds.len());
            for cwd in &scope.cwds {
                let worlds = self.worlds_of(cwd.as_deref()).and(&scope.world);
                if worlds.is_never() {
                    continue;
                }
                let path = expand_path(destination, cwd.as_deref(), self.home);
                // `a/..` counts as the folder it is, so a loop fills no room.
                let is_plain = ctx.keeps != Rounds::AnyFolder && scope.folders == Folders::Kept;
                let path = path.map(|path| if is_plain { path } else { normalize(&path) });
                if let Some(path) = &path {
                    self.note_folder(path, &worlds);
                }
                moved.push(path);
            }
            if certain {
                scope.cwds.clear();
            }
            scope.add_cwds(moved, ctx.keeps);
            scope.sets_folder = false;
            return;
        }
        for code in python_command_code(&argv) {
            self.python(&code, scope, ctx.live, ctx.depth + 1);
        }
        let command_paths = with_process_substitutions_as_paths(command);
        let mut operands: Vec<String> = argv_readings(&command_paths, ctx.bang_is_clobber)
            .iter()
            .flat_map(|words| destructive_operands(words, |word| self.names_nothing(word, scope)))
            .collect();
        let fed = if ctx.feeds_delete {
            argv_readings(command, ctx.bang_is_clobber)
        } else {
            Vec::new()
        };
        for mut words in fed {
            let refs: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
            let heads = super::head_candidates(&refs, super::LookupPolicy::KeepLookups);
            if heads.iter().any(|(head, _)| head == "find") {
                words.push(super::ShellWord {
                    text: "-delete".into(),
                    ..super::ShellWord::default()
                });
                operands.extend(destructive_operands(&words, |word| {
                    self.names_nothing(word, scope)
                }));
            } else {
                if heads
                    .iter()
                    .any(|(head, args)| head == "ls" && args.iter().all(|w| w.starts_with('-')))
                {
                    operands.push(".".into());
                }
                operands.extend(
                    refs.iter()
                        .skip(1)
                        .filter(|w| !w.starts_with('-'))
                        .map(|w| w.to_string()),
                );
            }
        }
        for operand in operands {
            self.push(&operand, scope, ctx.live);
        }
        let passed = passed::folders(
            command,
            ctx.bang_is_clobber,
            ctx.feeds_delete,
            &scope.variables,
            &mut self.passed_room,
        );
        self.limit_reached |= passed.is_none();
        for (folder, certain) in passed.into_iter().flatten() {
            self.limit_reached |= words::may_be_any_path(&folder);
            self.push_filled(
                &words::with_unread_marked(&folder),
                scope,
                ctx.live && certain,
                false,
            );
        }
        let found = rsync::targets(command, ctx.bang_is_clobber, &scope.variables);
        self.limit_reached |= found.limit_reached;
        for (target, certain) in found.folders {
            self.push(&target, scope, ctx.live && certain);
        }
    }

    /// The folder a `cd` names, with each variable the command sets filled in.
    /// As typed where the guard knows none of them.
    fn filled_folder<'t>(&mut self, typed: &'t str, scope: &mut Scope) -> Cow<'t, str> {
        if let Some(path) = folder::relative(typed, folder::NAME) {
            let path = self.filled_folder(&path, scope).into_owned();
            return Cow::Owned(path);
        }
        let names: Vec<_> = VARIABLE.captures_iter(typed).collect();
        let names: Vec<_> = names.iter().map(variable_name).collect();
        if !names.iter().any(|name| scope.variables.is_set(name)) {
            return Cow::Borrowed(typed);
        }
        if self.pass == Pass::Plain {
            self.needs_spelling = true;
            return Cow::Borrowed(typed);
        }
        // Only the older values tell a skipped `+=` from one that ran.
        if self.pass != Pass::Older && names.iter().any(|name| scope.variables.is_added_to(name)) {
            self.needs_older = true;
            return Cow::Borrowed(typed);
        }
        let limit = typed.len() + MAX_FILL_BYTES;
        let fill = words::fill_variables(typed, &scope.variables, false, limit, false);
        scope.cwds_cut |= fill.cut || words::may_be_any_path(&fill.text);
        let folder = words::stored_value(&fill.text);
        if self.pass == Pass::Older {
            // A script that got no arguments reads each `$1` in it as no text.
            let tests = self.without_arguments.iter();
            let world = tests.fold(scope.world.clone(), |world, test| world.with(*test));
            let read = conditions::without_arguments(&folder).filter(|_| !world.is_never());
            return Cow::Owned(read.unwrap_or(folder));
        }
        Cow::Owned(folder)
    }

    fn python_calls(&mut self, code: &str, scope: &Scope, live: bool) {
        let found = python_targets::call_targets(code);
        self.limit_reached |= found.limit_reached;
        for target in found.paths {
            let live = live && target.certain;
            self.push_read(&target.path, scope, live, target.is_new_reading);
        }
    }

    fn python(&mut self, code: &str, scope: &Scope, live: bool, depth: usize) {
        if depth > MAX_SCAN_DEPTH {
            self.limit_reached = true;
            return;
        }
        self.python_calls(code, scope, live);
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

/// True when `segment` ends the round or the script it runs in. In a pipe or
/// in the background it ends only a child shell.
fn ends_round(segment: &LiveSegment) -> bool {
    let words = super::shell_argv(&segment.text);
    let ends = |word: &super::ShellWord| {
        matches!(word.text.as_str(), "continue" | "break" | "exit" | "return")
    };
    !segment.piped && !segment.backgrounded && words.first().is_some_and(ends)
}

/// Which words of a command [`TargetScan::assign`] reads.
#[derive(Clone, Copy)]
enum AssignedIn<'n> {
    Command,
    /// Those in front of an `eval`, or all when it has none.
    BeforeEval,
    /// The `eval` and its text, but for these names, which it set already.
    Eval(&'n BTreeSet<String>),
}

impl AssignedIn<'_> {
    fn select(self, words: &mut Vec<super::ShellWord>) {
        if matches!(self, Self::Command) {
            return;
        }
        let texts: Vec<&str> = words.iter().map(|word| word.text.as_str()).collect();
        let at = later::eval_at(&texts).unwrap_or(words.len());
        match self {
            Self::Command => {}
            Self::BeforeEval => words.truncate(at),
            Self::Eval(taken) => {
                words.drain(..at);
                words.retain(|word| {
                    let name = word.text.split(['=', '+']).next();
                    !name.is_some_and(|name| taken.contains(name))
                });
            }
        }
    }
}

/// True when the arguments of `scope` surely spell a command.
fn starts_surely(scope: &Scope) -> bool {
    let arguments = scope.arguments.as_ref();
    arguments.is_some_and(View::surely_starts_command)
}

/// True for a `bash -c …` with nothing before it.
fn starts_with_shell(command: &str) -> bool {
    let mut words = command.split_whitespace();
    matches!(words.next(), Some("bash" | "sh" | "zsh"))
        && matches!(words.next(), Some("-c" | "-lc"))
}

/// The folders of one shell, which a child of it cannot change.
#[derive(Clone)]
struct ShellFolders {
    cwds: Vec<Option<PathBuf>>,
    after_wrapped: Option<Vec<Option<PathBuf>>>,
}

impl ShellFolders {
    fn of(scope: &Scope) -> Self {
        Self {
            cwds: scope.cwds.clone(),
            after_wrapped: scope.cwds_after_wrapped.clone(),
        }
    }

    fn give_back(self, scope: &mut Scope) {
        scope.cwds = self.cwds;
        scope.cwds_after_wrapped = self.after_wrapped;
    }
}

/// What a subshell gives back when it closes.
struct Outside {
    folders: ShellFolders,
    /// Where the `&&` chain around it began.
    pre_and_cwds: Option<Vec<Option<PathBuf>>>,
}

/// Puts `scope` and `pre_and_cwds` back where each subshell that closes in
/// `changes` began. `subshells` holds one entry for each that is still open, and
/// `before` the folders from before the segment.
fn leave_subshells(
    changes: impl Iterator<Item = Change>,
    before: ShellFolders,
    scope: &mut Scope,
    pre_and_cwds: &mut Option<Vec<Option<PathBuf>>>,
    subshells: &mut Vec<Outside>,
) {
    for change in changes {
        match change {
            Change::Opened(Part::Subshell) => subshells.push(Outside {
                folders: before.clone(),
                pre_and_cwds: pre_and_cwds.take(),
            }),
            Change::Closed(Part::Subshell) => {
                if let Some(outside) = subshells.pop() {
                    outside.folders.give_back(scope);
                    *pre_and_cwds = outside.pre_and_cwds;
                }
            }
            _ => {}
        }
    }
}

/// Gives `scope` the variables from before each subshell that closes in
/// `changes`. `open` holds an entry for each that is still open, and `before`
/// the variables from before the segment.
fn restore_values(
    changes: impl Iterator<Item = Change>,
    before: Option<Rc<Variables>>,
    scope: &mut Scope,
    open: &mut Vec<Option<Rc<Variables>>>,
) {
    let mut outside = None;
    for change in changes {
        match change {
            Change::Opened(Part::Subshell) => open.push(before.clone()),
            Change::Closed(Part::Subshell) => outside = open.pop().flatten().or(outside),
            _ => {}
        }
    }
    if let Some(outside) = outside {
        scope.variables = Rc::unwrap_or_clone(outside);
    }
}

/// `command` with each copy of a descriptor that may be closed, as in `>&7`,
/// read as a file. The plain split blanks a copy, which would hide that its
/// command may fail.
fn with_unsure_copies_as_files(command: &str) -> Cow<'_, str> {
    static COPY: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r">&([3-9]|[0-9]{2,})").unwrap());
    COPY.replace_all(command, "> $1")
}

fn plain_segments(command: &str, mode: super::ShellSegmentMode) -> Vec<LiveSegment> {
    let command = &with_unsure_copies_as_files(command);
    let separators = super::segment_separators_mode(command, mode);
    let texts: Vec<_> = super::command_segments_mode(command, mode).collect();
    let ends_with = |index: usize, separator: &str| {
        separators
            .get(index)
            .is_some_and(|found| found == separator)
    };
    let ends_branch = |index: usize| {
        let next_is_empty = texts.get(index + 1).is_some_and(String::is_empty);
        next_is_empty && ends_with(index, ";") && ends_with(index + 1, ";")
    };
    let segment = |(index, text): (usize, &String)| LiveSegment {
        text: text.clone(),
        piped: ends_with(index, "|"),
        backgrounded: ends_with(index, "&"),
        and_chained: ends_with(index, "&&"),
        or_chained: ends_with(index, "||"),
        ends_branch: ends_branch(index),
        inputs: Vec::new(),
        arguments: None,
    };
    texts.iter().enumerate().map(segment).collect()
}

/// What a search for a workspace in a folder found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Search {
    Found,
    /// The folder is too large or cannot be read, so it may hold one.
    Unfinished,
    Nothing,
}

/// Searches `target` for a workspace, by name in `roots` first.
/// INVARIANT: A registered workspace is found even when the disk search does
/// not finish.
fn search(target: &Path, cwd: Option<&Path>, roots: &[PathBuf]) -> Search {
    let text = target.to_string_lossy();
    let mut candidates = Vec::new();
    let mut is_finished = true;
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
        let real_base = normalize(&base);
        if own_worktree(&real_base, cwd) {
            return Search::Nothing;
        }
        is_finished = glob_directories(&base, &parts, &mut candidates, &mut 2048).is_ok();
        let below_base = Path::new(&glob::Pattern::escape(&real_base.to_string_lossy()))
            .join(parts.iter().collect::<PathBuf>());
        let patterns = [text.into_owned(), below_base.to_string_lossy().into_owned()]
            .map(|pattern| glob::Pattern::new(&pattern));
        for root in roots {
            if patterns.iter().flatten().any(|p| p.matches_path(root)) {
                candidates.push(root.clone());
            }
        }
    } else {
        candidates.push(target.to_path_buf());
    }
    let candidates: Vec<PathBuf> = candidates
        .iter()
        .map(|path| normalize(path))
        .filter(|path| !own_worktree(path, cwd))
        .collect();
    let holds_root = |path: &PathBuf| roots.iter().any(|root| root.starts_with(path));
    if candidates.iter().any(holds_root) {
        return Search::Found;
    }
    if !is_finished {
        return Search::Unfinished;
    }
    let mut found = Search::Nothing;
    for path in candidates.iter().filter(|path| path.is_dir()) {
        match search_below(path, cwd, &mut 2048) {
            Search::Found => return Search::Found,
            Search::Unfinished => found = Search::Unfinished,
            Search::Nothing => {}
        }
    }
    found
}

/// INVARIANT: Bound read work. An unreadable subtree or a spent budget is
/// [`Search::Unfinished`], never [`Search::Nothing`].
/// Never follow descendant symlinks, which can cycle or escape the target.
fn search_below(path: &Path, cwd: Option<&Path>, budget: &mut usize) -> Search {
    if own_worktree(path, cwd) {
        return Search::Nothing;
    }
    if path.join(".lucidos").is_dir() && path.join("data").is_dir() {
        return Search::Found;
    }
    if *budget == 0 {
        return Search::Unfinished;
    }
    *budget -= 1;
    let Ok(entries) = std::fs::read_dir(path) else {
        return Search::Unfinished;
    };
    let mut found = Search::Nothing;
    for entry in entries {
        let Some((entry, kind)) = entry
            .ok()
            .and_then(|e| Some((e.path(), e.file_type().ok()?)))
        else {
            found = Search::Unfinished;
            continue;
        };
        if !kind.is_dir() {
            continue;
        }
        match search_below(&entry, cwd, budget) {
            Search::Found => return Search::Found,
            Search::Unfinished if *budget == 0 => return Search::Unfinished,
            Search::Unfinished => found = Search::Unfinished,
            Search::Nothing => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn create_workspace(parent: &Path, name: &str) -> PathBuf {
        let root = parent.join(name);
        std::fs::create_dir_all(root.join(".lucidos")).unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        root
    }

    /// The commands whose verdict in `cwd` differs from `expected`.
    pub(super) fn wrong_verdicts<'a>(
        commands: &[&'a str],
        cwd: &Path,
        expected: Option<Catastrophe>,
    ) -> Vec<&'a str> {
        commands
            .iter()
            .copied()
            .filter(|command| floor_shell_verdict(command, Some(cwd), &[], None) != expected)
            .collect()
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
            floor_shell_verdict(&heredoc, cwd, &roots, None),
            Some(Catastrophe::Unproven(REASON))
        );
    }

    #[test]
    fn python_source_consumers_and_deferred_bindings_keep_targets() {
        let source = "shutil.rmtree('demo')";
        assert!(python_targets::call_targets(&format!("print(\"{source}\")")).is_empty());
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
            floor_shell_verdict(&command, None, &[], None),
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
    fn braces_around_a_disk_command_are_stopped() {
        for command in [
            "{mkfs.ext4,/dev/sda}",
            "{dd,if=/dev/zero,of=/dev/sda}",
            "sudo {mkfs.ext4,/dev/sda}",
        ] {
            assert!(formats_or_overwrites_disk(command, false), "{command}");
        }
        for command in ["echo {mkfs.ext4,/dev/sda}", "{ls,/dev/sda}"] {
            assert!(!formats_or_overwrites_disk(command, false), "{command}");
        }
    }
}
