//! `$PWD` and `$(pwd)`, read as the folder the floor follows.

use crate::engine::command_guard as guard;
use std::borrow::Cow;
use std::collections::HashMap;

/// The variable that stands for the current folder. No shell name holds a `µ`.
pub(super) const NAME: &str = "PWDµ";

/// `command` with [`NAME`] in place of each `$(pwd)` and, when `reads_variable`,
/// of each `$PWD`. `None` when it holds neither.
pub(super) fn named(command: &str, reads_output: bool, reads_variable: bool) -> Option<String> {
    let has_variable = reads_variable && command.contains("PWD");
    let has_output = reads_output && command.contains("pwd");
    if !has_variable && !has_output {
        return None;
    }
    let spans = guard::substitution_spans(command);
    let spans: HashMap<_, _> = spans.iter().map(|span| (span.whole.start, span)).collect();
    let mut out = String::with_capacity(command.len());
    let mut quotes = guard::ShellQuoteStack::default();
    let mut copied = 0;
    let mut any = false;
    for (at, c) in command.char_indices() {
        if at >= copied && !quotes.suppresses_expansion() {
            let end = match spans.get(&at) {
                Some(span) => {
                    let is_pwd = has_output && span.splices && is_pwd(&command[span.body.clone()]);
                    if !is_pwd {
                        // The text of another command is a script of its own.
                        out.push_str(&command[copied..span.whole.end]);
                        copied = span.whole.end;
                    }
                    is_pwd.then_some(span.whole.end)
                }
                None if c == '$' && has_variable => {
                    let found = super::VARIABLE.find_at(command, at);
                    let found = found.filter(|found| found.start() == at);
                    let is_pwd = |text: &str| matches!(text, "$PWD" | "${PWD}");
                    found.filter(|f| is_pwd(f.as_str())).map(|f| f.end())
                }
                None => None,
            };
            if let Some(end) = end {
                out.push_str(&command[copied..at]);
                let goes_on = command[end..].starts_with(|c: char| c.is_alphanumeric() || c == '_');
                // A `${…}` inside another one would hide where the outer one ends.
                let (open, close) = if goes_on { ("{", "}") } else { ("", "") };
                out.push_str(&format!("${open}{NAME}{close}"));
                copied = end;
                any = true;
            }
        }
        if !quotes.step(c) {
            break;
        }
    }
    out.push_str(&command[copied..]);
    any.then_some(out)
}

/// What `command` writes into a pipe, when that is the current folder.
pub(super) fn written(command: &str) -> Option<&'static str> {
    is_pwd(command).then_some("echo \"$(pwd)\"")
}

fn is_pwd(body: &str) -> bool {
    matches!(body.trim(), "pwd" | "pwd -P" | "pwd -L")
}

/// `path` from the current folder on, when it starts with the variable `name`.
pub(super) fn relative<'t>(path: &'t str, name: &str) -> Option<Cow<'t, str>> {
    let rest = path.strip_prefix('$')?;
    let tail = match rest.strip_prefix('{') {
        Some(rest) => rest.strip_prefix(name)?.strip_prefix('}')?,
        None => rest.strip_prefix(name)?,
    };
    (tail.is_empty() || tail.starts_with('/')).then(|| Cow::Owned(format!(".{tail}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_whole_folder_outside_single_quotes_gets_the_name() {
        let named = |text| named(text, true, true);
        assert_eq!(named("rm \"$PWD\"/a").unwrap(), "rm \"$PWDµ\"/a");
        assert_eq!(named("rm $(pwd)a `pwd`").unwrap(), "rm ${PWDµ}a $PWDµ");
        assert_eq!(named("O=${O:-$PWD/b}").unwrap(), "O=${O:-$PWDµ/b}");
        for text in ["rm '$PWD'", "rm $PWDX ${PWD##*/}", "a=$(cd ..; pwd)", "ls"] {
            assert_eq!(named(text), None, "{text}");
        }
        assert_eq!(relative("$PWDµ/a", NAME).unwrap(), "./a");
        assert_eq!(relative("${PWDµ}", NAME).unwrap(), ".");
        assert_eq!(relative("${PWDµ}a", NAME), None);
    }
}
