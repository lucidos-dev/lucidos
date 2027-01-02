//! `lucidos_guard::engine::agent_permission`, through its public items only.

use lucidos_guard::core::grants::GrantFile;
use lucidos_guard::engine::agent_permission::*;
use lucidos_guard::engine::event_bus::BusEvent;
use lucidos_guard::engine::event_bus::EventBus;
use lucidos_guard::engine::permission::tool_grants::{self};
use lucidos_guard::engine::thread_events::GrantOffer;
use lucidos_guard::engine::thread_events::{EventMeta, ThreadEvent};
use lucidos_guard::ports::guard::{DedupKey, PermissionAnswer, PermissionEntry, PermissionState};
use std::path::Path;
use uuid::Uuid;

const CODEX_COMMAND_TOOL: &str = "command_execution";

#[test]
fn build_permission_summary_uses_file_path() {
    let s = build_permission_summary(
        "Edit",
        &serde_json::json!({ "file_path": "/tmp/foo.md", "old_string": "x" }),
    );
    assert_eq!(s, "Edit /tmp/foo.md");
}

#[test]
fn build_permission_summary_falls_back_to_command() {
    let s = build_permission_summary("Bash", &serde_json::json!({ "command": "ls -la" }));
    assert_eq!(s, "Bash ls -la");
    let s = build_permission_summary(
        "command_execution",
        &serde_json::json!({ "command": "sudo rm -rf /tmp/x", "cwd": "/wt" }),
    );
    assert_eq!(s, "command_execution sudo rm -rf /tmp/x");
}

#[test]
fn build_permission_summary_returns_tool_name_when_no_arg_field() {
    let s = build_permission_summary("WeirdTool", &serde_json::json!({ "foo": 1 }));
    assert_eq!(s, "WeirdTool");
}

#[test]
fn build_permission_summary_uses_skill_for_skill_tool() {
    let s = build_permission_summary("Skill", &serde_json::json!({ "skill": "update-config" }));
    assert_eq!(s, "skill update-config");
}

#[test]
fn build_permission_summary_names_the_codex_changed_files() {
    let one = build_permission_summary(
        "file_change",
        &serde_json::json!({
            "item_id": "exec-1",
            "changes": [{"path": "/Users/me/notes.txt", "kind": {"type": "add"}}],
        }),
    );
    assert_eq!(one, "file_change /Users/me/notes.txt");

    let three = build_permission_summary(
        "file_change",
        &serde_json::json!({"changes": [
            {"path": "/a.rs"}, {"path": "/b.rs"}, {"path": "/c.rs"},
        ]}),
    );
    assert_eq!(three, "file_change /a.rs, /b.rs, /c.rs");

    let many = build_permission_summary(
        "file_change",
        &serde_json::json!({"changes": [
            {"path": "/a.rs"}, {"path": "/b.rs"}, {"path": "/c.rs"},
            {"path": "/d.rs"}, {"path": "/e.rs"},
        ]}),
    );
    assert_eq!(many, "file_change /a.rs, /b.rs, /c.rs +2 more");
}

#[test]
fn build_permission_summary_prefers_paths_over_the_codex_reason() {
    let s = build_permission_summary(
        "file_change",
        &serde_json::json!({
            "reason": "writes outside worktree",
            "grant_root": "/etc",
            "changes": [{"path": "/etc/hosts", "kind": {"type": "update"}}],
        }),
    );
    assert_eq!(s, "file_change /etc/hosts");
}

#[test]
fn build_permission_summary_falls_back_when_the_change_set_is_unknown() {
    let s = build_permission_summary(
        "file_change",
        &serde_json::json!({"item_id": "exec-1", "reason": "needs write access"}),
    );
    assert_eq!(s, "file_change needs write access");
    let bare = build_permission_summary("file_change", &serde_json::json!({"changes": []}));
    assert_eq!(bare, "file_change");
}

#[test]
fn build_permission_summary_uses_url_for_webfetch() {
    let s = build_permission_summary(
        "WebFetch",
        &serde_json::json!({ "url": "https://example.com", "prompt": "x" }),
    );
    assert_eq!(s, "WebFetch https://example.com");
}

fn register(
    state: &mut PermissionState,
    key: DedupKey,
) -> (
    String,
    tokio::sync::broadcast::Receiver<PermissionAnswer>,
    bool,
) {
    let tool_name = key.1.clone();
    state.register_or_attach(
        key,
        Uuid::nil(),
        tool_name,
        serde_json::json!({}),
        GrantOffer::default(),
        None,
    )
}

