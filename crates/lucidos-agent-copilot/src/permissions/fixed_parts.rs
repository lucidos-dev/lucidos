//! The fixed first part of a file pattern: the path before its first wildcard.
//!
//! Copilot does not document its pattern syntax. INVARIANT: where a text could
//! mean several patterns, every reading is returned.

use super::read_request::separates_names;

/// Longer texts, and texts with more readings, are not judged.
const MAX_CHARS: usize = 4096;
const MAX_READINGS: usize = 256;

/// The fixed first part of every pattern `text` could hold, without the empty
/// ones. `None` when there are too many to judge: a group such as `+(a|b)`
/// repeats without end. `None` too when brackets do not pair up, since where a
/// group ends is then a guess.
pub(super) fn fixed_parts(text: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = text.chars().take(MAX_CHARS + 1).collect();
    if chars.len() > MAX_CHARS || !brackets_pair_up(&chars) {
        return None;
    }
    let mut parts = Vec::new();
    let mut readings = 0;
    for piece in pieces(&chars) {
        // A leading `!` excludes files, so it names no place to search.
        let mut open = match piece.first() {
            Some('!') | None => continue,
            Some(_) => vec![(String::new(), piece.to_vec())],
        };
        while let Some((fixed, rest)) = open.pop() {
            readings += 1;
            if readings > MAX_READINGS {
                return None;
            }
            match read_on(fixed, &rest)? {
                Reading::Done(part) if part.is_empty() || parts.contains(&part) => {}
                Reading::Done(part) => parts.push(part),
                Reading::Alternatives(found) => open.extend(found),
            }
        }
    }
    Some(parts)
}

fn brackets_pair_up(chars: &[char]) -> bool {
    let mut closers = Vec::new();
    let mut at = 0;
    while let Some(&c) = chars.get(at) {
        match c {
            '\\' => at += 1,
            '{' => closers.push('}'),
            '(' => closers.push(')'),
            '[' => closers.push(']'),
            '}' | ')' | ']' => {
                if closers.pop() != Some(c) {
                    return false;
                }
            }
            _ => {}
        }
        at += 1;
    }
    closers.is_empty()
}

enum Reading {
    Done(String),
    /// What each alternative of a group adds to the fixed part, and the text
    /// still to read.
    Alternatives(Vec<(String, Vec<char>)>),
}

/// `None` at a group that repeats.
fn read_on(mut fixed: String, rest: &[char]) -> Option<Reading> {
    let mut at = 0;
    while let Some(&c) = rest.get(at) {
        if let Some(group) = Group::at(rest, at) {
            let tail = &rest[group.end..];
            let mut found: Vec<_> = group
                .alternatives
                .into_iter()
                .map(|alternative| (fixed.clone(), [alternative, tail].concat()))
                .collect();
            // A folder name can hold the brackets too, as in `app/(auth)`.
            if c != '?' {
                fixed.push(c);
                found.push((fixed, rest[at + 1..].to_vec()));
            }
            return Some(Reading::Alternatives(found));
        }
        match c {
            '*' | '+' if rest.get(at + 1) == Some(&'(') => return None,
            '*' | '?' | '[' => {
                let folder_end = fixed.rfind('/').map_or(0, |slash| slash + 1);
                fixed.truncate(folder_end);
                break;
            }
            '\\' => {
                at += 1;
                fixed.extend(rest.get(at));
            }
            '"' | '\'' => {}
            _ => fixed.push(c),
        }
        at += 1;
    }
    Some(Reading::Done(fixed.trim().to_string()))
}

/// Each place a pattern can start, read to the end of the text and to the next
/// separator. A folder name may hold a space, and a list may use one.
fn pieces(chars: &[char]) -> Vec<&[char]> {
    let mut pieces = Vec::new();
    let mut separators = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        if let Some(group) = Group::at(chars, at).filter(|_| chars[at] != '(') {
            at = group.end;
            continue;
        }
        if separates_names(chars[at]) {
            separators.push(at);
        }
        at += if chars[at] == '\\' { 2 } else { 1 };
    }
    let mut start = 0;
    for end in separators {
        if end > start {
            pieces.extend([&chars[start..], &chars[start..end]]);
        }
        start = end + 1;
    }
    pieces.push(&chars[start..]);
    pieces
}

