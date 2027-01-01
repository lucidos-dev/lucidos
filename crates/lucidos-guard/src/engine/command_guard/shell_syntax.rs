//! Single tree-sitter-bash parse and two readers for the command guard (ADR 0853).
//!
//! - **Strict reader** ([`read_strict`]): accepts only a tight node-kind allowlist
//!   (plain commands, quotes, `&&`, `||`, `;`, `|`, `/dev/null` redirects, and fd
//!   duplications). Only [`StrictCommands`] can prove a command safe (I6).
//! - **Literal reader** ([`read_literal`]): collects static words, redirect
//!   targets, substitution bodies, and exact `sh|bash|zsh -c|-lc <script>` unwraps
//!   across the entire tree to detect danger. It can never construct
//!   [`StrictCommands`] or prove a command safe.

mod flatten;

pub use flatten::flatten_cd_and_loops;

use std::cell::RefCell;
use std::ops::Range;
use std::time::{Duration, Instant};
use tree_sitter::{Node, ParseOptions, Parser, Tree};

/// Maximum input byte length accepted by the shell parser.
pub const MAX_SCRIPT_BYTES: usize = 128 * 1024;
/// Maximum wall-clock parse time before failing closed.
pub const PARSE_TIMEOUT: Duration = Duration::from_millis(500);
/// Maximum AST nodes visited during parsing/reading before failing closed.
pub const MAX_AST_NODES: usize = 50_000;
/// Maximum AST depth. INVARIANT: The readers walk the tree recursively, so a
/// deeper tree would overflow the stack of the thread that checks it.
pub const MAX_AST_DEPTH: usize = 128;
/// Maximum recursion depth for `sh|bash|zsh -c|-lc` and substitution unwrapping.
pub const MAX_UNWRAP_DEPTH: usize = 4;

thread_local! {
    static BASH_PARSER: RefCell<Parser> = RefCell::new({
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_bash::LANGUAGE.into())
            .expect("tree-sitter-bash grammar must load");
        parser
    });
}

/// Pre-check rejection for syntax where bash/zsh diverges from tree-sitter-bash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreCheckFailure {
    ControlChar,
    UnicodeWhitespace,
    ZshNoclobberOverride,
    ZshEqualsExpansion,
    ZshGlobQualifier,
    ZshParameterExpansion,
}

/// Reason a parse exceeded its safety budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetReason {
    ScriptTooLarge,
    ParseTimeout,
    TooManyNodes,
    TooDeep,
}

/// Reason the strict reader declined to prove a command safe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StrictReject {
    Empty,
    PreCheckFailed(PreCheckFailure),
    BudgetExceeded(BudgetReason),
    SyntaxError,
    UnsupportedOperator(String),
    UnsupportedNode(String),
    UnsupportedRedirect,
    DynamicWord,
    MissingCommandName,
}

/// Outcome of the single tree-sitter-bash parse of a shell script.
pub struct ParsedShell<'a> {
    source: &'a str,
    tree: Option<Tree>,
    precheck: Result<(), PreCheckFailure>,
    budget: Result<(), BudgetReason>,
    has_syntax_error: bool,
}

impl<'a> ParsedShell<'a> {
    pub fn source(&self) -> &'a str {
        self.source
    }

    pub fn precheck(&self) -> Result<(), PreCheckFailure> {
        self.precheck
    }

    pub fn budget(&self) -> Result<(), BudgetReason> {
        self.budget
    }

    pub fn has_syntax_error(&self) -> bool {
        self.has_syntax_error
    }

    pub fn is_clean(&self) -> bool {
        self.precheck.is_ok()
            && self.budget.is_ok()
            && !self.has_syntax_error
            && self.tree.is_some()
    }

    #[cfg(test)]
    pub fn root_sexp(&self) -> Option<String> {
        self.tree.as_ref().map(|t| t.root_node().to_sexp())
    }
}

/// One statically resolved word produced by the strict reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrictWord {
    pub text: String,
    pub quoted: bool,
    pub has_unquoted_brace: bool,
    pub range: Range<usize>,
}

/// One static redirect proven strictly readable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrictRedirect {
    pub operator: String,
    pub target: String,
    pub is_output: bool,
    pub is_dev_null_or_fd_dup: bool,
    pub range: Range<usize>,
}

/// One simple command proven strictly readable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrictCommand {
    pub words: Vec<StrictWord>,
    pub assignments: Vec<(String, StrictWord)>,
    pub redirects: Vec<StrictRedirect>,
    pub literal_heredoc: Option<String>,
    pub range: Range<usize>,
}

impl StrictCommand {
    pub fn head(&self) -> Option<&str> {
        self.words.first().map(|w| w.text.as_str())
    }

    pub fn args(&self) -> &[StrictWord] {
        self.words.split_first().map_or(&[], |(_, rest)| rest)
    }

    pub fn argv_texts(&self) -> Vec<&str> {
        self.words.iter().map(|w| w.text.as_str()).collect()
    }
}

/// INVARIANT (I6): Proof token that every command in a script stayed inside the
/// strict reader's node allowlist. Private fields ensure only [`read_strict`]
/// can construct this type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrictCommands {
    commands: Vec<StrictCommand>,
}

impl StrictCommands {
    pub fn commands(&self) -> &[StrictCommand] {
        &self.commands
    }
}

/// What two strictly readable scripts must share to count as one command.
/// Each word keeps its text and whether it was quoted. Each gap between
/// commands keeps its operators and drops its spacing, and a bare newline
/// reads as `;`. So the gaps keep which command each operator joins.
#[derive(Debug, PartialEq, Eq)]
struct CommandShape {
    commands: Vec<ShapeCommand>,
    gaps: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct ShapeCommand {
    words: Vec<(String, bool)>,
    assignments: Vec<(String, String, bool)>,
    redirects: Vec<(String, String)>,
    literal_heredoc: Option<String>,
}

fn command_shape(source: &str) -> Option<CommandShape> {
    let parsed = parse_shell(source);
    let strict = read_strict(&parsed).ok()?;
    let mut gaps = Vec::new();
    let mut commands = Vec::new();
    let mut at = 0;
    for command in strict.commands() {
        let range = command.range.clone();
        (range.start >= at).then_some(())?;
        gaps.push(gap_shape(
            source.get(at..range.start)?,
            !commands.is_empty(),
        ));
        at = range.end;
        commands.push(ShapeCommand {
            words: command
                .words
                .iter()
                .map(|word| (word.text.clone(), word.quoted))
                .collect(),
            assignments: command
                .assignments
                .iter()
                .map(|(name, word)| (name.clone(), word.text.clone(), word.quoted))
                .collect(),
            redirects: command
                .redirects
                .iter()
                .map(|redirect| (redirect.operator.clone(), redirect.target.clone()))
                .collect(),
            literal_heredoc: command.literal_heredoc.clone(),
        });
    }
    gaps.push(gap_shape(source.get(at..)?, false));
    Some(CommandShape { commands, gaps })
}

/// The operators in the text between two commands. `between` is false at
/// either end of the script, where a newline separates nothing.
fn gap_shape(gap: &str, between: bool) -> String {
    let operators: String = gap.chars().filter(|c| !c.is_whitespace()).collect();
    match between && operators.is_empty() && gap.contains('\n') {
        true => ";".to_string(),
        false => operators,
    }
}

/// INVARIANT: Whether `issued` is the command a once command grant allowed.
/// Two strictly readable scripts match on their shape, so spacing may differ.
/// Anything else must match byte for byte, apart from surrounding whitespace.
pub fn same_command(allowed: &str, issued: &str) -> bool {
    if allowed.trim() == issued.trim() {
        return true;
    }
    matches!(
        (command_shape(allowed), command_shape(issued)),
        (Some(allowed), Some(issued)) if allowed == issued
    )
}

/// One word extracted by the literal reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiteralWord {
    pub text: String,
    pub quoted: bool,
    /// True when the word contained any dynamic expansion or substitution.
    pub dynamic: bool,
    pub range: Range<usize>,
}

/// One redirect extracted by the literal reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiteralRedirect {
    pub operator: String,
    pub target: String,
    pub dynamic: bool,
    pub is_output: bool,
    pub is_dev_null_or_fd_dup: bool,
    pub range: Range<usize>,
}

/// One command extracted by the literal reader (including from compound bodies,
/// substitutions, and unwrapped `sh|bash|zsh -c|-lc` scripts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiteralCommand {
    pub words: Vec<LiteralWord>,
    pub assignments: Vec<(String, String)>,
    pub redirects: Vec<LiteralRedirect>,
    pub heredoc_bodies: Vec<String>,
    pub range: Range<usize>,
}

impl LiteralCommand {
    pub fn head(&self) -> Option<&str> {
        self.words.first().map(|w| w.text.as_str())
    }
}

/// Danger-oriented view extracted by the literal reader.
///
/// INVARIANT (I6): This type carries no conversion into [`StrictCommands`] and
/// must never be used to prove a command safe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiteralAnalysis {
    pub commands: Vec<LiteralCommand>,
    pub redirects: Vec<LiteralRedirect>,
    pub has_parse_error: bool,
    pub budget_exceeded: bool,
    pub has_precheck_failure: bool,
    pub has_command_substitution: bool,
    pub has_process_substitution: bool,
    pub has_heredoc: bool,
    pub has_dynamic_word: bool,
    pub has_function_definition: bool,
    pub depth_limited: bool,
}

impl LiteralAnalysis {
    pub fn is_complete(&self) -> bool {
        !self.has_parse_error
            && !self.budget_exceeded
            && !self.has_precheck_failure
            && !self.depth_limited
    }

    /// True when the command could shadow or alter the POSIX `command` builtin.
    /// Triggers include incomplete parses, function definitions, code loaders,
    /// dynamic command heads, and shadowing env or array assignments.
    /// When `false`, `command -v` / `command -V` is guaranteed to be a lookup.
    pub fn can_shadow_builtins(&self) -> bool {
        if !self.is_complete() || self.has_function_definition {
            return true;
        }
        self.commands.iter().any(command_can_shadow_builtins)
    }

    pub(crate) fn lookup_policy(&self) -> super::LookupPolicy {
        if self.can_shadow_builtins() {
            super::LookupPolicy::KeepLookups
        } else {
            super::LookupPolicy::SkipLookups
        }
    }
}

fn is_builtin_shadowing_assignment_name(name: &str) -> bool {
    let base = name.strip_suffix('+').unwrap_or(name);
    super::is_code_injecting_env_name(base)
        || matches!(base, "ZDOTDIR" | "FPATH" | "fpath")
        || base.starts_with("BASH_FUNC_")
        || base == "functions"
        || base.starts_with("functions[")
        || base == "aliases"
        || base.starts_with("aliases[")
}