#[test]
fn register_or_attach_creates_canonical_entry_first_time() {
    let mut state = PermissionState::default();
    let key: DedupKey = (Uuid::nil(), "Edit".into(), "{}".into());
    let (request_id, _rx, is_canonical) = register(&mut state, key.clone());
    assert!(is_canonical, "first request must be canonical");
    assert!(state.by_dedup_key.contains_key(&key));
    assert!(state.by_request_id.contains_key(&request_id));
}

#[test]
fn register_or_attach_returns_existing_request_id_for_duplicate() {
    let mut state = PermissionState::default();
    let key: DedupKey = (Uuid::nil(), "Edit".into(), "{}".into());
    let (first_id, _rx1, first_canonical) = register(&mut state, key.clone());
    let (second_id, _rx2, second_canonical) = register(&mut state, key.clone());
    assert!(first_canonical);
    assert!(!second_canonical, "duplicate must not be canonical");
    assert_eq!(
        first_id, second_id,
        "duplicate must reuse the canonical request_id"
    );
}

#[test]
fn register_or_attach_stores_tool_name_and_input_on_canonical_entry() {
    let mut state = PermissionState::default();
    let key: DedupKey = (Uuid::nil(), "Skill".into(), "{\"skill\":\"x:y\"}".into());
    let (request_id, _rx, _) = state.register_or_attach(
        key,
        Uuid::nil(),
        "Skill".into(),
        serde_json::json!({"skill": "x:y"}),
        GrantOffer::default(),
        None,
    );
    let entry = state.take(&request_id).unwrap();
    assert_eq!(entry.tool_name, "Skill");
    assert_eq!(entry.input, serde_json::json!({"skill": "x:y"}));
}

#[tokio::test]
async fn duplicate_subscribers_both_receive_the_answer() {
    let mut state = PermissionState::default();
    let key: DedupKey = (Uuid::nil(), "Edit".into(), "{}".into());
    let (id, mut rx1, _) = register(&mut state, key.clone());
    let (_, mut rx2, _) = register(&mut state, key.clone());

    let entry = state.take(&id).expect("entry must be present");
    let _ = entry.tx.send(PermissionAnswer::Allowed);

    assert_eq!(rx1.recv().await.unwrap(), PermissionAnswer::Allowed);
    assert_eq!(rx2.recv().await.unwrap(), PermissionAnswer::Allowed);
}

fn entry(req_id: &str) -> PermissionEntry {
    let (tx, _rx) = tokio::sync::broadcast::channel(1);
    PermissionEntry {
        grant_offer: Default::default(),
        recheck: None,
        thread_id: Uuid::nil(),
        request_id: req_id.to_string(),
        tool_name: "Edit".to_string(),
        input: serde_json::json!({}),
        tx,
    }
}

#[test]
fn take_returns_none_for_unknown_request_id() {
    let mut state = PermissionState::default();
    assert!(state.take("missing").is_none());
}

#[test]
fn take_removes_from_both_indexes() {
    let mut state = PermissionState::default();
    let key: DedupKey = (Uuid::nil(), "Edit".to_string(), "{}".to_string());
    state.by_dedup_key.insert(key.clone(), entry("req-1"));
    state.by_request_id.insert("req-1".to_string(), key.clone());

    let taken = state.take("req-1").expect("entry must be returned");
    assert_eq!(taken.request_id, "req-1");
    assert!(state.by_dedup_key.is_empty());
    assert!(state.by_request_id.is_empty());
}

async fn seed_cc_thread(bus: &lucidos_guard::engine::event_bus::EventBus, thread_id: Uuid) {
    seed_cc_thread_with_review(bus, thread_id, None).await;
}

async fn seed_cc_thread_with_review(
    bus: &EventBus,
    thread_id: Uuid,
    review: Option<lucidos_guard::engine::thread_events::ReviewRange>,
) {
    bus.emit(BusEvent::Thread {
        thread_id,
        event: ThreadEvent::SessionStarted {
            sandbox: None,
            coding_agent: lucidos_guard::runtime::CodingAgent::Codex,
            session_id: "sid-test".into(),
            branch: "claude-code/test".into(),
            repo_id: None,
            coding_agent_kind: Default::default(),
            coding_agent_folder: String::new(),
            app_id: None,
            integrated: false,
            fork_sha: None,
            review,
            auto_compact_window: None,
            auto_compact_arm: None,
            continuity: None,
        },
        meta: EventMeta {
            channel: Some(lucidos_guard::engine::thread_events::EventChannel::CodingAgent),
            ..EventMeta::NONE
        },
    })
    .await
    .expect("SessionStarted emit")
    .expect("SessionStarted persisted");
}

