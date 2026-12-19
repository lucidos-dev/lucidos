//! INVARIANT: Rewrites a line holding a `cd` or a `for` loop into plain commands the
//! fast path already reads, or gives up. The rewrite only ever adds readings.
//! Every command keeps its own text. A `cd` adds a listing of the new directory and a
//! copy with each operand under it. A loop repeats its body once per word. So the rewrite proves the
//! line safe only when every expanded command would pass on its own (ADR 0728).
//!
//! Plan: `docs/plans/2026-12-18-command-judge-failures-never-break-work.md`, decision 15.

use tree_sitter::Node;

use super::{node_text, parse_shell, read_strict_command_name, read_strict_word, StrictWord};

const MAX_LOOP_WORDS: usize = 32;
const MAX_CWDS: usize = 8;
const MAX_FLAT_BYTES: usize = 16 * 1024;

/// The line rewritten without `cd` and `for`, or `None` when it holds neither or
/// holds a shape the rewrite does not prove. A copy under a `cd` names its operands
/// from `workspace` when one is given, so a secret path gate sees their full spelling.
pub fn flatten_cd_and_loops(script: &str, workspace: Option<&str>) -> Option<String> {
    if script.contains("CDPATH") {
        return None;
    }
    let parsed = parse_shell(script);
    if !parsed.is_clean() {
        return None;
    }
    let root = parsed.tree.as_ref()?.root_node();
    let mut flat = Flat {
        source: script,
        workspace: workspace.unwrap_or_default(),
        cwds: vec![String::new()],
        out: Vec::new(),
        rewrote: false,
    };
    flat.statements(root, None)?;
    let text = flat.out.join("; ");
    (flat.rewrote && text.len() <= MAX_FLAT_BYTES).then_some(text)
}

struct Flat<'s> {
    source: &'s str,
    workspace: &'s str,
    /// Every directory the line can be in by now, relative to where it started.
    /// A failed `cd` leaves the shell where it was, so a move only adds one.
    cwds: Vec<String>,
    out: Vec<String>,
    rewrote: bool,
}

/// The loop variable and the word it holds in this pass of the body.
type Binding<'a> = Option<(&'a str, &'a StrictWord)>;

impl Flat<'_> {
    fn statements(&mut self, node: Node<'_>, binding: Binding<'_>) -> Option<()> {
        match node.kind() {
            "program" | "do_group" | "list" => {
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if child.kind() == "comment" {
                        continue;
                    }
                    if !child.is_named() {
                        let separator = matches!(
                            node_text(child, self.source),
                            ";" | "\n" | "&&" | "||" | "do" | "done"
                        );
                        separator.then_some(())?;
                        continue;
                    }
                    self.statements(child, binding)?;
                }
                Some(())
            }
            "command" => {
                let words = self.command(node, binding)?;
                if words.first().is_some_and(|head| head.text == "cd") {
                    binding.is_none().then_some(())?;
                    return self.change_dir(&words);
                }
                self.emit(&[words]);
                Some(())
            }
            "pipeline" => {
                let mut stages = Vec::new();
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if !child.is_named() {
                        (node_text(child, self.source) == "|").then_some(())?;
                        continue;
                    }
                    (child.kind() == "command").then_some(())?;
                    let words = self.command(child, binding)?;
                    (words.first()?.text != "cd").then_some(())?;
                    stages.push(words);
                }
                self.emit(&stages);
                Some(())
            }
            "for_statement" => {
                binding.is_none().then_some(())?;
                self.for_loop(node)
            }
            _ => None,
        }
    }

    fn for_loop(&mut self, node: Node<'_>) -> Option<()> {
        let variable = node_text(node.child_by_field_name("variable")?, self.source);
        is_inert_loop_variable(variable).then_some(())?;
        let mut cursor = node.walk();
        let values: Vec<StrictWord> = node
            .children_by_field_name("value", &mut cursor)
            .map(|value| read_strict_word(value, self.source).ok())
            .collect::<Option<_>>()?;
        (!values.is_empty() && values.len() <= MAX_LOOP_WORDS).then_some(())?;
        let body = node.child_by_field_name("body")?;
        for value in &values {
            self.statements(body, Some((variable, value)))?;
        }
        self.rewrote = true;
        Some(())
    }

    fn command(&self, node: Node<'_>, binding: Binding<'_>) -> Option<Vec<StrictWord>> {
        let mut words = Vec::new();
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            match child.kind() {
                "command_name" => words.push(read_strict_command_name(child, self.source).ok()?),
                "comment" => {}
                _ if !child.is_named() => return None,
                _ => {
                    (!words.is_empty()).then_some(())?;
                    words.push(self.argument(child, binding)?);
                }
            }
        }
        (!words.is_empty()).then_some(words)
    }

    fn argument(&self, node: Node<'_>, binding: Binding<'_>) -> Option<StrictWord> {
        if let Ok(word) = read_strict_word(node, self.source) {
            return Some(word);
        }
        let (variable, value) = binding?;
        let text = node_text(node, self.source);
        let quoted = [format!("\"${variable}\""), format!("\"${{{variable}}}\"")];
        if quoted.iter().any(|spelling| spelling == text) {
            return Some(value.clone());
        }
        // An unquoted expansion splits and globs again, so only a word the
        // shell leaves whole reads the same.
        let unquoted = [format!("${variable}"), format!("${{{variable}}}")];
        let whole = !value.text.is_empty()
            && !value.has_unquoted_brace
            && value.text.chars().all(is_inert_char);
        (whole && unquoted.iter().any(|spelling| spelling == text)).then(|| value.clone())
    }

    fn change_dir(&mut self, words: &[StrictWord]) -> Option<()> {
        let [_, dir] = words else { return None };
        let target = dir.text.as_str();
        let plain = !target.is_empty()
            && !target.starts_with(['-', '/', '~'])
            && target
                .split('/')
                .all(|part| part != ".." && part.chars().all(is_plain_path_char));
        plain.then_some(())?;
        let moved: Vec<String> = self.cwds.iter().map(|cwd| join(cwd, target)).collect();
        // A later command with no operand acts on the new directory. So each
        // one is read under its full spelling, which the secret path gate matches.
        for cwd in &moved {
            let listing = [bare_word("ls"), bare_word(&join(self.workspace, cwd))];
            self.out.push(render(&listing, ""));
        }
        self.cwds.extend(moved);
        self.cwds.sort();
        self.cwds.dedup();
        (self.cwds.len() <= MAX_CWDS).then_some(())?;
        self.rewrote = true;
        Some(())
    }

    fn emit(&mut self, stages: &[Vec<StrictWord>]) {
        for cwd in &self.cwds {
            let base = match cwd.is_empty() {
                true => String::new(),
                false => join(self.workspace, cwd),
            };
            let line: Vec<String> = stages.iter().map(|words| render(words, &base)).collect();
            self.out.push(line.join(" | "));
        }
    }
}

