pub fn build_merge_prompt(
    merge_target: &str,
    context: Option<&str>,
    description: Option<&str>,
    is_app: bool,
) -> String {
    let mut prompt = String::new();
    prompt.push_str("Your branch needs to be merged with main before it can be applied. ");
    if let Some(ctx) = context {
        prompt.push_str(ctx);
        prompt.push('\n');
    }
    if is_app {
        prompt.push_str(&format!(
            "\n\
            Please run the following steps:\n\n\
            1. Run `git merge {} --no-edit` to merge into your branch\n\
            2. If there are merge conflicts, resolve them (read the files, understand both sides, \
               edit to keep both working, `git add` each resolved file, then `git commit --no-edit`)\n\
            3. Do a quick bug-check pass on the merged result, and run the app's own test/lint \
               commands if it ships any\n\n\
            If any conflict is ambiguous, ask the user before proceeding.",
            merge_target,
        ));
    } else {
        prompt.push_str(&format!(
            "\n\
            Please run the following steps:\n\n\
            1. Run `git merge {} --no-edit` to merge into your branch\n\
            2. If there are merge conflicts, resolve them (read the files, understand both sides, \
               edit to keep both working, `git add` each resolved file, then `git commit --no-edit`)\n\
            3. Run `/harden` to harden the merged code (it runs the test suites the change needs)\n\
            4. Fix any failures before finishing\n\n\
            If any conflict is ambiguous, ask the user before proceeding.",
            merge_target,
        ));
    }
    if let Some(desc) = description {
        prompt.push_str(&format!("\n\nThe change being applied: {}", desc));
    }
    prompt
}

pub struct LaneMemberBrief<'a> {
    pub title: &'a str,
    pub summary: &'a str,
    pub branch: &'a str,
    pub snapshot_sha: &'a str,
    /// Why the repository's landing check failed this change's clean merge.
    pub landing_check_failure: Option<&'a str>,
}

const LANE_SUMMARY_CHARS: usize = 400;

pub fn build_lane_thread_prompt(members: &[LaneMemberBrief<'_>]) -> String {
    let mut prompt = match members.len() {
        1 => "This change would not land cleanly onto main, so it lands through a lane \
              batch. The integration branch starts at main. Merge it:\n"
            .to_string(),
        n => format!(
            "These {n} changes would not land cleanly onto main, so they land together as \
             one lane batch. The integration branch starts at main. Merge them in this order:\n"
        ),
    };
    for (i, member) in members.iter().enumerate() {
        let message = shell_single_quote(&format!("Land: {}", member.title));
        prompt.push_str(&format!(
            "\n{}. {} (branch `{}`)\n   `git merge --no-ff {} -m {}`\n",
            i + 1,
            member.title,
            member.branch,
            member.snapshot_sha,
            message
        ));
        let summary = member.summary.split("\n\n").next().unwrap_or("").trim();
        if !summary.is_empty() {
            let cut = summary.floor_char_boundary(LANE_SUMMARY_CHARS);
            prompt.push_str(&format!("   What it does: {}\n", &summary[..cut]));
        }
        if let Some(failure) = member.landing_check_failure {
            prompt.push_str(&format!(
                "   It merged cleanly, but the repository's landing check failed the merge \
                 with main. Fix what it reports inside this merge:\n{}\n",
                indent(failure)
            ));
        }
    }
    prompt.push_str(
        "\nThen:\n\
         1. Resolve each conflict inside the merge that raised it, then `git commit --no-edit`.\n\
         2. Run `/harden` once, after the last merge. It reviews your resolutions and runs \
            the suites the merged result needs.\n\
         3. Ask the user with the question tool when a resolution needs a judgment.\n\
         4. Never rebase, and never touch a source thread's worktree.\n\n\
         End your turn when everything is merged and hardened. The batch lands then.",
    );
    prompt
}

pub struct MissingMergeBrief<'a> {
    pub change_id: uuid::Uuid,
    pub title: &'a str,
    pub branch: &'a str,
    pub snapshot_sha: &'a str,
}