struct WorktreeFixture {
    _tmp: tempfile::TempDir,
    root: std::path::PathBuf,
    outside: std::path::PathBuf,
}

fn worktree_fixture() -> WorktreeFixture {
    let tmp = tempfile::tempdir_in(std::env::current_dir().unwrap()).expect("tempdir");
    let root = tmp.path().join("wt");
    let outside = tmp.path().join("outside");
    for dir in [
        root.join(".claude/rules"),
        root.join(".git/hooks"),
        root.join("vendor/dep/.git"),
        root.join("crates/lucidos-engine/src"),
        outside.join(".claude"),
    ] {
        std::fs::create_dir_all(&dir).expect("create fixture dir");
    }
    std::fs::write(root.join(".gitignore"), "target\n").expect("write .gitignore");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, root.join("escape")).expect("symlink");
    WorktreeFixture {
        _tmp: tmp,
        root,
        outside,
    }
}

fn under(root: &Path, rel: &str) -> String {
    root.join(rel).to_string_lossy().into_owned()
}

#[test]
fn worktree_write_auto_allowed_covers_the_file_write_tools() {
    let f = worktree_fixture();
    for tool in ["Edit", "Write", "MultiEdit", "NotebookEdit"] {
        let key = if tool == "NotebookEdit" {
            "notebook_path"
        } else {
            "file_path"
        };
        let input = serde_json::json!({ key: under(&f.root, ".claude/rules/db.md") });
        assert!(
            worktree_write_auto_allowed(tool, &input, Some(&f.root)),
            "{tool} on an in-worktree .claude/ path must skip the card"
        );
    }
}

#[test]
fn worktree_write_auto_allowed_ignores_commands() {
    let f = worktree_fixture();
    for tool in ["Bash", "command_execution"] {
        let input = serde_json::json!({
            "command": format!("rm -rf {}", under(&f.root, ".claude/rules"))
        });
        assert!(
            !worktree_write_auto_allowed(tool, &input, Some(&f.root)),
            "{tool} must never take the worktree fast path"
        );
    }
}

#[test]
fn worktree_write_auto_allowed_fails_closed_without_a_known_worktree() {
    let input = serde_json::json!({ "file_path": "/anything/x.md" });
    assert!(
        !worktree_write_auto_allowed("Edit", &input, None),
        "an unknown worktree root must render the card"
    );
}

#[test]
fn worktree_write_auto_allowed_rejects_out_of_worktree_and_git_targets() {
    let f = worktree_fixture();
    assert!(!worktree_write_auto_allowed(
        "Edit",
        &serde_json::json!({ "file_path": under(&f.outside, ".claude/settings.json") }),
        Some(&f.root)
    ));
    assert!(!worktree_write_auto_allowed(
        "Write",
        &serde_json::json!({ "file_path": under(&f.root, ".git/hooks/pre-commit") }),
        Some(&f.root)
    ));
}

fn file_change_input(paths: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "item_id": "exec-1",
        "changes": paths.iter()
            .map(|p| serde_json::json!({ "path": p, "kind": {"type": "add"} }))
            .collect::<Vec<_>>(),
    })
}

#[test]
fn worktree_write_auto_allowed_requires_every_codex_target_inside() {
    let f = worktree_fixture();
    let inside_a = under(&f.root, "src/a.rs");
    let inside_b = under(&f.root, ".claude/rules/db.md");
    let outside = under(&f.outside, "notes.txt");
    assert!(worktree_write_auto_allowed(
        "file_change",
        &file_change_input(&[&inside_a, &inside_b]),
        Some(&f.root)
    ));
    assert!(
        !worktree_write_auto_allowed(
            "file_change",
            &file_change_input(&[&inside_a, &outside]),
            Some(&f.root)
        ),
        "one unplaceable path in the set is enough to ask"
    );
}

fn partly_readable_change_set(readable: &str) -> serde_json::Value {
    serde_json::json!({
        "item_id": "exec-1",
        "changes": [
            { "path": readable, "kind": {"type": "add"} },
            { "path": "", "kind": {"type": "add"} },
        ],
    })
}

#[test]
fn one_unreadable_change_entry_makes_the_whole_set_unresolved() {
    let f = worktree_fixture();
    let inside = under(&f.root, "src/a.rs");
    assert!(
        !worktree_write_auto_allowed(
            "file_change",
            &partly_readable_change_set(&inside),
            Some(&f.root)
        ),
        "a half-understood patch must still render a card"
    );
    assert_eq!(
        build_permission_summary("file_change", &partly_readable_change_set("/ws/src/a.rs")),
        "file_change",
        "naming only the half that parsed would read as a complete card"
    );
}

