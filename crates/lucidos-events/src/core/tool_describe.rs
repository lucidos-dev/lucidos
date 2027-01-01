use std::borrow::Cow;

use super::plain_text::plain_text_line;

pub fn awaited_subject(reason: &str) -> &str {
    // INVARIANT: Matched as verb, gap, preposition rather than as six literal phrases.
    // The TS twin's `\s+` accepts ANY run of whitespace, and the two must not
    // disagree: a single-space literal list left `waiting  for the lock`
    // stripped in the transcript and doubled here.
    for verb in ["waiting", "wait"] {
        let Some(rest) = strip_word(reason, verb) else {
            continue;
        };
        for preposition in ["for", "on", "until"] {
            let Some(subject) = strip_word(rest, preposition) else {
                continue;
            };
            return if subject.is_empty() { reason } else { subject };
        }
    }
    reason
}

/// INVARIANT: `s` past a leading `word` and the whitespace after it, or `None` when `s`
/// does not open on that whole word.
///
/// The trailing whitespace is what makes it a WORD match: without it
/// `waiting form the lock` would strip on `for`. A word ending the string is
/// still a match, so the caller can tell an empty subject from no match.
///
/// `split_at_checked` is the UTF-8 guard. It refuses an index that is not a
/// char boundary, so a reason opening with a multi-byte character falls
/// through instead of panicking.
fn strip_word<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let (head, tail) = s.split_at_checked(word.len())?;
    if !head.eq_ignore_ascii_case(word) {
        return None;
    }
    let rest = tail.trim_start();
    if !tail.is_empty() && rest.len() == tail.len() {
        return None;
    }
    Some(rest)
}

/// INVARIANT: Head-truncate `s` to `max` bytes, appending `...` when it actually cuts.
/// Returns `s` unchanged when it already fits. UTF-8-safe.
///
/// **The appended `...` is part of the return value**, so a caller must not
/// also wrap the result in a `"{}..."` format string: a truncated value then
/// renders as six dots, which the frontend accents as two separate markers
/// (`highlightEllipsis` marks only the trailing three). A `describe_tool` arm
/// that wants the trailing in-progress `...` should elide with
/// `middle_truncate`, which marks its cut with `…` and appends nothing.
pub fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let end = s.floor_char_boundary(max);
        format!("{}...", &s[..end])
    }
}

pub fn middle_truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    const ELLIPSIS: &str = "…";
    if max <= ELLIPSIS.len() {
        return ELLIPSIS.to_string();
    }
    let budget = max - ELLIPSIS.len();
    let head_bytes = budget.div_ceil(2);
    let tail_bytes = budget / 2;
    let head_end = s.floor_char_boundary(head_bytes);
    let tail_start = s.ceil_char_boundary(s.len() - tail_bytes);
    if tail_start <= head_end {
        return ELLIPSIS.to_string();
    }
    format!("{}{}{}", &s[..head_end], ELLIPSIS, &s[tail_start..])
}

pub fn first_command_line(cmd: &str) -> &str {
    cmd.lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim())
        .unwrap_or(cmd)
}

/// INVARIANT: Shell basenames that mark a `<shell> -c <script>` wrapper, for the step-row
/// label ([`shell_script_body`]).
///
/// A SUPERSET of `command_guard::GUARD_SHELLS`, which unwraps the same shapes to
/// decide what the permission guard classifies. The containment is asserted, and
/// it holds in one direction on purpose:
///
/// * A shell the GUARD knows must be one the label knows, or a payload would be
///   scanned and then displayed still wrapped.
/// * The reverse is allowed, and `fish` is the whole difference.
///   Over-recognizing costs a label nothing. The guard, though, discards
///   operands after the script as positional parameters, and fish does not
///   follow that POSIX rule: it evaluates EVERY `-c` in turn, so
///   `fish -c 'ls' -c 'rm -rf /'` would hand the classifier `ls` alone.
///   Teaching the guard fish means handling its whole script-carrying flag
///   surface, which is a security change on its own terms.
pub const WRAPPER_SHELLS: [&str; 7] = ["sh", "bash", "zsh", "dash", "ksh", "ash", "fish"];

/// INVARIANT: The script inside a login-shell wrapper, or `cmd` unchanged when there is no
/// wrapper to see through.
///
/// Some agent harnesses report a shell step as the whole login-shell invocation,
/// while `Bash` reports the script alone. Only `command_execution` goes through
/// here: an explicit `bash -lc "..."` in `Bash` must show verbatim.
///
/// Conservative by construction. Anything not recognizably
/// `<shell> -<letters including c> <one quoted-or-bare script>` comes back
/// untouched, and the result is always a suffix of `cmd`.
///
/// # Why this is not `command_guard::unwrap_shell_command`
///
/// Both unwrap the same shapes and share [`WRAPPER_SHELLS`], but their errors
/// have opposite costs. On an UNQUOTED operand (`zsh -lc git status`) the
/// guard returns `git status`, since reading too much only ever scans more.
/// POSIX `sh -c` really runs `git` with `$0=status`, so a step row must
/// decline instead of naming a command that never ran. Do not collapse them.
pub fn shell_script_body(cmd: &str) -> Cow<'_, str> {
    let Some((shell, rest)) = cmd.trim_start().split_once(char::is_whitespace) else {
        return Cow::Borrowed(cmd);
    };
    if !WRAPPER_SHELLS.contains(&shell.rsplit('/').next().unwrap_or(shell)) {
        return Cow::Borrowed(cmd);
    }
    let Some((flags, script)) = rest.trim_start().split_once(char::is_whitespace) else {
        return Cow::Borrowed(cmd);
    };
    let Some(letters) = flags.strip_prefix('-') else {
        return Cow::Borrowed(cmd);
    };
    if letters.is_empty() || !letters.chars().all(|c| c.is_ascii_alphabetic()) {
        return Cow::Borrowed(cmd);
    }
    if !letters.contains('c') {
        return Cow::Borrowed(cmd);
    }
    let script = script.trim();
    match script.as_bytes().first() {
        Some(b'\'' | b'"') => unquote_shell_word(script).unwrap_or(Cow::Borrowed(cmd)),
        // INVARIANT: An UNQUOTED suffix is the script only when it is a single word.
        // POSIX `sh -c` reads ONE operand as the script and assigns the rest to
        // the positional parameters. So `zsh -lc git status` runs `git` with
        // `$0=status`, and reading it as `git status` would put a command in
        // the row that never ran.
        Some(_) if !script.contains(char::is_whitespace) => Cow::Borrowed(script),
        _ => Cow::Borrowed(cmd),
    }
}

