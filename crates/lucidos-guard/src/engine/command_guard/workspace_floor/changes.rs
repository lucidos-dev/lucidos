//! The forms of `${…}` that pass a changed value, such as `${NAME%/*}`.

use std::sync::LazyLock;

/// How a `${…}` changes the value of its variable.
pub(super) enum Change<'t> {
    /// `%`, `%%`, `#` and `##`, which drop an end the pattern matches.
    Trim {
        at_end: bool,
        longest: bool,
        pattern: Pattern,
    },
    /// `/a/b`, and `//a/b` for each match.
    Replace {
        every: bool,
        anchor: Option<Anchor>,
        pattern: Pattern,
        with: &'t str,
    },
    /// `:start` and `:start:length`.
    Slice { start: i64, length: Option<i64> },
    /// zsh's `:h`, once per folder to go up.
    Parent { times: usize },
}

/// The end of the value that a `/#a/b` or a `/%a/b` must match at.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Anchor {
    Start,
    End,
}

/// A `${…}` that passes a changed value.
pub(super) struct Changed<'t> {
    pub(super) name: &'t str,
    pub(super) change: Change<'t>,
}

impl<'t> Changed<'t> {
    /// Reads the text between the braces. `None` for every other form, and for
    /// a pattern with a variable or a quote in it.
    pub(super) fn in_body(body: &'t str) -> Option<Self> {
        static FORM: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"(?s)^([A-Za-z_]\w*)(?:\[[^\]]*\])?(%%?|##?|//?|:)(.*)$").unwrap()
        });
        let found = FORM.captures(body)?;
        let part = |n| found.get(n).map_or("", |part| part.as_str());
        let (operator, rest) = (part(2), part(3));
        let change = match operator {
            ":" => slice(rest).or_else(|| parent(rest))?,
            "/" | "//" => replace(rest, operator == "//")?,
            _ => Change::Trim {
                at_end: operator.starts_with('%'),
                longest: operator.len() == 2,
                pattern: Pattern::new(rest)?,
            },
        };
        let name = part(1);
        Some(Changed { name, change })
    }
}

fn slice<'t>(rest: &str) -> Option<Change<'t>> {
    let (start, length) = match rest.split_once(':') {
        Some((start, length)) => (start, Some(length.trim().parse().ok()?)),
        None => (rest, None),
    };
    let start = start.trim().parse().ok()?;
    Some(Change::Slice { start, length })
}

fn parent<'t>(rest: &str) -> Option<Change<'t>> {
    let is_parent = rest.split(':').all(|modifier| modifier == "h");
    is_parent.then(|| Change::Parent {
        times: rest.split(':').count(),
    })
}

fn replace(rest: &str, every: bool) -> Option<Change<'_>> {
    let anchor = match rest.chars().next() {
        Some('#') if !every => Some(Anchor::Start),
        Some('%') if !every => Some(Anchor::End),
        _ => None,
    };
    let rest = &rest[usize::from(anchor.is_some())..];
    // The shell reads a `/` that starts the pattern as part of it.
    let mut is_escaped = false;
    let end = rest.char_indices().position(|(at, c)| {
        let ends = c == '/' && at > 0 && !is_escaped;
        is_escaped = c == '\\' && !is_escaped;
        ends
    });
    let end = end.and_then(|nth| rest.char_indices().nth(nth));
    let (pattern, with) = match end {
        Some((at, _)) => (&rest[..at], &rest[at + 1..]),
        None => (rest, ""),
    };
    Some(Change::Replace {
        every,
        anchor,
        pattern: Pattern::new(pattern)?,
        with,
    })
}

impl Change<'_> {
    /// `value` after this change, with `with` as the text of a replacement.
    /// `None` when the work passes `room`, which it takes from it.
    pub(super) fn applied(&self, value: &str, with: &str, room: &mut usize) -> Option<String> {
        let text: Vec<char> = value.chars().collect();
        let kept = match self {
            Change::Trim {
                at_end,
                longest,
                pattern,
            } => {
                let ends = pattern.ends(&text, *at_end, room)?;
                let end = if *longest { ends.last() } else { ends.first() };
                let dropped = end.copied().unwrap_or(0);
                if *at_end {
                    &text[..text.len() - dropped]
                } else {
                    &text[dropped..]
                }
            }
            Change::Slice { start, length } => sliced(&text, *start, *length),
            Change::Parent { times } => {
                return Some((0..*times).fold(value.to_string(), |path, _| parent_of(&path)));
            }
            Change::Replace {
                every,
                anchor,
                pattern,
                ..
            } => return replaced(&text, pattern, *every, *anchor, with, room),
        };
        Some(kept.iter().collect())
    }
}