fn bare_word(text: &str) -> StrictWord {
    StrictWord {
        text: text.to_string(),
        quoted: false,
        has_unquoted_brace: false,
        range: 0..0,
    }
}

fn is_plain_path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

/// A character an unquoted expansion neither splits on nor globs.
fn is_inert_char(c: char) -> bool {
    is_plain_path_char(c) || matches!(c, '/' | '+' | ',' | ':' | '=' | '@' | '%')
}

/// A loop variable the shell reads for nothing else. An uppercase name or one
/// with `_` can be `PATH`, `IFS` or `http_proxy`. zsh ties these lowercase
/// names to its search paths.
fn is_inert_loop_variable(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && !matches!(name, "path" | "cdpath" | "fpath" | "manpath")
}

fn is_bare_char(c: char) -> bool {
    is_plain_path_char(c) || matches!(c, '/' | '*' | '?' | '~' | '+' | ',' | ':' | '=' | '@' | '%')
}

fn join(cwd: &str, path: &str) -> String {
    match cwd {
        "" => path.to_string(),
        _ => format!("{cwd}/{path}"),
    }
}

/// One command as shell text. An operand that names a relative path moves under
/// `cwd`. A word stays bare only when the shell reads nothing in it beyond a glob.
fn render(words: &[StrictWord], cwd: &str) -> String {
    words
        .iter()
        .enumerate()
        .map(|(index, word)| {
            let operand = index > 0 && !word.text.starts_with(['-', '/', '~']);
            let text = match operand && !cwd.is_empty() {
                true => join(cwd, &word.text),
                false => word.text.clone(),
            };
            match !word.quoted && !text.is_empty() && text.chars().all(is_bare_char) {
                true => text,
                false => format!("'{}'", text.replace('\'', "'\\''")),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::flatten_cd_and_loops;

    fn flat(script: &str) -> Option<String> {
        flatten_cd_and_loops(script, None)
    }

    #[test]
    fn a_loop_repeats_its_body_per_word() {
        assert_eq!(
            flat("for f in a.csv 'b c.csv'; do head -3 \"$f\"; tail -1 \"$f\"; done").as_deref(),
            Some("head -3 a.csv; tail -1 a.csv; head -3 'b c.csv'; tail -1 'b c.csv'")
        );
        assert_eq!(
            flat("for f in a.csv b.csv; do tail -1 $f; done").as_deref(),
            Some("tail -1 a.csv; tail -1 b.csv")
        );
    }

    #[test]
    fn a_glob_word_stays_a_glob() {
        assert_eq!(
            flat("for f in data/*.csv; do head -3 \"$f\"; done").as_deref(),
            Some("head -3 data/*.csv")
        );
    }

    #[test]
    fn a_cd_adds_a_reading_under_the_new_directory() {
        assert_eq!(
            flat("cd data/logs; for f in *.csv; do head -3 \"$f\"; done").as_deref(),
            Some("ls data/logs; head -3 *.csv; head -3 data/logs/*.csv")
        );
        assert_eq!(
            flat("cd data && ls -la | head -3").as_deref(),
            Some("ls data; ls -la | head -3; ls -la | head -3")
        );
        assert_eq!(
            flatten_cd_and_loops("cd logs; cat a.txt", Some("/ws")).as_deref(),
            Some("ls /ws/logs; cat a.txt; cat /ws/logs/a.txt")
        );
    }

    #[test]
    fn shapes_the_rewrite_does_not_prove_give_up() {
        for script in [
            "head -3 a.txt",
            "cd ..; cat x",
            "cd /etc; cat passwd",
            "cd ~/.ssh; cat id_rsa",
            "cd \"$HOME\"; ls",
            "CDPATH=/etc cd x; cat y",
            "for f in $(ls); do cat \"$f\"; done",
            "for f in a; do \"$f\"; done",
            "for f in a; do cat \"$f\" > out; done",
            "for f in a; do cat \"$g\"; done",
            "for f in a; do for g in b; do cat $g; done; done",
            "for f in a; do cd x; done",
            "for f; do cat \"$f\"; done",
            "cd data & ls",
            "(cd data; ls)",
            "for f in 'a -o x'; do sort $f; done",
            "for f in *.csv; do cat ${f}; done",
            "for f in ''; do cat $f; done",
            "for PATH in bin; do ls; done",
            "for my_var in a; do cat \"$my_var\"; done",
            "for path in bin; do ls; done",
        ] {
            assert_eq!(flat(script), None, "{script}");
        }
    }
}
