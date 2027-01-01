//! Commands whose command word, or whose whole text, comes from a variable.

use super::guesses;
use super::later::{self, Script};
use super::passed::{self, Reread};
use super::variables::{indexed_assignment, Variables};
use super::words;
use crate::engine::command_guard as guard;

/// The most text the filled commands of one scan hold.
pub(super) const MAX_COMMAND_BYTES: usize = 4 * super::MAX_FILL_BYTES;
/// What reading one filled command costs on top of its text.
const COMMAND_BYTES: usize = 256;

/// Each command that `command` may run once its command word is filled. The rest
/// stays as typed. With `drops_empty` a word that [`guesses::may_vanish`] also
/// counts as left out. After a word that stays unread, the next one may start
/// the command.
/// `None` when they pass `room` bytes, which they take from it.
pub(super) fn filled(
    command: &str,
    bang_is_clobber: bool,
    variables: &Variables,
    drops_empty: bool,
    room: &mut usize,
) -> Option<Vec<Script>> {
    if !command.contains(['$', '`']) {
        return Some(Vec::new());
    }
    let masked = words::with_expansions_masked(command);
    let argv = guard::argv_without_syntax(&guard::shell_argv(&masked), bang_is_clobber);
    let texts: Vec<&str> = argv
        .iter()
        .map(|word| match word.text.trim_start_matches('(') {
            "" => word.text.as_str(),
            text => text,
        })
        .collect();
    let mut found = Vec::new();
    for at in command_words(&texts) {
        let word = command_word(&masked, argv[at].source.clone());
        let source = &command[word.clone()];
        if !source.contains(['$', '`']) || indexed_assignment(source).is_some() {
            continue;
        }
        let args = super::floor_argv(&marked(source), bang_is_clobber);
        let (before, after) = (&command[..word.start], &command[word.end..]);
        let typed: Vec<_> = args.iter().map(|arg| unmarked(&arg.text)).collect();
        let vanishes = |text: &str| guesses::may_vanish(text, variables);
        let is_droppable = drops_empty && args.iter().all(|arg| !arg.quoted);
        if is_droppable && typed.iter().all(|text| vanishes(text)) {
            found.push(charged(format!("{before}{after}"), false, room)?);
        }
        let readings = passed::texts(&args, variables, Reread::No, room)?;
        if readings.iter().all(|(texts, _)| *texts == typed) && names_no_program(&typed) {
            if let Some(next) = after_unread(&argv, at, command, variables, room)? {
                let text = format!("{before}{}", &command[next..]);
                found.push(charged(text, false, room)?);
            }
        }
        for (texts, certain) in readings {
            if texts == typed {
                continue;
            }
            if is_droppable && texts.iter().all(|text| vanishes(text)) {
                found.push(charged(format!("{before}{after}"), false, room)?);
            }
            let typed_again: Vec<_> = texts.iter().map(|text| quoted(text, certain)).collect();
            let text = format!("{before}{}{after}", typed_again.join(" "));
            found.push(charged(text, certain, room)?);
        }
    }
    Some(found)
}

/// `script`, the marked text a shell gets with `-c`, once the outer shell has
/// filled it. Empty when it holds no variable the guard knows. `None` as in
/// [`filled`].
pub(super) fn wrapped_scripts(
    script: &str,
    variables: &Variables,
    room: &mut usize,
) -> Option<Vec<Script>> {
    let typed = unmarked(script);
    let mut found = filled_script(script, variables, room)?;
    if found.iter().all(|script| script.text == typed) {
        found.clear();
    }
    Some(found)
}

/// Each reading of the marked text `script` once a shell has filled it.
pub(super) fn filled_script(
    script: &str,
    variables: &Variables,
    room: &mut usize,
) -> Option<Vec<Script>> {
    let word = guard::ShellWord {
        text: script.to_string(),
        quoted: true,
        ..guard::ShellWord::default()
    };
    scripts(&[word], variables, room)
}

/// True when the guard cannot tell which program `typed` names.
fn names_no_program(typed: &[String]) -> bool {
    let name = typed.last().and_then(|text| text.rsplit('/').next());
    name.is_some_and(|name| name.contains(['$', '`', words::OUTPUT]))
}

/// Where the deletion starts that the unread command word `at` may run: at the
/// next word that is no option, past others that are unread too.
fn after_unread(
    argv: &[guard::ShellWord],
    at: usize,
    command: &str,
    variables: &Variables,
    room: &mut usize,
) -> Option<Option<usize>> {
    let mut rest = &argv[at + 1..];
    while let Some(skipped) = rest
        .iter()
        .position(|word| !guard::is_flag_token(&word.text))
    {
        rest = &rest[skipped..];
        let start = rest[0].source.start;
        let source = &command[rest[0].source.clone()];
        if !source.contains(['$', '`']) {
            return Some(may_delete(rest).then_some(start));
        }
        let word = super::floor_argv(&marked(source), true);
        let typed: Vec<_> = word.iter().map(|word| unmarked(&word.text)).collect();
        let readings = passed::texts(&word, variables, Reread::No, room)?;
        if readings.iter().any(|(texts, _)| *texts != typed) {
            return Some(Some(start));
        }
        rest = &rest[1..];
    }
    Some(None)
}