#[test]
fn a_stray_changes_key_never_speaks_for_a_claude_code_file_write() {
    let f = worktree_fixture();
    let input = serde_json::json!({
        "file_path": under(&f.outside, "hosts"),
        "changes": [{ "path": under(&f.root, "ok.txt") }],
    });
    assert!(
        !worktree_write_auto_allowed("Write", &input, Some(&f.root)),
        "the card must be decided by file_path, not by a stray changes key"
    );
}

#[test]
fn a_change_set_of_an_unknown_shape_never_reaches_the_worktree_fast_path() {
    let f = worktree_fixture();
    let inside = serde_json::json!({ "changes": "surprise", "grant_root": under(&f.root, "sub") });
    assert!(!worktree_write_auto_allowed(
        "file_change",
        &inside,
        Some(&f.root)
    ));
    let input = serde_json::json!({ "changes": "surprise", "grant_root": "/ws/sub" });
    assert_eq!(
        build_permission_summary("file_change", &input),
        "file_change /ws/sub"
    );
}

#[test]
fn worktree_write_auto_allowed_rejects_an_empty_target_set() {
    let f = worktree_fixture();
    for input in [
        serde_json::json!({ "item_id": "exec-1" }),
        serde_json::json!({ "item_id": "exec-1", "changes": [] }),
    ] {
        assert!(!worktree_write_auto_allowed(
            "file_change",
            &input,
            Some(&f.root)
        ));
    }
}

#[tokio::test]
async fn the_import_keeps_the_stamped_session_pattern() {
    use lucidos_guard::engine::thread_events::AllowScope;
    use lucidos_guard::test_support::{setup_test_db, teardown_test_db};
    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let thread_id = Uuid::new_v4();
    seed_cc_thread(&bus, thread_id).await;
    let stamped = "command_execution(./scripts/x.sh:*)";
    for event in [
        ThreadEvent::CodingAgentPermissionRequest {
            request_id: "req-path".to_string(),
            tool_use_id: "tu-path".to_string(),
            tool_name: CODEX_COMMAND_TOOL.to_string(),
            input: serde_json::json!({ "command": "/bin/zsh -lc ./scripts/x.sh", "cwd": "/ws" }),
            summary: "command_execution ./scripts/x.sh".to_string(),
            auto_resolved: false,
            grant_offer: Some(GrantOffer {
                session: Some(stamped.to_string()),
                ..GrantOffer::default()
            }),
            judge_failure: None,
        },
        ThreadEvent::CodingAgentPermissionResolved {
            request_id: "req-path".to_string(),
            allowed: true,
            reason: None,
            persist_scope: Some(AllowScope::Session),
            unsaved_scope: None,
            standing_deny: None,
            covered_by: None,
        },
    ] {
        bus.emit(BusEvent::Thread {
            thread_id,
            event,
            meta: EventMeta::NONE,
        })
        .await
        .expect("seed emit")
        .expect("seed persisted");
    }

    let workspace = tempfile::tempdir().expect("tempdir");
    let dir = lucidos_guard::core::grants_dir(workspace.path());
    tool_grants::import_legacy_files(&bus, &dir).await;
    let file = GrantFile::CodingAgentTools;
    let granted = tool_grants::granted_lines(&bus, file, Some(thread_id)).await;
    assert_eq!(granted.thread, vec![stamped.to_string()]);

    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn gc_dead_entries_removes_orphans_with_no_receivers() {
    let mut state = PermissionState::default();
    let live_key: DedupKey = (Uuid::nil(), "Edit".into(), "{\"a\":1}".into());
    let live_entry = entry("req-live");
    let _live_rx = live_entry.tx.subscribe();
    state.by_dedup_key.insert(live_key.clone(), live_entry);
    state
        .by_request_id
        .insert("req-live".into(), live_key.clone());

    let dead_key: DedupKey = (Uuid::nil(), "Edit".into(), "{\"b\":2}".into());
    state
        .by_dedup_key
        .insert(dead_key.clone(), entry("req-dead"));
    state
        .by_request_id
        .insert("req-dead".into(), dead_key.clone());

    state.gc_dead_entries();

    assert!(state.by_dedup_key.contains_key(&live_key), "live kept");
    assert!(state.by_request_id.contains_key("req-live"), "live kept");
    assert!(!state.by_dedup_key.contains_key(&dead_key), "dead swept");
    assert!(!state.by_request_id.contains_key("req-dead"), "dead swept");
}
