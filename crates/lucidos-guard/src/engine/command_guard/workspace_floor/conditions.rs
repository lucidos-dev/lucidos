//! Which commands of a function never run with the arguments of a call, as
//! after `[ -n "$1" ] &&` when `$1` is empty.

use super::arguments::{self, View};
use super::given::{self, Arguments};
use super::outline::Outline;
use super::parts::Change;
use super::variables::Variables;
use crate::engine::command_guard as guard;
use std::borrow::Cow;
use std::sync::LazyLock;

/// How surely the shell runs a command.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Runs {
    Surely,
    Maybe,
    Never,
}

/// A command that must pass, or fail, before another one runs.
struct Condition {
    command: usize,
    passes: bool,
    /// The condition around this one, by index.
    outer: Option<usize>,
}

/// The commands joined by `&&` and `||` up to one place in a part.
#[derive(Clone, Copy, Default)]
struct Chain {
    /// The condition for the whole branch.
    branch: Option<usize>,
    /// The condition for the next command.
    next: Option<usize>,
    /// The conditions for what follows when the last command passes or fails.
    passed: Option<usize>,
    failed: Option<usize>,
    /// The condition for the next `else` or `elif`.
    otherwise: Option<usize>,
    is_joined: bool,
    after_or: bool,
    /// True in a loop whose body may run when its test fails.
    is_until: bool,
}

impl Chain {
    fn within(branch: Option<usize>) -> Self {
        Self {
            branch,
            next: branch,
            otherwise: branch,
            ..Self::default()
        }
    }

    fn start_branch(&mut self, branch: Option<usize>) {
        self.branch = branch;
        self.next = branch;
    }
}

/// The conditions of each segment of a function body.
///
/// INVARIANT: A condition is listed only if the segment cannot run without it.
/// Where that is in doubt, as after `a || b`, it is left out.
#[derive(Default)]
pub(super) struct Conditions {
    all: Vec<Condition>,
    of_segments: Vec<Option<usize>>,
}

impl Conditions {
    pub(super) fn new(outline: &Outline) -> Self {
        let mut found = Self::default();
        let mut chain = Chain::default();
        let mut outside = Vec::new();
        for (index, segment) in outline.segments.iter().enumerate() {
            let changes = &outline.marks[index].changes;
            match segment.text.split_whitespace().next() {
                Some("then") => {
                    chain.otherwise = chain.failed;
                    chain.start_branch(chain.passed);
                }
                Some("do") if !chain.is_until => chain.start_branch(chain.passed),
                _ => {}
            }
            follow(&changes.before, &mut chain, &mut outside);
            chain.is_until |= segment.text.contains("until");
            found.of_segments.push(chain.next);
            follow(&changes.after, &mut chain, &mut outside);
            if segment.piped {
                continue;
            }
            chain.passed = if chain.after_or {
                chain.branch
            } else {
                found.add(index, true, chain.next)
            };
            chain.failed = if chain.is_joined {
                chain.branch
            } else {
                found.add(index, false, chain.branch)
            };
            chain.next = match (segment.and_chained, segment.or_chained) {
                (true, _) => chain.passed,
                (_, true) => chain.failed,
                _ => chain.branch,
            };
            chain.after_or = segment.or_chained;
            chain.is_joined = segment.and_chained || segment.or_chained;
        }
        found
    }

    fn add(&mut self, command: usize, passes: bool, outer: Option<usize>) -> Option<usize> {
        self.all.push(Condition {
            command,
            passes,
            outer,
        });
        Some(self.all.len() - 1)
    }

    /// True when a test that decides over segment `index` came out against it.
    /// `results` holds what is known of each segment.
    pub(super) fn rule_out(&self, index: usize, results: &[Option<bool>]) -> bool {
        let first = self.of_segments.get(index).copied().flatten();
        let mut around = std::iter::successors(first, |at| self.all[*at].outer);
        around.any(|at| results[self.all[at].command] == Some(!self.all[at].passes))
    }
}

/// Takes in the parts that `changes` open and close.
fn follow(changes: &[Change], chain: &mut Chain, outside: &mut Vec<Chain>) {
    for change in changes {
        match change {
            Change::Opened(_) => {
                outside.push(*chain);
                *chain = Chain::within(chain.next);
            }
            Change::Closed(_) => *chain = outside.pop().unwrap_or_default(),
            Change::NextBranch => chain.start_branch(chain.otherwise),
        }
    }
}

/// How a test of the arguments in segment `index` comes out: `[ -n "$1" ]`,
/// `[ $# -gt 0 ]` and the like. `None` when the guard cannot tell.
pub(super) fn result(outline: &Outline, index: usize, variables: &Variables) -> Option<bool> {
    let segment = &outline.segments[index];
    result_with(
        outline,
        index,
        &segment.text,
        segment.arguments.as_ref()?,
        variables,
    )
}

