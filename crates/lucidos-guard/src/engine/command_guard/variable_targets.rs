//! Where a redirect through a shell variable lands, for the protected-path
//! write check ([`super::command_may_write_under`]).
//!
//! A target such as `"$N"` writes wherever `N` points. The check resolves `N`
//! only from plain assignments earlier in the same command, and the temp dir
//! only in its `${TMPDIR:-/tmp}` spelling. Every other target counts as a
//! write: unknown is never "no write".

use std::borrow::Cow;
use std::cell::Cell;

use super::shell_syntax::{self, ParsedShell};

/// How many variables deep a value may refer before it counts as unknown.
const MAX_DEPTH: usize = 4;

/// How many values one target may take before it counts as unknown.
const MAX_VALUES: usize = 16;

/// Words that make what follows conditional or repeated, so an assignment
/// after one may not run before the write.
const CONTROL_WORDS: [&str; 18] = [
    "if", "then", "else", "elif", "fi", "do", "done", "while", "until", "for", "case", "esac",
    "select", "function", "!", "[[", "time", "coproc",
];

/// Variables the shell itself rewrites, such as `PWD` on every `cd` and `_`
/// after every command, so no earlier assignment fixes their value.
const SHELL_MANAGED: [&str; 3] = ["PWD", "OLDPWD", "_"];

/// How many variable lookups one target may take before it counts as
/// unknown. Each value may refer to the one before it several times, so the
/// work grows as a power of the depth without this cap.
const MAX_LOOKUPS: usize = 64;

/// The longest path a value may grow to before it counts as unknown.
const MAX_VALUE_BYTES: usize = 4096;

const GLOB_CHARS: [char; 3] = ['*', '?', '['];

#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece {
    Text(String),
    /// The inherited temp dir, a shared scratch root.
    ScratchTmpdir,
}

/// One path a word can expand to.
type Value = Vec<Piece>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quote {
    None,
    Single,
    Double,
}

enum Expansion<'w> {
    Plain(&'w str),
    WithDefault {
        name: &'w str,
        colon: bool,
        default: &'w str,
    },
}

enum Occurrence {
    Ignored,
    Use,
    Assignment { at: usize, value: Range },
}

type Range = std::ops::Range<usize>;

/// The command a redirect target sits in, read once for every target.
pub(super) struct VariableScope<'a> {
    original: &'a str,
    /// `original` with heredoc bodies blanked. `None` when the command runs
    /// code this reader cannot follow, such as a substitution or a group.
    code: Option<Cow<'a, str>>,
    quotes: Vec<Quote>,
    tmpdir_scratch: bool,
    /// Expansions the current target has resolved, against [`MAX_LOOKUPS`].
    lookups: Cell<usize>,
}

impl<'a> VariableScope<'a> {
    pub(super) fn new(original: &'a str, parsed: &ParsedShell<'_>) -> Self {
        let code = match shell_syntax::blank_heredoc_bodies(parsed) {
            Some(blanked) => Some(Cow::Owned(blanked)),
            None if original.contains("<<") => None,
            None => Some(Cow::Borrowed(original)),
        };
        let quoted = code.and_then(|code| quote_states(&code).map(|quotes| (code, quotes)));
        let (code, quotes) = match quoted {
            Some((code, quotes)) => (Some(code), quotes),
            None => (None, Vec::new()),
        };
        Self {
            original,
            code,
            quotes,
            tmpdir_scratch: crate::runtime::temp_dirs::inherited_tmpdir_is_scratch(),
            lookups: Cell::new(0),
        }
    }

    /// Whether the redirect `target`, as written, may write under a path
    /// `names` matches. A target with a quote, escape or expansion counts
    /// unless every value it can take resolves to a path outside. So does a
    /// capture cut off at a quoted space.
    pub(super) fn target_may_name(&self, target: &str, names: &dyn Fn(&str) -> bool) -> bool {
        if !target.contains(['$', '`', '"', '\'', '\\']) {
            return names(target);
        }
        self.lookups.set(0);
        self.word_values(target, 0)
            .is_none_or(|values| values.iter().any(|value| !lies_outside(value, names)))
    }

