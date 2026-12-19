use super::*;
use crate::core::changes::ChangeStatus;
use crate::runtime::AgentId;

fn cc_id() -> AgentId {
    AgentId::new("claude-code").unwrap()
}

fn pi_id() -> AgentId {
    AgentId::new("pi").unwrap()
}

fn cache_with(entries: &[(&str, &AgentId, &[&str])]) -> HashMap<String, CcCommandsInfo> {
    entries
        .iter()
        .map(|(path, agent_id, skills)| {
            (
                crate::runtime::agent_commands::commands_cache_key(path, agent_id),
                CcCommandsInfo {
                    builtin_commands: vec![],
                    skill_commands: skills.iter().map(|s| (*s).to_string()).collect(),
                },
            )
        })
        .collect()
}

#[test]
fn lookup_returns_cached_entry_for_matching_repo() {
    let cc = cc_id();
    let cache = cache_with(&[
        ("/repo/a", &cc, &["skill-a"]),
        ("/repo/b", &cc, &["skill-b"]),
    ]);
    let info = lookup_repo_commands_in_cache(&cache, "/repo/a", &cc);
    assert_eq!(info.skill_commands, vec!["skill-a".to_string()]);
}

#[test]
fn lookup_returns_empty_for_unknown_repo_never_falls_back_to_other_repos() {
    let cc = cc_id();
    let cache = cache_with(&[
        ("/repo/a", &cc, &["skill-a"]),
        ("/repo/b", &cc, &["skill-b"]),
    ]);
    let info = lookup_repo_commands_in_cache(&cache, "/repo/never-cached", &cc);
    assert!(
        info.skill_commands.is_empty(),
        "must not leak other repos' skills"
    );
    assert!(info.builtin_commands.is_empty());
}

#[test]
fn lookup_returns_empty_for_empty_cache() {
    let cc = cc_id();
    let cache: HashMap<String, CcCommandsInfo> = HashMap::new();
    let info = lookup_repo_commands_in_cache(&cache, "/any/path", &cc);
    assert!(info.skill_commands.is_empty());
    assert!(info.builtin_commands.is_empty());
}

#[test]
fn pi_init_entry_leaves_claude_code_entry_for_same_repo_intact() {
    let cc = cc_id();
    let pi = pi_id();
    let mut cache = cache_with(&[("/repo/a", &cc, &["cc-skill"])]);
    let pi_key = crate::runtime::agent_commands::commands_cache_key("/repo/a", &pi);
    cache.insert(
        pi_key,
        CcCommandsInfo {
            builtin_commands: vec!["harden".to_string()],
            skill_commands: vec!["pi-skill".to_string()],
        },
    );

    let cc_info = lookup_repo_commands_in_cache(&cache, "/repo/a", &cc);
    let pi_info = lookup_repo_commands_in_cache(&cache, "/repo/a", &pi);
    assert_eq!(cc_info.skill_commands, vec!["cc-skill".to_string()]);
    assert!(cc_info.builtin_commands.is_empty());
    assert_eq!(pi_info.builtin_commands, vec!["harden".to_string()]);
    assert_eq!(pi_info.skill_commands, vec!["pi-skill".to_string()]);
}

#[test]
fn hardening_succeeded_requires_marker_and_no_cancel() {
    assert!(hardening_succeeded(false, true));
    assert!(!hardening_succeeded(true, true));
    assert!(!hardening_succeeded(false, false));
    assert!(!hardening_succeeded(true, false));
}

#[test]
fn change_applied_concurrently_only_true_for_applied_status() {
    for status in ChangeStatus::ALL {
        assert_eq!(
            change_applied_concurrently(Some(status)),
            status == ChangeStatus::Applied,
            "{status}"
        );
    }
    assert!(!change_applied_concurrently(None));
}