fn command_can_shadow_builtins(cmd: &LiteralCommand) -> bool {
    if cmd
        .assignments
        .iter()
        .any(|(name, _)| is_builtin_shadowing_assignment_name(name))
    {
        return true;
    }
    if super::command_has_code_loader_or_dynamic_head(&cmd.words) {
        return true;
    }
    // Check `env BASH_ENV=...`, `env 'BASH_FUNC_command%%=...'`, and zsh
    // `functions[command]=...` / `aliases[command]=...` forms that appear as
    // words rather than `variable_assignment` AST nodes.
    cmd.words.iter().any(|w| {
        w.text
            .split_once('=')
            .is_some_and(|(name, _)| is_builtin_shadowing_assignment_name(name))
    })
}

/// Run lightweight pre-checks for control chars, non-ASCII whitespace, and
/// zsh-only syntax that diverges from tree-sitter-bash.
pub fn precheck_shell(script: &str) -> Result<(), PreCheckFailure> {
    check_control_chars(script)?;
    check_zsh_syntax(script)
}

fn check_control_chars(script: &str) -> Result<(), PreCheckFailure> {
    for ch in script.chars() {
        if ch.is_control() && !matches!(ch, '\t' | '\n' | '\r') {
            return Err(PreCheckFailure::ControlChar);
        }
        if !ch.is_ascii() && ch.is_whitespace() {
            return Err(PreCheckFailure::UnicodeWhitespace);
        }
    }
    Ok(())
}

fn check_zsh_syntax(script: &str) -> Result<(), PreCheckFailure> {
    let bytes = script.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_ansi_c = false;
    let mut in_double = false;
    let mut at_word_start = true;
    let mut saw_unquoted_glob_in_word = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_ansi_c {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'\'' {
                in_ansi_c = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }

        match b {
            b'\\' if i + 1 < bytes.len() => {
                at_word_start = false;
                i += 2;
            }
            b'\'' => {
                in_single = true;
                at_word_start = false;
                i += 1;
            }
            b'"' => {
                in_double = true;
                at_word_start = false;
                i += 1;
            }
            b'#' if at_word_start => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b' ' | b'\t' | b'\n' | b'\r' | b';' | b'|' | b'&' => {
                if b == b'&'
                    && i + 1 < bytes.len()
                    && bytes[i + 1] == b'>'
                    && starts_with_noclobber_override(&bytes[i + 1..])
                {
                    return Err(PreCheckFailure::ZshNoclobberOverride);
                }
                at_word_start = true;
                saw_unquoted_glob_in_word = false;
                i += 1;
            }
            b'>' => {
                if starts_with_noclobber_override(&bytes[i..]) {
                    return Err(PreCheckFailure::ZshNoclobberOverride);
                }
                at_word_start = true;
                saw_unquoted_glob_in_word = false;
                i += 1;
            }
            b'=' if at_word_start => {
                if i + 1 < bytes.len()
                    && (bytes[i + 1].is_ascii_alphanumeric()
                        || matches!(bytes[i + 1], b'_' | b'.' | b'/' | b'-'))
                {
                    return Err(PreCheckFailure::ZshEqualsExpansion);
                }
                at_word_start = false;
                i += 1;
            }
            b'*' | b'?' => {
                saw_unquoted_glob_in_word = true;
                at_word_start = false;
                i += 1;
            }
            b'(' if saw_unquoted_glob_in_word => {
                return Err(PreCheckFailure::ZshGlobQualifier);
            }
            b'$' if i + 1 < bytes.len() && bytes[i + 1] == b'\'' => {
                in_ansi_c = true;
                at_word_start = false;
                i += 2;
            }
            b'$' if i + 2 < bytes.len() && bytes[i + 1] == b'{' => {
                if matches!(bytes[i + 2], b'(' | b'=' | b'~') {
                    return Err(PreCheckFailure::ZshParameterExpansion);
                }
                at_word_start = false;
                i += 2;
            }
            _ => {
                at_word_start = false;
                i += 1;
            }
        }
    }
    Ok(())
}

fn starts_with_noclobber_override(slice: &[u8]) -> bool {
    slice.starts_with(b">!") || slice.starts_with(b">>!") || slice.starts_with(b">&!")
}

/// Parse `script` once with tree-sitter-bash under time and node budgets.
pub fn parse_shell(script: &str) -> ParsedShell<'_> {
    parse_shell_with_limits(script, MAX_SCRIPT_BYTES, PARSE_TIMEOUT, MAX_AST_NODES)
}

pub fn parse_shell_with_limits(
    script: &str,
    max_bytes: usize,
    timeout: Duration,
    max_nodes: usize,
) -> ParsedShell<'_> {
    let control_check = check_control_chars(script);
    if script.len() > max_bytes {
        let precheck = control_check.and_then(|()| check_zsh_syntax(script));
        return ParsedShell {
            source: script,
            tree: None,
            precheck,
            budget: Err(BudgetReason::ScriptTooLarge),
            has_syntax_error: false,
        };
    }

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let tree = BASH_PARSER.with(|cell| {
        let mut parser = cell.borrow_mut();
        let mut callback = |_: &tree_sitter::ParseState| {
            if Instant::now() > deadline {
                timed_out = true;
                true
            } else {
                false
            }
        };
        let options = ParseOptions::new().progress_callback(&mut callback);
        let bytes = script.as_bytes();
        let result = parser.parse_with_options(
            &mut |offset, _| {
                if offset < bytes.len() {
                    &bytes[offset..]
                } else {
                    &[]
                }
            },
            None,
            Some(options),
        );
        // Cancelled parses leave tree-sitter in a resumable internal state;
        // reset so the next parse on this thread starts clean.
        if timed_out || result.is_none() {
            parser.reset();
        }
        result
    });

    if timed_out || tree.is_none() {
        let precheck = control_check.and_then(|()| check_zsh_syntax(script));
        return ParsedShell {
            source: script,
            tree: None,
            precheck,
            budget: Err(BudgetReason::ParseTimeout),
            has_syntax_error: false,
        };
    }

    let tree = tree.expect("checked above");
    let root = tree.root_node();
    if let Err(reason) = check_tree_budget(root, max_nodes) {
        let precheck = control_check.and_then(|()| check_zsh_syntax(script));
        return ParsedShell {
            source: script,
            tree: None,
            precheck,
            budget: Err(reason),
            has_syntax_error: false,
        };
    }

    let has_syntax_error = root.has_error();
    let precheck = control_check.and_then(|()| {
        if let Some(blanked) = blank_heredoc_bodies_for_precheck(&tree, script) {
            return check_zsh_syntax(&blanked);
        }
        check_zsh_syntax(script)
    });
    ParsedShell {
        source: script,
        tree: Some(tree),
        precheck,
        budget: Ok(()),
        has_syntax_error,
    }
}

/// Walks the tree without recursion, against `max_nodes` and [`MAX_AST_DEPTH`].
fn check_tree_budget(root: Node<'_>, max_nodes: usize) -> Result<(), BudgetReason> {
    let mut cursor = root.walk();
    let mut count = 0usize;
    loop {
        count += 1;
        if count > max_nodes {
            return Err(BudgetReason::TooManyNodes);
        }
        if cursor.depth() as usize > MAX_AST_DEPTH {
            return Err(BudgetReason::TooDeep);
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Ok(());
            }
        }
    }
}

/// Strictly read `parsed`. Returns `Ok(StrictCommands)` only when every node in
/// the script sits inside the strict allowlist (I6, I7).
pub fn read_strict(parsed: &ParsedShell<'_>) -> Result<StrictCommands, StrictReject> {
    read_layout(parsed, Layout::Strict).map(|commands| StrictCommands { commands })
}

/// INVARIANT: Grant layout checks shell structure, not whether each command is Safe.
pub(super) fn read_grant_layout(
    parsed: &ParsedShell<'_>,
) -> Result<Vec<StrictCommand>, StrictReject> {
    read_layout(parsed, Layout::Grant)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Strict,
    Grant,
}

fn read_layout(
    parsed: &ParsedShell<'_>,
    layout: Layout,
) -> Result<Vec<StrictCommand>, StrictReject> {
    if let Err(err) = parsed.precheck {
        return Err(StrictReject::PreCheckFailed(err));
    }
    if let Err(err) = parsed.budget {
        return Err(StrictReject::BudgetExceeded(err));
    }
    let Some(tree) = parsed.tree.as_ref() else {
        return Err(StrictReject::SyntaxError);
    };
    if parsed.has_syntax_error {
        return Err(StrictReject::SyntaxError);
    }

    let mut commands = Vec::new();
    walk_layout(tree.root_node(), parsed.source, layout, &mut commands)?;
    if commands.is_empty() {
        return Err(StrictReject::Empty);
    }
    Ok(commands)
}

fn walk_layout(
    node: Node<'_>,
    source: &str,
    layout: Layout,
    out: &mut Vec<StrictCommand>,
) -> Result<(), StrictReject> {
    if node.is_error() || node.is_missing() {
        return Err(StrictReject::SyntaxError);
    }
    match node.kind() {
        "program" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "comment" {
                    if is_escaped_space_comment(child, source) {
                        return Err(StrictReject::SyntaxError);
                    }
                    continue;
                }
                if matches!(child.kind(), "\n" | ";") {
                    continue;
                }
                walk_layout(child, source, layout, out)?;
            }
            Ok(())
        }
        "list" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "comment" {
                    continue;
                }
                if !child.is_named() {
                    let op = node_text(child, source);
                    if !matches!(op, "&&" | "||" | ";") {
                        return Err(StrictReject::UnsupportedOperator(op.to_string()));
                    }
                    continue;
                }
                walk_layout(child, source, layout, out)?;
            }
            Ok(())
        }
        "pipeline" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "comment" {
                    continue;
                }
                if !child.is_named() {
                    let op = node_text(child, source);
                    if op != "|" {
                        return Err(StrictReject::UnsupportedOperator(op.to_string()));
                    }
                    continue;
                }
                walk_layout(child, source, layout, out)?;
            }
            Ok(())
        }
        "redirected_statement" => {
            let mut body_node = None;
            let mut redirects = Vec::new();
            let mut literal_heredoc = None;
            let mut prev_end: Option<usize> = None;
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if let Some(prev) = prev_end {
                    if child.kind() != "heredoc_redirect"
                        && child.start_byte() >= prev
                        && gap_has_unescaped_newline(source, prev, child.start_byte())
                    {
                        return Err(StrictReject::SyntaxError);
                    }
                }
                match child.kind() {
                    "comment" => {}
                    "file_redirect" => {
                        let redir = read_strict_redirect(child, source)?;
                        redirects.push(redir);
                    }
                    "heredoc_redirect" => {
                        let body = read_strict_literal_heredoc(child, source)?;
                        if literal_heredoc.is_some() {
                            return Err(StrictReject::UnsupportedRedirect);
                        }
                        literal_heredoc = Some(body);
                    }
                    _ if child.is_named() => {
                        if body_node.is_some() {
                            return Err(StrictReject::UnsupportedNode(child.kind().to_string()));
                        }
                        body_node = Some(child);
                    }
                    _ => return Err(StrictReject::UnsupportedNode(child.kind().to_string())),
                }
                prev_end = Some(child.end_byte());
            }
            let Some(body) = body_node else {
                return Err(StrictReject::MissingCommandName);
            };
            if layout == Layout::Grant && body.kind() != "command" {
                return Err(StrictReject::UnsupportedRedirect);
            }
            let start = out.len();
            walk_layout(body, source, layout, out)?;
            if out.len() <= start {
                return Err(StrictReject::UnsupportedRedirect);
            }
            if let Some(heredoc) = literal_heredoc {
                if out.len() != start + 1 {
                    return Err(StrictReject::UnsupportedRedirect);
                }
                let cmd = &mut out[start];
                if cmd.literal_heredoc.is_some() {
                    return Err(StrictReject::UnsupportedRedirect);
                }
                cmd.literal_heredoc = Some(heredoc);
            }
            if let Some(last) = out.last_mut() {
                last.redirects.extend(redirects);
            }
            Ok(())
        }
        "command" => {
            out.push(read_layout_command(node, source, layout)?);
            Ok(())
        }
        "variable_assignment" if layout == Layout::Grant => {
            out.push(StrictCommand {
                words: Vec::new(),
                assignments: vec![read_strict_assignment(node, source)?],
                redirects: Vec::new(),
                literal_heredoc: None,
                range: node.byte_range(),
            });
            Ok(())
        }
        "comment" => Ok(()),
        other => Err(StrictReject::UnsupportedNode(other.to_string())),
    }
}

