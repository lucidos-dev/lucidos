use std::path::{Component, Path, PathBuf};

use serde_json::{json, Value};

pub const QUESTION_TOOL: &str = "ask_user_question";
pub const SUBMIT_REVIEW_VERDICT_TOOL: &str = "submit_review_verdict";
pub const READ_ONLY_REVIEW_ENV: &str = "LUCIDOS_PI_READ_ONLY_REVIEW";

/// INVARIANT: Every pi tool a Pi session may call. A name outside this list is refused,
/// so a tool a later pi adds stays blocked until it gets a row here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiTool {
    Bash,
    Edit,
    Write,
    Read,
    AskUserQuestion,
    SubmitReviewVerdict,
}

impl PiTool {
    pub const ALL: [PiTool; 6] = [
        PiTool::Bash,
        PiTool::Edit,
        PiTool::Write,
        PiTool::Read,
        PiTool::AskUserQuestion,
        PiTool::SubmitReviewVerdict,
    ];

    pub fn parse(pi_name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.pi_name() == pi_name)
    }

    pub fn pi_name(self) -> &'static str {
        match self {
            PiTool::Bash => "bash",
            PiTool::Edit => "edit",
            PiTool::Write => "write",
            PiTool::Read => "read",
            PiTool::AskUserQuestion => QUESTION_TOOL,
            PiTool::SubmitReviewVerdict => SUBMIT_REVIEW_VERDICT_TOOL,
        }
    }

    /// INVARIANT: The name the permission core is asked under. The core matches names by
    /// case, so pi's lower-case name would skip every guard. `bash` asks under
    /// the command name whose statically safe commands need no card.
    pub fn permission_name(self) -> &'static str {
        match self {
            PiTool::Bash => "command_execution",
            PiTool::Edit => "Edit",
            PiTool::Write => "Write",
            PiTool::Read => "Read",
            PiTool::AskUserQuestion => QUESTION_TOOL,
            PiTool::SubmitReviewVerdict => SUBMIT_REVIEW_VERDICT_TOOL,
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct PermissionAsk {
    pub tool_name: &'static str,
    pub input: Value,
    /// INVARIANT: The one path the verdict covers. The gate extension writes it back
    /// into the call, so pi opens the file the gate judged and no other.
    pub path: Option<PathBuf>,
}

const PATH_FORM_REFUSAL: &str = "Write the path as an absolute path, or relative to the working \
     folder. A path that starts with `~`, `@` or `file:`, or that holds a tab, a line break or \
     a non-ASCII space, is refused.";

/// INVARIANT: Resolves a pi path the way pi does, or refuses it. pi expands `~`, strips
/// a leading `@`, reads `file://` and rewrites some Unicode spaces. The gate
/// refuses those forms, so the path it judges is the path pi opens.
pub fn resolve_path(raw: &str, cwd: &Path) -> Result<PathBuf, String> {
    let odd_space = raw.chars().any(|c| c != ' ' && c.is_whitespace());
    let lowered = raw.to_ascii_lowercase();
    let odd_start = ["~", "@", "file:"]
        .iter()
        .any(|prefix| lowered.starts_with(prefix));
    if raw.is_empty() || odd_space || odd_start || !cwd.is_absolute() {
        return Err(PATH_FORM_REFUSAL.to_string());
    }
    let mut resolved = PathBuf::new();
    for component in cwd.join(raw).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    Ok(resolved)
}

fn text_field<'a>(input: &'a Value, key: &str, tool: PiTool) -> Result<&'a str, String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("The {} call carries no `{key}` text.", tool.pi_name()))
}

fn path_field(input: &Value, cwd: &Path, tool: PiTool) -> Result<PathBuf, String> {
    resolve_path(text_field(input, "path", tool)?, cwd)
}

fn edit_pairs(input: &Value) -> Result<Vec<Value>, String> {
    let unreadable = || "The edit call carries no readable `edits` list.".to_string();
    let edits = input
        .get("edits")
        .and_then(Value::as_array)
        .filter(|edits| !edits.is_empty())
        .ok_or_else(unreadable)?;
    edits
        .iter()
        .map(|edit| {
            let old = edit.get("oldText").and_then(Value::as_str);
            let new = edit.get("newText").and_then(Value::as_str);
            match (old, new) {
                (Some(old), Some(new)) => Ok(json!({ "old_string": old, "new_string": new })),
                _ => Err(unreadable()),
            }
        })
        .collect()
}