/// As [`result`], where segment `index` reads as `text` with the arguments of
/// `view`.
pub(super) fn result_with(
    outline: &Outline,
    index: usize,
    text: &str,
    view: &View,
    variables: &Variables,
) -> Option<bool> {
    let is_fed = index > 0 && outline.segments[index - 1].piped;
    if is_fed || outline.marks[index].changes.negated {
        return None;
    }
    let words = guard::shell_argv(text);
    let is_keyword = |word: &guard::ShellWord| {
        matches!(
            word.text.as_str(),
            "if" | "elif" | "then" | "else" | "do" | "while" | "until" | "{"
        )
    };
    let first = words.iter().position(|word| !is_keyword(word))?;
    let (opener, test) = words[first..].split_first()?;
    let closer = match opener.text.as_str() {
        "[" => "]",
        "[[" => "]]",
        "test" => "",
        _ => return None,
    };
    let test = match test.split_last() {
        _ if closer.is_empty() => test,
        Some((last, test)) if last.text == closer => test,
        _ => return None,
    };
    // `[ -n $1 ]` and `[ -n "$@" ]` pass when there is no word after the `-n`.
    let is_empty = |word: &guard::ShellWord| {
        (word.quoted || closer == "]]")
            && !word.text.contains("[@]")
            && variables.is_empty_argument(&word.text)
    };
    let (test, is_inverted) = match test {
        [first, test @ ..] if first.text == "!" && !test.is_empty() => (test, true),
        test => (test, false),
    };
    let passes = match test {
        [word] if is_empty(word) => Some(false),
        [option, word] if is_empty(word) => match option.text.as_str() {
            "-n" => Some(false),
            "-z" => Some(true),
            _ => None,
        },
        [word, operator, other] if is_empty(word) && other.quoted && other.text.is_empty() => {
            match operator.text.as_str() {
                "=" | "==" => Some(true),
                "!=" => Some(false),
                _ => None,
            }
        }
        [number, operator, other] if number.expands && number.text == "$#" => {
            compare(view.count()?, &operator.text, other.text.parse().ok()?)
        }
        _ => None,
    };
    passes.map(|passes| passes != is_inverted)
}

/// The one variable that the test `words` reads, when the guard can work out how
/// the test comes out from its text.
pub(super) fn tested_name(words: &[guard::ShellWord]) -> Option<&str> {
    let mut names = Vec::new();
    for word in words.iter().filter(|word| word.expands) {
        names.extend(super::VARIABLE.captures_iter(&word.text));
    }
    let first = super::variable_name(names.first()?);
    let is_first = |found: &regex::Captures<'_>| super::variable_name(found) == first;
    names.iter().all(is_first).then(|| {
        let text = names[0].get(1).or_else(|| names[0].get(2));
        text.map_or("", |name| name.as_str())
    })
}

/// How the test `words` comes out with `variables`. `None` when the guard cannot
/// tell, or when it is another test than `-n`, `-z`, `=` and `!=`.
pub(super) fn known_result(words: &[guard::ShellWord], variables: &Variables) -> Option<bool> {
    let (opener, test) = words.split_first()?;
    let (last, inner) = test.split_last()?;
    let (test, splits) = match (opener.text.as_str(), last.text.as_str()) {
        ("[", "]") => (inner, true),
        ("[[", "]]") => (inner, false),
        ("test", _) => (test, true),
        _ => return None,
    };
    let text_of = |word: &guard::ShellWord| {
        if !word.expands {
            return Some(word.text.clone());
        }
        let limit = super::MAX_READ_BYTES;
        let fill = super::words::fill_variables(&word.text, variables, false, limit, false);
        let is_known = fill.known
            && !fill.text.contains(['$', '`', super::words::OUTPUT])
            && (word.quoted || !splits);
        is_known.then_some(fill.text)
    };
    let is_plain = |text: &str| !text.contains(['*', '?', '[', '\\']);
    match test {
        [word] => Some(!text_of(word)?.is_empty()),
        [option, word] if option.text == "-n" => Some(!text_of(word)?.is_empty()),
        [option, word] if option.text == "-z" => Some(text_of(word)?.is_empty()),
        [word, operator, other] => {
            let (text, other) = (text_of(word)?, text_of(other)?);
            match operator.text.as_str() {
                "=" | "==" if is_plain(&other) => Some(text == other),
                "!=" if is_plain(&other) => Some(text != other),
                _ => None,
            }
        }
        _ => None,
    }
}

/// How `command` comes out when it only tests numbered `arguments` that the
/// guard knows. No command but `set` and `shift` changes those.
pub(super) fn result_of_arguments(
    command: &str,
    arguments: Option<Arguments>,
    variables: &Variables,
) -> Option<bool> {
    let named = given::with_arguments_named(command, arguments);
    let words = guard::shell_argv(&super::with_unread_as_words(&named));
    tested_name(&words).filter(|name| arguments::is_internal(name))?;
    known_result(&words, variables)
}

/// How the test `command` comes out in a script that got no arguments. `None`
/// when it tests anything else.
pub(super) fn result_without_arguments(command: &str) -> Option<bool> {
    let mut words = guard::shell_argv(command);
    let mut any = false;
    for word in words.iter_mut().filter(|word| word.expands) {
        let is_count = word.text == "$#";
        if !is_count && without_arguments(&word.text).as_deref() != Some("") {
            return None;
        }
        any = true;
        word.text = if is_count { "0" } else { "" }.to_string();
        word.expands = false;
    }
    let texts: Vec<&str> = words.iter().map(|word| word.text.as_str()).collect();
    match texts[..] {
        _ if !any => None,
        ["[", count, operator, other, "]"] | ["test", count, operator, other]
            if operator.starts_with('-') =>
        {
            compare(count.parse().ok()?, operator, other.parse().ok()?)
        }
        _ => known_result(&words, &Variables::default()),
    }
}

/// `text` as a script that got no arguments reads it. `None` when it names none.
pub(super) fn without_arguments(text: &str) -> Option<String> {
    static ARGUMENT: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\$(?:[1-9@*]|\{[1-9@*][0-9]*\})").unwrap());
    match ARGUMENT.replace_all(text, "") {
        Cow::Borrowed(_) => None,
        Cow::Owned(text) => Some(text),
    }
}

fn compare(count: usize, operator: &str, other: usize) -> Option<bool> {
    match operator {
        "-eq" => Some(count == other),
        "-ne" => Some(count != other),
        "-lt" => Some(count < other),
        "-le" => Some(count <= other),
        "-gt" => Some(count > other),
        "-ge" => Some(count >= other),
        _ => None,
    }
}
