use super::operations::bare_head;
use crate::engine::command_guard as guard;
use crate::engine::command_guard::shell_syntax;

/// A script that a heredoc hands to a shell or to Python.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::engine::command_guard) enum Input {
    Shell(String),
    Python(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::engine::command_guard) struct LiveSegment {
    pub(in crate::engine::command_guard) text: String,
    pub(in crate::engine::command_guard) piped: bool,
    pub(in crate::engine::command_guard) backgrounded: bool,
    pub(in crate::engine::command_guard) chained: bool,
    pub(in crate::engine::command_guard) inputs: Vec<Input>,
}

pub(in crate::engine::command_guard) fn live_segments(
    command: &str,
    amp_gt_is_redirect: bool,
) -> Option<Vec<LiveSegment>> {
    let parsed = shell_syntax::parse_shell(command);
    let raw_segments = shell_syntax::extract_live_segments(&parsed, amp_gt_is_redirect)?;
    let mut shadowed = false;
    let mut segments = Vec::with_capacity(raw_segments.len());
    for raw in raw_segments {
        let mut inputs = Vec::new();
        for doc in raw.heredocs {
            let input = heredoc_input(raw.piped, &raw.consumer_text, &doc.body);
            inputs.extend(input.or_else(|| shadowed.then(|| Input::Shell(doc.body.clone()))));
            if !doc.literal {
                inputs.extend(doc.sub_bodies.into_iter().map(Input::Shell));
            }
        }
        shadowed |= can_shadow_command(&raw.text);
        segments.push(LiveSegment {
            text: raw.text,
            piped: raw.piped,
            backgrounded: raw.backgrounded,
            chained: raw.and_chained || raw.or_chained,
            inputs,
        });
    }
    Some(segments)
}

fn can_shadow_command(command: &str) -> bool {
    static FUNCTION: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^\s*[^\s(]+\s*\(\s*\)").unwrap());
    FUNCTION.is_match(command)
        || command.split_whitespace().next().is_some_and(|head| {
            matches!(
                head,
                "function" | "alias" | "hash" | "enable" | "source" | "."
            )
        })
}

/// `None` when the consumer only reads `body` as data.
fn heredoc_input(piped: bool, consumer_text: &str, body: &str) -> Option<Input> {
    let shell = || Some(Input::Shell(body.to_string()));
    if piped {
        return shell();
    }
    let parsed = shell_syntax::parse_shell(consumer_text);
    let lit = shell_syntax::read_literal(&parsed);
    if !lit.is_complete() || lit.commands.len() != 1 {
        return shell();
    }
    let cmd = &lit.commands[0];
    let refs: Vec<&str> = cmd.words.iter().map(|w| w.text.as_str()).collect();
    let candidates = guard::head_candidates(&refs, lit.lookup_policy());
    if candidates.is_empty()
        || candidates
            .iter()
            .any(|(head, _)| guard::GUARD_SHELLS.contains(&head.as_str()))
    {
        return shell();
    }
    if candidates
        .iter()
        .any(|(head, _)| head.starts_with("python"))
    {
        return Some(Input::Python(body.to_string()));
    }
    let sink = |head: &str, args: &[&str]| {
        bare_head(&refs, args, head)
            && (guard::DATA_SINK_HEADS.contains(&head)
                || (head == "git" && matches!(args.first(), Some(&("commit" | "tag" | "notes")))))
    };
    if !candidates.iter().all(|(head, args)| sink(head, args)) {
        return shell();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(command: &str) -> Vec<String> {
        live_segments(command, true)
            .unwrap()
            .into_iter()
            .map(|s| s.text.trim().to_string())
            .collect()
    }

    #[test]
    fn quotes_comments_and_bodies_start_no_command() {
        assert_eq!(
            texts("echo 'a; rm -rf ~' && ls"),
            ["echo 'a; rm -rf ~'", "ls"]
        );
        assert_eq!(texts("echo \"$(a; b)\" | wc"), ["echo \"$(a; b)\"", "wc"]);
        assert_eq!(texts("# a; rm -rf ~\nls 2>&1 >|out"), ["", "ls 2>&1 >|out"]);
        let segments = live_segments("cat > notes.md <<'EOF'\nrm -rf ~\nEOF\nls", true).unwrap();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].inputs, []);
        assert_eq!(segments[1].text, "ls");
    }

    #[test]
    fn a_body_belongs_to_the_command_that_reads_it() {
        let input = |command: &str| {
            live_segments(command, true)
                .unwrap()
                .into_iter()
                .flat_map(|s| s.inputs)
                .next()
        };
        let body = || "x\n".to_string();
        assert_eq!(input("sh <<'E'\nx\nE"), Some(Input::Shell(body())));
        assert_eq!(input("cat <<'E' | sh\nx\nE"), Some(Input::Shell(body())));
        assert_eq!(input("env ./cat <<'E'\nx\nE"), Some(Input::Shell(body())));
        assert_eq!(input("node <<'E'\nx\nE"), Some(Input::Shell(body())));
        assert_eq!(input("python3 - <<'E'\nx\nE"), Some(Input::Python(body())));
        assert_eq!(input("git commit -F - <<'E'\nx\nE"), None);
        assert_eq!(
            input("git -c alias.x='!sh' x <<'E'\nx\nE"),
            Some(Input::Shell(body()))
        );
        assert_eq!(input("tee -a notes.md <<'E'\nx\nE"), None);
        assert_eq!(input("cat <<'E' >/dev/null\nx\nE"), None);
    }

    #[test]
    fn unplaceable_text_has_no_live_segments() {
        assert_eq!(live_segments("echo 'open", true), None);
        assert_eq!(live_segments("cat <<'E'", true), None);
        assert_eq!(live_segments("echo ${x\n}", true), None);
    }
}