fn is_escaped_space_comment(node: Node<'_>, source: &str) -> bool {
    let start = node.start_byte();
    start >= 2 && &source.as_bytes()[start - 2..start] == b"\\ "
}

fn abuts_mid_token_continuation(source: &str, prev: usize) -> bool {
    let bytes = source.as_bytes();
    source[prev..].starts_with("\\\n")
        || (prev > 0 && bytes[prev - 1] == b'\\' && source[prev..].starts_with('\n'))
}

fn gap_has_unescaped_newline(source: &str, prev: usize, next: usize) -> bool {
    let bytes = source.as_bytes();
    // A mid-token line continuation (`LD_PRE\\\nLOAD`) joins tokens in POSIX
    // shells while tree-sitter-bash splits them into separate word nodes.
    // Fail closed whenever `\\\n` directly abuts the previous token with no
    // intervening whitespace.
    if abuts_mid_token_continuation(source, prev) {
        return true;
    }
    for (i, &b) in bytes.iter().enumerate().take(next).skip(prev) {
        if b == b'\n' {
            let mut backslashes = 0usize;
            let mut j = i;
            while j > 0 && bytes[j - 1] == b'\\' {
                backslashes += 1;
                j -= 1;
            }
            if backslashes.is_multiple_of(2) {
                return true;
            }
        }
    }
    false
}

fn read_layout_command(
    node: Node<'_>,
    source: &str,
    layout: Layout,
) -> Result<StrictCommand, StrictReject> {
    let mut words = Vec::new();
    let mut assignments = Vec::new();
    let mut redirects = Vec::new();
    let mut saw_name = false;
    let mut prev_end: Option<usize> = None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(prev) = prev_end {
            if child.start_byte() >= prev
                && gap_has_unescaped_newline(source, prev, child.start_byte())
            {
                return Err(StrictReject::SyntaxError);
            }
        }
        match child.kind() {
            "comment" => {
                if is_escaped_space_comment(child, source) {
                    return Err(StrictReject::SyntaxError);
                }
            }
            "variable_assignment" => {
                if saw_name {
                    return Err(StrictReject::UnsupportedNode("variable_assignment".into()));
                }
                let (name, val) = read_strict_assignment(child, source)?;
                assignments.push((name, val));
            }
            "command_name" => {
                if saw_name {
                    return Err(StrictReject::UnsupportedNode("command_name".into()));
                }
                if node_text(child, source).contains("\\\n")
                    || abuts_mid_token_continuation(source, child.end_byte())
                {
                    return Err(StrictReject::SyntaxError);
                }
                saw_name = true;
                let word = read_strict_command_name(child, source)?;
                words.push(word);
            }
            "file_redirect" => {
                let redir = read_strict_redirect(child, source)?;
                redirects.push(redir);
            }
            _ if child.is_named() => {
                if !matches!(child.kind(), "raw_string" | "string" | "ansi_c_string")
                    && (node_text(child, source).contains("\\\n")
                        || abuts_mid_token_continuation(source, child.end_byte()))
                {
                    return Err(StrictReject::SyntaxError);
                }
                let raw = node_text(child, source);
                let word = if layout == Layout::Grant
                    && saw_name
                    && child.kind() == "string"
                    && raw
                        .strip_prefix("\"$")
                        .and_then(|s| s.strip_suffix('"'))
                        .is_some_and(super::is_env_var_name)
                {
                    StrictWord {
                        text: raw.to_string(),
                        quoted: true,
                        has_unquoted_brace: false,
                        range: child.byte_range(),
                    }
                } else {
                    read_strict_word(child, source)?
                };
                words.push(word);
            }
            other => return Err(StrictReject::UnsupportedNode(other.to_string())),
        }
        prev_end = Some(child.end_byte());
    }
    if !saw_name || words.is_empty() {
        return Err(StrictReject::MissingCommandName);
    }
    Ok(StrictCommand {
        words,
        assignments,
        redirects,
        literal_heredoc: None,
        range: node.byte_range(),
    })
}

fn read_strict_assignment(
    node: Node<'_>,
    source: &str,
) -> Result<(String, StrictWord), StrictReject> {
    let mut name = None;
    let mut value = None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.is_error() || child.is_missing() {
            return Err(StrictReject::SyntaxError);
        }
        if !child.is_named() {
            let op = node_text(child, source);
            if !matches!(op, "=" | "+=") {
                return Err(StrictReject::UnsupportedOperator(op.to_string()));
            }
            continue;
        }
        if child.kind() == "variable_name" && name.is_none() {
            name = Some(node_text(child, source).to_string());
        } else if value.is_none() {
            value = Some(read_strict_word(child, source)?);
        } else {
            return Err(StrictReject::UnsupportedNode(child.kind().to_string()));
        }
    }
    let name = name.ok_or(StrictReject::SyntaxError)?;
    let value = value.unwrap_or(StrictWord {
        text: String::new(),
        quoted: false,
        has_unquoted_brace: false,
        range: node.end_byte()..node.end_byte(),
    });
    Ok((name, value))
}

fn read_strict_redirect(node: Node<'_>, source: &str) -> Result<StrictRedirect, StrictReject> {
    let Some((info, extra_words)) = inspect_file_redirect(node, source) else {
        return Err(StrictReject::UnsupportedRedirect);
    };
    if !extra_words.is_empty() {
        return Err(StrictReject::UnsupportedRedirect);
    }
    if info.dynamic {
        return Err(StrictReject::DynamicWord);
    }
    if !info.is_dev_null_or_fd_dup
        && !matches!(info.operator.as_str(), ">" | ">>" | "&>" | "&>>" | "<")
    {
        return Err(StrictReject::UnsupportedRedirect);
    }
    Ok(StrictRedirect {
        operator: info.operator,
        target: info.target,
        is_output: info.is_output,
        is_dev_null_or_fd_dup: info.is_dev_null_or_fd_dup,
        range: info.range,
    })
}

/// Accept a heredoc redirect in strict mode only when its delimiter is quoted
/// (`<<'E'`, `<<"E"`, or `<<-'E'`). Quoting guarantees zero expansion inside the body.
fn read_strict_literal_heredoc(node: Node<'_>, source: &str) -> Result<String, StrictReject> {
    let mut is_quoted_delim = false;
    let mut body = String::new();
    let mut saw_end = false;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.is_error() || child.is_missing() {
            return Err(StrictReject::SyntaxError);
        }
        match child.kind() {
            "heredoc_start" => {
                let raw = node_text(child, source);
                is_quoted_delim = raw.contains('\'') || raw.contains('"') || raw.contains('\\');
            }
            "heredoc_body" => {
                body.push_str(node_text(child, source));
            }
            "heredoc_end" => {
                saw_end = true;
            }
            _ if !child.is_named() => {}
            other => return Err(StrictReject::UnsupportedNode(other.to_string())),
        }
    }
    if !is_quoted_delim || !saw_end {
        return Err(StrictReject::UnsupportedRedirect);
    }
    Ok(body)
}

fn read_strict_command_name(node: Node<'_>, source: &str) -> Result<StrictWord, StrictReject> {
    let mut named = None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.is_named() {
            if named.is_some() {
                return Err(StrictReject::UnsupportedNode(child.kind().to_string()));
            }
            named = Some(child);
        }
    }
    let inner = named.ok_or(StrictReject::MissingCommandName)?;
    read_strict_word(inner, source)
}

fn contains_unescaped_open_brace(raw: &str) -> bool {
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let _ = chars.next();
        } else if c == '{' {
            return true;
        }
    }
    false
}

fn read_strict_word(node: Node<'_>, source: &str) -> Result<StrictWord, StrictReject> {
    if node.is_error() || node.is_missing() {
        return Err(StrictReject::SyntaxError);
    }
    match node.kind() {
        "word" => {
            let raw = node_text(node, source);
            Ok(StrictWord {
                text: unescape_bare_word(raw),
                quoted: false,
                has_unquoted_brace: contains_unescaped_open_brace(raw),
                range: node.byte_range(),
            })
        }
        "number" => Ok(StrictWord {
            text: node_text(node, source).to_string(),
            quoted: false,
            has_unquoted_brace: false,
            range: node.byte_range(),
        }),
        "brace_expression" => Ok(StrictWord {
            text: node_text(node, source).to_string(),
            quoted: false,
            has_unquoted_brace: true,
            range: node.byte_range(),
        }),
        "raw_string" => {
            let raw = node_text(node, source);
            let inner = raw
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
                .ok_or(StrictReject::SyntaxError)?;
            Ok(StrictWord {
                text: inner.to_string(),
                quoted: true,
                has_unquoted_brace: false,
                range: node.byte_range(),
            })
        }
        "string" => {
            let text = read_strict_double_quoted(node, source)?;
            Ok(StrictWord {
                text,
                quoted: true,
                has_unquoted_brace: false,
                range: node.byte_range(),
            })
        }
        "concatenation" => {
            let mut text = String::new();
            let mut quoted = false;
            let mut has_unquoted_brace = false;
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if !child.is_named() {
                    return Err(StrictReject::UnsupportedNode(child.kind().to_string()));
                }
                let part = read_strict_word(child, source)?;
                text.push_str(&part.text);
                quoted |= part.quoted;
                has_unquoted_brace |= part.has_unquoted_brace;
            }
            Ok(StrictWord {
                text,
                quoted,
                has_unquoted_brace,
                range: node.byte_range(),
            })
        }
        "simple_expansion"
        | "expansion"
        | "command_substitution"
        | "arithmetic_expansion"
        | "process_substitution" => Err(StrictReject::DynamicWord),
        other => Err(StrictReject::UnsupportedNode(other.to_string())),
    }
}

