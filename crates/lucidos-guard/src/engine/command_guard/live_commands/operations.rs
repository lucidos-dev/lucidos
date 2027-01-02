use crate::engine::command_guard as guard;
use std::cell::LazyCell;

const MAX_DEPTH: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation<'a> {
    Disk,
    NamedCommand(&'a str),
}

impl Operation<'_> {
    fn conservative(self, text: &str) -> bool {
        match self {
            Self::NamedCommand(_) => false,
            Self::Disk => guard::disk_operation_text(text),
        }
    }

    fn ambiguous_conservative(self, text: &str) -> bool {
        match self {
            Self::NamedCommand(name) => conservative_named_command(text, name),
            _ => self.conservative(text),
        }
    }
}

fn conservative_named_command(text: &str, name: &str) -> bool {
    contains_command_word(text, name)
        || contains_command_word(&guard::strip_shell_quotes(text), name)
}

fn contains_command_word(text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let bytes = text.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
    let mut offset = 0;
    while let Some(pos) = text[offset..].find(name) {
        let start = offset + pos;
        let end = start + name.len();
        let before_ok = start == 0 || !is_word(bytes[start - 1]);
        let after_ok = end == bytes.len() || !is_word(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        offset = start + text[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

pub(in crate::engine::command_guard) fn names_command(command: &str, name: &str) -> bool {
    shell(command, 0, command, Operation::NamedCommand(name))
}

pub(in crate::engine::command_guard) fn disk(command: &str, is_python: bool) -> bool {
    if is_python {
        python(command, 0, command, Operation::Disk)
    } else {
        // INVARIANT: Leading shell comments cannot supply operands or executable input.
        // Exclude them from the fallback context as well as the operation walk.
        // Do not strip inline text or interpreter input with shell rules.
        let mut command = command.trim_start_matches([' ', '\t', '\n']);
        while command.starts_with('#') {
            command = command
                .split_once('\n')
                .map_or("", |(_, rest)| rest.trim_start_matches([' ', '\t', '\n']));
        }
        inspect(command, 0, command, Operation::Disk)
    }
}

fn inspect(command: &str, depth: usize, context: &str, operation: Operation) -> bool {
    if depth >= MAX_DEPTH {
        return operation.ambiguous_conservative(context);
    }
    if matches!(operation, Operation::NamedCommand(_)) {
        return shell(command, depth + 1, context, operation);
    }
    let first = command
        .lines()
        .map(str::trim)
        .find(|s| !s.is_empty() && !s.starts_with('#'))
        .unwrap_or("");
    if first.starts_with("import ") || first.starts_with("from ") || first.starts_with("print(") {
        return python(command, depth + 1, context, operation);
    }
    shell(command, depth + 1, context, operation)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputPipeline {
    Open,
    Closed,
    Piped,
}

struct PendingHeredoc {
    doc: guard::Heredoc,
    consumer: usize,
    posix_consumer: Option<usize>,
    pipeline: InputPipeline,
}

fn ambiguous_fallback(
    prefix: &str,
    posix_prefix: Option<&str>,
    rest: &str,
    depth: usize,
    context: &str,
    operation: Operation,
) -> bool {
    operation.ambiguous_conservative(context)
        || segment_readings(prefix, posix_prefix, depth, context, operation)
        || segment_inner(rest, depth, context, operation, false)
}

fn shell(command: &str, depth: usize, context: &str, operation: Operation) -> bool {
    let mut quotes = guard::ShellQuoteStack::default();
    let mut pending: Vec<PendingHeredoc> = Vec::new();
    let mut open_inputs = 0;
    let mut start = 0;
    let mut posix_start: Option<usize> = None;
    let mut i = 0;
    let mut word_start = true;
    let mut after_paren = false;
    while i < command.len() {
        match quotes.step_all_quotes(command, i) {
            Err(()) => {
                return ambiguous_fallback(
                    &command[start..i],
                    posix_start.map(|at| &command[at..i]),
                    &command[start..],
                    depth,
                    context,
                    operation,
                );
            }
            Ok(Some(next)) => {
                if !command[i..].starts_with("\\\n") {
                    word_start = false;
                    after_paren = false;
                }
                i = next;
                continue;
            }
            Ok(None) => {}
        }
        match guard::expansion_end(command, i) {
            Some(guard::ExpansionEnd::Ambiguous) => {
                return ambiguous_fallback(
                    &command[start..i],
                    posix_start.map(|at| &command[at..i]),
                    &command[start..],
                    depth,
                    context,
                    operation,
                );
            }
            Some(guard::ExpansionEnd::Closed(end)) => {
                quotes.reset_dollar();
                word_start = false;
                after_paren = false;
                i = end;
                continue;
            }
            None => {}
        }
        if ["$(", "<(", ">("]
            .iter()
            .any(|s| command[i..].starts_with(s))
            || command.as_bytes()[i] == b'`'
        {
            if let Some(span) = guard::substitution_spans(&command[i..]).first() {
                if span.ambiguous {
                    return ambiguous_fallback(
                        &command[start..i],
                        posix_start.map(|at| &command[at..i]),
                        &command[start..],
                        depth,
                        context,
                        operation,
                    );
                }
                if inspect(
                    &command[i..][span.body.clone()],
                    depth + 1,
                    context,
                    operation,
                ) {
                    return true;
                }
                quotes.reset_dollar();
                i += span.whole.end;
                word_start = false;
                after_paren = false;
                continue;
            }
        }
        let byte = command.as_bytes()[i];
        // INVARIANT: Redirect modifiers are plumbing, not control operators. Keep the
        // consumer intact across `2>&1`, `&>>file`, `>|file` and `>>!file`.
        // The quote-aware traversal places the operator; the ordinary argv
        // reader places its target, including a quoted or concatenated path.
        if command[i..].starts_with("&>") {
            // INVARIANT: Bash/zsh attach this redirect to the preceding command. A
            // POSIX shell instead backgrounds that command and starts a new
            // one at `>`. Unwrapping loses the interpreter, so inspect both
            // readings rather than choosing this machine's shell semantics.
            // Finish only the current POSIX prefix, then retain its next
            // start alongside the unchanged Bash start. Sibling redirects
            // spend no recursion depth and no suffix is scanned repeatedly.
            if segment(
                &command[posix_start.unwrap_or(start)..i],
                depth,
                context,
                operation,
            ) {
                return true;
            }
            quotes.reset_dollar();
            after_paren = false;
            posix_start = Some(i + 1);
            i += 1;
            continue;
        }
        if command[i..].starts_with("<&") {
            quotes.reset_dollar();
            i += 2;
            word_start = false;
            after_paren = false;
            continue;
        }
        if byte == b'>' {
            quotes.reset_dollar();
            let target = i + guard::output_redirect_len(&command[i..]);
            if operation == Operation::Disk && disk_redirect_target(command, target) {
                return true;
            }
            i = target;
            word_start = false;
            after_paren = false;
            continue;
        }
        if byte == b'#' && after_paren {
            return ambiguous_fallback(
                &command[start..i],
                posix_start.map(|at| &command[at..i]),
                &command[start..],
                depth,
                context,
                operation,
            );
        }
        if byte == b'#' && word_start {
            quotes.reset_dollar();
            if segment_readings(
                &command[start..i],
                posix_start.map(|at| &command[at..i]),
                depth,
                context,
                operation,
            ) {
                return true;
            }
            i = command[i..].find('\n').map_or(command.len(), |n| i + n);
            start = i;
            posix_start = None;
            after_paren = false;
            continue;
        }
        // INVARIANT: A compound can pipe a heredoc after its terminator or after a
        // separator inside the group. This simple-command walk cannot prove
        // that stdin stays data there, so retain the original conservative
        // floor. Protected expansions, arithmetic and quoted data were
        // already skipped above. No signal means keep scanning, not Safe.
        let brace_group = byte == b'{'
            && word_start
            && command
                .as_bytes()
                .get(i + 1)
                .is_none_or(|next| guard::ends_shell_word(*next));
        if (byte == b'(' || brace_group) && operation.conservative(context) {
            return true;
        }
        if command[i..].starts_with("<<<") {
            quotes.reset_dollar();
            if operation.conservative(context) {
                return true;
            }
            i += 3;
            word_start = true;
            after_paren = false;
            continue;
        }
        if command[i..].starts_with("<<") {
            quotes.reset_dollar();
            let Some((doc, end)) = guard::heredoc_opener(command, i + 2) else {
                return ambiguous_fallback(
                    &command[start..i],
                    posix_start.map(|at| &command[at..i]),
                    &command[start..],
                    depth,
                    context,
                    operation,
                );
            };
            pending.push(PendingHeredoc {
                doc,
                consumer: start,
                posix_consumer: posix_start,
                pipeline: InputPipeline::Open,
            });
            i = end;
            word_start = false;
            after_paren = false;
            continue;
        }
        if b";|&\n".contains(&byte) {
            quotes.reset_dollar();
            let conditional = command[i..].starts_with("||") || command[i..].starts_with("&&");
            let separator_len = if conditional || command[i..].starts_with("|&") {
                2
            } else {
                1
            };
            for input in &mut pending[open_inputs..] {
                input.pipeline = if byte == b'|' && !conditional {
                    InputPipeline::Piped
                } else {
                    InputPipeline::Closed
                };
            }
            open_inputs = pending.len();
            if segment_readings(
                &command[start..i],
                posix_start.map(|at| &command[at..i]),
                depth,
                context,
                operation,
            ) {
                return true;
            }
            posix_start = None;
            if byte == b'\n' && !pending.is_empty() {
                let mut at = i + 1;
                for PendingHeredoc {
                    doc,
                    consumer,
                    posix_consumer,
                    pipeline,
                } in pending.drain(..)
                {
                    let Some((body_end, end)) = guard::heredoc_body_end(command, at, &doc) else {
                        return operation.ambiguous_conservative(context);
                    };
                    let body = &command[at..body_end];
                    if (!doc.literal
                        && guard::substitution_bodies(body)
                            .iter()
                            .any(|s| inspect(s, depth + 1, context, operation)))
                        || stdin(
                            &command[consumer..i],
                            body,
                            depth,
                            context,
                            doc.literal,
                            pipeline == InputPipeline::Piped,
                            operation,
                        )
                        || posix_consumer.is_some_and(|consumer| {
                            stdin(
                                &command[consumer..i],
                                body,
                                depth,
                                context,
                                doc.literal,
                                pipeline == InputPipeline::Piped,
                                operation,
                            )
                        })
                    {
                        return true;
                    }
                    at = end;
                }
                i = at;
                start = at;
                open_inputs = 0;
                word_start = true;
                after_paren = false;
                continue;
            }
            start = i + separator_len;
            i += separator_len - 1;
        }
        let c = command[i..].chars().next().unwrap();
        if !quotes.step(c) {
            return ambiguous_fallback(
                &command[start..i],
                posix_start.map(|at| &command[at..i]),
                &command[start..],
                depth,
                context,
                operation,
            );
        }
        word_start = b" \t\n;|&".contains(&byte);
        after_paren = matches!(byte, b'(' | b')');
        i += c.len_utf8();
    }
    (quotes.is_unbalanced() && operation.ambiguous_conservative(context))
        || segment_readings(
            &command[start..],
            posix_start.map(|at| &command[at..]),
            depth,
            context,
            operation,
        )
}

fn segment_readings(
    main: &str,
    posix: Option<&str>,
    depth: usize,
    context: &str,
    operation: Operation,
) -> bool {
    segment(main, depth, context, operation)
        || posix.is_some_and(|command| segment(command, depth, context, operation))
}

fn disk_redirect_target(command: &str, mut at: usize) -> bool {
    loop {
        if command[at..].starts_with("\\\n") {
            at += 2;
        } else if command
            .as_bytes()
            .get(at)
            .is_some_and(u8::is_ascii_whitespace)
        {
            at += 1;
        } else {
            break;
        }
    }
    let start = at;
    let mut quotes = guard::QuoteState::default();
    while at < command.len() {
        if let Some(next) = quotes.step_all_quotes(command, at) {
            at = next;
        } else if guard::ends_shell_word(command.as_bytes()[at]) {
            break;
        } else {
            at += guard::char_len_at(command, at);
        }
    }
    guard::shell_argv(&command[start..at])
        .first()
        .is_some_and(|word| guard::is_disk_device(&word.text))
}

fn stdin(
    consumer: &str,
    body: &str,
    depth: usize,
    context: &str,
    literal: bool,
    piped: bool,
    operation: Operation,
) -> bool {
    let words = guard::shell_argv(consumer);
    let refs: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
    if piped {
        return operation.conservative(context) || inspect(body, depth + 1, context, operation);
    }
    guard::head_candidates(&refs, guard::LookupPolicy::KeepLookups)
        .iter()
        .any(|(head, args)| match head.as_str() {
            h if guard::DATA_SINK_HEADS.contains(&h) => {
                !bare_head(&refs, args, h) && operation.conservative(context)
            }
            "xargs" | "gxargs" | "parallel" => operation.conservative(context),
            h if guard::EXEC_WRAPPER_HEADS.contains(&h)
                || guard::EXEC_WRAPPER_HEADS_WITH_OPERAND.contains(&h) =>
            {
                false
            }
            h if matches!(operation, Operation::NamedCommand(_)) => {
                guard::GUARD_SHELLS.contains(&h) && inspect(body, depth + 1, context, operation)
            }
            _ if !literal && body.contains('$') => operation.conservative(context),
            h if guard::GUARD_SHELLS.contains(&h) => inspect(body, depth + 1, context, operation),
            h if h.starts_with("python") => python(body, depth + 1, context, operation),
            _ => operation.conservative(context),
        })
}

fn segment(command: &str, depth: usize, context: &str, operation: Operation) -> bool {
    segment_inner(command, depth, context, operation, true)
}

fn segment_inner(
    command: &str,
    depth: usize,
    context: &str,
    operation: Operation,
    scan_substitutions: bool,
) -> bool {
    if depth >= MAX_DEPTH {
        return operation.ambiguous_conservative(context);
    }
    if scan_substitutions
        && guard::substitution_bodies(command)
            .iter()
            .any(|s| inspect(s, depth + 1, context, operation))
    {
        return true;
    }
    let inner = guard::unwrap_shell_command(command);
    if inner != command && !matches!(operation, Operation::NamedCommand(_)) {
        return inspect(&inner, depth + 1, context, operation);
    }
    let bash_inner = guard::has_bang_redirect(command)
        .then(|| guard::unwrap_shell_command_mode(command, false))
        .filter(|bash| bash != command && bash != &inner);
    if let Some(bash) = bash_inner.as_deref() {
        if inspect(bash, depth + 1, context, operation) {
            return true;
        }
    }
    let words = guard::shell_argv(command);
    let refs: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
    if let Operation::NamedCommand(name) = operation {
        let heads = guard::head_candidates(&refs, guard::LookupPolicy::KeepLookups);
        return heads.iter().any(|(head, _)| head == name)
            || (inner != command && inspect(&inner, depth + 1, context, operation))
            || (command.contains("<<<")
                && heads
                    .iter()
                    .any(|(head, _)| guard::GUARD_SHELLS.contains(&head.as_str()))
                && operation.ambiguous_conservative(context));
    }
    if refs
        .get(guard::command_head_index(&refs))
        .is_some_and(|head| {
            matches!(
                guard::normalized_head(head),
                "if" | "then"
                    | "else"
                    | "elif"
                    | "fi"
                    | "while"
                    | "until"
                    | "for"
                    | "select"
                    | "do"
                    | "done"
                    | "case"
                    | "esac"
                    | "function"
                    | "coproc"
                    | "time"
                    | "[["
            )
        })
        && operation.conservative(context)
    {
        return true;
    }
    if refs.iter().any(|w| guard::is_code_injecting_assignment(w))
        && operation.conservative(context)
    {
        return true;
    }
    let proven_inert = LazyCell::new(|| segment_proven_inert(command));
    guard::head_candidates(&refs, guard::LookupPolicy::SkipLookups)
        .iter()
        .any(|(head, args)| match head.as_str() {
            h if h == "mkfs" || h.starts_with("mkfs.") => {
                args.iter().any(|arg| guard::is_disk_device(arg))
                    || (words.iter().any(|word| word.expands) && operation.conservative(context))
            }
            "dd" => {
                args.iter()
                    .any(|arg| arg.strip_prefix("of=").is_some_and(guard::is_disk_device))
                    || (words.iter().any(|word| word.expands) && operation.conservative(context))
            }
            h if h.starts_with("python") => {
                if let Some(code) = args.windows(2).find_map(|w| (w[0] == "-c").then_some(w[1])) {
                    python(code, depth + 1, context, operation)
                } else {
                    !heredoc_is_code_input(command, args) && operation.conservative(context)
                }
            }
            h if guard::GUARD_SHELLS.contains(&h) && heredoc_is_code_input(command, args) => false,
            "cd" => false,
            h if guard::DATA_SINK_HEADS.contains(&h) => {
                !bare_head(&refs, args, h) && operation.conservative(context)
            }
            "rg" | "grep" | "which" => {
                guard::args_have_exec_capable_flag(args) && operation.conservative(context)
            }
            // INVARIANT: The invoked command's operands may come from stdin, so its
            // argv alone cannot prove that it avoids a protected target.
            "xargs" | "gxargs" | "parallel" => operation.conservative(context),
            h if guard::EXEC_WRAPPER_HEADS.contains(&h)
                || guard::EXEC_WRAPPER_HEADS_WITH_OPERAND.contains(&h) =>
            {
                false
            }
            h if INERT_READERS.contains(&h) && *proven_inert => false,
            // INVARIANT: An unknown program can run a file written by an earlier sink,
            // or change how a later command resolves (for example, `hash`).
            _ => operation.conservative(context),
        })
}

/// INVARIANT: Heads the floor exempts in a segment proven to only read. None evaluates
/// an operand as code, as `test -v` evaluates an array subscript. None runs a
/// command that a config file names, as git runs hooks and `ack` a pager.
const INERT_READERS: [&str; 16] = [
    "sed", "sort", "find", "nl", "cut", "tr", "diff", "cmp", "stat", "file", "du", "jq", "column",
    "basename", "dirname", "realpath",
];

/// INVARIANT: True when `command` only reads ([`guard::script_proven_read_only`]) and
/// expands nothing that can run code. zsh's `${(e)x}` and an arithmetic
/// `$((x))` both run a command substitution that the value of `x` holds.
fn segment_proven_inert(command: &str) -> bool {
    !command.contains('`')
        && !command.contains("$(")
        && !command.contains("${")
        && guard::script_proven_read_only(command)
}

pub(super) fn bare_head(words: &[&str], args: &[&str], head: &str) -> bool {
    words.get(words.len() - args.len() - 1) == Some(&head)
}

fn heredoc_is_code_input(command: &str, args: &[&str]) -> bool {
    command.contains("<<")
        && args
            .iter()
            .take_while(|a| !a.starts_with('<'))
            .all(|a| a.starts_with('-'))
}

fn python(code: &str, depth: usize, context: &str, operation: Operation) -> bool {
    if depth >= MAX_DEPTH {
        return operation.conservative(context);
    }
    let Some(calls) = guard::python_shell_outs(code) else {
        return operation.conservative(context);
    };
    if calls
        .commands
        .iter()
        .any(|cmd| inspect(cmd, depth + 1, context, operation))
    {
        return true;
    }
    let Some(executable) = python_without_literals(&calls.rest) else {
        return operation.conservative(context);
    };
    let compact: String = executable.chars().filter(|c| !c.is_whitespace()).collect();
    // INVARIANT: The existing side-effect proof is deliberately broad. Requiring known
    // data calls as well prevents an unknown callable from receiving an inert
    // string exemption, including an alias of an execution primitive.
    let unknown_execution =
        guard::python_side_effect_signal(&compact) || !python_data_calls(&executable);
    unknown_execution && operation.conservative(context)
}

fn python_data_calls(code: &str) -> bool {
    static CALL: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"([\w.]+)\s*\(").unwrap());
    static IMPORT: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\b(from|import)\s+([^\n;]+)").unwrap());
    let imports_known = IMPORT.captures_iter(code).all(|c| {
        if &c[1] == "from" {
            return c[2].trim() == "pathlib import Path";
        }
        c[2].split(',').all(|item| {
            let module = item.split_whitespace().next().unwrap_or("");
            matches!(
                module,
                "os" | "shutil" | "pathlib" | "sys" | "json" | "math" | "re"
            )
        })
    });
    imports_known
        && CALL.captures_iter(code).all(|c| {
            matches!(
                &c[1],
                "print"
                    | "str"
                    | "repr"
                    | "len"
                    | "range"
                    | "Path"
                    | "pathlib.Path"
                    | "open"
                    | "shutil.which"
                    | "os.environ.get"
                    | "os.environ.getitem"
            ) || c[1].ends_with(".write_text")
                || c[1].ends_with(".write_bytes")
                || c[1].rsplit_once('.').is_some_and(|(receiver, method)| {
                    !matches!(receiver, "os" | "shutil") && PURE_METHODS.contains(&method)
                })
        })
        && ![
            ".system", ".popen", "__", "eval", "exec", "getattr", "setattr", "lambda", "def ",
        ]
        .iter()
        .any(|s| code.contains(s))
}

const PURE_METHODS: [&str; 12] = [
    "read_text",
    "read_bytes",
    "replace",
    "index",
    "find",
    "count",
    "split",
    "splitlines",
    "join",
    "strip",
    "startswith",
    "endswith",
];

fn python_without_literals(code: &str) -> Option<String> {
    let mut out = String::new();
    let mut i = 0;
    while i < code.len() {
        let c = code[i..].chars().next()?;
        if c == '#' {
            i = code[i..].find('\n').map_or(code.len(), |n| i + n);
        } else if matches!(c, '\'' | '"') {
            i = guard::python_string_end(code, i, "")?;
            out.push(' ');
        } else if c == '_' || c.is_alphabetic() {
            let end = guard::python_word_end(code, i);
            let word = &code[i..end];
            if code[end..].starts_with(['\'', '"']) && guard::is_python_string_prefix(word) {
                // INVARIANT: Formatted strings can run arbitrary expressions.
                if word.to_ascii_lowercase().contains(['f', 't']) {
                    return None;
                }
                i = guard::python_string_end(code, end, word)?;
                out.push(' ');
            } else {
                out.push_str(word);
                i = end;
            }
        } else {
            out.push(c);
            i += c.len_utf8();
        }
    }
    Some(out)
}