fn unquote_shell_word(s: &str) -> Option<Cow<'_, str>> {
    let bytes = s.as_bytes();
    let quote = *bytes.first()?;
    if quote != b'\'' && quote != b'"' {
        return None;
    }
    let mut unescaped: Option<String> = None;
    let mut chunk_start = 1;
    let mut i = 1;
    while i < bytes.len() {
        if bytes[i] == quote {
            if quote == b'\'' && s[i..].starts_with("'\\''") {
                let buf = unescaped.get_or_insert_with(String::new);
                buf.push_str(&s[chunk_start..i]);
                buf.push('\'');
                i += 4;
                chunk_start = i;
                continue;
            }
            if i + 1 != bytes.len() {
                return None;
            }
            return Some(match unescaped {
                Some(mut buf) => {
                    buf.push_str(&s[chunk_start..i]);
                    Cow::Owned(buf)
                }
                None => Cow::Borrowed(&s[1..i]),
            });
        }
        if quote == b'"' && bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if matches!(next, b'"' | b'\\' | b'$' | b'`' | b'\n') {
                let buf = unescaped.get_or_insert_with(String::new);
                buf.push_str(&s[chunk_start..i]);
                if next != b'\n' {
                    buf.push(next as char);
                }
                i += 2;
                chunk_start = i;
                continue;
            }
        }
        i += 1;
    }
    None
}

/// INVARIANT: The bare tool name inside an `mcp__<server>__<tool>` identifier, or `None`
/// when `name` is not shaped like one. Every surface uses that naming: the
/// engine's own MCP client and every coding-agent harness. Both description
/// paths split it here so they cannot drift.
pub fn mcp_tool_suffix(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("mcp__")?;
    rest.find("__").map(|sep| &rest[sep + 2..])
}

pub fn describe_search_result(result: &str, items_key: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(result).ok()?;
    let count = parsed.get(items_key)?.as_array()?.len();
    let truncated = parsed
        .get("truncated")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Some(if truncated {
        format!("{} {}, truncated", count, items_key)
    } else {
        format!("{} {}", count, items_key)
    })
}

pub fn describe_tool_result(tool_name: &str, result: &str, success: bool) -> Option<String> {
    if !success {
        let msg = result.lines().next().unwrap_or(result);
        return Some(truncate(msg, 120));
    }
    match tool_name {
        "read_file" => Some(format!("{} chars", result.len())),
        "list_files" => Some(format!("{} items", result.lines().count())),
        "glob_files" => describe_search_result(result, "paths"),
        "grep_files" => describe_search_result(result, "matches"),
        "search_artifacts" => Some(format!("{} results", result.lines().count())),
        "run_python" | "run_bash" => result.lines().next().map(|l| truncate(l, 100)),
        "write_file" | "edit_file" | "create_app" | "execute_intent" => Some("Done".to_string()),
        "git_commit" => result.lines().next().map(|l| truncate(l, 80)),
        "git_diff" | "git_log" => Some(format!("{} lines", result.lines().count())),
        "http_request" | "proxy_request" => result.lines().next().map(|l| truncate(l, 80)),
        _ => {
            if result.len() <= 80 {
                Some(result.to_string())
            } else {
                Some(format!("{} chars", result.len()))
            }
        }
    }
}

pub fn describe_tool(name: &str, args: &serde_json::Value) -> String {
    tool_label(name, args).unwrap_or_else(|| format!("Executing {}...", name))
}

fn search_label(verb: &str, args: &serde_json::Value) -> String {
    match args["q"].as_str().map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => format!("{verb} for \"{}\"...", middle_truncate(q, 50)),
        None => format!("{verb}..."),
    }
}

fn recall_label(verb: &str, what: Option<&str>) -> String {
    match what.map(str::trim).filter(|w| !w.is_empty()) {
        Some(w) => format!("{verb} \"{}\" in memory...", middle_truncate(w, 50)),
        None => format!("{verb} in memory..."),
    }
}

fn drafts_label(args: &serde_json::Value) -> String {
    match args["thread_id"].as_str().map(str::trim) {
        Some(id) if !id.is_empty() => "Reading a thread's draft...".to_string(),
        _ => "Listing unsent drafts...".to_string(),
    }
}

const CONTEXT_CEILING_LABEL: &str = "Setting a context ceiling...";

const SUBMIT_DRAFT_LABEL: &str = "Submitting the saved draft...";

fn keep_alive_switch_label(args: &serde_json::Value) -> String {
    match args["state"].as_str() {
        Some("on") => "Turning the cache keep-alive back on...".to_string(),
        _ => "Turning the cache keep-alive off for a thread...".to_string(),
    }
}