/// INVARIANT: What the permission core is asked for one pi tool call: the canonical
/// name and an input in that name's own shape. `None` is the question tool,
/// which asks the owner and needs no permission.
pub fn permission_ask(
    tool: PiTool,
    input: &Value,
    cwd: &Path,
) -> Result<Option<PermissionAsk>, String> {
    let tool_name = tool.permission_name();
    let with_path = |path: PathBuf, mut rest: Value| {
        rest["file_path"] = Value::from(path.to_string_lossy().into_owned());
        PermissionAsk {
            tool_name,
            input: rest,
            path: Some(path),
        }
    };
    Ok(Some(match tool {
        PiTool::AskUserQuestion => return Ok(None),
        PiTool::SubmitReviewVerdict => {
            if !input.is_object() {
                return Err("The submit_review_verdict call must carry a JSON object.".to_string());
            }
            return Ok(None);
        }
        PiTool::Bash => {
            let command = text_field(input, "command", tool)?;
            if command.trim().is_empty() {
                return Err("The bash call carries an empty command.".to_string());
            }
            PermissionAsk {
                tool_name,
                input: json!({ "command": command, "cwd": cwd.to_string_lossy() }),
                path: None,
            }
        }
        PiTool::Edit => {
            let path = path_field(input, cwd, tool)?;
            let mut pairs = edit_pairs(input)?;
            let rest = if pairs.len() == 1 {
                pairs.remove(0)
            } else {
                json!({ "edits": pairs })
            };
            with_path(path, rest)
        }
        PiTool::Write => {
            let path = path_field(input, cwd, tool)?;
            let content = text_field(input, "content", tool)?;
            with_path(path, json!({ "content": content }))
        }
        PiTool::Read => {
            let path = path_field(input, cwd, tool)?;
            let mut rest = json!({});
            for key in ["offset", "limit"] {
                if let Some(value) = input.get(key).filter(|value| !value.is_null()) {
                    rest[key] = value.clone();
                }
            }
            with_path(path, rest)
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CWD: &str = "/home/user/worktree";

    fn ask(tool: PiTool, input: Value) -> PermissionAsk {
        permission_ask(tool, &input, Path::new(CWD))
            .unwrap()
            .unwrap()
    }

    #[test]
    fn every_pi_tool_name_maps_to_its_canonical_name() {
        let table: Vec<_> = PiTool::ALL
            .into_iter()
            .map(|tool| (tool.pi_name(), tool.permission_name()))
            .collect();
        assert_eq!(
            table,
            [
                ("bash", "command_execution"),
                ("edit", "Edit"),
                ("write", "Write"),
                ("read", "Read"),
                ("ask_user_question", "ask_user_question"),
                ("submit_review_verdict", "submit_review_verdict"),
            ]
        );
        for tool in PiTool::ALL {
            assert_eq!(PiTool::parse(tool.pi_name()), Some(tool));
        }
    }

    #[test]
    fn a_name_outside_the_list_is_no_tool() {
        for name in ["Bash", "BASH", "grep", "find", "ls", "powershell", ""] {
            assert_eq!(PiTool::parse(name), None, "{name}");
        }
    }

    #[test]
    fn a_bash_call_asks_as_a_command_in_the_working_folder() {
        let asked = ask(PiTool::Bash, json!({ "command": "ls -la", "timeout": 5 }));
        assert_eq!(asked.tool_name, "command_execution");
        assert_eq!(asked.input, json!({ "command": "ls -la", "cwd": CWD }));
        assert_eq!(asked.path, None);
    }

    #[test]
    fn a_bash_call_with_no_command_is_refused() {
        for input in [
            json!({}),
            json!({ "command": "  " }),
            json!({ "command": 7 }),
        ] {
            assert!(permission_ask(PiTool::Bash, &input, Path::new(CWD)).is_err());
        }
    }

    #[test]
    fn file_tools_ask_with_an_absolute_file_path() {
        let write = ask(PiTool::Write, json!({ "path": "src/a.rs", "content": "x" }));
        assert_eq!(write.tool_name, "Write");
        assert_eq!(
            write.input,
            json!({ "file_path": "/home/user/worktree/src/a.rs", "content": "x" })
        );
        assert_eq!(
            write.path.as_deref(),
            Some(Path::new("/home/user/worktree/src/a.rs"))
        );

        let read = ask(
            PiTool::Read,
            json!({ "path": "/etc/hosts", "offset": 3, "limit": null }),
        );
        assert_eq!(read.tool_name, "Read");
        assert_eq!(
            read.input,
            json!({ "file_path": "/etc/hosts", "offset": 3 })
        );
    }

    #[test]
    fn one_edit_asks_in_the_single_edit_shape_and_several_as_a_list() {
        let one = ask(
            PiTool::Edit,
            json!({ "path": "a.rs", "edits": [{ "oldText": "a", "newText": "b" }] }),
        );
        assert_eq!(one.tool_name, "Edit");
        assert_eq!(
            one.input,
            json!({
                "file_path": "/home/user/worktree/a.rs",
                "old_string": "a",
                "new_string": "b",
            })
        );

        let two = ask(
            PiTool::Edit,
            json!({ "path": "a.rs", "edits": [
                { "oldText": "a", "newText": "b" },
                { "oldText": "c", "newText": "d" },
            ] }),
        );
        assert_eq!(
            two.input,
            json!({
                "file_path": "/home/user/worktree/a.rs",
                "edits": [
                    { "old_string": "a", "new_string": "b" },
                    { "old_string": "c", "new_string": "d" },
                ],
            })
        );
    }

    #[test]
    fn an_unreadable_file_call_is_refused() {
        let cwd = Path::new(CWD);
        for (tool, input) in [
            (PiTool::Edit, json!({ "path": "a.rs" })),
            (PiTool::Edit, json!({ "path": "a.rs", "edits": [] })),
            (
                PiTool::Edit,
                json!({ "path": "a.rs", "edits": [{ "oldText": "a" }] }),
            ),
            (
                PiTool::Edit,
                json!({ "edits": [{ "oldText": "a", "newText": "b" }] }),
            ),
            (PiTool::Write, json!({ "path": "a.rs" })),
            (PiTool::Write, json!({ "content": "x" })),
            (PiTool::Read, json!({})),
            (PiTool::Read, json!({ "path": 7 })),
        ] {
            assert!(permission_ask(tool, &input, cwd).is_err(), "{input}");
        }
    }

    #[test]
    fn the_question_tool_needs_no_permission() {
        let asked = permission_ask(PiTool::AskUserQuestion, &json!({}), Path::new(CWD));
        assert_eq!(asked, Ok(None));
    }

    #[test]
    fn the_review_verdict_tool_accepts_objects_and_refuses_non_objects() {
        let asked = permission_ask(
            PiTool::SubmitReviewVerdict,
            &json!({ "status": "reviewed", "summary": "ok", "changed_files": [], "findings": [] }),
            Path::new(CWD),
        );
        assert_eq!(asked, Ok(None));
        for bad in [json!(null), json!("reviewed"), json!([])] {
            assert!(permission_ask(PiTool::SubmitReviewVerdict, &bad, Path::new(CWD)).is_err());
        }
    }

    #[test]
    fn a_path_resolves_against_the_working_folder_without_dot_segments() {
        let cwd = Path::new(CWD);
        for (raw, resolved) in [
            ("a.rs", "/home/user/worktree/a.rs"),
            ("./src//a.rs", "/home/user/worktree/src/a.rs"),
            ("src/../a b.rs", "/home/user/worktree/a b.rs"),
            ("../other/a.rs", "/home/user/other/a.rs"),
            ("/etc/../etc/hosts", "/etc/hosts"),
            ("/../../etc/hosts", "/etc/hosts"),
        ] {
            assert_eq!(resolve_path(raw, cwd), Ok(PathBuf::from(resolved)), "{raw}");
        }
    }

    #[test]
    fn a_path_form_pi_would_rewrite_is_refused() {
        let cwd = Path::new(CWD);
        for raw in [
            "",
            "~",
            "~/.bashrc",
            "~user/x",
            "@a.rs",
            "file:///etc/hosts",
            "FILE:///etc/hosts",
            "a\u{00a0}b.rs",
            "a\u{202f}b.rs",
            "a\u{3000}b.rs",
            "a\tb.rs",
            "a\nb.rs",
        ] {
            assert!(resolve_path(raw, cwd).is_err(), "{raw:?}");
        }
        assert!(resolve_path("a.rs", Path::new("relative")).is_err());
    }
}