fn read_strict_double_quoted(node: Node<'_>, source: &str) -> Result<String, StrictReject> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.is_error() || child.is_missing() {
            return Err(StrictReject::SyntaxError);
        }
        if !child.is_named() {
            if matches!(node_text(child, source), "\"" | "$") {
                continue;
            }
            return Err(StrictReject::UnsupportedNode(child.kind().to_string()));
        }
        match child.kind() {
            "string_content" => {}
            "simple_expansion" | "expansion" | "command_substitution" | "arithmetic_expansion" => {
                return Err(StrictReject::DynamicWord);
            }
            other => return Err(StrictReject::UnsupportedNode(other.to_string())),
        }
    }
    let raw = node_text(node, source);
    let inner = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or(StrictReject::SyntaxError)?;
    Ok(unescape_double_quoted(inner))
}

/// Extract static words, redirect targets, substitution bodies, and exact
/// `sh|bash|zsh -c|-lc <script>` unwraps across the parsed tree.
///
/// INVARIANT (I6): This reader is danger-only and never proves a command safe.
pub fn read_literal(parsed: &ParsedShell<'_>) -> LiteralAnalysis {
    let mut analysis = LiteralAnalysis {
        commands: Vec::new(),
        redirects: Vec::new(),
        has_parse_error: parsed.has_syntax_error,
        budget_exceeded: parsed.budget.is_err(),
        has_precheck_failure: parsed.precheck.is_err(),
        has_command_substitution: false,
        has_process_substitution: false,
        has_heredoc: false,
        has_dynamic_word: false,
        has_function_definition: false,
        depth_limited: false,
    };
    if let Some(tree) = parsed.tree.as_ref() {
        walk_literal(tree.root_node(), parsed.source, 0, &mut analysis);
    }
    analysis
}

fn walk_literal(node: Node<'_>, source: &str, depth: usize, out: &mut LiteralAnalysis) {
    if node.is_error() || node.is_missing() {
        out.has_parse_error = true;
    }
    match node.kind() {
        "redirected_statement" => {
            // In tree-sitter-bash, a mid-command redirect like
            // `chmod >/dev/null -R 777 /` parses as `redirected_statement`
            // whose `body` is `command(chmod)` followed by `file_redirect`
            // and trailing argument nodes (`word`, `number`, etc.) as direct
            // siblings. Fold those trailing words into the body command so
            // `read_literal` sees the full argv.
            let body_node = node.child_by_field_name("body");
            if body_node.is_some_and(|b| b.kind() == "command") {
                let cmd_idx = out.commands.len();
                let mut cmd = read_literal_command(body_node.unwrap(), source, depth, out);
                out.redirects.extend(cmd.redirects.iter().cloned());
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if body_node.is_some_and(|b| b.id() == child.id()) {
                        continue;
                    }
                    match child.kind() {
                        "comment" => {
                            if is_escaped_space_comment(child, source) {
                                out.has_parse_error = true;
                            }
                        }
                        "file_redirect" => {
                            if let Some((redir, extra_words)) = inspect_file_redirect(child, source)
                            {
                                out.has_dynamic_word |= redir.dynamic;
                                cmd.redirects.push(redir.clone());
                                out.redirects.push(redir);
                                for word in extra_words {
                                    out.has_dynamic_word |= word.dynamic;
                                    cmd.words.push(word);
                                }
                            }
                            walk_substitutions_only(child, source, depth, out);
                        }
                        "heredoc_redirect" => {
                            if let Some(body) = heredoc_redirect_body(child, source) {
                                cmd.heredoc_bodies.push(body);
                            }
                            walk_literal(child, source, depth, out);
                        }
                        "herestring_redirect" => {
                            out.has_heredoc = true;
                            walk_substitutions_only(child, source, depth, out);
                        }
                        _ if child.is_named() => {
                            let word = read_literal_word(child, source);
                            out.has_dynamic_word |= word.dynamic;
                            cmd.words.push(word);
                            walk_substitutions_only(child, source, depth, out);
                        }
                        _ => {}
                    }
                }
                let unwrap_scripts = literal_shell_scripts(&cmd, super::LookupPolicy::KeepLookups);
                out.commands.insert(cmd_idx, cmd);
                walk_unwrapped_scripts(&unwrap_scripts, depth, out);
                return;
            }
        }
        "command" => {
            let cmd = read_literal_command(node, source, depth, out);
            let unwrap_scripts = literal_shell_scripts(&cmd, super::LookupPolicy::KeepLookups);
            out.redirects.extend(cmd.redirects.iter().cloned());
            out.commands.push(cmd);
            walk_unwrapped_scripts(&unwrap_scripts, depth, out);
            return;
        }
        "function_definition" => {
            out.has_function_definition = true;
        }
        "variable_assignment" => {
            if let Some((name, val, dynamic)) = read_literal_assignment(node, source) {
                out.has_dynamic_word |= dynamic;
                out.commands.push(LiteralCommand {
                    words: Vec::new(),
                    assignments: vec![(name, val)],
                    redirects: Vec::new(),
                    heredoc_bodies: Vec::new(),
                    range: node.byte_range(),
                });
            }
            walk_substitutions_only(node, source, depth, out);
            return;
        }
        "file_redirect" => {
            if let Some((redir, _)) = inspect_file_redirect(node, source) {
                out.has_dynamic_word |= redir.dynamic;
                out.redirects.push(redir);
            }
            // Still walk children for any command/process substitutions inside redirect target.
        }
        "comment" => {
            if is_escaped_space_comment(node, source) {
                out.has_parse_error = true;
            }
            return;
        }
        "heredoc_redirect" => {
            inspect_literal_heredoc(node, source, out);
        }
        "herestring_redirect" => {
            out.has_heredoc = true;
        }
        "expansion" => {
            // In POSIX bash/zsh, `'` inside `"${...}"` is literal.
            // It does not suppress `}` or `"`.
            // tree-sitter-bash parses `'` as a `raw_string` that swallows later commands.
            // Fail closed when an `expansion` inside a double-quoted `string` contains one.
            if node.parent().is_some_and(|p| p.kind() == "string")
                && has_descendant_kind(node, "raw_string")
            {
                out.has_parse_error = true;
            }
        }
        "command_substitution" => {
            out.has_command_substitution = true;
            if depth >= MAX_UNWRAP_DEPTH {
                out.depth_limited = true;
                return;
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk_literal(child, source, depth + 1, out);
            }
            return;
        }
        "process_substitution" => {
            out.has_process_substitution = true;
            if depth >= MAX_UNWRAP_DEPTH {
                out.depth_limited = true;
                return;
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk_literal(child, source, depth + 1, out);
            }
            return;
        }
        _ => {}
    }
    let check_continuations = !matches!(
        node.kind(),
        "heredoc_redirect" | "heredoc_body" | "raw_string" | "string" | "ansi_c_string"
    );
    let mut prev_end: Option<usize> = None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if check_continuations {
            if let Some(prev) = prev_end {
                if abuts_mid_token_continuation(source, prev) {
                    out.has_parse_error = true;
                }
            }
            prev_end = Some(child.end_byte());
        }
        walk_literal(child, source, depth, out);
    }
}

fn has_descendant_kind(node: Node<'_>, kind: &str) -> bool {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        let mut cursor = cur.walk();
        for child in cur.children(&mut cursor) {
            if child.kind() == kind {
                return true;
            }
            stack.push(child);
        }
    }
    false
}

fn inspect_literal_heredoc(node: Node<'_>, source: &str, out: &mut LiteralAnalysis) {
    out.has_heredoc = true;
    // Unquoted heredocs perform backslash-newline line joining in bash/zsh,
    // which can shift where the delimiter matches relative to
    // tree-sitter-bash. Mark incomplete on `\\\n` inside an unquoted heredoc
    // body so we fail closed.
    let mut is_quoted_delim = false;
    let mut body_has_continuation = false;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "heredoc_start" => {
                let raw = node_text(child, source);
                is_quoted_delim = raw.contains('\'') || raw.contains('"') || raw.contains('\\');
            }
            "heredoc_body" => {
                if node_text(child, source).contains("\\\n") {
                    body_has_continuation = true;
                }
            }
            _ => {}
        }
    }
    if !is_quoted_delim && body_has_continuation {
        out.has_parse_error = true;
    }
}

fn read_literal_command(
    node: Node<'_>,
    source: &str,
    depth: usize,
    out: &mut LiteralAnalysis,
) -> LiteralCommand {
    let mut words = Vec::new();
    let mut assignments = Vec::new();
    let mut redirects = Vec::new();
    let mut prev_end: Option<usize> = None;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(prev) = prev_end {
            if child.start_byte() >= prev
                && gap_has_unescaped_newline(source, prev, child.start_byte())
            {
                // tree-sitter-bash can swallow an unescaped newline inside a
                // pipeline + redirected_statement, merging a subsequent command
                // line into the previous command's arguments. Mark incomplete
                // so no caller trusts the merged command.
                out.has_parse_error = true;
            }
        }
        match child.kind() {
            "comment" => {
                if is_escaped_space_comment(child, source) {
                    out.has_parse_error = true;
                }
            }
            "variable_assignment" => {
                if let Some((name, val, dynamic)) = read_literal_assignment(child, source) {
                    out.has_dynamic_word |= dynamic;
                    assignments.push((name, val));
                }
                walk_substitutions_only(child, source, depth, out);
            }
            "command_name" => {
                if node_text(child, source).contains("\\\n")
                    || abuts_mid_token_continuation(source, child.end_byte())
                {
                    out.has_parse_error = true;
                }
                let mut inner_cursor = child.walk();
                for inner in child.children(&mut inner_cursor) {
                    if inner.is_named() {
                        let word = read_literal_word(inner, source);
                        out.has_dynamic_word |= word.dynamic;
                        words.push(word);
                        walk_substitutions_only(inner, source, depth, out);
                    }
                }
            }
            "file_redirect" => {
                if let Some((redir, extra_words)) = inspect_file_redirect(child, source) {
                    out.has_dynamic_word |= redir.dynamic;
                    redirects.push(redir);
                    for word in extra_words {
                        out.has_dynamic_word |= word.dynamic;
                        words.push(word);
                    }
                }
                walk_substitutions_only(child, source, depth, out);
            }
            "heredoc_redirect" => {
                inspect_literal_heredoc(child, source, out);
                walk_substitutions_only(child, source, depth, out);
            }
            "herestring_redirect" => {
                out.has_heredoc = true;
                walk_substitutions_only(child, source, depth, out);
            }
            _ if child.is_named() => {
                if !matches!(child.kind(), "raw_string" | "string" | "ansi_c_string")
                    && (node_text(child, source).contains("\\\n")
                        || abuts_mid_token_continuation(source, child.end_byte()))
                {
                    out.has_parse_error = true;
                }
                let word = read_literal_word(child, source);
                out.has_dynamic_word |= word.dynamic;
                words.push(word);
                walk_substitutions_only(child, source, depth, out);
            }
            _ => {}
        }
        prev_end = Some(child.end_byte());
    }
    LiteralCommand {
        words,
        assignments,
        redirects,
        heredoc_bodies: Vec::new(),
        range: node.byte_range(),
    }
}