/// Whether the command `words` may delete, when an unread word stands before
/// it. INVARIANT: `$GIT mv a b` and `$GIT rm -r .` stay unread, since a Git in a
/// variable is common and those forms are harmless there.
fn may_delete(words: &[guard::ShellWord]) -> bool {
    const DELETING: [&str; 14] = [
        "rm", "mv", "trash", "find", "rsync", "xargs", "gxargs", "perl", "sh", "bash", "zsh",
        "dash", "ksh", "eval",
    ];
    let bare = |word: &'_ guard::ShellWord| word.text.trim_end_matches([')', ';']).to_string();
    let texts: Vec<_> = words.iter().map(bare).collect();
    let refs: Vec<_> = texts.iter().map(String::as_str).collect();
    match guard::normalized_head(refs[0]) {
        "mv" => return false,
        "rm" => return !removes_only_folder(&refs[1..]),
        _ => {}
    }
    let candidates = guard::head_candidates(&refs, guard::LookupPolicy::KeepLookups);
    candidates.iter().any(|(head, _)| {
        DELETING.contains(&head.as_str()) || head.starts_with("python") || head.contains('$')
    })
}

/// True when an `rm` with `args` names the current folder alone and does not
/// force it, so a plain `rm` refuses.
fn removes_only_folder(args: &[&str]) -> bool {
    let is_force = |flag: &str| match flag.strip_prefix("--") {
        Some(long) => long.starts_with('f'),
        None => flag.contains('f'),
    };
    let (flags, targets): (Vec<&str>, Vec<&str>) =
        args.iter().partition(|text| guard::is_flag_token(text));
    !flags.iter().any(|flag| is_force(flag)) && targets.iter().all(|at| matches!(*at, "." | "./"))
}

/// Where the words a command may run stand in `texts`. None in one with an
/// `eval`: [`later::scripts`] reads its text again.
fn command_words(texts: &[&str]) -> Vec<usize> {
    let mut heads = Vec::new();
    let mut has_eval = false;
    guard::walk_head_candidates(texts, guard::LookupPolicy::KeepLookups, |step| {
        match step {
            guard::HeadStep::Opener(_, "eval") => has_eval = true,
            guard::HeadStep::Candidate(at, head) => {
                heads.push(at);
                if matches!(head, "xargs" | "gxargs") {
                    heads.push(at + 1 + super::xargs_consumer(&texts[at + 1..]));
                }
            }
            _ => {}
        }
        false
    });
    heads.retain(|at| *at < texts.len());
    heads.sort_unstable();
    heads.dedup();
    if has_eval {
        heads.clear();
    }
    heads
}

/// The scripts a shell reads when it joins `args` with spaces.
pub(super) fn scripts(
    args: &[guard::ShellWord],
    variables: &Variables,
    room: &mut usize,
) -> Option<Vec<Script>> {
    let mut found = Vec::new();
    for (texts, certain) in passed::texts(args, variables, Reread::Yes, room)? {
        let text = texts.join(" ");
        for Script { text, certain, .. } in later::with_values_now(Script::new(text, certain)) {
            if !text.trim().is_empty() {
                found.push(charged(text, certain, room)?);
            }
        }
    }
    Some(found)
}

fn charged(text: String, certain: bool, room: &mut usize) -> Option<Script> {
    let left = room.checked_sub(COMMAND_BYTES + text.len());
    *room = left.unwrap_or(0);
    left.map(|_| Script::new(text, certain))
}

/// The part of the word at `source` that names the command, without the `(`,
/// `)`, `;` and redirect glued to it.
fn command_word(masked: &str, source: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let word = &masked[source.clone()];
    let word = &word[..guard::unquoted_redirect_at(word).unwrap_or(word.len())];
    let glued = ['(', ')', ';'];
    let start = source.start + word.len() - word.trim_start_matches(glued).len();
    start..start + word.trim_matches(glued).len()
}

/// `text` with the marks [`passed::texts`] reads.
pub(super) fn marked(text: &str) -> String {
    words::with_split_references(&words::with_unread_as_words(&words::with_literal_dollars(
        text,
    )))
}

fn unmarked(text: &str) -> String {
    words::stored_list_word(text).replace(words::SPLIT_REFERENCE, "")
}

/// `text` as one word that the shell passes unchanged, with a `$HOME` that
/// starts it as `~`. Unless `certain`, each reference in it is unread.
fn quoted(text: &str, certain: bool) -> String {
    let (home, rest) = match text.strip_prefix("$HOME") {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => ("~", rest),
        _ => ("", text),
    };
    let rest = if certain {
        rest.to_string()
    } else {
        words::with_references_unread(rest)
    };
    let is_plain = |c: char| c.is_alphanumeric() || "_-./:=@%+,~".contains(c);
    if !text.is_empty() && rest.chars().all(is_plain) {
        return format!("{home}{rest}");
    }
    let (slash, rest) = match rest.strip_prefix('/').filter(|_| !home.is_empty()) {
        Some(rest) => ("/", rest),
        None => ("", rest.as_str()),
    };
    format!("{home}{slash}'{}'", rest.replace('\'', r"'\''"))
}