/// A `start` or a `length` below zero counts from the end.
fn sliced(text: &[char], start: i64, length: Option<i64>) -> &[char] {
    let count = i64::try_from(text.len()).unwrap_or(i64::MAX);
    let from_end = |at: i64| if at < 0 { count.saturating_add(at) } else { at };
    let first = from_end(start);
    let last = match length {
        Some(length) if length >= 0 => first.saturating_add(length).min(count),
        Some(length) => from_end(length),
        None => count,
    };
    let bounds = usize::try_from(first).ok().zip(usize::try_from(last).ok());
    bounds
        .and_then(|(first, last)| text.get(first..last))
        .unwrap_or(&[])
}

fn parent_of(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(at) => match trimmed[..at].trim_end_matches('/') {
            "" => "/".to_string(),
            parent => parent.to_string(),
        },
        None if path.starts_with('/') => "/".to_string(),
        None => ".".to_string(),
    }
}

fn replaced(
    text: &[char],
    pattern: &Pattern,
    every: bool,
    anchor: Option<Anchor>,
    with: &str,
    room: &mut usize,
) -> Option<String> {
    if anchor == Some(Anchor::End) {
        let dropped = pattern.ends(text, true, room)?.last().copied();
        let kept = &text[..text.len() - dropped.unwrap_or(0)];
        let with = if dropped.is_some() { with } else { "" };
        return Some(kept.iter().collect::<String>() + with);
    }
    let mut out = String::new();
    let mut at = 0;
    while at < text.len() {
        let ends = pattern.ends(&text[at..], false, room)?;
        match ends.last().filter(|end| **end > 0) {
            Some(end) => {
                *room = room.checked_sub(with.len())?;
                out.push_str(with);
                at += end;
                if !every {
                    break;
                }
            }
            None if anchor.is_some() => break,
            None => {
                out.push(text[at]);
                at += 1;
            }
        }
    }
    out.extend(&text[at..]);
    Some(out)
}

/// A shell pattern, read one character at a time.
pub(super) struct Pattern(Vec<Token>);

