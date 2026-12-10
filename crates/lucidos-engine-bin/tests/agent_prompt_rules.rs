use lucidos_agent_claude_code::ClaudeCodeDriver;
use lucidos_agent_codex::CodexDriver;
use lucidos_agent_session::test_support::coding_agent_prompt_fixtures;
use lucidos_api::runtime::agent_driver::CodingAgentDriver;

const PROMPT_FLAVOR_CEILINGS: &[(&str, &str, usize)] = &[
    ("worktree", "claude-code", 26506),
    ("worktree", "codex", 26928),
    ("external_repo", "claude-code", 19320),
    ("external_repo", "codex", 19742),
    ("recovery", "claude-code", 25223),
    ("recovery", "codex", 25645),
    ("external_repo_recovery", "claude-code", 19222),
    ("external_repo_recovery", "codex", 19644),
    ("app_worktree", "claude-code", 21927),
    ("app_worktree", "codex", 22349),
    ("app_worktree_recovery", "claude-code", 20487),
    ("app_worktree_recovery", "codex", 20909),
    ("conflict_resolution", "claude-code", 8107),
    ("conflict_resolution", "codex", 10490),
];

#[test]
fn every_prompt_flavor_with_real_driver_rules_stays_under_its_size_ceiling() {
    let drivers: [&dyn CodingAgentDriver; 2] =
        [&ClaudeCodeDriver::default(), &CodexDriver::default()];
    let mut seen = 0;
    for driver in drivers {
        let label = driver.id().as_str();
        let rules = driver
            .extra_prompt_rules()
            .expect("registered prompt rules");
        for (flavor, prompt) in coding_agent_prompt_fixtures(Some(rules)) {
            let ceiling = PROMPT_FLAVOR_CEILINGS
                .iter()
                .find(|&&(f, b, _)| f == flavor && b == label)
                .unwrap_or_else(|| panic!("no prompt ceiling for {flavor}/{label}"))
                .2;
            assert!(
                prompt.len() <= ceiling,
                "{flavor}/{label} is {} bytes, above the {ceiling}-byte ceiling",
                prompt.len()
            );
            seen += 1;
        }
    }
    assert_eq!(seen, PROMPT_FLAVOR_CEILINGS.len());
}

#[test]
fn driver_instructions_preserve_permissions_and_wake_modes() {
    for (_, prompt) in coding_agent_prompt_fixtures(None) {
        for needle in ["PERMISSION CONFIG:", "--allowedTools", "cc-allowed-tools"] {
            assert!(!prompt.contains(needle), "shared prompt contains {needle}");
        }
    }
    let driver = CodexDriver::default();
    for (_, prompt) in coding_agent_prompt_fixtures(driver.extra_prompt_rules()) {
        for needle in [
            "`no-wake` files every report",
            "`--wake-mode wake`, the default",
            "Add `--relation child` only to act on its result",
        ] {
            assert!(
                prompt.contains(needle),
                "missing wake instruction: {needle}"
            );
        }
        assert!(!prompt.contains("PERMISSION CONFIG:"));
    }
}
