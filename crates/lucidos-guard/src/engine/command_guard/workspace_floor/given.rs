//! What a shell with `-c` gets beside its script: the variables set in front
//! of it, and the arguments after the script.

use super::commands;
use super::later::Script;
use super::passed;
use super::variables::{Value, Variables};
use super::words;
use crate::engine::command_guard as guard;
use std::borrow::Cow;
use std::path::Path;
use std::sync::LazyLock;

/// The arguments of the script a scope belongs to. Each value is a variable
/// with a made-up name.
#[derive(Clone, Copy)]
pub(super) struct Arguments {
    /// How deep the script stands. INVARIANT: It keeps the names of one script
    /// apart from those of a script inside it.
    depth: usize,
    count: usize,
    /// True when the script may give `$1` another meaning, as after a `shift`.
    may_change: bool,
}

impl Arguments {
    fn name(self, index: usize) -> String {
        format!("argµ{}_{index}", self.depth)
    }

    /// The list of every argument but `$0`.
    fn list(self) -> String {
        format!("argsµ{}_", self.depth)
    }

    /// The variable, without its braces, that holds what `parameter` passes.
    fn named(self, parameter: &str) -> Option<String> {
        if matches!(parameter, "@" | "*") {
            return Some(format!("{}[{parameter}]", self.list()));
        }
        let index = parameter.parse().ok().filter(|index| *index < self.count)?;
        Some(if self.may_change && index > 0 {
            // The floor reads a list word at an index as any word of the list.
            format!("{}[{index}]", self.list())
        } else {
            self.name(index)
        })
    }
}

/// A `$1`, `$@` or `$NAME`, with or without braces. The name is in group 1 or 2.
static PARAMETER: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"\$(?:\{([A-Za-z_]\w*|\d+|[@*])|([A-Za-z_]\w*|\d|[@*]))").unwrap()
});

/// `text` with the variable that `rename` gives for each parameter in it.
fn with_parameters_renamed(text: &str, rename: impl Fn(&str) -> Option<String>) -> Cow<'_, str> {
    PARAMETER.replace_all(text, |found: &regex::Captures<'_>| {
        let braced = found.get(1);
        let name = braced.or_else(|| found.get(2)).map_or("", |n| n.as_str());
        match (rename(name), braced) {
            (Some(name), Some(_)) => format!("${{{name}"),
            (Some(name), None) => format!("${{{name}}}"),
            (None, _) => found[0].to_string(),
        }
    })
}

/// `command`, a part of a script that got `arguments`, with a variable in place
/// of each argument it names.
pub(super) fn with_arguments_named(command: &str, arguments: Option<Arguments>) -> Cow<'_, str> {
    static BARE_LOOP: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?:^|\s)for\s+[A-Za-z_]\w*\s*$").unwrap());
    let Some(arguments) = arguments else {
        return Cow::Borrowed(command);
    };
    let command = if BARE_LOOP.is_match(command) {
        Cow::Owned(format!("{} in \"$@\"", command.trim_end()))
    } else {
        Cow::Borrowed(command)
    };
    if !command.contains('$') {
        return command;
    }
    let mut out = String::with_capacity(command.len());
    let mut quotes = guard::ShellQuoteStack::default();
    let mut copied = 0;
    for (at, c) in command.char_indices() {
        if at >= copied && c == '$' && !quotes.suppresses_expansion() {
            let found = PARAMETER.find_at(&command, at);
            if let Some(found) = found.filter(|found| found.start() == at) {
                let rename = |name: &str| arguments.named(name);
                out.push_str(&command[copied..at]);
                out.push_str(&with_parameters_renamed(found.as_str(), rename));
                copied = found.end();
            }
        }
        if !quotes.step(c) {
            break;
        }
    }
    out.push_str(&command[copied..]);
    Cow::Owned(out)
}

/// The scripts one shell may read, with the variables it knows there.
pub(super) struct Given {
    pub(super) scripts: Vec<Script>,
    pub(super) variables: Variables,
    /// True when a value did not fit, so it stays unread.
    pub(super) cut: bool,
}