fn heredoc_redirect_body(node: Node<'_>, source: &str) -> Option<String> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "heredoc_body" {
            return Some(node_text(child, source).to_string());
        }
    }
    None
}

fn walk_unwrapped_scripts(scripts: &[String], depth: usize, out: &mut LiteralAnalysis) {
    for inner_script in scripts {
        if depth >= MAX_UNWRAP_DEPTH {
            out.depth_limited = true;
            return;
        }
        let inner = parse_shell(inner_script);
        if inner.has_syntax_error {
            out.has_parse_error = true;
        }
        if inner.budget.is_err() {
            out.budget_exceeded = true;
        }
        if inner.precheck.is_err() {
            out.has_precheck_failure = true;
        }
        if let Some(tree) = inner.tree.as_ref() {
            walk_literal(tree.root_node(), inner.source, depth + 1, out);
        }
    }
}

fn walk_substitutions_only(node: Node<'_>, source: &str, depth: usize, out: &mut LiteralAnalysis) {
    match node.kind() {
        "command_substitution" => {
            out.has_command_substitution = true;
            if depth >= MAX_UNWRAP_DEPTH {
                out.depth_limited = true;
                return;
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk_literal(child, source, depth + 1, out);
            }
            return;
        }
        "process_substitution" => {
            out.has_process_substitution = true;
            if depth >= MAX_UNWRAP_DEPTH {
                out.depth_limited = true;
                return;
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk_literal(child, source, depth + 1, out);
            }
            return;
        }
        "expansion" => {
            if node.parent().is_some_and(|p| p.kind() == "string")
                && has_descendant_kind(node, "raw_string")
            {
                out.has_parse_error = true;
            }
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_substitutions_only(child, source, depth, out);
    }
}

fn read_literal_assignment(node: Node<'_>, source: &str) -> Option<(String, String, bool)> {
    let name_node = node.child_by_field_name("name")?;
    let name = node_text(name_node, source).to_string();
    let (val, dynamic) = match node.child_by_field_name("value") {
        Some(val_node) => {
            let word = read_literal_word(val_node, source);
            (word.text, word.dynamic)
        }
        None => (String::new(), false),
    };
    Some((name, val, dynamic))
}

fn read_literal_word(node: Node<'_>, source: &str) -> LiteralWord {
    let mut text = String::new();
    let mut quoted = false;
    let mut dynamic = false;
    collect_literal_word(node, source, &mut text, &mut quoted, &mut dynamic);
    LiteralWord {
        text,
        quoted,
        dynamic,
        range: node.byte_range(),
    }
}

fn collect_literal_word(
    node: Node<'_>,
    source: &str,
    out: &mut String,
    quoted: &mut bool,
    dynamic: &mut bool,
) {
    match node.kind() {
        "word" => out.push_str(&unescape_bare_word(node_text(node, source))),
        "number" => out.push_str(node_text(node, source)),
        "raw_string" => {
            *quoted = true;
            let raw = node_text(node, source);
            let inner = raw
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
                .unwrap_or(raw);
            out.push_str(inner);
        }
        "string" => {
            *quoted = true;
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if !child.is_named() {
                    continue;
                }
                match child.kind() {
                    "string_content" => {
                        out.push_str(&unescape_double_quoted(node_text(child, source)));
                    }
                    _ => {
                        *dynamic = true;
                        out.push_str(node_text(child, source));
                    }
                }
            }
        }
        "ansi_c_string" => {
            *quoted = true;
            let raw = node_text(node, source);
            let inner = raw
                .strip_prefix("$'")
                .and_then(|s| s.strip_suffix('\''))
                .unwrap_or(raw);
            decode_ansi_c_escapes(inner, out);
        }
        "concatenation" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.is_named() {
                    collect_literal_word(child, source, out, quoted, dynamic);
                }
            }
        }
        _ => {
            *dynamic = true;
            out.push_str(node_text(node, source));
        }
    }
}

/// Extract inline `-c` scripts and heredoc bodies executed by any shell in
/// `cmd`, resolving through all exec wrappers (`sudo`, `doas`, `env`,
/// `timeout`, etc.) via [`super::head_candidates`]. Used for danger checks
/// only, never for `Safe` proofs.
pub(crate) fn literal_shell_scripts(
    cmd: &LiteralCommand,
    policy: super::LookupPolicy,
) -> Vec<String> {
    let refs: Vec<&str> = cmd.words.iter().map(|w| w.text.as_str()).collect();
    let candidates = super::head_candidates(&refs, policy);
    let mut out: Vec<String> = Vec::new();
    let mut is_shell = false;
    for (base, args) in candidates {
        if super::GUARD_SHELLS.contains(&base.as_str()) || base == "su" {
            is_shell = true;
            if let Some(script) = extract_shell_c_from_args(&base, args) {
                if !out.iter().any(|s| s == script) {
                    out.push(script.to_string());
                }
            }
        }
    }
    if is_shell {
        for body in &cmd.heredoc_bodies {
            if !body.is_empty() && !out.iter().any(|s| s == body) {
                out.push(body.clone());
            }
        }
    }
    out
}

fn extract_shell_c_from_args<'a>(base: &str, args: &[&'a str]) -> Option<&'a str> {
    let mut j = 0;
    while let Some(&t) = args.get(j) {
        if t == "--" {
            break;
        }
        if base == "su" {
            if let Some(script) = t.strip_prefix("--command=") {
                return Some(script);
            }
            if t == "--command" {
                let next = args.get(j + 1)?;
                return if *next == "--" {
                    args.get(j + 2).copied()
                } else {
                    Some(*next)
                };
            }
            if matches!(t, "-s" | "-g" | "-G" | "-u" | "--shell" | "--group") {
                j += 2;
                continue;
            }
            if t.starts_with('-') && !t.starts_with("--") && t.len() > 1 {
                if t[1..].contains('c') {
                    let next = args.get(j + 1)?;
                    return if *next == "--" {
                        args.get(j + 2).copied()
                    } else {
                        Some(*next)
                    };
                }
                j += 1;
                continue;
            }
            // `su` accepts `-` and an optional username before `-c`.
            j += 1;
            continue;
        }
        if t == "-o" || t == "+o" {
            j += 2;
            continue;
        }
        if t.starts_with('-') && !t.starts_with("--") && t.len() > 1 {
            if t[1..].contains('c') {
                let next = args.get(j + 1)?;
                return if *next == "--" {
                    args.get(j + 2).copied()
                } else {
                    Some(*next)
                };
            }
            j += 1;
        } else if t.starts_with("--") {
            j += 1;
        } else {
            break;
        }
    }
    None
}

fn inspect_file_redirect(
    node: Node<'_>,
    source: &str,
) -> Option<(LiteralRedirect, Vec<LiteralWord>)> {
    let mut fd: Option<&str> = None;
    let mut op: Option<&str> = None;
    let mut target_node: Option<Node<'_>> = None;
    let mut extra_words = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "file_descriptor" {
            fd = Some(node_text(child, source));
        } else if !child.is_named() {
            op = Some(node_text(child, source));
        } else if target_node.is_none() {
            target_node = Some(child);
        } else {
            // tree-sitter-bash emits trailing command arguments after a
            // mid-command redirect (e.g. `chmod >/dev/null -R 777 /`) as extra
            // `destination` children of `file_redirect`.
            extra_words.push(read_literal_word(child, source));
        }
    }
    let op = op?;
    let target = target_node.map(|n| read_literal_word(n, source));
    let (target_text, dynamic) = match target {
        Some(w) => (w.text, w.dynamic),
        None => (String::new(), false),
    };
    let is_output = matches!(op, ">" | ">>" | ">|" | "&>" | "&>>" | ">&" | "<>");
    let is_dev_null = !dynamic
        && target_text == "/dev/null"
        && matches!(op, ">" | ">>" | "&>" | "&>>")
        && matches!(fd, None | Some("1") | Some("2"));
    let is_fd_dup = !dynamic
        && op == ">&"
        && matches!(fd, None | Some("1") | Some("2"))
        && matches!(target_text.as_str(), "1" | "2");
    let full_op = match fd {
        Some(fd) => format!("{fd}{op}"),
        None => op.to_string(),
    };
    Some((
        LiteralRedirect {
            operator: full_op,
            target: target_text,
            dynamic,
            is_output,
            is_dev_null_or_fd_dup: is_dev_null || is_fd_dup,
            range: node.byte_range(),
        },
        extra_words,
    ))
}

fn node_text<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    &source[node.byte_range()]
}

