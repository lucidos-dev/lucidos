use lucidos_agent_claude_code::ClaudeCodeDriver;
use lucidos_agent_codex::CodexDriver;
use lucidos_agent_copilot::CopilotDriver;
use lucidos_agent_pi::PiDriver;
use lucidos_agent_session::test_support::coding_agent_prompt_fixtures;
use lucidos_api::runtime::agent_driver::CodingAgentDriver;

// Columns match the drivers below: Claude Code, Codex, Pi, Copilot.
const PROMPT_FLAVOR_CEILINGS: &[(&str, [usize; 4])] = &[
    ("worktree", [4368, 4676, 4516, 4471]),
    ("external_repo", [3448, 3756, 3596, 3551]),
    ("recovery", [4605, 4913, 4753, 4708]),
    ("external_repo_recovery", [3685, 3993, 3833, 3788]),
    ("app_worktree", [6232, 6540, 6380, 6335]),
    ("app_worktree_recovery", [6451, 6759, 6599, 6554]),
    ("conflict_resolution", [2110, 2443, 2313, 2277]),
];

#[test]
fn every_prompt_flavor_with_real_driver_rules_stays_under_its_size_ceiling() {
    let drivers: [&dyn CodingAgentDriver; 4] = [
        &ClaudeCodeDriver::default(),
        &CodexDriver::default(),
        &PiDriver::default(),
        &CopilotDriver::default(),
    ];
    let mut over = Vec::new();
    for (i, driver) in drivers.into_iter().enumerate() {
        let label = driver.id().as_str();
        let rules = driver
            .extra_prompt_rules()
            .expect("registered prompt rules");
        let fixtures = coding_agent_prompt_fixtures(Some(rules));
        assert_eq!(fixtures.len(), PROMPT_FLAVOR_CEILINGS.len());
        for ((flavor, prompt), (expected, ceilings)) in
            fixtures.into_iter().zip(PROMPT_FLAVOR_CEILINGS)
        {
            assert_eq!(flavor, *expected);
            let size = prompt.len();
            let ceiling = ceilings[i];
            if size > ceiling {
                over.push(format!("{flavor}/{label}: {size} > {ceiling}"));
            }
            assert_eq!(prompt.contains("--allowedTools"), label == "claude-code");
            assert_eq!(prompt.contains("lucidos --help"), label == "codex");
            assert!(!prompt.contains("--wake-mode"));
        }
    }
    assert!(over.is_empty(), "{}", over.join("\n"));
}

#[test]
fn turn_markers_replace_shell_round_trips_but_not_merge_commits() {
    for (flavor, prompt) in coding_agent_prompt_fixtures(None) {
        for required in [
            "<!-- read:yes -->",
            "<!-- read:no -->",
            "NEVER POST TO THE LUCIDOS ENGINE API AS THE USER",
        ] {
            assert!(prompt.contains(required), "{flavor}: missing {required}");
        }
        for removed in [
            "lucidos request-read",
            "THREAD VERDICTS:",
            "HTML ARTIFACT TYPE SCALE:",
            "CHECKPOINT AND PAUSE:",
            "--allowedTools",
        ] {
            assert!(!prompt.contains(removed), "{flavor}: {removed}");
        }
        let merge = flavor == "conflict_resolution";
        assert_eq!(prompt.contains("<!-- commit:"), !merge, "{flavor}");
        assert_eq!(prompt.contains("git commit --no-edit"), merge, "{flavor}");
    }
}

#[test]
fn pi_assembled_prompts_distinguish_native_sub_agents_from_lucidos_threads() {
    let rules = PiDriver::default()
        .extra_prompt_rules()
        .expect("registered Pi prompt rules");
    for (flavor, prompt) in coding_agent_prompt_fixtures(Some(rules)) {
        assert!(
            prompt.contains("No native sub-agent or web search tool"),
            "{flavor}: missing native tool restriction"
        );
        assert!(
            prompt.contains("Lucidos threads and review sub-threads"),
            "{flavor}: missing Lucidos thread distinction"
        );
        assert!(
            prompt.contains("separate engine features"),
            "{flavor}: missing engine feature framing"
        );
        assert!(
            !prompt.contains("No sub-agents or web search"),
            "{flavor}: ambiguous blanket sub-agent ban still present"
        );
    }
}
