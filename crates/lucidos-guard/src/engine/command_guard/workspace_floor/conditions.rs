//! Which commands of a function never run with the arguments of a call, as
//! after `[ -n "$1" ] &&` when `$1` is empty.

use super::arguments::View;
use super::outline::Outline;
use super::parts::Change;
use super::variables::Variables;
use crate::engine::command_guard as guard;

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
    let view = segment.arguments.as_ref()?;
    let is_fed = index > 0 && outline.segments[index - 1].piped;
    if is_fed || outline.marks[index].changes.negated {
        return None;
    }
    let words = guard::shell_argv(&segment.text);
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
            compare(view, &operator.text, other.text.parse().ok()?)
        }
        _ => None,
    };
    passes.map(|passes| passes != is_inverted)
}

fn compare(view: &View, operator: &str, other: usize) -> Option<bool> {
    let count = view.count()?;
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