pub fn tool_label(name: &str, args: &serde_json::Value) -> Option<String> {
    Some(match name {
        "list_files" => "Listing files in workspace...".to_string(),
        "glob_files" => format!(
            "Globbing {}...",
            args["pattern"].as_str().unwrap_or("pattern")
        ),
        "grep_files" => {
            let pat = args["pattern"].as_str().unwrap_or("pattern");
            if let Some(path_glob) = args.get("path_glob").and_then(|v| v.as_str()) {
                format!("Grepping {} in {}...", pat, path_glob)
            } else {
                format!("Grepping {}...", pat)
            }
        }
        "read_file" => format!("Reading {}...", args["path"].as_str().unwrap_or("file")),
        "write_file" => format!("Writing {}...", args["path"].as_str().unwrap_or("file")),
        "edit_file" => format!("Editing {}...", args["path"].as_str().unwrap_or("file")),
        "copy_file" => format!(
            "Copying {} → {}...",
            args["source"].as_str().unwrap_or("file"),
            args["destination"].as_str().unwrap_or("file")
        ),
        "delete_file" => format!("Deleting {}...", args["path"].as_str().unwrap_or("file")),
        "run_python" => "Running Python code...".to_string(),
        "run_bash" => {
            let cmd = args["command"].as_str().unwrap_or("command");
            format!(
                "Running: {}...",
                middle_truncate(first_command_line(cmd), 60)
            )
        }
        "run_python_background" => "Running Python in background...".to_string(),
        "run_bash_background" => {
            let cmd = args["command"].as_str().unwrap_or("command");
            format!(
                "Running in background: {}...",
                middle_truncate(first_command_line(cmd), 60)
            )
        }
        "bash_output" => "Checking background task output...".to_string(),
        "bash_kill" => "Stopping background task...".to_string(),
        "http_request" => {
            let url = args["url"].as_str().unwrap_or("URL");
            if let Some(path) = args["temp_path"].as_str() {
                format!("Fetching {} → .lucidos/tmp/{}...", url, path)
            } else if let Some(path) = args["output_path"].as_str() {
                format!("Fetching {} → artifacts/{}...", url, path)
            } else {
                format!("Fetching {}...", url)
            }
        }
        "proxy_request" => {
            let name = args["name"].as_str().unwrap_or("proxy");
            let method = args["method"].as_str().unwrap_or("GET");
            let path = args["path"].as_str().unwrap_or("");
            format!("{} via {} proxy: {}...", method, name, path)
        }
        "reload_proxy_modules" => "Reloading WASM auth modules...".to_string(),
        "import_file" => format!(
            "Importing {}...",
            args["source_path"].as_str().unwrap_or("file")
        ),
        "create_trigger" => format!(
            "Creating trigger '{}'...",
            args["name"].as_str().unwrap_or("trigger")
        ),
        "list_triggers" => "Listing triggers...".to_string(),
        "delete_trigger" => format!(
            "Deleting trigger {}...",
            args["trigger_id"].as_str().unwrap_or("trigger")
        ),
        "pause_trigger" => "Pausing trigger...".to_string(),
        "resume_trigger" => "Resuming trigger...".to_string(),
        "run_trigger" => "Running trigger now...".to_string(),
        "list_trigger_groups" => "Listing trigger groups...".to_string(),
        "create_trigger_group" => format!(
            "Creating trigger group '{}'...",
            args["name"].as_str().unwrap_or("group")
        ),
        "rename_trigger_group" => format!(
            "Renaming trigger group to '{}'...",
            args["name"].as_str().unwrap_or("group")
        ),
        "reorder_trigger_groups" => "Reordering trigger groups...".to_string(),
        "delete_trigger_group" => "Deleting trigger group...".to_string(),
        "set_language" => format!(
            "Setting language to {}...",
            args["language"].as_str().unwrap_or("language")
        ),
        "set_timezone" => format!(
            "Setting timezone to {}...",
            args["timezone"].as_str().unwrap_or("timezone")
        ),
        "set_environment_variable" => format!(
            "Setting environment variable {}...",
            args["name"].as_str().unwrap_or("variable")
        ),
        // INVARIANT: The flat set_language / set_timezone / enable_push_notifications arms
        // are kept for replaying historical events; new writes go through
        // set_preference.
        "set_preference" => format!(
            "Updating {} setting...",
            args["key"].as_str().unwrap_or("preference")
        ),
        "get_preferences" => "Reading preferences...".to_string(),
        "get_backup_status" => "Checking backup status...".to_string(),
        "fetch_news" => format!(
            "Fetching news about '{}'...",
            args["topic"].as_str().unwrap_or("topic")
        ),
        "browser_open" => format!("Opening {}...", args["url"].as_str().unwrap_or("URL")),
        "browser_extract" => format!(
            "Extracting {} from {}...",
            args["format"].as_str().unwrap_or("content"),
            args["selector"].as_str().unwrap_or("elements")
        ),
        "browser_click" => format!(
            "Clicking {}...",
            args["selector"].as_str().unwrap_or("element")
        ),
        "browser_type" => format!(
            "Typing into {}...",
            args["selector"].as_str().unwrap_or("input")
        ),
        "browser_eval" => "Executing JavaScript...".to_string(),
        "browser_screenshot" => {
            let path = args["path"].as_str().unwrap_or("screenshot.png");
            if let Some(url) = args.get("url").and_then(|v| v.as_str()) {
                format!("Taking screenshot of {}...", url)
            } else {
                format!("Taking screenshot {}...", path)
            }
        }
        "browser_close" => "Closing browser...".to_string(),
        "web_search" => format!(
            "Searching for {}...",
            args["query"].as_str().unwrap_or("web")
        ),
        "request_credential" => format!(
            "Requesting {} credentials...",
            args["service_name"].as_str().unwrap_or("API")
        ),
        "connect_oauth_account" => format!(
            "Connecting {} account...",
            args["provider"].as_str().unwrap_or("OAuth")
        ),
        "create_app" => format!(
            "Creating {} '{}'...",
            if args["kind"] == "widget" {
                "widget"
            } else {
                "app"
            },
            args["name"].as_str().unwrap_or("app")
        ),
        "list_apps" => "Listing apps...".to_string(),
        "list_intents" => "Listing intents...".to_string(),
        "list_knowhow" => "Listing know-how...".to_string(),
        "load_knowhow" => match args["id"].as_str() {
            Some(id) => format!("Loading know-how '{id}'..."),
            None => "Loading know-how...".to_string(),
        },
        "unload_knowhow" => match args["id"].as_str() {
            Some(id) => format!("Unloading know-how '{id}'..."),
            None => "Unloading know-how...".to_string(),
        },
        "execute_intent" => "Refusing the retired intent tool...".to_string(),
        "refresh_app" => format!(
            "Refreshing {}...",
            args.get("app_name")
                .or(args.get("app_id"))
                .and_then(|v| v.as_str())
                .unwrap_or("app")
        ),
        "capture_app" => format!(
            "Capturing {}...",
            args.get("app_name")
                .or(args.get("app_id"))
                .and_then(|v| v.as_str())
                .unwrap_or("app")
        ),
        "run_coding_agent" | "run_claude" => {
            if let Some(label) = args
                .get("coding_agent_name")
                .and_then(|v| v.as_str())
                .filter(|v| !v.trim().is_empty())
            {
                format!("Executing {label}...")
            } else {
                match args.get("coding_agent").and_then(|v| v.as_str()) {
                    Some(agent) if !agent.trim().is_empty() => {
                        let normalized = agent.replace('_', "-");
                        let label = normalized
                            .parse::<crate::core::coding_agent::CodingAgent>()
                            .map(|a| a.display_name())
                            .unwrap_or(agent);
                        format!("Executing {label}...")
                    }
                    _ => "Executing coding agent...".to_string(),
                }
            }
        }
        "configure_email" => format!(
            "Configuring email account '{}'...",
            args["name"].as_str().unwrap_or("email")
        ),
        "send_email" => format!(
            "Sending email to {}...",
            args["to"]
                .as_array()
                .map(|a| a
                    .iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(", "))
                .unwrap_or_default()
        ),
        "read_emails" => format!(
            "Reading emails from {}...",
            args.get("folder")
                .and_then(|v| v.as_str())
                .unwrap_or("INBOX")
        ),
        "read_email" => format!("Reading email #{}...", args["uid"].as_u64().unwrap_or(0)),
        "emit_event" => format!(
            "Emitting {} event...",
            args["event_type"].as_str().unwrap_or("event")
        ),
        "setup_mcp_server" => format!(
            "Setting up MCP server '{}'...",
            args["name"].as_str().unwrap_or("server")
        ),
        "list_mcp_servers" => "Listing MCP servers...".to_string(),
        "start_mcp_server" => format!(
            "Starting MCP server '{}'...",
            args["id"].as_str().unwrap_or("server")
        ),
        "stop_mcp_server" => format!(
            "Stopping MCP server '{}'...",
            args["id"].as_str().unwrap_or("server")
        ),
        "enable_mcp_server" => format!(
            "Enabling MCP server '{}' in this thread...",
            args["id"].as_str().unwrap_or("server")
        ),
        "disable_mcp_server" => format!(
            "Disabling MCP server '{}' in this thread...",
            args["id"].as_str().unwrap_or("server")
        ),
        "remove_mcp_server" => format!(
            "Removing MCP server '{}'...",
            args["id"].as_str().unwrap_or("server")
        ),
        "navigate_ui" => {
            let target = args["target"].as_str().unwrap_or("panel");
            match target {
                "app" | "app-ui" => format!(
                    "Opening {}...",
                    args.get("app_name")
                        .or(args.get("app_id"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("app")
                ),
                // INVARIANT: `file_path`, not `path`: that is what `get_navigate_ui_tool`
                // declares (`llm/tools/misc.rs`) and what the frontend reads off
                // the `NavigationRequested` payload. Reading `path` matched no
                // key, so every file navigation rendered the bare "Opening
                // file..." instead of naming the file.
                "file" => format!(
                    "Opening {}...",
                    args["file_path"].as_str().unwrap_or("file")
                ),
                "url" => format!("Opening {}...", args["url"].as_str().unwrap_or("URL")),
                _ => format!("Opening {}...", target),
            }
        }
        "update_trigger" => format!(
            "Updating trigger {}...",
            args["name"]
                .as_str()
                .or(args["trigger_id"].as_str())
                .unwrap_or("trigger")
        ),
        "send_notification" => format!(
            "Sending notification '{}'...",
            args["title"].as_str().unwrap_or("notification")
        ),
        "ask_user_question" => match args["questions"].as_array() {
            Some(questions) if questions.len() > 1 => {
                format!("Asking {} questions...", questions.len())
            }
            Some(questions) if questions.len() == 1 => {
                let q = &questions[0];
                let text = q
                    .get("question")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .or_else(|| q.get("header").and_then(|v| v.as_str()))
                    .unwrap_or("a question");
                format!("Asking: {}", truncate(&plain_text_line(text), 60))
            }
            _ => "Asking a question...".to_string(),
        },
        "await_event" => {
            let reason = args
                .get("reason")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match reason {
                Some(reason) => format!(
                    "Waiting: {}",
                    truncate(awaited_subject(&plain_text_line(reason)), 60)
                ),
                None => "Waiting for an event...".to_string(),
            }
        }
        "list_event_waits" => "Checking what this thread is waiting for...".to_string(),
        "cancel_event_wait" => match args.get("all").and_then(|v| v.as_bool()) {
            Some(true) => "Stopping every subscription on this thread...".to_string(),
            _ => "Stopping a subscription...".to_string(),
        },
        "todo_write" if args["action"] == "read" => "Reading todo list...".to_string(),
        "todo_write" => match args["todos"].as_array() {
            Some(todos) if todos.is_empty() => "Clearing todo list...".to_string(),
            _ => "Updating todo list...".to_string(),
        },
        "judge" => match args["questions"].as_object().map(|q| q.len()) {
            Some(1) => "Judging 1 question...".to_string(),
            Some(n) => format!("Judging {} questions...", n),
            None => "Judging...".to_string(),
        },
        "save_thread_image" => format!(
            "Saving image to {}...",
            args["path"].as_str().unwrap_or("artifacts")
        ),
        "view_image" => format!("Viewing {}...", args["image"].as_str().unwrap_or("image")),
        "generate_image" => format!(
            "Generating image: {}...",
            middle_truncate(
                &plain_text_line(args["prompt"].as_str().unwrap_or("image")),
                50
            )
        ),
        "git_clone" => format!(
            "Cloning {}...",
            args["url"].as_str().unwrap_or("repository")
        ),
        "save_email_attachment" => format!(
            "Saving email attachment #{}...",
            args["attachment_index"].as_u64().unwrap_or(0)
        ),
        "run_thread" => format!(
            "Running thread: {}...",
            middle_truncate(
                &plain_text_line(args["prompt"].as_str().unwrap_or("task")),
                50
            )
        ),
        "follow_up_child_thread" => match args["message"].as_str() {
            Some(message) => format!(
                "Following up with child thread: {}...",
                middle_truncate(&plain_text_line(message), 50)
            ),
            None => "Following up with child thread...".to_string(),
        },
        "list_threads" => "Listing threads...".to_string(),
        "count_threads" => "Counting threads...".to_string(),
        "search_threads" => search_label("Searching past conversations", args),
        "list_drafts" => drafts_label(args),
        "submit_saved_draft" => SUBMIT_DRAFT_LABEL.to_string(),
        "list_held_messages" => "Listing held messages...".to_string(),
        "detach_child_thread" => "Moving a child thread to top level...".to_string(),
        "archive_thread" => "Archiving a thread...".to_string(),
        "switch_cache_keep_alive" => keep_alive_switch_label(args),
        "set_context_ceiling" => CONTEXT_CEILING_LABEL.to_string(),
        crate::llm::tool_names::REACT => "Reacting to your message".to_string(),
        "request_read" => match args[crate::llm::tool_capabilities::READ_ARG].as_bool() {
            Some(false) => "No read needed".to_string(),
            _ => "Asking you to read this reply...".to_string(),
        },
        "expect_wake" => "Noting when this thread expects to wake".to_string(),
        "wake_parent" => match args[crate::llm::tool_capabilities::WAKE_ARG].as_bool() {
            Some(false) => "Filing the report for the parent thread".to_string(),
            _ => "Waking the parent thread...".to_string(),
        },
        "triage_threads" => "Triaging threads...".to_string(),
        "apply_thread_triage" => "Applying the approved triage...".to_string(),
        "list_changes" => "Listing changes...".to_string(),
        "apply_change" => "Applying change...".to_string(),
        "apply_when_settled" => "Arming a standing apply...".to_string(),
        "apply_as_they_settle" => "Applying, and arming the rest...".to_string(),
        "cancel_standing_apply" => "Canceling a standing apply...".to_string(),
        "set_aside_change" => "Setting a change aside...".to_string(),
        "bring_back_change" => "Bringing a change back...".to_string(),
        "correct_memory" | "correct_memory_by_id" => "Updating memory...".to_string(),
        "search_memory" => search_label("Searching memory", args),
        "memory_source" => "Tracing a memory to its conversation...".to_string(),
        "query_events" => format!(
            "Querying {} events...",
            args["event_type"].as_str().unwrap_or("all")
        ),
        "count_events" => match args["event_type"].as_str() {
            Some(event_type) => format!("Counting {} events...", event_type),
            None => "Counting events...".to_string(),
        },
        "list_event_types" => "Listing event types...".to_string(),
        "terminal_suggestions" => "Suggesting a terminal command...".to_string(),
        "notifications" | "read_notifications" => match args["action"].as_str() {
            Some("mark_read") => "Marking notification read...".to_string(),
            Some("mark_all_read") => "Marking all notifications read...".to_string(),
            _ => "Reading notifications...".to_string(),
        },
        "triggers" => match args["action"].as_str() {
            Some("create") => format!(
                "Creating trigger '{}'...",
                args["name"].as_str().unwrap_or("trigger")
            ),
            Some("update") => "Updating trigger...".to_string(),
            Some("delete") => "Deleting trigger...".to_string(),
            Some("pause") => "Pausing trigger...".to_string(),
            Some("resume") => "Resuming trigger...".to_string(),
            Some("run") => "Running trigger now...".to_string(),
            _ => "Listing triggers...".to_string(),
        },
        "trigger_groups" => match args["action"].as_str() {
            Some("create") => format!(
                "Creating trigger group '{}'...",
                args["name"].as_str().unwrap_or("group")
            ),
            Some("rename") => format!(
                "Renaming trigger group to '{}'...",
                args["name"].as_str().unwrap_or("group")
            ),
            Some("reorder") => "Reordering trigger groups...".to_string(),
            Some("delete") => "Deleting trigger group...".to_string(),
            _ => "Listing trigger groups...".to_string(),
        },
        "preferences" => match args["action"].as_str() {
            Some("set") => format!(
                "Updating {} setting...",
                args["key"].as_str().unwrap_or("preference")
            ),
            _ => "Reading preferences...".to_string(),
        },
        "env_vars" => match args["action"].as_str() {
            Some("set") => format!(
                "Setting environment variable {}...",
                args["name"].as_str().unwrap_or("variable")
            ),
            Some("delete") => format!(
                "Deleting environment variable {}...",
                args["name"].as_str().unwrap_or("variable")
            ),
            _ => "Listing environment variables...".to_string(),
        },
        "widgets" => {
            let widget = args["app_id"].as_str().unwrap_or("widget");
            match args["action"].as_str() {
                Some("size") => format!("Resizing widget '{}'...", widget),
                Some("fit") => format!("Checking that widget '{}' fits its boxes...", widget),
                Some("make_reusable") => format!("Making widget '{}' reusable...", widget),
                Some("stop_reusing") => format!("Stopping reuse of widget '{}'...", widget),
                Some("dashboard") => "Reading the dashboard...".to_string(),
                Some("add_to_dashboard") => {
                    format!("Adding widget '{}' to the dashboard...", widget)
                }
                Some("remove_from_dashboard") => {
                    format!("Removing widget '{}' from the dashboard...", widget)
                }
                Some("arrange") => "Arranging the dashboard...".to_string(),
                _ => "Listing reusable widgets...".to_string(),
            }
        }
        "manage_repositories" => match args["action"].as_str() {
            Some("add") => format!(
                "Adding repository '{}'...",
                args["name"].as_str().unwrap_or("repo")
            ),
            Some("remove") => format!(
                "Removing repository '{}'...",
                args["name"].as_str().unwrap_or("repo")
            ),
            Some("list") => "Listing repositories...".to_string(),
            _ => "Managing repositories...".to_string(),
        },
        "manage_models" => match args["action"].as_str() {
            Some("add") => format!(
                "Adding model '{}'...",
                args["id"].as_str().unwrap_or("model")
            ),
            Some("remove") => format!(
                "Removing model '{}'...",
                args["id"].as_str().unwrap_or("model")
            ),
            Some("enable") => format!(
                "Enabling model '{}'...",
                args["id"].as_str().unwrap_or("model")
            ),
            Some("disable") => format!(
                "Disabling model '{}'...",
                args["id"].as_str().unwrap_or("model")
            ),
            Some("update") => format!(
                "Updating model '{}'...",
                args["id"].as_str().unwrap_or("model")
            ),
            Some("list") => "Listing models...".to_string(),
            _ => "Managing models...".to_string(),
        },
        "events" => match args["action"].as_str() {
            Some("emit") => format!(
                "Emitting {} event...",
                args["event_type"].as_str().unwrap_or("event")
            ),
            Some("count") => match args["event_type"].as_str() {
                Some(event_type) => format!("Counting {} events...", event_type),
                None => "Counting events...".to_string(),
            },
            Some("event_types") => "Listing event types...".to_string(),
            _ => format!(
                "Querying {} events...",
                args["event_type"].as_str().unwrap_or("all")
            ),
        },
        // INVARIANT: An arm for every action that writes. The default here is the list
        // label, so an action falling through narrates a write as a read. The
        // wording matches the flat aliases above, and a test holds them equal.
        "changes" => match args["action"].as_str() {
            Some("apply") => "Applying change...".to_string(),
            Some("apply_when_settled") => "Arming a standing apply...".to_string(),
            Some("apply_as_they_settle") => "Applying, and arming the rest...".to_string(),
            Some("cancel_standing_apply") => "Canceling a standing apply...".to_string(),
            Some("set_aside") => "Setting a change aside...".to_string(),
            Some("bring_back") => "Bringing a change back...".to_string(),
            _ => "Listing changes...".to_string(),
        },
        "list_thread_queue" => "Listing Thread Queue...".to_string(),
        "update_thread_queue_policy" => "Updating Thread Queue policy...".to_string(),
        "thread_queue" => match args["action"].as_str() {
            Some("update_policy") => "Updating Thread Queue policy...".to_string(),
            Some("run_now") => "Running queued entry now...".to_string(),
            Some("drop") => "Dropping queued entry...".to_string(),
            _ => "Listing Thread Queue...".to_string(),
        },
        // INVARIANT: The GROUPED names are what the model actually emits, since the flat
        // ones are back-compat aliases that are never offered. So a grouped arm
        // ignoring `action` mislabels every action but one, and rendering a
        // read as "Updating memory..." claims a write that never happened.
        "memory" => match args["action"].as_str() {
            Some("search") => search_label("Searching memory", args),
            Some("source") => "Tracing a memory to its conversation...".to_string(),
            _ => "Updating memory...".to_string(),
        },
        "recall" => match args["action"].as_str() {
            Some("find") => recall_label("Finding", args["query"].as_str()),
            Some("search") => recall_label("Searching messages", args["text"].as_str()),
            Some("date") => "Dating a memory line...".to_string(),
            _ => "Opening a memory line...".to_string(),
        },
        "recall_zoom" => "Opening a memory line...".to_string(),
        "recall_find" => recall_label("Finding", args["query"].as_str()),
        "recall_search" => recall_label("Searching messages", args["text"].as_str()),
        "recall_date" => "Dating a memory line...".to_string(),
        "threads" => match args["action"].as_str() {
            Some("count") => "Counting threads...".to_string(),
            Some("search") => search_label("Searching past conversations", args),
            Some("drafts") => drafts_label(args),
            Some("submit_draft") => SUBMIT_DRAFT_LABEL.to_string(),
            Some("held_messages") => "Listing held messages...".to_string(),
            Some("detach_child") => "Moving a child thread to top level...".to_string(),
            Some("archive") => "Archiving a thread...".to_string(),
            Some("cache_keep_alive") => keep_alive_switch_label(args),
            Some("context_ceiling") => CONTEXT_CEILING_LABEL.to_string(),
            Some("triage") => "Triaging threads...".to_string(),
            Some("apply_triage") => "Applying the approved triage...".to_string(),
            _ => "Listing threads...".to_string(),
        },
        "mcp" => match args["action"].as_str() {
            Some("setup") => format!(
                "Setting up MCP server '{}'...",
                args["name"].as_str().unwrap_or("server")
            ),
            Some("start") => format!(
                "Starting MCP server '{}'...",
                args["id"].as_str().unwrap_or("server")
            ),
            Some("stop") => format!(
                "Stopping MCP server '{}'...",
                args["id"].as_str().unwrap_or("server")
            ),
            Some("enable") => format!(
                "Enabling MCP server '{}' in this thread...",
                args["id"].as_str().unwrap_or("server")
            ),
            Some("disable") => format!(
                "Disabling MCP server '{}' in this thread...",
                args["id"].as_str().unwrap_or("server")
            ),
            Some("remove") => format!(
                "Removing MCP server '{}'...",
                args["id"].as_str().unwrap_or("server")
            ),
            _ => "Listing MCP servers...".to_string(),
        },
        "plugins" => match args["action"].as_str() {
            Some("install") => format!(
                "Installing plugin from {}...",
                args["source"].as_str().unwrap_or("source")
            ),
            Some("register_marketplace") => format!(
                "Registering marketplace {}...",
                args["source"].as_str().unwrap_or("source")
            ),
            Some("update") => format!(
                "Updating plugin '{}'...",
                args["id"].as_str().unwrap_or("plugin")
            ),
            Some("uninstall") => format!(
                "Uninstalling plugin '{}'...",
                args["id"].as_str().unwrap_or("plugin")
            ),
            _ => "Checking plugins for updates...".to_string(),
        },
        "browser_forget_login" => format!(
            "Forgetting login for {}...",
            args["domain"].as_str().unwrap_or("site")
        ),
        "browser_clear_data" => "Clearing browser data...".to_string(),
        "install_plugin" => format!(
            "Installing plugin from {}...",
            args["source"].as_str().unwrap_or("source")
        ),
        "register_plugin_marketplace" => format!(
            "Registering marketplace {}...",
            args["source"].as_str().unwrap_or("source")
        ),
        "check_plugin_updates" => match args.get("id").and_then(|v| v.as_str()) {
            Some(id) => format!("Checking plugin '{}' for updates...", id),
            None => "Checking installed plugins for updates...".to_string(),
        },
        "update_plugin" => format!(
            "Updating plugin '{}'...",
            args["id"].as_str().unwrap_or("plugin")
        ),
        "uninstall_plugin" => format!(
            "Uninstalling plugin '{}'...",
            args["id"].as_str().unwrap_or("plugin")
        ),
        "enable_push_notifications" => "Enabling push notifications...".to_string(),
        _ if name.starts_with("mcp__") => {
            format!("MCP: {}...", mcp_tool_suffix(name).unwrap_or(name))
        }
        _ => return None,
    })
}

fn change_kind_verb(kind: Option<&serde_json::Value>) -> &'static str {
    let name = match kind {
        Some(serde_json::Value::String(s)) => s.as_str(),
        Some(v) => v.get("type").and_then(|t| t.as_str()).unwrap_or(""),
        None => "",
    };
    match name {
        "add" => "Write",
        "update" => "Edit",
        "delete" => "Delete",
        _ => "Change",
    }
}

pub fn humanize_tool_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "Run tool".to_string();
    }
    if !trimmed.contains('_') && !trimmed.contains('-') {
        return trimmed.to_string();
    }
    let words: Vec<&str> = trimmed
        .split(['_', '-'])
        .filter(|part| !part.is_empty())
        .collect();
    if words.is_empty() {
        return "Run tool".to_string();
    }
    let joined = words.join(" ");
    let mut chars = joined.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => "Run tool".to_string(),
    }
}