    fn word_values(&self, word: &str, depth: usize) -> Option<Vec<Value>> {
        if depth >= MAX_DEPTH {
            return None;
        }
        let mut values: Vec<Value> = vec![Vec::new()];
        let mut quote = Quote::None;
        let mut i = 0;
        while let Some(c) = word[i..].chars().next() {
            match (quote, c) {
                (Quote::Single, '\'') | (Quote::Double, '"') => quote = Quote::None,
                (Quote::Single, _) => push_char(&mut values, c),
                (Quote::None, '\'') => quote = Quote::Single,
                (Quote::None, '"') => quote = Quote::Double,
                (_, '\\' | '`') => return None,
                (_, '$') => {
                    let (expansion, len) = parse_expansion(&word[i..])?;
                    let expanded = self.expansion_values(&expansion, depth)?;
                    values = concatenated(&values, &expanded)?;
                    i += len;
                    continue;
                }
                (Quote::None, '*' | '?' | '[' | ']' | '{' | '}' | '~') => return None,
                (Quote::None, '=') if i == 0 => return None,
                _ => push_char(&mut values, c),
            }
            i += c.len_utf8();
        }
        (quote == Quote::None).then_some(values)
    }

    fn expansion_values(&self, expansion: &Expansion<'_>, depth: usize) -> Option<Vec<Value>> {
        let lookups = self.lookups.get() + 1;
        if lookups > MAX_LOOKUPS {
            return None;
        }
        self.lookups.set(lookups);
        match *expansion {
            Expansion::Plain(name) => self.variable_values(name, depth),
            Expansion::WithDefault {
                name: "TMPDIR",
                colon: true,
                default: "/tmp",
            } if self.tmpdir_scratch && self.never_assigned("TMPDIR") => {
                Some(vec![vec![Piece::ScratchTmpdir]])
            }
            Expansion::WithDefault { name, default, .. } => {
                let mut values = self.variable_values(name, depth)?;
                values.extend(self.word_values(default, depth + 1)?);
                (values.len() <= MAX_VALUES).then_some(values)
            }
        }
    }

    /// Every value `name` can hold where it is used. `None` unless its first
    /// occurrence is an assignment that always runs, and every later one is a
    /// use or another assignment that resolves.
    fn variable_values(&self, name: &str, depth: usize) -> Option<Vec<Value>> {
        if SHELL_MANAGED.contains(&name) {
            return None;
        }
        let code = self.code.as_deref()?;
        let occurrences = self.occurrences(name)?;
        let mut live = occurrences
            .iter()
            .filter(|o| !matches!(o, Occurrence::Ignored));
        match live.next()? {
            Occurrence::Assignment { at, value } if self.always_runs(code, *at, value.end) => {}
            _ => return None,
        }
        let mut values = Vec::new();
        for occurrence in &occurrences {
            if let Occurrence::Assignment { value, .. } = occurrence {
                values.extend(self.word_values(&code[value.clone()], depth + 1)?);
                if values.len() > MAX_VALUES {
                    return None;
                }
            }
        }
        Some(values)
    }

    fn never_assigned(&self, name: &str) -> bool {
        self.occurrences(name).is_some_and(|occurrences| {
            !occurrences
                .iter()
                .any(|o| matches!(o, Occurrence::Assignment { .. }))
        })
    }

    /// Each place `code` spells `name` as a whole word. `None` when one may
    /// bind it in a way this reader cannot resolve: inside a heredoc body, a
    /// double-quoted string or an expansion operator, or as a loop variable.
    fn occurrences(&self, name: &str) -> Option<Vec<Occurrence>> {
        let code = self.code.as_deref()?;
        let in_heredoc_body = word_positions(self.original, name)
            .any(|at| code.get(at..at + name.len()) != Some(name));
        if in_heredoc_body {
            return None;
        }
        word_positions(code, name)
            .map(|at| self.occurrence(code, name, at))
            .collect()
    }

