//! Text that a shell runs as a script of its own: what `eval` and `trap` are
//! given, and what a command writes into a shell.

use super::arguments;
use super::commands;
use super::passed::{self, Reread};
use super::variables::Variables;
use crate::engine::command_guard as guard;
use crate::engine::command_guard::HeadStep;
use std::sync::LazyLock;

/// A script to read, and whether the shell surely runs just that text.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Script {
    pub(super) text: String,
    pub(super) certain: bool,
    /// True when the shell that reads the command runs it, as `eval` does. It
    /// then sees the arguments of the function around it.
    pub(super) in_same_shell: bool,
    /// True when the arguments of a function spell the command that gives it.
    pub(super) wrapped: bool,
    /// False when a variable that a skipped branch may have emptied is in it.
    pub(super) empties_are_sure: bool,
}

/// `script`, and once more with the value that each variable set again since has
/// now. INVARIANT: The guard cannot tell which value the text meant, so then
/// neither is certain.
pub(super) fn with_values_now(script: Script) -> Vec<Script> {
    static SET_AGAIN: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(\$\{?[A-Za-z0-9_]+)µ\d*\b").unwrap());
    let now = SET_AGAIN.replace_all(&script.text, "$1");
    if now == script.text {
        return vec![script];
    }
    let texts = [now.into_owned(), script.text.clone()];
    texts
        .map(|text| Script {
            text,
            certain: false,
            ..script.clone()
        })
        .into()
}

/// What [`scripts`] and [`trap`] found, up to their limit of bytes.
#[derive(Default)]
pub(super) struct Found {
    pub(super) scripts: Vec<Script>,
    pub(super) cut: bool,
}

/// Fills the words of one command with the variables it sees.
struct Filler<'a> {
    variables: &'a Variables,
    room: usize,
    cut: bool,
}

impl<'a> Filler<'a> {
    /// INVARIANT: The text of `argv` itself is free in each reading of
    /// [`passed::texts`], so only what a variable adds can pass `room`.
    fn new(argv: &[guard::ShellWord], variables: &'a Variables, room: usize) -> Self {
        let typed: usize = argv.iter().map(|word| word.text.len()).sum();
        Self {
            variables,
            room: room + passed::MAX_READINGS * typed,
            cut: false,
        }
    }

    /// Passes each reading of `words` to `read`.
    fn scripts(
        &mut self,
        words: &[guard::ShellWord],
        mut read: impl FnMut(&[String]) -> Vec<Script>,
    ) -> Vec<Script> {
        let texts = passed::texts(words, self.variables, Reread::Yes, &mut self.room);
        self.cut |= texts.is_none();
        let mut scripts: Vec<Script> = Vec::new();
        for (texts, certain) in texts.into_iter().flatten() {
            for script in read(&texts).into_iter().flat_map(with_values_now) {
                let certain = certain && script.certain;
                match scripts.iter_mut().find(|known| known.text == script.text) {
                    Some(known) => known.certain |= certain,
                    None => scripts.push(Script { certain, ..script }),
                }
            }
        }
        let is_sure = |word: &guard::ShellWord| self.variables.has_only_empty_arguments(&word.text);
        let empties_are_sure = words.iter().all(is_sure);
        for script in &mut scripts {
            script.empties_are_sure = empties_are_sure;
        }
        scripts
    }
}

/// The last `count` words of `argv`, where the arguments of a command stand.
fn last(argv: &[guard::ShellWord], count: usize) -> &[guard::ShellWord] {
    &argv[argv.len() - count..]
}

/// How the output of a command reaches a shell that runs it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Feeds {
    /// As the command writes it.
    AsWritten,
    /// Through a program that may change it.
    Changed,
}

/// The scripts `command` hands to `eval`, or writes into a shell when it
/// `feeds` one. Its variables may add `room` bytes.
pub(super) fn scripts(
    command: &str,
    feeds: Option<Feeds>,
    bang_is_clobber: bool,
    variables: &Variables,
    room: usize,
) -> Found {
    let feeds_shell = feeds.is_some();
    if !feeds_shell && !["eval", "<<<"].iter().any(|mark| command.contains(mark)) {
        return Found::default();
    }
    let marked = commands::marked(command);
    let argv = super::floor_argv(&marked, bang_is_clobber);
    let refs: Vec<_> = argv.iter().map(|word| word.text.as_str()).collect();
    let mut filler = Filler::new(&argv, variables, room);
    let mut scripts = Vec::new();
    if let Some(args) = eval_operands(&refs) {
        let args = last(&argv, args.len()).iter().map(|word| guard::ShellWord {
            text: arguments::with_names_kept(&word.text).into_owned(),
            ..word.clone()
        });
        let args: Vec<_> = args.collect();
        let evaluated = filler.scripts(&args, |words| vec![certain(words.join(" "))]);
        scripts.extend(evaluated.into_iter().map(|script| Script {
            in_same_shell: true,
            ..script
        }));
    }
    let own = scripts.len();
    let candidates = guard::head_candidates(&refs, guard::LookupPolicy::KeepLookups);
    let copies_input = |(head, _): &(String, &[&str])| matches!(head.as_str(), "cat" | "tee");
    if reads_script(&refs) || feeds_shell && candidates.iter().any(copies_input) {
        if let Some(text) = here_string(&marked) {
            scripts.extend(filler.scripts(&[text], |words| vec![certain(words.join(" "))]));
        }
    }
    if feeds_shell {
        for (head, args) in &candidates {
            let args = last(&argv, args.len());
            match head.as_str() {
                "echo" => scripts.extend(filler.scripts(args, echoed)),
                "printf" => {
                    let mut cut = false;
                    scripts.extend(filler.scripts(args, |args| formatted(args, &mut cut)));
                    filler.cut |= cut;
                }
                _ => {}
            }
        }
    }
    if feeds == Some(Feeds::Changed) {
        scripts[own..]
            .iter_mut()
            .for_each(|script| script.certain = false);
    }
    Found {
        scripts,
        cut: filler.cut,
    }
}