fn file_path_arg(args: &serde_json::Value) -> &str {
    for key in ["file_path", "path", "filePath", "target_file", "fileName"] {
        if let Some(s) = args.get(key).and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                return s;
            }
        }
    }
    ""
}

fn command_arg(args: &serde_json::Value) -> &str {
    for key in ["command", "cmd", "fullCommandText"] {
        if let Some(s) = args.get(key).and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                return s;
            }
        }
    }
    ""
}

fn strip_diff_path_prefix<'a>(candidate: &'a str, prefix: &str) -> Option<&'a str> {
    let unquoted = candidate
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(candidate);
    unquoted.strip_prefix(prefix)
}

fn patch_file_changes(args: &serde_json::Value) -> Vec<(&'static str, &str)> {
    let mut changes = Vec::new();
    let fields = ["patch", "input", "diff", "content"]
        .into_iter()
        .filter_map(|key| args.get(key).and_then(serde_json::Value::as_str));
    for body in args.as_str().into_iter().chain(fields) {
        let mut pending_old: Option<&str> = None;
        for raw_line in body.lines() {
            let line = raw_line.trim_end_matches('\r');
            if let Some(rest) = line.strip_prefix("--- ") {
                let candidate = rest.split('\t').next().unwrap_or(rest);
                pending_old = (candidate == "/dev/null"
                    || strip_diff_path_prefix(candidate, "a/").is_some())
                .then_some(candidate);
                continue;
            }
            let entry = if let Some(rest) = line.strip_prefix("+++ ") {
                let candidate = rest.split('\t').next().unwrap_or(rest);
                match pending_old.take() {
                    Some("/dev/null") => {
                        strip_diff_path_prefix(candidate, "b/").map(|path| ("Write", path))
                    }
                    Some(old) if candidate == "/dev/null" => {
                        strip_diff_path_prefix(old, "a/").map(|path| ("Delete", path))
                    }
                    _ => strip_diff_path_prefix(candidate, "b/").map(|path| ("Edit", path)),
                }
            } else {
                pending_old = None;
                if let Some(rest) = line.strip_prefix("*** Add File: ") {
                    Some(("Write", rest))
                } else if let Some(rest) = line.strip_prefix("*** Update File: ") {
                    Some(("Edit", rest))
                } else {
                    line.strip_prefix("*** Delete File: ")
                        .map(|rest| ("Delete", rest))
                }
            };
            if let Some((verb, path)) = entry {
                if !path.is_empty() && path != "/dev/null" {
                    changes.push((verb, path));
                }
            }
        }
    }
    changes
}