enum Token {
    Star,
    AnyOne,
    One(char),
    OneOf {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

impl Token {
    fn matches(&self, c: char) -> bool {
        match self {
            Token::Star | Token::AnyOne => true,
            Token::One(one) => *one == c,
            Token::OneOf { negated, ranges } => {
                ranges.iter().any(|(from, to)| (*from..=*to).contains(&c)) != *negated
            }
        }
    }
}

impl Pattern {
    /// `None` for a pattern with a form the guard does not read.
    fn new(text: &str) -> Option<Self> {
        if text.contains(['$', '`', '\'', '"', '(']) {
            return None;
        }
        let mut tokens = Vec::new();
        let mut rest = text.chars();
        while let Some(c) = rest.next() {
            tokens.push(match c {
                '*' => Token::Star,
                '?' => Token::AnyOne,
                '\\' => Token::One(rest.next().unwrap_or('\\')),
                '[' => {
                    let (inside, after) = rest.as_str().split_once(']')?;
                    rest = after.chars();
                    one_of(inside)?
                }
                c => Token::One(c),
            });
        }
        Some(Pattern(tokens))
    }

    /// How many characters each match takes that begins at the start of `text`,
    /// or at its end and goes back. The shortest comes first. `None` when the
    /// steps pass `room`, which they take from it.
    fn ends(&self, text: &[char], from_end: bool, room: &mut usize) -> Option<Vec<usize>> {
        let count = self.0.len();
        let token = |at: usize| &self.0[if from_end { count - 1 - at } else { at }];
        // `reached[n]` holds when the characters so far match `n` tokens.
        let skip_stars = |reached: &mut Vec<bool>| {
            for at in 0..count {
                reached[at + 1] |= reached[at] && matches!(token(at), Token::Star);
            }
        };
        let mut reached = vec![false; count + 1];
        reached[0] = true;
        skip_stars(&mut reached);
        let mut ends = Vec::new();
        for taken in 0..=text.len() {
            if reached[count] {
                ends.push(taken);
            }
            if taken == text.len() || !reached.contains(&true) {
                break;
            }
            *room = room.checked_sub(count + 1)?;
            let at = if from_end {
                text.len() - 1 - taken
            } else {
                taken
            };
            let mut next = vec![false; count + 1];
            for n in (0..count).filter(|n| reached[*n] && token(*n).matches(text[at])) {
                let is_star = matches!(token(n), Token::Star);
                next[if is_star { n } else { n + 1 }] = true;
            }
            skip_stars(&mut next);
            reached = next;
        }
        Some(ends)
    }
}

/// The token for a `[inside]`. `None` for a named class such as `[:alpha:]`.
fn one_of(inside: &str) -> Option<Token> {
    let listed = inside.strip_prefix(['!', '^']);
    let mut rest: Vec<char> = listed.unwrap_or(inside).chars().collect();
    if rest.is_empty() || rest.contains(&'[') || rest.contains(&'\\') {
        return None;
    }
    let mut ranges = Vec::new();
    while let Some(from) = rest.first().copied() {
        let is_range = rest.len() > 2 && rest[1] == '-';
        ranges.push((from, if is_range { rest[2] } else { from }));
        rest.drain(..if is_range { 3 } else { 1 });
    }
    Some(Token::OneOf {
        negated: listed.is_some(),
        ranges,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_gives_the_text_the_shell_passes() {
        for (value, form, expected) in [
            ("a/b/c", "%/*", "a/b"),
            ("a/b/c", "%%/*", "a"),
            ("a/b/c", "#*/", "b/c"),
            ("a/b/c", "##*/", "c"),
            ("a/b/c", "%x", "a/b/c"),
            ("a.tar.gz", "%.*", "a.tar"),
            ("a.tar.gz", "%.[a-g]z", "a.tar"),
            ("a.tar.gz", "%.[!a-g]z", "a.tar.gz"),
            ("a1b", "#?1", "b"),
            ("a*b", "%\\**", "a"),
            ("a/b/c", "/b/x", "a/x/c"),
            ("a/b/c", "/\\//_", "a_b/c"),
            ("a/b/c", "//\\//_", "a_b_c"),
            ("a/b/c", "////_", "a_b_c"),
            ("a/b/c", "//b", "a//c"),
            ("aXbXc", "/X*X/-", "a-c"),
            ("ab ab", "/#ab/x", "x ab"),
            ("ab ab", "/%ab/x", "ab x"),
            ("ab ab", "/%b*/x", "ax"),
            ("abc", "/#b/x", "abc"),
            ("abcdef", ":2", "cdef"),
            ("abcdef", ":1:2", "bc"),
            ("abcdef", ": -2", "ef"),
            ("abcdef", ":1:-1", "bcde"),
            ("abcdef", ":4:9", "ef"),
            ("abcdef", ":9", ""),
            ("/a/b/", ":h", "/a"),
            ("/a", ":h", "/"),
            ("a", ":h", "."),
            ("a/b/c", ":h:h", "a"),
            ("æøå/ø", "%/ø", "æøå"),
        ] {
            let body = format!("F{form}");
            let changed = Changed::in_body(&body).unwrap_or_else(|| panic!("{form} is not read"));
            let with = match changed.change {
                Change::Replace { with, .. } => with,
                _ => "",
            };
            let room = &mut 10_000;
            let text = changed.change.applied(value, with, room);
            assert_eq!(text.as_deref(), Some(expected), "{value} {form}");
        }
    }

    #[test]
    fn a_form_the_guard_does_not_read_gives_no_change() {
        for body in [
            "F",
            "#F",
            "F^^",
            "F@Q",
            "F:-x",
            "F:+x",
            "F:?",
            "F:n:2",
            "F:t",
            "F%$S",
            "F%\"$S\"",
            "F%@(a|b)",
            "F%[[:alpha:]]",
            "F%[a",
            "!F%x",
            "1%x",
        ] {
            assert!(Changed::in_body(body).is_none(), "{body}");
        }
    }
}