/// The scripts `command` sets as a `trap`.
pub(super) fn trap(
    command: &str,
    bang_is_clobber: bool,
    variables: &Variables,
    room: usize,
) -> Found {
    if !command.contains("trap") {
        return Found::default();
    }
    let marked = commands::marked(command);
    let argv = super::floor_argv(&marked, bang_is_clobber);
    let refs: Vec<_> = argv.iter().map(|word| word.text.as_str()).collect();
    let candidates = guard::head_candidates(&refs, guard::LookupPolicy::KeepLookups);
    let operands = candidates
        .iter()
        .filter(|(head, _)| head == "trap")
        .map(|(_, args)| args.strip_prefix(&["--"]).unwrap_or(args));
    let mut filler = Filler::new(&argv, variables, room);
    let mut scripts = Vec::new();
    for args in operands {
        let is_script = |text: &str| {
            !text.is_empty() && !text.starts_with('-') && !text.bytes().all(|b| b.is_ascii_digit())
        };
        if let [text, _, ..] = args {
            if is_script(text) {
                let text = &last(&argv, args.len())[..1];
                scripts.extend(filler.scripts(text, |words| vec![certain(words.join(" "))]));
            }
        }
    }
    Found {
        scripts,
        cut: filler.cut,
    }
}

impl Script {
    /// A script that the arguments of no function spell.
    pub(super) fn new(text: String, certain: bool) -> Self {
        Script {
            certain,
            ..self::certain(text)
        }
    }
}

fn certain(text: String) -> Script {
    Script {
        text,
        certain: true,
        in_same_shell: false,
        wrapped: false,
        empties_are_sure: true,
    }
}

/// The words after an `eval` that stands where a command starts.
fn eval_operands<'a>(words: &'a [&'a str]) -> Option<&'a [&'a str]> {
    let args = &words[eval_at(words)? + 1..];
    Some(args.strip_prefix(&["--"]).unwrap_or(args))
}

/// Where in `words` an `eval` stands as a command.
pub(super) fn eval_at(words: &[&str]) -> Option<usize> {
    let mut at = None;
    guard::walk_head_candidates(words, guard::LookupPolicy::KeepLookups, |step| {
        at = match step {
            HeadStep::Opener(at, "eval") => Some(at),
            HeadStep::Candidate(at, "eval") => Some(at),
            _ => None,
        };
        at.is_some()
    });
    at
}

/// How text on the input of `words` reaches a shell, when their output does as
/// in `feeds`.
pub(super) fn hands_on(words: &[&str], feeds: Feeds) -> Option<Feeds> {
    let candidates = guard::head_candidates(words, guard::LookupPolicy::KeepLookups);
    let mut found = Some(Feeds::Changed);
    for (head, args) in &candidates {
        match head.as_str() {
            "tee" => return Some(feeds),
            "cat" if args.iter().all(|arg| arg.starts_with('-')) => return Some(feeds),
            "cat" if args.iter().any(|arg| matches!(*arg, "-" | "/dev/stdin")) => {
                return Some(feeds)
            }
            // With only files it does not read its input.
            "cat" => found = None,
            _ => {}
        }
    }
    found
}

/// True when `words` run a shell that takes its script from its input. One with
/// `-c` or a script file reads its input as data.
pub(super) fn reads_script(words: &[&str]) -> bool {
    let candidates = guard::head_candidates(words, guard::LookupPolicy::KeepLookups);
    let takes_operands =
        |(head, _): &(String, &[&str])| matches!(head.as_str(), "xargs" | "gxargs" | "parallel");
    !candidates.iter().any(takes_operands)
        && candidates.iter().any(|(head, args)| {
            guard::GUARD_SHELLS.contains(&head.as_str()) && takes_script_from_input(args)
        })
}

fn takes_script_from_input(args: &[&str]) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match *arg {
            "-" | "/dev/stdin" => return true,
            "--" => return args.next().is_none_or(|file| *file == "/dev/stdin"),
            "--rcfile" | "--init-file" => {
                args.next();
            }
            long if long.starts_with("--") => {}
            flags if flags.starts_with(['-', '+']) => {
                // With `-n` a shell runs nothing it reads.
                if flags.starts_with('-') && flags.contains(['c', 'n']) {
                    return false;
                }
                if flags.starts_with('-') && flags.contains('s') {
                    return true;
                }
                if flags.ends_with(['o', 'O']) {
                    args.next();
                }
            }
            _ => return false,
        }
    }
    true
}

