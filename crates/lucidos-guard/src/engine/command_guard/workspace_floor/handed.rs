//! Commands behind a bracket, a keyword, an output or a redirect that hides them.

use super::words;
use crate::engine::command_guard as guard;
use std::borrow::Cow;

/// `command` with a space after each `(` in front of its first word. A word
/// split would read `(NAME=value` and `(sudo` as one word.
pub(super) fn with_brackets_apart(command: &str) -> Cow<'_, str> {
    let mut rest = without_openers(command);
    let mut front = command[..command.len() - rest.len()].to_string();
    while let Some(after) = rest.strip_prefix('(') {
        front.push_str("( ");
        rest = without_openers(after);
    }
    let apart = front + rest;
    if apart == command {
        return Cow::Borrowed(command);
    }
    Cow::Owned(apart)
}

/// The part of `command` that gives a shell a script with `-c`. `None` when
/// nothing hides that script. A keyword or an output in front of it does, and
/// so does a redirect.
pub(super) fn shell_with_script(command: &str, bang_is_clobber: bool) -> Option<String> {
    let typed = command;
    let command = without_openers(command);
    if guard::shell_script_operand_at_mode(command, bang_is_clobber).is_none() {
        // A word split would cut `NAME=$(a b)` in front of the shell.
        let masked = words::with_expansions_masked(command);
        let at = guard::shell_script_operand_at_mode(&masked, bang_is_clobber)?;
        let front = words::with_unread_as_words(&command[..at]);
        let held = format!("{front}{}", &command[at..]);
        guard::shell_script_operand_at_mode(&held, bang_is_clobber)?;
        return shell_with_script(&held, bang_is_clobber).or(Some(held));
    }
    if *guard::unwrap_shell_command_mode(command, bang_is_clobber) != *command {
        return (command != typed).then(|| command.to_string());
    }
    let masked = words::with_expansions_masked(command);
    let argv = guard::argv_without_syntax(&guard::shell_argv(&masked), bang_is_clobber);
    let kept: Vec<&str> = argv
        .iter()
        .map(|word| {
            let source = &masked[word.source.clone()];
            let length = guard::unquoted_redirect_at(source).unwrap_or(source.len());
            &command[word.source.start..word.source.start + length]
        })
        .collect();
    let kept = kept.join(" ");
    (kept != command).then_some(kept)
}

/// `command` from its first word that is no keyword such as `then` or `{`.
fn without_openers(command: &str) -> &str {
    let mut rest = command.trim_start();
    while let Some((word, after)) = rest.split_once(char::is_whitespace) {
        // `eval` joins the words after it into a new script.
        if word == "eval" || !guard::COMPOUND_OPENERS.contains(&word) {
            break;
        }
        rest = after.trim_start();
    }
    rest
}