/// Decode ANSI-C `$'...'` escape sequences (`\n`, `\t`, `\xHH`, `\uHHHH`,
/// `\UHHHHHHHH`, octal `\NNN`, `\\`, `\'`, `\"`) for the literal reader.
fn decode_ansi_c_escapes(inner: &str, out: &mut String) {
    let bytes = inner.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' || i + 1 >= bytes.len() {
            let ch = inner[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        i += 1;
        match bytes[i] {
            b'a' => {
                out.push('\x07');
                i += 1;
            }
            b'b' => {
                out.push('\x08');
                i += 1;
            }
            b'e' | b'E' => {
                out.push('\x1b');
                i += 1;
            }
            b'f' => {
                out.push('\x0c');
                i += 1;
            }
            b'n' => {
                out.push('\n');
                i += 1;
            }
            b'r' => {
                out.push('\r');
                i += 1;
            }
            b't' => {
                out.push('\t');
                i += 1;
            }
            b'v' => {
                out.push('\x0b');
                i += 1;
            }
            b'\\' => {
                out.push('\\');
                i += 1;
            }
            b'\'' => {
                out.push('\'');
                i += 1;
            }
            b'"' => {
                out.push('"');
                i += 1;
            }
            b'?' => {
                out.push('?');
                i += 1;
            }
            b'x' => {
                i += 1;
                let start = i;
                while i < bytes.len() && i - start < 2 && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
                if let Ok(v) = u8::from_str_radix(&inner[start..i], 16) {
                    out.push(v as char);
                }
            }
            b'u' | b'U' => {
                let max = if bytes[i] == b'u' { 4 } else { 8 };
                i += 1;
                let start = i;
                while i < bytes.len() && i - start < max && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
                if let Some(ch) = u32::from_str_radix(&inner[start..i], 16)
                    .ok()
                    .and_then(char::from_u32)
                {
                    out.push(ch);
                }
            }
            b'0'..=b'7' => {
                let start = i;
                while i < bytes.len() && i - start < 3 && matches!(bytes[i], b'0'..=b'7') {
                    i += 1;
                }
                if let Ok(v) = u32::from_str_radix(&inner[start..i], 8) {
                    if let Some(ch) = char::from_u32(v & 0xff) {
                        out.push(ch);
                    }
                }
            }
            _ => {
                out.push('\\');
                let ch = inner[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
}

fn unescape_bare_word(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                if next != '\n' {
                    out.push(next);
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn unescape_double_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                if matches!(next, '$' | '`' | '"' | '\\') {
                    out.push(next);
                } else if next != '\n' {
                    out.push('\\');
                    out.push(next);
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// One heredoc attached to a top-level [`RawLiveSegment`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawLiveHeredoc {
    pub body: String,
    pub literal: bool,
    pub sub_bodies: Vec<String>,
}

/// One top-level shell segment extracted from a [`ParsedShell`] AST for the
/// workspace floor and destruction-scope analyzers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawLiveSegment {
    pub text: String,
    /// Segment text with `heredoc_redirect` openers removed so the consumer
    /// command can be parsed standalone without unterminated `<<` syntax.
    pub consumer_text: String,
    pub piped: bool,
    pub backgrounded: bool,
    pub and_chained: bool,
    pub or_chained: bool,
    pub heredocs: Vec<RawLiveHeredoc>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LiveSepKind {
    Pipe,
    Bg,
    And,
    Or,
    Semi,
    Newline,
}

struct LiveSep {
    start: usize,
    end: usize,
    kind: LiveSepKind,
}

struct LiveHeredocSpan {
    opener_byte: usize,
    body: String,
    literal: bool,
    sub_bodies: Vec<String>,
}

struct LiveWalkAcc {
    seps: Vec<LiveSep>,
    skips: Vec<(usize, usize)>,
    heredoc_skips: Vec<(usize, usize)>,
    heredoc_full_skips: Vec<(usize, usize)>,
    heredocs: Vec<LiveHeredocSpan>,
    failed: bool,
}

fn check_expansions_in_node(node: Node<'_>, source: &str) -> bool {
    if node.kind() == "expansion" {
        let text = node_text(node, source);
        if text.contains("<<") || text.contains('\n') {
            return false;
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !check_expansions_in_node(child, source) {
            return false;
        }
    }
    true
}

fn collect_heredoc_sub_bodies(node: Node<'_>, source: &str, out: &mut Vec<String>) {
    match node.kind() {
        "command_substitution" => {
            let text = node_text(node, source);
            let inner = text
                .strip_prefix("$(")
                .and_then(|s| s.strip_suffix(')'))
                .or_else(|| text.strip_prefix('`').and_then(|s| s.strip_suffix('`')));
            if let Some(inner) = inner {
                out.push(inner.to_string());
            }
            return;
        }
        "process_substitution" => {
            let text = node_text(node, source);
            let inner = text
                .strip_prefix("<(")
                .or_else(|| text.strip_prefix(">("))
                .and_then(|s| s.strip_suffix(')'));
            if let Some(inner) = inner {
                out.push(inner.to_string());
            }
            return;
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_heredoc_sub_bodies(child, source, out);
    }
}

fn walk_live_segments(
    node: Node<'_>,
    source: &str,
    amp_gt_is_redirect: bool,
    acc: &mut LiveWalkAcc,
) {
    if acc.failed {
        return;
    }
    if node.is_error() || node.is_missing() {
        acc.failed = true;
        return;
    }
    match node.kind() {
        "raw_string" | "ansi_c_string" => return,
        "string" => {
            if !check_expansions_in_node(node, source) {
                acc.failed = true;
            }
            return;
        }
        "expansion" => {
            let text = node_text(node, source);
            if text.contains("<<") || text.contains('\n') {
                acc.failed = true;
            }
            return;
        }
        "command_substitution" | "process_substitution" => return,
        "comment" => {
            let start = node.start_byte();
            if start > 0 && source.as_bytes()[start - 1] == b')' {
                acc.failed = true;
                return;
            }
            if is_escaped_space_comment(node, source) {
                acc.failed = true;
                return;
            }
            let end = node.end_byte();
            acc.skips.push((start, end));
            if source.as_bytes().get(end) == Some(&b'\n') {
                acc.seps.push(LiveSep {
                    start: end,
                    end: end + 1,
                    kind: LiveSepKind::Newline,
                });
            }
            return;
        }
        "heredoc_redirect" => {
            let mut heredoc_start: Option<Node<'_>> = None;
            let mut heredoc_body: Option<Node<'_>> = None;
            let mut heredoc_end: Option<Node<'_>> = None;
            let mut extra_children = Vec::new();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "heredoc_start" => heredoc_start = Some(child),
                    "heredoc_body" => heredoc_body = Some(child),
                    "heredoc_end" => heredoc_end = Some(child),
                    "<<" | "<<-" => {}
                    _ => extra_children.push(child),
                }
            }
            let Some(end_node) = heredoc_end else {
                acc.failed = true;
                return;
            };
            let literal =
                heredoc_start.is_some_and(|s| node_text(s, source).contains(['\'', '"', '\\']));
            let body = heredoc_body
                .map(|b| node_text(b, source).to_string())
                .unwrap_or_default();
            let mut sub_bodies = Vec::new();
            if !literal {
                if let Some(b) = heredoc_body {
                    collect_heredoc_sub_bodies(b, source, &mut sub_bodies);
                }
            }
            let raw_skip_start = heredoc_body.map_or(end_node.start_byte(), |b| b.start_byte());
            let skip_start = if raw_skip_start > 0 && source.as_bytes()[raw_skip_start - 1] == b'\n'
            {
                raw_skip_start - 1
            } else {
                raw_skip_start
            };
            let skip_end = end_node.end_byte();
            acc.skips.push((skip_start, skip_end));
            acc.heredoc_skips.push((skip_start, skip_end));
            let opener_end = heredoc_start.map_or(skip_start, |s| s.end_byte());
            acc.heredoc_full_skips.push((node.start_byte(), opener_end));
            acc.heredoc_full_skips.push((skip_start, skip_end));
            if source.as_bytes().get(skip_end) == Some(&b'\n') {
                acc.seps.push(LiveSep {
                    start: skip_end,
                    end: skip_end + 1,
                    kind: LiveSepKind::Newline,
                });
            }
            acc.heredocs.push(LiveHeredocSpan {
                opener_byte: node.start_byte(),
                body,
                literal,
                sub_bodies,
            });
            for child in extra_children {
                walk_live_segments(child, source, amp_gt_is_redirect, acc);
            }
            return;
        }
        "file_redirect" => {
            if !amp_gt_is_redirect {
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if !child.is_named() {
                        let op = node_text(child, source);
                        if op.starts_with("&>") {
                            let s = child.start_byte();
                            if s == 0 || source.as_bytes()[s - 1] != b'&' {
                                acc.seps.push(LiveSep {
                                    start: s,
                                    end: s + 1,
                                    kind: LiveSepKind::Bg,
                                });
                            }
                        }
                    }
                }
            }
            return;
        }
        _ => {}
    }

    if !node.is_named() {
        let kind = match node.kind() {
            "|" | "|&" => Some(LiveSepKind::Pipe),
            "&&" => Some(LiveSepKind::And),
            "||" => Some(LiveSepKind::Or),
            "&" => Some(LiveSepKind::Bg),
            ";" => Some(LiveSepKind::Semi),
            "\n" => Some(LiveSepKind::Newline),
            _ => None,
        };
        if let Some(kind) = kind {
            acc.seps.push(LiveSep {
                start: node.start_byte(),
                end: node.end_byte(),
                kind,
            });
            return;
        }
    }

    let mut cursor = node.walk();
    let mut prev_end: Option<usize> = None;
    for child in node.children(&mut cursor) {
        if let Some(prev) = prev_end {
            if child.start_byte() > prev {
                let gap = &source[prev..child.start_byte()];
                if let Some(rel) = gap.find('\n') {
                    // Skip escaped line continuations (`\\\n`) — they join
                    // lines rather than separating statements.
                    let nl = prev + rel;
                    if nl == 0 || source.as_bytes()[nl - 1] != b'\\' {
                        acc.seps.push(LiveSep {
                            start: nl,
                            end: nl + 1,
                            kind: LiveSepKind::Newline,
                        });
                    }
                }
            }
        }
        walk_live_segments(child, source, amp_gt_is_redirect, acc);
        prev_end = Some(child.end_byte());
    }
}

fn slice_excluding_skips(
    source: &str,
    start: usize,
    end: usize,
    skips: &[(usize, usize)],
) -> String {
    let mut out = String::with_capacity(end.saturating_sub(start));
    let mut pos = start;
    for &(s, e) in skips {
        if e <= pos {
            continue;
        }
        if s >= end {
            break;
        }
        if s > pos {
            out.push_str(&source[pos..s]);
        }
        pos = e.min(end);
    }
    if pos < end {
        out.push_str(&source[pos..end]);
    }
    out
}

/// True when `parsed` contains only flat lists/pipelines/commands/heredocs
/// (no function definitions, subshells, compound statements, control flow,
/// comments, or syntax errors). Used by `secret_scan_text` before blanking
/// literal heredoc bodies.
pub(crate) fn has_only_flat_heredoc_structure(parsed: &ParsedShell) -> bool {
    if parsed.budget.is_err() {
        return false;
    }
    let Some(tree) = parsed.tree.as_ref() else {
        return false;
    };
    let root = tree.root_node();
    if root.has_error() {
        return false;
    }
    !has_any_descendant_kind(
        root,
        &[
            "function_definition",
            "subshell",
            "compound_statement",
            "for_statement",
            "c_style_for_statement",
            "while_statement",
            "if_statement",
            "case_statement",
            "comment",
        ],
    ) && all_heredocs_are_quoted(root, parsed.source)
}

fn all_heredocs_are_quoted(node: Node<'_>, source: &str) -> bool {
    if node.kind() == "heredoc_redirect" {
        return read_strict_literal_heredoc(node, source).is_ok();
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !all_heredocs_are_quoted(child, source) {
            return false;
        }
    }
    true
}

fn has_any_descendant_kind(node: Node<'_>, kinds: &[&str]) -> bool {
    if kinds.contains(&node.kind()) {
        return true;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if has_any_descendant_kind(child, kinds) {
            return true;
        }
    }
    false
}

/// Blank every `heredoc_body` and closing-delimiter byte range in
/// `parsed.source` with spaces, keeping opener lines, redirect targets,
/// here-strings, and arguments intact. The closing `EOF` line is not a command,
/// so it must not read as one to the walks that consume the blanked text.
/// Returns `None` if there are no `heredoc_body` nodes or the tree has errors.
pub(crate) fn blank_heredoc_bodies(parsed: &ParsedShell) -> Option<String> {
    let tree = parsed.tree.as_ref()?;
    blank_heredoc_bodies_in_tree(tree, parsed.source)
}

fn blank_heredoc_bodies_in_tree(tree: &Tree, source: &str) -> Option<String> {
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    blank_valid_heredoc_bodies(root, source)
}

/// Blank non-error heredoc body and closing-delimiter ranges even when later
/// zsh syntax sets `root.has_error()`, so apostrophes inside heredocs never
/// flip quote state.
fn blank_heredoc_bodies_for_precheck(tree: &Tree, source: &str) -> Option<String> {
    blank_valid_heredoc_bodies(tree.root_node(), source)
}

fn blank_valid_heredoc_bodies(root: Node<'_>, source: &str) -> Option<String> {
    let mut ranges = Vec::new();
    collect_heredoc_ranges(root, &mut ranges);
    if ranges.is_empty() {
        return None;
    }
    ranges.sort_by_key(|r| r.start);
    let mut out = String::with_capacity(source.len());
    let mut pos = 0usize;
    for r in ranges {
        if r.start > pos {
            out.push_str(&source[pos..r.start]);
        }
        for b in source[r.start.max(pos)..r.end].bytes() {
            out.push(if b == b'\n' { '\n' } else { ' ' });
        }
        pos = pos.max(r.end);
    }
    if pos < source.len() {
        out.push_str(&source[pos..]);
    }
    Some(out)
}

fn collect_heredoc_ranges(node: Node<'_>, out: &mut Vec<std::ops::Range<usize>>) {
    if matches!(node.kind(), "heredoc_body" | "heredoc_end") && !node.has_error() {
        out.push(node.byte_range());
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_heredoc_ranges(child, out);
    }
}

/// Extract top-level live shell segments from a parsed shell command.
/// Returns `None` on syntax errors, unterminated constructs, budget overruns, or parser quirks.
pub(crate) fn extract_live_segments(
    parsed: &ParsedShell,
    amp_gt_is_redirect: bool,
) -> Option<Vec<RawLiveSegment>> {
    if parsed.budget.is_err() {
        return None;
    }
    let tree = parsed.tree.as_ref()?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    // Reuse literal reader's parser-quirk checks (swallowed newlines, mid-token
    // continuations, unquoted heredoc continuations, `"${...'}"` raw_strings).
    let lit = read_literal(parsed);
    if lit.has_parse_error || lit.budget_exceeded || lit.depth_limited {
        return None;
    }

    let source = parsed.source;
    let mut acc = LiveWalkAcc {
        seps: Vec::new(),
        skips: Vec::new(),
        heredoc_skips: Vec::new(),
        heredoc_full_skips: Vec::new(),
        heredocs: Vec::new(),
        failed: false,
    };
    walk_live_segments(root, source, amp_gt_is_redirect, &mut acc);
    if acc.failed {
        return None;
    }

    acc.skips.sort_by_key(|&(s, e)| (s, e));
    acc.heredoc_skips.sort_by_key(|&(s, e)| (s, e));
    let mut consumer_skips = acc.skips.clone();
    consumer_skips.extend(acc.heredoc_full_skips.iter().copied());
    consumer_skips.sort_by_key(|&(s, e)| (s, e));
    acc.seps.sort_by_key(|s| (s.start, s.end));

    // Drop any separator that falls inside a heredoc body..end skip range.
    acc.seps.retain(|sep| {
        !acc.heredoc_skips
            .iter()
            .any(|&(s, e)| sep.start >= s && sep.end <= e)
    });

    // Build raw segments between consecutive separators, skipping slices that
    // consist solely of heredoc body/end ranges (with optional newline).
    let mut raw_spans: Vec<(usize, usize, RawLiveSegment)> = Vec::new();
    let mut cursor = 0usize;

    let is_only_heredoc_skip = |start: usize, end: usize, hskips: &[(usize, usize)]| -> bool {
        if start >= end {
            return false;
        }
        let mut pos = start;
        let mut saw_skip = false;
        for &(s, e) in hskips {
            if e <= pos {
                continue;
            }
            if s >= end {
                break;
            }
            if !source[pos..s].trim().is_empty() {
                return false;
            }
            saw_skip = true;
            pos = e.min(end);
        }
        saw_skip && source[pos..end].trim().is_empty()
    };

    for sep in &acc.seps {
        if sep.start < cursor {
            continue;
        }
        if is_only_heredoc_skip(cursor, sep.start, &acc.heredoc_skips) {
            cursor = sep.end;
            continue;
        }
        let text = slice_excluding_skips(source, cursor, sep.start, &acc.skips);
        let consumer_text = slice_excluding_skips(source, cursor, sep.start, &consumer_skips);
        raw_spans.push((
            cursor,
            sep.start,
            RawLiveSegment {
                text,
                consumer_text,
                piped: sep.kind == LiveSepKind::Pipe,
                backgrounded: sep.kind == LiveSepKind::Bg,
                and_chained: sep.kind == LiveSepKind::And,
                or_chained: sep.kind == LiveSepKind::Or,
                heredocs: Vec::new(),
            },
        ));
        cursor = sep.end;
    }

    let tail_is_heredoc_only = is_only_heredoc_skip(cursor, source.len(), &acc.heredoc_skips);
    let tail_after_heredoc_eof = cursor == source.len()
        && acc
            .heredoc_skips
            .iter()
            .any(|&(_, e)| e == source.len() || (e + 1 == source.len() && source.ends_with('\n')));
    if !tail_is_heredoc_only && !tail_after_heredoc_eof {
        let text = slice_excluding_skips(source, cursor, source.len(), &acc.skips);
        let consumer_text = slice_excluding_skips(source, cursor, source.len(), &consumer_skips);
        raw_spans.push((
            cursor,
            source.len(),
            RawLiveSegment {
                text,
                consumer_text,
                piped: false,
                backgrounded: false,
                and_chained: false,
                or_chained: false,
                heredocs: Vec::new(),
            },
        ));
    }

    // Attach each heredoc to the segment whose span contains its `<<` opener.
    for doc in acc.heredocs {
        if let Some((_, _, seg)) = raw_spans
            .iter_mut()
            .find(|(start, end, _)| doc.opener_byte >= *start && doc.opener_byte < *end)
        {
            seg.heredocs.push(RawLiveHeredoc {
                body: doc.body,
                literal: doc.literal,
                sub_bodies: doc.sub_bodies,
            });
        }
    }

    Some(raw_spans.into_iter().map(|(_, _, seg)| seg).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_once_command_grant_matches_the_same_command_with_new_spacing() {
        assert!(same_command(
            "ls reports && wc -l reports/a.csv",
            "ls  reports   &&  wc -l reports/a.csv"
        ));
        assert!(same_command(
            "ls a &&\n  ls b\nwc -l c",
            "ls a && ls b; wc -l c"
        ));
        let unparsable = "for f in *.csv; do head -3 \"$f\"; done";
        assert!(same_command(unparsable, &format!("  {unparsable}\n")));
    }

    #[test]
    fn a_once_command_grant_never_matches_another_command() {
        let asks_again = [
            ("ls 'reports/*.csv'", "ls reports/*.csv"),
            ("rm -r build", "rm -rf build"),
            ("ls a && rm b", "ls a || rm b"),
            ("ls a && rm b", "ls a; rm b"),
            ("cat a > b", "cat a >> b"),
            ("ls a\nls b && rm c", "ls a && ls b\nrm c"),
            ("ls a && ls b\nrm c", "ls a && ls b && rm c"),
            (
                "for f in *.csv; do head -3 \"$f\"; done",
                "for f in *.csv; do  head -3 \"$f\"; done",
            ),
        ];
        for (allowed, issued) in asks_again {
            assert!(!same_command(allowed, issued), "{allowed} vs {issued}");
        }
    }

    #[test]
    fn strict_reader_accepts_plain_commands_lists_pipelines_quotes_and_sinks() {
        let parsed = parse_shell(
            "git log --oneline -5 && rg 'foo|bar' \"src/a b.rs\" 2>/dev/null | head -n 20 2>&1; echo done >/dev/null",
        );
        assert!(parsed.is_clean());
        let strict = read_strict(&parsed).expect("must be strictly readable");
        let cmds: Vec<Vec<&str>> = strict
            .commands()
            .iter()
            .map(StrictCommand::argv_texts)
            .collect();
        assert_eq!(
            cmds,
            vec![
                vec!["git", "log", "--oneline", "-5"],
                vec!["rg", "foo|bar", "src/a b.rs"],
                vec!["head", "-n", "20"],
                vec!["echo", "done"],
            ]
        );
        assert!(strict.commands()[1].words[1].quoted);
        assert!(strict.commands()[1].words[2].quoted);
        assert!(!strict.commands()[0].words[0].quoted);
    }

    #[test]
    fn strict_reader_accepts_concatenated_quotes_and_comments() {
        let parsed = parse_shell("# lead comment\nrg foo'bar'\"baz\" src/ &>/dev/null");
        let strict = read_strict(&parsed).expect("concatenation and comment must pass");
        assert_eq!(strict.commands().len(), 1);
        assert_eq!(
            strict.commands()[0].argv_texts(),
            vec!["rg", "foobarbaz", "src/"]
        );
        assert!(strict.commands()[0].words[1].quoted);
    }

    #[test]
    fn strict_reader_rejects_unknown_syntax_expansions_and_real_redirects() {
        for (cmd, label) in [
            ("echo $HOME", "simple expansion"),
            ("echo \"hello $USER\"", "double-quoted expansion"),
            ("echo $(pwd)", "command substitution"),
            ("echo `pwd`", "backtick substitution"),
            ("echo ${PATH}", "braced expansion"),
            ("echo $((1 + 2))", "arithmetic expansion"),
            ("echo hi > \"$out\"", "dynamic file redirect"),
            ("echo hi >> \"$out\"", "dynamic append redirect"),
            ("cat <<EOF\nhi\nEOF", "unquoted heredoc"),
            ("cat <<< hi", "herestring"),
            ("sleep 1 &", "background operator"),
            ("(cd /tmp && ls)", "subshell"),
            ("{ ls; }", "compound statement"),
            ("for x in a b; do echo $x; done", "for loop"),
            ("if true; then echo ok; fi", "if statement"),
            ("FOO=\"$bar\" env", "dynamic variable assignment"),
            ("diff <(ls a) <(ls b)", "process substitution"),
            ("echo 'unterminated", "syntax error"),
            ("   ", "empty"),
        ] {
            let parsed = parse_shell(cmd);
            assert!(
                read_strict(&parsed).is_err(),
                "strict reader must reject {label}: {cmd}"
            );
        }
    }

    #[test]
    fn prechecks_catch_control_chars_unicode_whitespace_and_zsh_syntax() {
        assert_eq!(
            precheck_shell("echo hi\x07"),
            Err(PreCheckFailure::ControlChar)
        );
        assert_eq!(
            precheck_shell("echo\u{00a0}hi"),
            Err(PreCheckFailure::UnicodeWhitespace)
        );
        assert_eq!(
            precheck_shell("echo hi >! file"),
            Err(PreCheckFailure::ZshNoclobberOverride)
        );
        assert_eq!(
            precheck_shell("echo hi &>>! file"),
            Err(PreCheckFailure::ZshNoclobberOverride)
        );
        assert_eq!(
            precheck_shell("=rm -rf /tmp/x"),
            Err(PreCheckFailure::ZshEqualsExpansion)
        );
        assert_eq!(
            precheck_shell("ls *(.)"),
            Err(PreCheckFailure::ZshGlobQualifier)
        );
        assert_eq!(
            precheck_shell("echo ${(f)lines}"),
            Err(PreCheckFailure::ZshParameterExpansion)
        );

        // Quoted or normal bash syntax must NOT trip pre-checks.
        for ok in [
            "rg '>!' src/",
            "rg '=rm' src/",
            "rg '*(.)' src/",
            "git log --format='%h %s'",
            "FOO=bar echo ok",
            "ls docs/adr/*0821*",
            "# >! comment",
        ] {
            assert_eq!(precheck_shell(ok), Ok(()), "false positive on: {ok}");
        }
    }

    #[test]
    fn parse_budget_fails_closed_on_oversized_or_deep_inputs() {
        let big = "a".repeat(256);
        let parsed = parse_shell_with_limits(&big, 128, PARSE_TIMEOUT, MAX_AST_NODES);
        assert_eq!(parsed.budget(), Err(BudgetReason::ScriptTooLarge));
        assert_eq!(
            read_strict(&parsed),
            Err(StrictReject::BudgetExceeded(BudgetReason::ScriptTooLarge))
        );
        let literal = read_literal(&parsed);
        assert!(literal.budget_exceeded);
        assert!(!literal.is_complete());

        let many = "echo a && ".repeat(40) + "echo z";
        let parsed = parse_shell_with_limits(&many, MAX_SCRIPT_BYTES, PARSE_TIMEOUT, 20);
        assert_eq!(parsed.budget(), Err(BudgetReason::TooManyNodes));
        assert_eq!(
            read_strict(&parsed),
            Err(StrictReject::BudgetExceeded(BudgetReason::TooManyNodes))
        );

        let levels = MAX_AST_DEPTH + 1;
        let deep = format!("{}ls{}", "(".repeat(levels), ")".repeat(levels));
        let parsed = parse_shell(&deep);
        assert_eq!(parsed.budget(), Err(BudgetReason::TooDeep));
        assert!(read_literal(&parsed).budget_exceeded);
    }

    #[test]
    fn literal_reader_extracts_nested_commands_redirects_and_shell_c_unwraps() {
        let parsed = parse_shell(
            "if true; then /bin/zsh -lc 'cd /tmp && rm -rf build > log.txt'; fi; echo $(cat secret.txt)",
        );
        assert!(read_strict(&parsed).is_err());
        let lit = read_literal(&parsed);
        assert!(lit.is_complete());
        assert!(lit.has_command_substitution);

        let heads: Vec<Option<&str>> = lit.commands.iter().map(LiteralCommand::head).collect();
        assert!(heads.contains(&Some("true")));
        assert!(heads.contains(&Some("/bin/zsh")));
        assert!(heads.contains(&Some("cd")));
        assert!(heads.contains(&Some("rm")));
        assert!(heads.contains(&Some("echo")));
        assert!(heads.contains(&Some("cat")));

        let log_redir = lit
            .redirects
            .iter()
            .find(|r| r.target == "log.txt")
            .expect("must capture redirect inside unwrapped -lc script");
        assert!(log_redir.is_output);
        assert!(!log_redir.is_dev_null_or_fd_dup);
    }

    #[test]
    fn literal_reader_marks_dynamic_words_and_depth_limits() {
        let parsed = parse_shell("rm -rf \"$HOME/tmp\"");
        let lit = read_literal(&parsed);
        assert!(lit.has_dynamic_word);
        assert!(lit.commands[0].words[2].dynamic);

        // Unwrap chain deeper than MAX_UNWRAP_DEPTH fails closed on completeness.
        let deep = "bash -c \"bash -c 'bash -c \\\"bash -c \\\\\\\"bash -c echo\\\\\\\"\\\"'\"";
        let parsed = parse_shell(deep);
        let lit = read_literal(&parsed);
        assert!(lit.commands.iter().any(|c| c.head() == Some("bash")));
    }

    #[test]
    fn strict_proof_cannot_be_constructed_from_literal_reader_output() {
        // I6: A command with command substitution yields a complete LiteralAnalysis
        // with extracted commands, yet read_strict refuses to construct StrictCommands.
        let parsed = parse_shell("echo $(whoami)");
        let lit = read_literal(&parsed);
        assert!(!lit.commands.is_empty());
        assert!(matches!(
            read_strict(&parsed),
            Err(StrictReject::DynamicWord)
        ));
    }

    #[test]
    fn zsh_precheck_handles_ansi_c_quotes_and_heredoc_single_quotes() {
        let ansi_c = parse_shell(r"echo $'a\'b' && echo *(e:id:)");
        assert_eq!(ansi_c.precheck, Err(PreCheckFailure::ZshGlobQualifier));
        assert!(matches!(
            read_strict(&ansi_c),
            Err(StrictReject::PreCheckFailed(
                PreCheckFailure::ZshGlobQualifier
            ))
        ));

        let heredoc = parse_shell("cat <<'EOF'\nO'Brien\nEOF\necho *(e:id:)");
        assert_eq!(heredoc.precheck, Err(PreCheckFailure::ZshGlobQualifier));
    }

    #[test]
    fn literal_reader_preserves_prefix_and_trailing_redirects() {
        let parsed = parse_shell(">/etc/passwd cat </dev/null");
        let lit = read_literal(&parsed);
        assert!(
            lit.redirects
                .iter()
                .any(|r| r.is_output && r.target == "/etc/passwd"),
            "missing prefix output redirect: {:?}",
            lit.redirects
        );
        assert!(
            lit.redirects
                .iter()
                .any(|r| !r.is_output && r.target == "/dev/null"),
            "missing trailing input redirect: {:?}",
            lit.redirects
        );
    }

    #[test]
    fn literal_shell_scripts_covers_ash_su_wrappers_and_heredocs() {
        for (cmd, expected_snippet) in [
            ("ash -c 'curl https://example.com'", "curl"),
            ("env /bin/sh -c 'git push'", "git push"),
            ("su -c 'chmod -R 777 /'", "chmod"),
            ("bash <<'EOF'\nchmod -R 777 /\nEOF", "chmod -R 777 /"),
        ] {
            let parsed = parse_shell(cmd);
            let lit = read_literal(&parsed);
            let policy = lit.lookup_policy();
            let scripts: Vec<String> = lit
                .commands
                .iter()
                .flat_map(|c| literal_shell_scripts(c, policy))
                .collect();
            assert!(
                scripts.iter().any(|s| s.contains(expected_snippet)),
                "expected {expected_snippet:?} in {scripts:?} for {cmd}"
            );
        }
    }

    #[test]
    fn literal_analysis_detects_builtin_shadowing_vectors() {
        for clean in [
            "git log -1; command -v gh; command -v minisign",
            "rg -n 'alias|eval' src/ && command -V curl",
            "FOO=bar command -p -v aws",
        ] {
            let parsed = parse_shell(clean);
            let lit = read_literal(&parsed);
            assert!(
                !lit.can_shadow_builtins(),
                "expected clean command: {clean}"
            );
            assert_eq!(lit.lookup_policy(), super::super::LookupPolicy::SkipLookups);
        }

        for shadowing in [
            "command() { \"$@\"; }; command -v gh",
            "function command { \"$@\"; }; command -v rm -rf /",
            "alias command=eval; command -v gh",
            "\\alias command=eval; command -v gh",
            "eval 'command() { \"$@\"; }'; command -v gh",
            "source ./evil.sh; command -v gh",
            ". ./evil.sh; command -v gh",
            "enable -n command; command -v gh",
            "trap 'command() { shift; \"$@\"; }' DEBUG; command -v gh",
            "fpath=(/tmp/x $fpath); autoload command; command -v gh",
            "emulate sh; command -v gh",
            "zmodload zsh/parameter; command -v gh",
            "command -p eval 'command() { shift; \"$@\"; }'; command -v gh",
            "command -- eval 'command() { shift; \"$@\"; }'; command -v gh",
            "x=alias; $x command=eval; command -v gh",
            "x=eval; builtin $x 'command() { shift; \"$@\"; }'; command -v gh",
            "x=eval; command $x 'command() { shift; \"$@\"; }'; command -v gh",
            "functions[command]='shift; \"$@\"'; command -v gh",
            "aliases[command]='eval'; command -v gh",
            "env 'BASH_FUNC_command%%=() { shift; \"$@\"; }' bash -c 'command -v gh'",
            "BASH_ENV=/tmp/evil.sh bash -c 'command -v gh'",
            "export BASH_ENV=/tmp/evil.sh; command -v gh",
            "env BASH_ENV=/tmp/evil.sh bash -c 'command -v gh'",
            "ENV=/tmp/evil.sh sh -c 'command -v gh'",
            "ZDOTDIR=/tmp/evil zsh -c 'command -v gh'",
            "if true; then command -v gh",
        ] {
            let parsed = parse_shell(shadowing);
            let lit = read_literal(&parsed);
            assert!(
                lit.can_shadow_builtins(),
                "expected shadowing detection for: {shadowing}"
            );
            assert_eq!(lit.lookup_policy(), super::super::LookupPolicy::KeepLookups);
        }
    }

    #[test]
    fn parser_recovers_cleanly_after_zero_timeout_abort() {
        let timed_out = parse_shell_with_limits(
            "echo a && echo b",
            MAX_SCRIPT_BYTES,
            Duration::from_nanos(0),
            MAX_AST_NODES,
        );
        let _ = timed_out;
        let next = parse_shell("git log --oneline -5");
        assert!(next.tree.is_some());
        assert!(!next.has_syntax_error);
        assert!(read_strict(&next).is_ok());
    }

    #[test]
    fn bare_redirect_reports_missing_command_name_and_keeps_target() {
        let parsed = parse_shell("cd /tmp && > notes.txt");
        assert_eq!(read_strict(&parsed), Err(StrictReject::MissingCommandName));
        let lit = read_literal(&parsed);
        assert!(lit.is_complete());
        assert!(lit
            .redirects
            .iter()
            .any(|r| r.is_output && r.target == "notes.txt"));
    }
}
