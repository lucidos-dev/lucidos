pub(crate) fn key(handle: &str) -> &'static str {
    let sources = [
        include_str!("../../lucidos-store/src/core/preference_catalog.rs"),
        include_str!("../../lucidos-agent-claude-code/src/prefs.rs"),
        include_str!("../../lucidos-agent-codex/src/prefs.rs"),
        include_str!("../../lucidos-agent-pi/src/prefs.rs"),
        include_str!("../../lucidos-agent-copilot/src/prefs.rs"),
    ];
    let declaration = format!("pub const {handle}: Pref<");
    let rest = sources
        .iter()
        .find_map(|catalog| catalog.split_once(&declaration).map(|(_, rest)| rest))
        .expect("catalog handle exists");
    let (_, fields) = rest.split_once("PrefSpec {").expect("handle has a spec");
    let spec = fields.split_once("});").expect("spec ends").0;
    let key = spec
        .lines()
        .map(str::trim)
        .find_map(|line| {
            line.strip_prefix("key: \"")
                .and_then(|key| key.strip_suffix("\","))
        })
        .expect("spec has a literal wire key");
    assert!(!key.is_empty());
    key
}

#[test]
fn gateway_fixture_keys_come_from_the_catalog() {
    let path = key("CODING_AGENT_CLAUDE_PATH");
    let policy = key("SNAPSHOT_RESTORE_BY_AGENTS");
    assert_ne!(path, policy);
    assert!(path.ends_with("_path"));
    assert!(policy.ends_with("_by_agents"));
}
