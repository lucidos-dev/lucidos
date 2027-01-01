//! The words brace expansion makes of an argv, for the checks that place a
//! deletion.

use super::words::{ANY_NAME, ANY_PATH, OUTPUT};
use crate::engine::command_guard::{first_brace_expansion, ShellWord, MAX_BRACE_WORDS};

/// The most opening braces one word may hold and still be read.
const MAX_OPEN_BRACES: usize = 256;

/// The characters of brace syntax, each with its stand-in while it is text.
const SYNTAX: [(char, char); 3] = [('{', '\u{11}'), (',', '\u{12}'), ('}', '\u{13}')];

/// The words of a command, with every brace spelled out (ADR 0962). No empty
/// word names the command, so a list like `{,rm,"-rf"}` names `rm`.
pub(super) fn expanded_words(words: Vec<ShellWord>) -> Vec<ShellWord> {
    let words = words.into_iter().flat_map(expanded_word);
    words.skip_while(|word| word.text.is_empty()).collect()
}

/// The words `word` makes, before any variable in it is filled. A sequence,
/// and a list of over [`MAX_BRACE_WORDS`] words, becomes a name the guard
/// cannot read. It comes twice, since the shell makes several words of it.
/// A `(` glued to the front is syntax, so it becomes a word of its own.
pub(in crate::engine::command_guard) fn expanded_word(mut word: ShellWord) -> Vec<ShellWord> {
    if word.braces.is_empty() {
        return vec![word];
    }
    let mut words = Vec::new();
    if word.opens_at == Some(0) {
        let opens = word.text.len() - word.text.trim_start_matches('(').len();
        word.text.drain(..opens);
        word.braces.iter_mut().for_each(|at| *at -= opens);
        let open = ShellWord {
            text: "(".into(),
            ..ShellWord::default()
        };
        words.resize(opens, open);
    }
    let masked = with_plain_braces_masked(&word);
    let texts = if masked.matches('{').count() > MAX_OPEN_BRACES {
        vec![ANY_PATH.to_string(); 2]
    } else {
        let mut texts = Vec::new();
        if !spell_out(&masked, &mut texts) {
            texts = vec![collapsed(masked); 2];
        }
        texts
    };
    let texts = texts
        .into_iter()
        .filter(|text| word.quoted || !text.is_empty());
    words.extend(texts.map(|text| ShellWord {
        expands: word.expands && text.contains(['$', '`']),
        quoted: word.quoted,
        expands_bare: word.expands_bare && text.contains(['$', '`', OUTPUT]),
        text: unmasked(text),
        ..ShellWord::default()
    }));
    words
}

/// The text of `word` with each brace character that is no syntax replaced:
/// one a quote or backslash covers, and one inside an unread run.
fn with_plain_braces_masked(word: &ShellWord) -> String {
    let mut in_run = false;
    word.text
        .char_indices()
        .map(|(at, c)| {
            in_run ^= c == OUTPUT;
            let plain = in_run || word.braces.binary_search(&at).is_err();
            let mask = SYNTAX.iter().find(|(syntax, _)| plain && *syntax == c);
            mask.map_or(c, |(_, mask)| *mask)
        })
        .collect()
}

fn unmasked(text: String) -> String {
    SYNTAX.iter().fold(text, |text, (syntax, mask)| {
        text.replace(*mask, &syntax.to_string())
    })
}

/// Pushes each word `word` makes. False once there are too many.
fn spell_out(word: &str, out: &mut Vec<String>) -> bool {
    let Some((open, close, items)) = first_brace_expansion(word) else {
        out.push(word.to_string());
        return out.len() <= MAX_BRACE_WORDS;
    };
    let (head, body, tail) = (&word[..open], &word[open + 1..close], &word[close + 1..]);
    let items = match items.as_slice() {
        [_] if body.contains('/') => {
            let [(_, open), _, (_, close)] = SYNTAX;
            return spell_out(&format!("{head}{open}{body}{close}{tail}"), out);
        }
        [_] => vec![ANY_NAME; 2],
        _ => items,
    };
    items
        .iter()
        .all(|item| spell_out(&format!("{head}{item}{tail}"), out))
}

/// `word` with each brace expansion as one unread name. An item that is no
/// plain name may be any path, so its list becomes [`ANY_PATH`].
fn collapsed(mut word: String) -> String {
    while let Some((open, close, items)) = first_brace_expansion(&word) {
        let is_list = items.len() > 1;
        let body = &word[open + 1..close];
        let mut names = body.split(['{', '}', ',']).filter(|name| !name.is_empty());
        let empty_item = body.starts_with(',')
            || body.ends_with(',')
            || ["{,", ",,", ",}"].iter().any(|empty| body.contains(empty));
        let plain = !is_list || !empty_item && names.all(is_plain_name);
        word.replace_range(open..=close, if plain { ANY_NAME } else { ANY_PATH });
    }
    word
}

/// True when `text` is part of one file name, whatever stands beside it.
pub(super) fn is_plain_name(text: &str) -> bool {
    !text.contains(['/', '$', '`', '~', '*', '?', '['])
        && !text.contains("..")
        && text.chars().any(|c| c != '.')
}