pub fn build_lane_missing_merges_prompt(missing: &[MissingMergeBrief<'_>]) -> String {
    let mut prompt = match missing.len() {
        1 => "Your previous turn finished, but this change still has no landing merge on the \
              integration branch:\n"
            .to_string(),
        n => format!(
            "Your previous turn finished, but these {n} changes still have no landing merge on \
             the integration branch:\n"
        ),
    };
    for (i, member) in missing.iter().enumerate() {
        let message = shell_single_quote(&format!("Land: {}", member.title));
        prompt.push_str(&format!(
            "\n{}. {} (change `{}`, branch `{}`)\n   `git merge --no-ff {} -m {}`\n",
            i + 1,
            member.title,
            member.change_id,
            member.branch,
            member.snapshot_sha,
            message
        ));
    }
    prompt.push_str(
        "\nMerge each listed snapshot with `--no-ff` so it appears as a landing merge on the \
         first-parent line, resolve any conflicts, and run `/harden` once after the last merge. \
         Never rebase, and never touch a source thread's worktree. End your turn when every \
         listed change is merged and hardened.",
    );
    prompt
}

const LANE_CATCH_UP_COMMITS: usize = 20;

pub fn build_lane_catch_up_prompt(main_sha: &str, commits: &[String]) -> String {
    let mut prompt =
        "main gained these commits while you resolved, and they conflict with the batch:\n"
            .to_string();
    for commit in commits.iter().take(LANE_CATCH_UP_COMMITS) {
        prompt.push_str(&format!("- {commit}\n"));
    }
    if commits.len() > LANE_CATCH_UP_COMMITS {
        prompt.push_str(&format!(
            "- and {} more\n",
            commits.len() - LANE_CATCH_UP_COMMITS
        ));
    }
    prompt.push_str(&format!(
        "\nMerge main with `git merge --no-ff {main_sha} -m 'Catch up with main'`, and resolve \
         the conflicts inside that merge. Run `/harden` again if your resolution changed code. \
         Then end your turn. The batch lands when it ends."
    ));
    prompt
}

fn indent(text: &str) -> String {
    text.lines()
        .map(|line| format!("      {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn shell_single_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lane_member<'a>(title: &'a str, sha: &'a str) -> LaneMemberBrief<'a> {
        LaneMemberBrief {
            title,
            summary: "Adds the thing.\n\nLonger notes nobody needs here.",
            branch: "lucidos-claude-code-repo-lucidos-x",
            snapshot_sha: sha,
            landing_check_failure: None,
        }
    }

    #[test]
    fn build_lane_missing_merges_prompt_lists_every_missing_member_and_harden() {
        let c1 = uuid::Uuid::from_u128(1);
        let c2 = uuid::Uuid::from_u128(2);
        let prompt = build_lane_missing_merges_prompt(&[
            MissingMergeBrief {
                change_id: c1,
                title: "First fix",
                branch: "lucidos-claude-code-repo-lucidos-a",
                snapshot_sha: "aaa111",
            },
            MissingMergeBrief {
                change_id: c2,
                title: "Owner's tweak",
                branch: "lucidos-claude-code-repo-lucidos-b",
                snapshot_sha: "bbb222",
            },
        ]);
        assert!(prompt.contains("these 2 changes"), "{prompt}");
        assert!(prompt.contains(&c1.to_string()), "{prompt}");
        assert!(prompt.contains(&c2.to_string()), "{prompt}");
        assert!(
            prompt.contains("git merge --no-ff aaa111 -m 'Land: First fix'"),
            "{prompt}"
        );
        assert!(
            prompt.contains(r"git merge --no-ff bbb222 -m 'Land: Owner'\''s tweak'"),
            "{prompt}"
        );
        assert!(prompt.contains("/harden"), "{prompt}");

        let single = build_lane_missing_merges_prompt(&[MissingMergeBrief {
            change_id: c1,
            title: "Only fix",
            branch: "lucidos-claude-code-repo-lucidos-a",
            snapshot_sha: "ccc333",
        }]);
        assert!(single.contains("this change"), "{single}");
        assert!(single.contains("git merge --no-ff ccc333"), "{single}");
    }

    #[test]
    fn lane_prompt_quotes_a_failed_landing_check() {
        let failed = LaneMemberBrief {
            landing_check_failure: Some("first-paint set 1950.01 kB\nover its 1950 kB budget"),
            ..lane_member("Shimmer label", "ddd444")
        };
        let prompt = build_lane_thread_prompt(&[failed, lane_member("Clean one", "eee555")]);
        assert!(
            prompt.contains("landing check failed the merge"),
            "{prompt}"
        );
        assert!(prompt.contains("      first-paint set 1950.01 kB\n      over its"));
        assert_eq!(
            prompt.matches("landing check failed").count(),
            1,
            "{prompt}"
        );
    }

    #[test]
    fn lane_prompt_merges_each_member_as_its_own_landing_merge_in_order() {
        let prompt = build_lane_thread_prompt(&[
            lane_member("First fix", "aaa111"),
            lane_member("Owner's tweak", "bbb222"),
        ]);
        let first = prompt
            .find("git merge --no-ff aaa111 -m 'Land: First fix'")
            .expect("the first member merges its snapshot");
        let second = prompt
            .find(r"git merge --no-ff bbb222 -m 'Land: Owner'\''s tweak'")
            .expect("a quote in a title stays one shell word");
        assert!(first < second, "lane order: {prompt}");
        assert!(prompt.contains("These 2 changes"));
        assert!(prompt.contains("What it does: Adds the thing."));
        assert!(!prompt.contains("Longer notes"), "only the first paragraph");
        assert_eq!(prompt.matches("/harden").count(), 1, "{prompt}");
        assert!(prompt.contains("question tool"));
        assert!(prompt.contains("Never rebase"));
        assert!(prompt.contains("never touch a source thread's worktree"));
    }

    #[test]
    fn lane_prompt_for_one_member_reads_singular() {
        let prompt = build_lane_thread_prompt(&[lane_member("Only fix", "ccc333")]);
        assert!(prompt.starts_with("This change would not land cleanly"));
        assert!(prompt.contains("git merge --no-ff ccc333 -m 'Land: Only fix'"));
    }

    #[test]
    fn lane_catch_up_prompt_names_main_and_its_new_commits() {
        let commits: Vec<String> = (0..25).map(|n| format!("c{n} Land: change {n}")).collect();
        let prompt = build_lane_catch_up_prompt("mainsha", &commits);
        assert!(prompt.contains("- c0 Land: change 0"));
        assert!(!prompt.contains("c24"), "the list is bounded");
        assert!(prompt.contains("- and 5 more"));
        assert!(prompt.contains("git merge --no-ff mainsha -m 'Catch up with main'"));
        assert!(prompt.contains("end your turn"));
    }

    #[test]
    fn merge_prompt_lucidos_source_keeps_harden_without_fixed_suites() {
        let prompt = build_merge_prompt("main", None, Some("desc"), false);
        assert!(prompt.contains("git merge main"));
        assert!(prompt.contains("/harden"));
        assert!(prompt.contains("desc"));
        assert!(
            !prompt.contains("make test"),
            "harden selects suites, the prompt must not; got: {prompt}",
        );
        assert!(
            !prompt.contains("npm test"),
            "harden selects suites, the prompt must not; got: {prompt}",
        );
    }

    #[test]
    fn merge_prompt_app_omits_harden_and_tests() {
        let prompt = build_merge_prompt("main", None, Some("desc"), true);
        assert!(
            prompt.contains("git merge main"),
            "still a real merge prompt"
        );
        assert!(
            prompt.contains("desc"),
            "still carries the change description"
        );
        assert!(
            !prompt.contains("/harden"),
            "app merge prompt must not mention /harden; got: {prompt}",
        );
        assert!(
            !prompt.contains("make test"),
            "app merge prompt must not mention make test; got: {prompt}",
        );
        assert!(
            !prompt.contains("npm test"),
            "app merge prompt must not mention npm test; got: {prompt}",
        );
    }
}
