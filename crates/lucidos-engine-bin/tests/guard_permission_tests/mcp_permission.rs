//! `lucidos_guard::engine::mcp_permission`, through its public items only.

use lucidos_guard::core::grants::GrantFile;
use lucidos_guard::engine::event_bus::EventBus;
use lucidos_guard::engine::mcp_permission::*;
use lucidos_guard::engine::permission::legacy::derive_mcp_allow_pattern;
use lucidos_guard::engine::permission::tool_grants::{self, AnsweredBy};
use lucidos_guard::engine::thread_events::AllowScope;
use lucidos_guard::engine::thread_events::EventChannel;
use lucidos_guard::ports::guard::{mcp_gate, McpGate};

fn allowed_in<'a>(grants: &'a [&'a str]) -> impl Fn(&str) -> bool + 'a {
    move |p| grants.contains(&p)
}

#[test]
fn derive_pattern_by_scope() {
    assert_eq!(
        derive_mcp_allow_pattern("slack", "channels_list", AllowScope::Narrow),
        Some("Mcp(slack:channels_list)".to_string())
    );
    assert_eq!(
        derive_mcp_allow_pattern("slack", "channels_list", AllowScope::Broad),
        Some("Mcp(slack:*)".to_string())
    );
    assert_eq!(
        derive_mcp_allow_pattern("slack", "channels_list", AllowScope::Session),
        Some("Mcp(slack:channels_list)".to_string())
    );
    assert_eq!(derive_mcp_allow_pattern("", "t", AllowScope::Narrow), None);
    assert_eq!(derive_mcp_allow_pattern("s", "", AllowScope::Narrow), None);
}

#[test]
fn broad_grant_covers_every_tool_narrow_only_the_exact() {
    assert!(mcp_is_allowed(
        "slack",
        "channels_list",
        allowed_in(&["Mcp(slack:*)"])
    ));
    assert!(mcp_is_allowed(
        "slack",
        "post_message",
        allowed_in(&["Mcp(slack:*)"])
    ));
    assert!(mcp_is_allowed(
        "slack",
        "channels_list",
        allowed_in(&["Mcp(slack:channels_list)"])
    ));
    assert!(!mcp_is_allowed(
        "slack",
        "post_message",
        allowed_in(&["Mcp(slack:channels_list)"])
    ));
    assert!(!mcp_is_allowed(
        "slack",
        "channels_list",
        allowed_in(&["Mcp(github:*)"])
    ));
    assert!(!mcp_is_allowed("", "t", allowed_in(&["Mcp(:*)"])));
}

#[test]
fn a_trigger_thread_runs_only_a_listed_or_auto_approved_server() {
    let trigger = Some(EventChannel::Trigger);
    assert_eq!(mcp_gate(false, trigger, true), McpGate::Proceed, "listed");
    assert_eq!(
        mcp_gate(true, trigger, false),
        McpGate::Proceed,
        "auto-approve"
    );
    assert_eq!(mcp_gate(false, trigger, false), McpGate::Refuse, "neither");

    assert_eq!(mcp_gate(true, None, false), McpGate::Proceed);
    assert_eq!(
        mcp_gate(true, Some(EventChannel::Chat), false),
        McpGate::Proceed
    );
    assert_eq!(mcp_gate(false, None, false), McpGate::Ask);
    assert_eq!(mcp_gate(false, None, true), McpGate::Ask);
    assert_eq!(
        mcp_gate(false, Some(EventChannel::Chat), false),
        McpGate::Ask
    );
}

#[tokio::test]
async fn a_standing_broad_grant_auto_allows_a_fresh_tool_on_that_server() {
    use lucidos_guard::test_support::{seed_coding_thread, setup_test_db, teardown_test_db};
    let (pool, db) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = seed_coding_thread(&bus, None).await;
    let pattern = derive_mcp_allow_pattern("github", "list_repos", AllowScope::Broad).unwrap();
    tool_grants::record_card_allow(
        &bus,
        GrantFile::McpTools,
        thread_id,
        "req",
        pattern,
        AllowScope::Broad,
        AnsweredBy::tap(None),
    )
    .await
    .unwrap();

    let granted = tool_grants::granted_lines(&bus, GrantFile::McpTools, None).await;
    assert!(mcp_is_allowed("github", "create_issue", |p| granted.contains(p)));
    assert!(!mcp_is_allowed("slack", "post_message", |p| granted.contains(p)));
    teardown_test_db(&db).await;
}