    fn occurrence(&self, code: &str, name: &str, at: usize) -> Option<Occurrence> {
        let before = &code[..at];
        let after = &code[at + name.len()..];
        if self.quotes[at] == Quote::Single {
            return Some(Occurrence::Ignored);
        }
        if before.ends_with('$') {
            return Some(Occurrence::Use);
        }
        if before.ends_with("${") {
            return (after.starts_with('}') || after.starts_with(":-") || after.starts_with('-'))
                .then_some(Occurrence::Use);
        }
        let starts_word = before
            .bytes()
            .last()
            .is_none_or(|b| b" \t\n;&|".contains(&b));
        if self.quotes[at] != Quote::None || !starts_word || !after.starts_with('=') {
            return None;
        }
        let start = at + name.len() + 1;
        let end = (start..code.len())
            .find(|&i| self.quotes[i] == Quote::None && b" \t\n;&|<>".contains(&code.as_bytes()[i]))
            .unwrap_or(code.len());
        Some(Occurrence::Assignment {
            at,
            value: start..end,
        })
    }

    /// True when the assignment at `at` stands alone and runs before anything
    /// after it: no operator, group, comment or control word precedes it, and
    /// only a `;` or a newline ends it.
    fn always_runs(&self, code: &str, at: usize, end: usize) -> bool {
        let rest = code[end..].trim_start_matches([' ', '\t']);
        let ends_alone = rest.is_empty() || rest.starts_with('\n') || rest.starts_with(';');
        let skeleton: String = code[..at]
            .char_indices()
            .map(|(i, c)| {
                if self.quotes[i] == Quote::None && !matches!(c, '\'' | '"') {
                    c
                } else {
                    'x'
                }
            })
            .collect();
        let lead = skeleton.trim_end_matches([' ', '\t']);
        ends_alone
            && !rest.starts_with(";;")
            && (lead.is_empty() || lead.ends_with('\n') || lead.ends_with(';'))
            && !lead.ends_with(";;")
            && !skeleton.contains(['&', '|', '{', '}', '#'])
            && !skeleton
                .split(|c: char| c.is_whitespace() || c == ';')
                .any(|word| CONTROL_WORDS.contains(&word))
    }
}

/// The quote state before each byte of `code`. `None` for text whose
/// quoting or flow this reader cannot follow: a backslash, a substitution,
/// a group or subshell, a comment, a quote left open, or a `${...}` holding
/// a quote, a flag or another expansion.
fn quote_states(code: &str) -> Option<Vec<Quote>> {
    let bytes = code.as_bytes();
    let mut states = Vec::with_capacity(bytes.len());
    let mut quote = Quote::None;
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if quote != Quote::Single && b == b'$' && bytes.get(i + 1) == Some(&b'{') {
            let len = code[i..].find('}')? + 1;
            if code[i + 2..i + len - 1].contains(['\'', '"', '(', '{', '$', '`', '\\']) {
                return None;
            }
            states.extend(std::iter::repeat_n(quote, len));
            i += len;
            continue;
        }
        let starts_word = i == 0 || b" \t\n;&|".contains(&bytes[i - 1]);
        states.push(quote);
        quote = match (quote, b) {
            (Quote::Single, b'\'') | (Quote::Double, b'"') => Quote::None,
            (Quote::Single, _) => Quote::Single,
            (_, b'\\' | b'`') => return None,
            (_, b'$') if bytes.get(i + 1) == Some(&b'(') => return None,
            (Quote::None, b'(' | b')') => return None,
            (Quote::None, b'#') if starts_word => return None,
            (Quote::None, b'\'') => Quote::Single,
            (Quote::None, b'"') => Quote::Double,
            (state, _) => state,
        };
        i += 1;
    }
    (quote == Quote::None).then_some(states)
}

/// Byte offsets where `text` spells `name` as a whole identifier.
fn word_positions<'t>(text: &'t str, name: &'t str) -> impl Iterator<Item = usize> + 't {
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    text.match_indices(name).filter_map(move |(at, _)| {
        let bytes = text.as_bytes();
        let open = at == 0 || !is_ident(bytes[at - 1]);
        let close = bytes.get(at + name.len()).is_none_or(|&b| !is_ident(b));
        (open && close).then_some(at)
    })
}