/// The text a `<<<` in `command` gives as input.
fn here_string(command: &str) -> Option<guard::ShellWord> {
    let mut words = guard::shell_argv(command).into_iter();
    while let Some(word) = words.next() {
        let Some(at) = word.redirect_at else {
            continue;
        };
        if let Some(text) = word.text[at..].strip_prefix("<<<") {
            return if text.is_empty() {
                words.next()
            } else {
                Some(guard::ShellWord {
                    text: text.to_string(),
                    ..word
                })
            };
        }
    }
    None
}

/// What `echo` writes. Shells differ on a backslash, so text with one counts
/// both as typed and with its escapes read.
fn echoed(args: &[String]) -> Vec<Script> {
    let is_option = |arg: &&String| {
        arg.strip_prefix('-')
            .is_some_and(|flags| !flags.is_empty() && flags.chars().all(|c| "neE".contains(c)))
    };
    let options = args.iter().take_while(is_option).count();
    let text = args[options..].join(" ");
    let read = with_escapes(&text);
    let mut scripts = vec![certain(text)];
    if read != scripts[0].text {
        scripts.push(certain(read));
    }
    scripts
}

/// What `printf` writes. A format the guard cannot read makes each word a
/// script that may run. Sets `cut` when the text passes the limit.
fn formatted(args: &[String], cut: &mut bool) -> Vec<Script> {
    let args = args.strip_prefix(&["--".to_string()]).unwrap_or(args);
    let Some((format, operands)) = args.split_first() else {
        return Vec::new();
    };
    if format == "-v" {
        return Vec::new();
    }
    let (text, is_exact) = printed(format, operands, cut);
    if is_exact {
        return vec![certain(text)];
    }
    args.iter()
        .map(|arg| with_escapes(arg))
        .chain([text])
        .map(|text| Script {
            certain: false,
            ..certain(text)
        })
        .collect()
}

/// The text of `format` with an operand in place of each conversion, and whether
/// `printf` writes just that: one other than `%s`, `%b` and `%%` may change its
/// operand. It repeats until it has used every operand.
fn printed(format: &str, operands: &[String], cut: &mut bool) -> (String, bool) {
    static CONVERSION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"%(?:%|\([^)]*\)T|[-+ #0-9.*]*[hjlLtz]*[A-Za-z])").unwrap()
    });
    let mut out = String::new();
    let mut is_exact = true;
    let mut operands = operands.iter();
    loop {
        let left = operands.len();
        let mut at = 0;
        for found in CONVERSION.find_iter(format) {
            out.push_str(&with_escapes(&format[at..found.start()]));
            at = found.end();
            if found.as_str() == "%%" {
                out.push('%');
                continue;
            }
            let operand = operands.next().map_or("", String::as_str);
            match found.as_str() {
                "%b" => out.push_str(&with_escapes(operand)),
                conversion => {
                    is_exact &= conversion == "%s";
                    out.push_str(operand);
                }
            }
        }
        out.push_str(&with_escapes(&format[at..]));
        if out.len() > super::MAX_READ_BYTES {
            *cut = true;
            return (out, is_exact);
        }
        if operands.len() == 0 || operands.len() == left {
            return (out, is_exact);
        }
    }
}

/// `text` with its backslash escapes read, the octal and hex ones included.
fn with_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let digits = |text: &str, most: usize, radix: u32| {
            let digit = |c: &char| c.is_digit(radix);
            text.chars().take(most).take_while(digit).count()
        };
        let (skip, used, radix) = match rest.chars().next() {
            Some('x') => (1, digits(&rest[1..], 2, 16), 16),
            Some('0') => (1, digits(&rest[1..], 3, 8), 8),
            _ => (0, digits(rest, 3, 8), 8),
        };
        if used > 0 {
            let code = u32::from_str_radix(&rest[skip..skip + used], radix);
            out.extend(code.ok().and_then(char::from_u32));
            rest = &rest[skip + used..];
            continue;
        }
        let Some(c) = rest.chars().next() else {
            out.push('\\');
            break;
        };
        rest = &rest[c.len_utf8()..];
        match c {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            'v' | 'f' | 'a' | 'b' | 'e' => {}
            '\\' => out.push('\\'),
            _ => out.extend(['\\', c]),
        }
    }
    out + rest
}

/// The names `text` may read a variable by.
pub(super) fn variable_names(text: &str) -> impl Iterator<Item = &str> {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.split('$').skip(1).filter_map(move |rest| {
        let rest = rest.trim_start_matches(['{', '#', '!']);
        let end = rest.find(|c| !is_name(c)).unwrap_or(rest.len());
        (end > 0).then(|| &rest[..end])
    })
}