fn format_file_changes_label(changes: &[(&str, &str)], fallback: &str) -> String {
    if changes.is_empty() {
        return fallback.into();
    }
    let verb = if changes.windows(2).all(|w| w[0].0 == w[1].0) {
        changes[0].0
    } else {
        "Change"
    };
    if changes.len() > 1 {
        format!("{} {} files", verb, changes.len())
    } else {
        let path = changes[0].1;
        if path.is_empty() {
            format!("{} 1 file", verb)
        } else {
            let name = path.rsplit('/').next().unwrap_or(path);
            format!("{} {}", verb, name)
        }
    }
}

/// Presentable step label for a known coding-agent tool.
///
/// Returns `None` if `name` has no dedicated arm. [`describe_cc_tool`] then
/// humanizes the name so raw `snake_case` names never leak into steps.
pub fn cc_tool_label(name: &str, args: &serde_json::Value) -> Option<String> {
    if name.starts_with("mcp__") {
        return Some(format!("MCP: {}", mcp_tool_suffix(name).unwrap_or(name)));
    }
    cc_builtin_tool_label(name, args)
}

pub fn cc_builtin_tool_label(name: &str, args: &serde_json::Value) -> Option<String> {
    fn basename(p: &str) -> &str {
        p.rsplit('/').next().unwrap_or(p)
    }
    fn dir_basename(p: &str) -> &str {
        let trimmed = p.trim_end_matches('/');
        if trimmed.is_empty() {
            "/"
        } else {
            basename(trimmed)
        }
    }
    let str_arg = |key: &str| args.get(key).and_then(|v| v.as_str()).unwrap_or("");

    let label = match name {
        "Read" | "view" | "read" => {
            let p = file_path_arg(args);
            if p.is_empty() {
                "Read file".into()
            } else {
                format!("Read {}", basename(p))
            }
        }
        "Edit" | "MultiEdit" | "edit" => {
            let p = file_path_arg(args);
            if p.is_empty() {
                "Edit file".into()
            } else {
                format!("Edit {}", basename(p))
            }
        }
        "str_replace_editor" => {
            let p = file_path_arg(args);
            let verb = match str_arg("command") {
                "view" => "Read",
                "create" => "Write",
                _ => "Edit",
            };
            if p.is_empty() {
                format!("{} file", verb)
            } else {
                format!("{} {}", verb, basename(p))
            }
        }
        "Write" | "create" | "write" => {
            let p = file_path_arg(args);
            if p.is_empty() {
                "Write file".into()
            } else {
                format!("Write {}", basename(p))
            }
        }
        "apply_patch" => {
            let changes = patch_file_changes(args);
            if !changes.is_empty() {
                format_file_changes_label(&changes, "Apply file changes")
            } else {
                let p = file_path_arg(args);
                if p.is_empty() {
                    "Apply file changes".into()
                } else {
                    format!("Edit {}", basename(p))
                }
            }
        }
        "list_dir" => {
            let p = ["path", "file_path", "filePath", "dir", "directory"]
                .iter()
                .find_map(|k| {
                    args.get(*k)
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                })
                .unwrap_or("");
            if p.is_empty() {
                "List directory".into()
            } else {
                format!("List {}", dir_basename(p))
            }
        }
        "Glob" | "glob" => {
            let pat = str_arg("pattern");
            if pat.is_empty() {
                "Find files".into()
            } else {
                format!("Find {}", middle_truncate(pat, 60))
            }
        }
        "Grep" | "grep" | "rg" => {
            let pat = {
                let p = str_arg("pattern");
                if p.is_empty() {
                    str_arg("query")
                } else {
                    p
                }
            };
            if pat.is_empty() {
                "Search code".into()
            } else {
                format!("Search '{}'", middle_truncate(pat, 60))
            }
        }
        "Bash" | "bash" | "shell" | "run_shell_command" | "powershell" => {
            let cmd = command_arg(args);
            if cmd.is_empty() {
                "Run command".into()
            } else {
                format!("Run {}", middle_truncate(first_command_line(cmd), 60))
            }
        }
        "WebFetch" | "web_fetch" => {
            let url = str_arg("url");
            if url.is_empty() {
                "Fetch URL".into()
            } else {
                let origin: String = url.splitn(4, '/').take(3).collect::<Vec<_>>().join("/");
                format!("Fetch {}", origin)
            }
        }
        "WebSearch" => {
            let q = str_arg("query");
            if q.is_empty() {
                "Web search".into()
            } else {
                format!("Search '{}'", middle_truncate(q, 60))
            }
        }
        "Agent" | "task" => {
            let desc = str_arg("description");
            if desc.is_empty() {
                "Run agent".into()
            } else {
                plain_text_line(desc)
            }
        }
        "Skill" | "skill" => {
            let s = {
                let sk = str_arg("skill");
                if sk.is_empty() {
                    str_arg("name")
                } else {
                    sk
                }
            };
            if s.is_empty() {
                "Run skill".into()
            } else {
                format!("Run skill: {}", s)
            }
        }
        "NotebookEdit" => {
            let p = file_path_arg(args);
            if p.is_empty() {
                "Edit notebook".into()
            } else {
                format!("Edit {}", basename(p))
            }
        }
        // INVARIANT: Same label as `todo_list` and `update_todo` below. Plan steps
        // across backends are one thing to the user and must read alike. The frontend
        // already assumes that, rendering all of them with one marker list.
        "TodoWrite" | "todo_list" | "update_todo" => "Update plan".into(),
        "ExitPlanMode" => "Present plan for approval".into(),
        "ask_user_question" | "AskUserQuestion" | "ask_user" => {
            let direct = str_arg("question").trim();
            if !direct.is_empty() {
                format!("Ask: {}", middle_truncate(&plain_text_line(direct), 60))
            } else if let Some(questions) = args.get("questions").and_then(|v| v.as_array()) {
                if questions.len() > 1 {
                    format!("Ask {} questions", questions.len())
                } else if let Some(first) = questions.first() {
                    let q = first
                        .get("question")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            first
                                .get("header")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        });
                    match q {
                        Some(text) => {
                            format!("Ask: {}", middle_truncate(&plain_text_line(text), 60))
                        }
                        None => "Ask user".into(),
                    }
                } else {
                    "Ask user".into()
                }
            } else {
                "Ask user".into()
            }
        }
        "submit_review_verdict" => "Submit review verdict".into(),
        "report_intent" => {
            let intent = str_arg("intent").trim();
            if intent.is_empty() {
                "Report intent".into()
            } else {
                middle_truncate(&plain_text_line(intent), 60)
            }
        }
        "sql" => {
            let desc = str_arg("description").trim();
            if !desc.is_empty() {
                plain_text_line(desc)
            } else {
                let query = str_arg("query");
                let line = first_command_line(query);
                if line.is_empty() {
                    "Run SQL".into()
                } else {
                    format!("SQL: {}", middle_truncate(line, 60))
                }
            }
        }
        "command_execution" => {
            let script = shell_script_body(str_arg("command"));
            let line = first_command_line(&script);
            if line.is_empty() {
                "Run command".into()
            } else {
                format!("Run {}", middle_truncate(line, 60))
            }
        }
        "file_change" => match args.get("changes").and_then(|c| c.as_array()) {
            Some(changes) if !changes.is_empty() => {
                let parsed: Vec<(&str, &str)> = changes
                    .iter()
                    .map(|c| {
                        (
                            change_kind_verb(c.get("kind")),
                            c.get("path").and_then(|p| p.as_str()).unwrap_or(""),
                        )
                    })
                    .collect();
                format_file_changes_label(&parsed, "Apply file changes")
            }
            _ => "Apply file changes".into(),
        },
        "web_search" => {
            let q = str_arg("query");
            if q.is_empty() {
                "Web search".into()
            } else {
                format!("Search '{}'", middle_truncate(q, 60))
            }
        }
        _ => return None,
    };
    Some(label)
}

pub fn describe_cc_tool(name: &str, args: &serde_json::Value) -> String {
    cc_tool_label(name, args).unwrap_or_else(|| humanize_tool_name(name))
}