/// Each reading of the script that `command` gives to a shell with `-c`, once
/// the outer shell has filled it. Empty when the typed script says it all.
/// `None` as in [`commands::filled`].
pub(super) fn scripts(
    command: &str,
    bang_is_clobber: bool,
    variables: &Variables,
    home: Option<&Path>,
    depth: usize,
    room: &mut usize,
) -> Option<Vec<Given>> {
    let literal = words::with_literal_dollars(command);
    let held = words::with_unread_as_words(&literal);
    let Some((front, script, tail)) = guard::split_shell_wrapper(&held, bang_is_clobber) else {
        return Some(Vec::new());
    };
    let typed_front = assignments(front);
    let args = arguments(tail, bang_is_clobber);
    let is_given = !typed_front.is_empty() || !args.is_empty();
    let has_inner = is_given && script.contains(words::LITERAL_DOLLAR);
    if !script.contains('$') && !has_inner {
        return Some(Vec::new());
    }
    if !is_given {
        let found = commands::wrapped_scripts(&script, variables, room)?;
        let is_typed = found.is_empty();
        let given = Given {
            scripts: found,
            variables: variables.clone().with_arguments(None),
            cut: false,
        };
        return Some(if is_typed { Vec::new() } else { vec![given] });
    }

    // INVARIANT: The outer shell fills the script and the arguments before any
    // variable in front of the shell counts. So each reference it fills gets
    // another name, which keeps the value from before.
    let names: Vec<&str> = typed_front.iter().map(|(name, _)| name.as_str()).collect();
    let before = |name: &str| format!("outerµ{depth}_{name}");
    let renamed = with_parameters_renamed(&literal, |name| match name {
        "@" | "*" => Some(format!("{}[{name}]", before(""))),
        _ if names.contains(&name) || name.starts_with(|c: char| c.is_ascii_digit()) => {
            Some(before(name))
        }
        _ => None,
    });
    let held = words::with_unread_as_words(&renamed);
    let (front, script, tail) = guard::split_shell_wrapper(&held, bang_is_clobber)?;
    let mut inner = variables.clone().with_arguments(None);
    let mut cut = false;
    for name in &names {
        cut |= inner.keep_as(name, &before(name), home);
    }
    // A later assignment in front of the shell reads an earlier one, unless a
    // command such as `env` stands between them.
    let renamed_front = assignments(front);
    for ((_, typed), (_, renamed)) in typed_front.iter().zip(&renamed_front) {
        let word = if typed.leads { typed } else { renamed };
        cut |= inner.read_given(std::slice::from_ref(&word.word));
    }
    let args = arguments(tail, bang_is_clobber);
    let found = commands::filled_script(&script, &inner, room)?;
    let mut given = Vec::new();
    for args in passed::arguments(&args, &inner, room)? {
        let mut variables = inner.clone();
        let mut cut = cut;
        *room = room.checked_sub(variables.bytes())?;
        if !args.is_empty() {
            let arguments = Arguments {
                depth,
                count: args.len(),
                may_change: found.iter().any(|script| changes_arguments(&script.text)),
            };
            cut |= bind(&mut variables, arguments, args);
            variables = variables.with_arguments(Some(arguments));
        }
        given.push(Given {
            scripts: found.clone(),
            variables,
            cut,
        });
    }
    Some(given)
}

/// An assignment in front of a shell.
struct Assignment {
    word: guard::ShellWord,
    /// True when only assignments stand before it, so the shell itself reads it.
    leads: bool,
}

/// Each `NAME=text` in `front`, with its name.
fn assignments(front: &str) -> Vec<(String, Assignment)> {
    let mut leads = true;
    let words = guard::shell_argv(&words::with_split_references(front));
    words
        .into_iter()
        .filter_map(|word| {
            let name = word.text.split_once('=').map(|(name, _)| name.to_string());
            let name = name.filter(|name| guard::is_env_var_name(name) && word.opens_at.is_none());
            leads &= name.is_some();
            name.map(|name| (name, Assignment { word, leads }))
        })
        .collect()
}

/// The words of `tail`, what follows a script.
fn arguments(tail: &str, bang_is_clobber: bool) -> Vec<guard::ShellWord> {
    let tail = super::with_process_substitutions_as_paths(tail);
    super::floor_argv(&words::with_split_references(&tail), bang_is_clobber)
}

/// Gives `variables` the value of each of `args`. An argument the guard did not
/// read in full, or that the script may change, counts only as a doubtful
/// value. True when one did not fit.
fn bind(variables: &mut Variables, arguments: Arguments, args: Vec<(String, bool)>) -> bool {
    let mut cut = false;
    for (index, (text, certain)) in args.iter().enumerate() {
        let value = Value::Text(text.clone());
        cut |= variables.bind_value(&arguments.name(index), value, *certain);
    }
    let rest = args.into_iter().skip(1);
    let (words, certain): (Vec<_>, Vec<_>) = rest
        .map(|(text, certain)| {
            let word = guard::ShellWord {
                expands: text.contains('$'),
                quoted: true,
                text,
                ..guard::ShellWord::default()
            };
            (word, certain)
        })
        .unzip();
    let certain = !arguments.may_change && certain.into_iter().all(|certain| certain);
    cut | variables.bind_value(&arguments.list(), Value::List(words), certain)
}

/// True when `script` may give `$1` another value than the shell got. It does
/// so in a function, after a `shift` and after a `set` with words.
fn changes_arguments(script: &str) -> bool {
    static FUNCTION: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\(\s*\)|\bfunction\s").unwrap());
    FUNCTION.is_match(script)
        || script
            .split([';', '&', '|', '\n', '(', ')', '{', '}'])
            .any(|command| {
                let mut words = command.split_whitespace();
                match words.find(|word| matches!(*word, "shift" | "set")) {
                    Some("set") => sets_arguments(words),
                    found => found.is_some(),
                }
            })
}

/// True when the `args` of a `set` hold more than options.
fn sets_arguments<'t>(mut args: impl Iterator<Item = &'t str>) -> bool {
    while let Some(arg) = args.next() {
        if matches!(arg, "-" | "--") || !arg.starts_with(['-', '+']) {
            return true;
        }
        if arg.ends_with('o') {
            args.next();
        }
    }
    false
}
