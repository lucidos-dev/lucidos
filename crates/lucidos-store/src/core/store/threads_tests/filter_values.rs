use super::*;

#[test]
fn status_filter_binds_collapse_all_three_variants_onto_one_predicate() {
    assert_eq!(StatusFilter::Any.binds(), (None, false));
    assert_eq!(
        StatusFilter::Active(true).binds(),
        (Some(vec!["running", "waiting_for_user_answer"]), false)
    );
    assert_eq!(
        StatusFilter::Active(false).binds(),
        (Some(vec!["running", "waiting_for_user_answer"]), true)
    );
    assert_eq!(
        StatusFilter::OneOf(&[ThreadStatus::Running]).binds(),
        (Some(vec!["running"]), false)
    );
}

#[test]
fn expand_source_filter_matches_both_migrated_and_legacy_coding_agent_sources() {
    let from_legacy = expand_source_filter(Some(&["claude_code".to_string()])).unwrap();
    assert!(from_legacy.contains(&"coding_agent".to_string()));
    assert!(from_legacy.contains(&"claude_code".to_string()));

    let from_canonical = expand_source_filter(Some(&["coding_agent".to_string()])).unwrap();
    assert!(from_canonical.contains(&"coding_agent".to_string()));
    assert!(from_canonical.contains(&"claude_code".to_string()));

    let chat_only = expand_source_filter(Some(&["chat".to_string()])).unwrap();
    assert_eq!(chat_only, vec!["chat".to_string()]);
    assert!(expand_source_filter(None).is_none());
}