/// A list of alternatives: `{a,b}`, `@(a|b)` or `(a|b)`.
struct Group<'a> {
    alternatives: Vec<&'a [char]>,
    /// The index after the closing bracket.
    end: usize,
}

impl<'a> Group<'a> {
    /// `None` when no group starts at `at`. A bracket that never closes is
    /// plain text.
    fn at(chars: &'a [char], at: usize) -> Option<Self> {
        let signed = chars.get(at + 1) == Some(&'(');
        let (inside, splitter, optional) = match chars[at] {
            '{' => (at + 1, ',', false),
            '(' => (at + 1, '|', false),
            '@' if signed => (at + 2, '|', false),
            '?' if signed => (at + 2, '|', true),
            _ => return None,
        };
        let mut alternatives = Vec::new();
        let (mut depth, mut start, mut i) = (0, inside, inside);
        loop {
            match *chars.get(i)? {
                '\\' => i += 1,
                '{' | '(' => depth += 1,
                '}' | ')' if depth > 0 => depth -= 1,
                '}' | ')' => break,
                c if c == splitter && depth == 0 => {
                    alternatives.push(&chars[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
            i += 1;
        }
        alternatives.push(&chars[start..i]);
        if optional {
            alternatives.push(&[]);
        }
        Some(Self {
            alternatives,
            end: i + 1,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fixed_part_ends_at_the_folder_before_the_first_wildcard() {
        for (pattern, expected) in [
            ("**/*.ts", &[][..]),
            ("*/link/x", &[]),
            ("lin*/x", &[]),
            ("!link/**", &[]),
            ("link/*", &["link/"]),
            ("link/sub*/x", &["link/"]),
            ("link/a.txt", &["link/a.txt"]),
            ("app/[slug]/x", &["app/"]),
            ("@scope/x/*", &["@scope/x/"]),
            ("app/(auth)/*", &["app/(auth)/", "app/auth/"]),
            ("(a b)/*", &["(a b)/", "a b/", "(a", "b)/"]),
            (r"\[x\]/*", &["[x]/"]),
            ("{[a,b],link}/*", &["b]/", "link/"]),
            ("{a}/*", &["a/", "{a}/"]),
            (
                "{a,b/{c}}/*",
                &["a/", "b/c/", "b/{c}/", "{a,b/c}/", "{a,b/{c}}/"],
            ),
            ("(a|b)/*", &["a/", "b/", "(a|b)/"]),
            ("?(a/)b/*", &["a/b/", "b/"]),
            ("a/*, my b/*", &["a/", "my b/", "my", "b/"]),
        ] {
            let mut parts = fixed_parts(pattern).unwrap();
            let mut expected = expected.to_vec();
            parts.sort();
            expected.sort();
            assert_eq!(parts, expected, "{pattern}");
        }
    }

    #[test]
    fn a_pattern_whose_brackets_do_not_pair_up_is_not_judged() {
        for pattern in ["{src,link/*", "{a)b,link}/*", "{(,link}/*", "{[}],link}/*"] {
            assert_eq!(fixed_parts(pattern), None, "{pattern}");
        }
        assert!(fixed_parts(r"a\{b/*").is_some());
    }

    #[test]
    fn a_pattern_with_a_repeating_group_is_not_judged() {
        assert_eq!(fixed_parts("+(li|nk)/*"), None);
        assert_eq!(fixed_parts("src/*(li|nk)/*"), None);
        assert!(fixed_parts("**/+(a|b)").is_some());
    }

    #[test]
    fn a_pattern_with_too_many_readings_is_not_judged() {
        assert_eq!(fixed_parts(&"{a,b}".repeat(12)), None);
        assert_eq!(fixed_parts(&"a".repeat(MAX_CHARS + 1)), None);
        assert!(fixed_parts("**/*.{ts,tsx,js,jsx}").is_some());
    }
}
