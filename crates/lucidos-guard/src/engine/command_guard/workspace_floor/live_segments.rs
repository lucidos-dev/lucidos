use super::arguments::View;
use super::operations::bare_head;
use crate::engine::command_guard as guard;
use crate::engine::command_guard::shell_syntax;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Input {
    Shell(String),
    Python(String),
    Uncertain(String),
    Data { body: String, written: bool },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct LiveSegment {
    pub(super) text: String,
    pub(super) piped: bool,
    pub(super) backgrounded: bool,
    pub(super) and_chained: bool,
    pub(super) or_chained: bool,
    /// True when a `;;` ends it, so a `case` takes its next pattern.
    pub(super) ends_branch: bool,
    pub(super) inputs: Vec<Input>,
    /// The arguments of the function this runs in, when the guard knows them.
    pub(super) arguments: Option<View>,
}

pub(super) fn live_segments(command: &str) -> Option<Vec<LiveSegment>> {
    live_segments_mode(command, true)
}

pub(super) fn live_segments_mode(
    command: &str,
    amp_gt_is_redirect: bool,
) -> Option<Vec<LiveSegment>> {
    let parsed = shell_syntax::parse_shell(command);
    let raw_segments = shell_syntax::extract_live_segments(&parsed, amp_gt_is_redirect)?;
    let mut first_shadow: Option<usize> = None;
    let mut segments = Vec::with_capacity(raw_segments.len());
    for (idx, raw) in raw_segments.into_iter().enumerate() {
        if first_shadow.is_none() && can_shadow_command(&raw.text) {
            first_shadow = Some(idx);
        }
        let mut seg = LiveSegment {
            text: raw.text,
            piped: raw.piped,
            backgrounded: raw.backgrounded,
            and_chained: raw.and_chained,
            or_chained: raw.or_chained,
            ends_branch: false,
            inputs: Vec::new(),
            arguments: None,
        };
        for doc in raw.heredocs {
            let mut input = heredoc_input(&seg, &raw.consumer_text, &doc.body);
            if matches!(input, Input::Data { .. })
                && first_shadow.is_some_and(|shadow| shadow < idx)
            {
                input = Input::Uncertain(doc.body.clone());
            }
            seg.inputs.push(input);
            if !doc.literal {
                seg.inputs
                    .extend(doc.sub_bodies.into_iter().map(Input::Shell));
            }
        }
        segments.push(seg);
    }
    Some(segments)
}

pub(super) fn can_shadow_command(command: &str) -> bool {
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

fn heredoc_input(consumer: &LiveSegment, consumer_text: &str, body: &str) -> Input {
    let shell = || Input::Shell(body.to_string());
    if consumer.piped {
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
        return Input::Python(body.to_string());
    }
    let sink = |head: &str, args: &[&str]| {
        bare_head(&refs, args, head)
            && (guard::DATA_SINK_HEADS.contains(&head)
                || (head == "git" && matches!(args.first(), Some(&("commit" | "tag" | "notes")))))
    };
    if !candidates.iter().all(|(head, args)| sink(head, args)) {
        return shell();
    }
    let tees_to_file = candidates
        .iter()
        .any(|(head, args)| head == "tee" && args.iter().any(|a| !a.starts_with('-')));
    let redirects_to_file = lit
        .redirects
        .iter()
        .any(|r| r.is_output && !r.is_dev_null_or_fd_dup);
    Input::Data {
        body: body.to_string(),
        written: tees_to_file || redirects_to_file,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(command: &str) -> Vec<String> {
        live_segments(command)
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
        let segments = live_segments("cat > notes.md <<'EOF'\nrm -rf ~\nEOF\nls").unwrap();
        assert_eq!(segments.len(), 2);
        assert_eq!(
            segments[0].inputs,
            [Input::Data {
                body: "rm -rf ~\n".into(),
                written: true
            }]
        );
        assert_eq!(segments[1].text, "ls");
    }

    #[test]
    fn a_body_belongs_to_the_command_that_reads_it() {
        let input = |command: &str| {
            live_segments(command)
                .unwrap()
                .into_iter()
                .flat_map(|s| s.inputs)
                .next()
                .unwrap()
        };
        let body = || "x\n".to_string();
        assert_eq!(input("sh <<'E'\nx\nE"), Input::Shell(body()));
        assert_eq!(input("cat <<'E' | sh\nx\nE"), Input::Shell(body()));
        assert_eq!(input("env ./cat <<'E'\nx\nE"), Input::Shell(body()));
        assert_eq!(input("node <<'E'\nx\nE"), Input::Shell(body()));
        assert_eq!(input("python3 - <<'E'\nx\nE"), Input::Python(body()));
        assert_eq!(
            input("git commit -F - <<'E'\nx\nE"),
            Input::Data {
                body: body(),
                written: false
            }
        );
        assert_eq!(
            input("git -c alias.x='!sh' x <<'E'\nx\nE"),
            Input::Shell(body())
        );
        assert_eq!(
            input("tee -a notes.md <<'E'\nx\nE"),
            Input::Data {
                body: body(),
                written: true
            }
        );
        assert_eq!(
            input("cat <<'E' >/dev/null\nx\nE"),
            Input::Data {
                body: body(),
                written: false
            }
        );
    }

    #[test]
    fn unplaceable_text_has_no_live_segments() {
        assert_eq!(live_segments("echo 'open"), None);
        assert_eq!(live_segments("cat <<'E'"), None);
        assert_eq!(live_segments("echo ${x\n}"), None);
    }
}