/// The expansion `s` opens with and its length. `None` for any form but
/// `$N`, `${N}`, `${N-d}` and `${N:-d}`, and for a zsh modifier or subscript.
fn parse_expansion(s: &str) -> Option<(Expansion<'_>, usize)> {
    let rest = s.strip_prefix('$')?;
    if let Some(braced) = rest.strip_prefix('{') {
        let inner = &braced[..braced.find('}')?];
        let name = &inner[..identifier_len(inner)];
        let op = &inner[name.len()..];
        if name.is_empty() || op.contains('{') {
            return None;
        }
        let expansion = if op.is_empty() {
            Expansion::Plain(name)
        } else if let Some(default) = op.strip_prefix(":-") {
            Expansion::WithDefault {
                name,
                colon: true,
                default,
            }
        } else {
            Expansion::WithDefault {
                name,
                colon: false,
                default: op.strip_prefix('-')?,
            }
        };
        return Some((expansion, inner.len() + 3));
    }
    let name = &rest[..identifier_len(rest)];
    if name.is_empty() || rest[name.len()..].starts_with([':', '[']) {
        return None;
    }
    Some((Expansion::Plain(name), name.len() + 1))
}

fn identifier_len(s: &str) -> usize {
    s.char_indices()
        .find(|&(i, c)| !(c == '_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())))
        .map_or(s.len(), |(i, _)| i)
}

fn push_char(values: &mut [Value], c: char) {
    for value in values {
        match value.last_mut() {
            Some(Piece::Text(text)) => text.push(c),
            _ => value.push(Piece::Text(c.to_string())),
        }
    }
}

/// Every `left` value followed by every `right` value.
fn concatenated(left: &[Value], right: &[Value]) -> Option<Vec<Value>> {
    if left.len() * right.len() > MAX_VALUES {
        return None;
    }
    let mut out = Vec::with_capacity(left.len() * right.len());
    for l in left {
        for r in right {
            let mut value = l.clone();
            for piece in r {
                match (value.last_mut(), piece) {
                    (Some(Piece::Text(text)), Piece::Text(more)) => text.push_str(more),
                    _ => value.push(piece.clone()),
                }
            }
            if value_bytes(&value) > MAX_VALUE_BYTES {
                return None;
            }
            out.push(value);
        }
    }
    Some(out)
}

fn value_bytes(value: &Value) -> usize {
    value
        .iter()
        .map(|piece| match piece {
            Piece::Text(text) => text.len(),
            Piece::ScratchTmpdir => 1,
        })
        .sum()
}

/// True when `value` is a path outside every `names` match: plain text that
/// names none, or a plain path below the scratch temp dir. A glob character
/// counts as unknown, since an unquoted expansion may match a protected file.
fn lies_outside(value: &Value, names: &dyn Fn(&str) -> bool) -> bool {
    match value.as_slice() {
        [] => true,
        [Piece::Text(path)] => !path.contains(GLOB_CHARS) && !names(path),
        [Piece::ScratchTmpdir, Piece::Text(rest)] => {
            rest.strip_prefix('/').is_some_and(|below| {
                !below.is_empty() && below.split('/').all(super::is_plain_path_segment)
            }) && !names(rest)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn may_name(command: &str, target: &str) -> bool {
        let parsed = shell_syntax::parse_shell(command);
        let scope = VariableScope::new(command, &parsed);
        scope.target_may_name(target, &|text| text.contains(".claude/"))
    }

    #[test]
    fn a_target_resolved_from_an_earlier_assignment_lands_where_it_points() {
        assert!(may_name("N=.claude/x; cat > \"$N\"", "\"$N\""));
        assert!(!may_name("N=/tmp/x; cat > \"$N\"", "\"$N\""));
        assert!(!may_name("D=/tmp; N=\"$D/x\"; cat > \"$N\"", "\"$N\""));
        assert!(may_name("D=.claude; N=\"$D/x\"; cat > \"$N\"", "\"$N\""));
    }

    #[test]
    fn an_unresolved_target_counts_as_a_write() {
        for (command, target) in [
            ("cat > \"$N\"", "\"$N\""),
            ("cat > \"$N\"; N=/tmp/x", "\"$N\""),
            ("true && N=/tmp/x; cat > \"$N\"", "\"$N\""),
            ("if true; then N=/tmp/x; fi; cat > \"$N\"", "\"$N\""),
            ("N=/tmp/x cat > \"$N\"", "\"$N\""),
            ("echo \"N=/tmp/x\"; cat > \"$N\"", "\"$N\""),
            ("echo hi # x; N=/tmp/x\ncat > \"$N\"", "\"$N\""),
            ("N=$(echo /tmp/x); cat > \"$N\"", "\"$N\""),
            ("N=/tmp/x; echo ${N:=y}; cat > \"$N\"", "\"$N\""),
            ("N=/tmp/x; cat > \"${N#/}\"", "\"${N#/}\""),
            ("N=/tmp/x; cat > $N:h", "$N:h"),
            ("N=/tmp/x; cat > $N[1]", "$N[1]"),
            ("N=/tmp/*; cat > $N", "$N"),
            ("N=~/x; cat > $N", "$N"),
            ("N=/tmp/x; cat > \"$1\"", "\"$1\""),
            ("N=/tmp/x; N=\"$N/y\"; cat > \"$N\"", "\"$N\""),
            ("cat > \"${TMPDIR}/x\"", "\"${TMPDIR}/x\""),
            ("cat > \"${TMPDIR:-/tmp}/../x\"", "\"${TMPDIR:-/tmp}/../x\""),
            (
                "N=/tmp/x\n# it's\nN=.claude/x\n# don't\ncat > \"$N\"",
                "\"$N\"",
            ),
            (
                "N=/tmp/x; echo \"${X:-\"'\"}\"; N=.claude/x; echo \"${X:-\"'\"}\"; cat > \"$N\"",
                "\"$N\"",
            ),
            (
                "N=/tmp/x; X=N; echo \"${(P)X::=.claude/x}\"; cat > \"$N\"",
                "\"$N\"",
            ),
            ("PWD=/tmp/x; cd .claude; cat > \"$PWD/x\"", "\"$PWD/x\""),
            (
                "OLDPWD=/tmp/x; cd .claude; cd /tmp; cat > \"$OLDPWD/x\"",
                "\"$OLDPWD/x\"",
            ),
            ("_=/tmp/x; echo .claude/x; cat > \"$_\"", "\"$_\""),
            ("N='/tmp/../.cla*/x'; cat > $N", "$N"),
            ("N=/tmp/x; cat > \"dir with space/../$N\"", "\"dir"),
            ("N=/tmp/x; cat > dir\\ x/../$N", "dir\\"),
        ] {
            assert!(may_name(command, target), "{command}");
        }
    }

    #[test]
    fn a_target_that_grows_past_the_work_cap_counts_as_a_write() {
        let refs = |name: &str| format!("${name}").repeat(200);
        let command = format!(
            "A=; B=\"{}\"; C=\"{}\"; D=\"{}\"; cat > \"$D\"",
            refs("A"),
            refs("B"),
            refs("C")
        );
        assert!(may_name(&command, "\"$D\""));
        let wide = format!("A=/tmp/x; B=\"{}\"; cat > \"$B\"", refs("A"));
        assert!(may_name(&wide, "\"$B\""));
    }

    #[test]
    fn a_literal_target_and_a_quoted_printf_flag_read_as_written() {
        let write = |command: &str| super::super::command_may_write_under(command, &[".claude/"]);
        assert!(!write("cat .claude/rules/a.md > '/tmp/price_$5.txt'"));
        assert!(write("N=/tmp/x; printf \"-v\" N .claude/x; cat a > \"$N\""));
    }

    #[test]
    fn a_heredoc_body_neither_binds_nor_hides_a_variable() {
        let literal = "N=/tmp/x; cat > \"$N\" <<'EOF'\nit's `.claude/x`\nEOF";
        assert!(!may_name(literal, "\"$N\""));
        let scratch = "N=\"${TMPDIR:-/tmp}/h.md\"; cat > \"$N\" <<'EOF'\nSee `.claude/x`.\nEOF";
        assert!(!may_name(scratch, "\"$N\""));
        let expanding = "N=/tmp/x; cat <<EOF\n${N:=.claude/x}\nEOF\ncat a > \"$N\"";
        assert!(may_name(expanding, "\"$N\""));
    }

    #[test]
    fn a_heredoc_terminator_is_no_command() {
        let command = "cat > /tmp/x.md <<'EOF'\n# Note\nSee .claude/rules/a.md.\nEOF";
        assert!(!super::super::command_may_write_under(
            command,
            &[".claude/"]
        ));
    }
}
