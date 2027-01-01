use super::*;
use lucidos_core::core::slug::slugify_kebab;
use lucidos_core::ports::git::{LegacyBranchMatcher, DEFAULT_REPO_NAME};
use lucidos_core::runtime::AgentId;
use std::collections::HashSet;
use uuid::Uuid;

fn taken(names: &[&str]) -> HashSet<String> {
    names.iter().map(|s| s.to_string()).collect()
}

fn id() -> Uuid {
    Uuid::parse_str("401a2d19-1111-2222-3333-444444444444").unwrap()
}

fn agent(id: &str) -> AgentId {
    AgentId::new(id).expect("valid agent id")
}

#[test]
fn base_carries_agent_and_scope() {
    assert_eq!(
        coding_agent_branch_base(
            &agent("stub-alpha"),
            &BranchScope::Repo("Lucidos".into()),
            "fix-auth-timeout",
            id()
        ),
        "lucidos-stub-alpha-repo-lucidos-fix-auth-timeout-401a2d19"
    );
    assert_eq!(
        coding_agent_branch_base(
            &agent("stub-alpha"),
            &BranchScope::App("habit-tracker".into()),
            "add-streaks",
            id()
        ),
        "lucidos-stub-alpha-app-habit-tracker-add-streaks-401a2d19"
    );
    assert_eq!(
        coding_agent_branch_base(
            &agent("stub-beta"),
            &BranchScope::Repo("example-repo".into()),
            "fix-auth",
            id()
        ),
        "lucidos-stub-beta-repo-example-repo-fix-auth-401a2d19"
    );
}

#[test]
fn identical_prompts_from_different_threads_derive_different_names() {
    let scope = BranchScope::Repo("lucidos".into());
    let slug = branch_slug("you are one of six parallel partitions");
    let a = coding_agent_branch_base(&agent("stub-alpha"), &scope, &slug, Uuid::new_v4());
    let b = coding_agent_branch_base(&agent("stub-alpha"), &scope, &slug, Uuid::new_v4());
    assert_ne!(a, b, "the thread id must separate two identical prompts");
}

#[test]
fn the_branch_id_matches_the_worktree_directory_id() {
    let thread_id = Uuid::new_v4();
    let workspace = std::path::Path::new("/tmp/does-not-need-to-exist");
    let branch = coding_agent_branch_base(
        &agent("stub-alpha"),
        &BranchScope::Repo("lucidos".into()),
        "fix-auth",
        thread_id,
    );
    let dir_name = format!("thread-{}", short_thread_id(thread_id));
    assert!(
        branch.ends_with(&format!("-{}", short_thread_id(thread_id))),
        "branch {branch} must end in the short thread id"
    );
    assert!(
        deterministic_worktree_path(workspace, thread_id).ends_with(&dir_name),
        "worktree dir must carry the same short id as the branch"
    );
}

#[test]
fn the_lucidos_repo_fallback_matches_the_registered_repo_name() {
    assert_eq!(
        slugify_kebab(DEFAULT_REPO_NAME),
        BranchScope::LUCIDOS_REPO,
        "an unregistered Lucidos checkout must slug to the same scope name \
         as the registered one"
    );
}

#[test]
fn base_keeps_its_shape_when_the_scope_name_slugifies_away() {
    assert_eq!(
        coding_agent_branch_base(
            &agent("stub-alpha"),
            &BranchScope::Repo("日本語".into()),
            "fix-thing",
            id()
        ),
        "lucidos-stub-alpha-repo-fix-thing-401a2d19"
    );
}

#[test]
fn a_title_that_slugifies_away_leaves_just_the_thread_id() {
    assert_eq!(branch_slug("🎉🎉🎉"), "thread");
    assert_eq!(branch_slug(""), "thread");
    assert_eq!(branch_slug("!!!"), "thread");
    assert_eq!(
        coding_agent_branch_base(
            &agent("stub-alpha"),
            &BranchScope::Repo("lucidos".into()),
            &branch_slug("🎉🎉🎉"),
            id()
        ),
        "lucidos-stub-alpha-repo-lucidos-thread-401a2d19"
    );
}

#[test]
fn first_of_a_slug_is_unnumbered_then_2_then_3() {
    let base = "lucidos-claude-code-repo-lucidos-fix-auth";
    assert_eq!(
        pick_free_branch_name(base, Some(&taken(&[])), "abc123"),
        base
    );
    assert_eq!(
        pick_free_branch_name(base, Some(&taken(&[base])), "abc123"),
        format!("{base}-2")
    );
    assert_eq!(
        pick_free_branch_name(base, Some(&taken(&[base, &format!("{base}-2")])), "abc123"),
        format!("{base}-3")
    );
}

#[test]
fn a_freed_number_is_reused() {
    let base = "lucidos-codex-repo-lucidos-fix";
    let existing = taken(&[base, &format!("{base}-3")]);
    assert_eq!(
        pick_free_branch_name(base, Some(&existing), "abc123"),
        format!("{base}-2")
    );
}

#[test]
fn an_unanswered_listing_falls_back_to_a_unique_suffix() {
    let base = "lucidos-claude-code-repo-lucidos-fix-auth";
    assert_eq!(
        pick_free_branch_name(base, None, "abc123"),
        format!("{base}-abc123")
    );
}

#[test]
fn a_taken_branch_name_is_told_apart_from_every_other_failure() {
    assert!(branch_name_is_taken(
        "Preparing worktree (new branch 'lucidos-claude-code-repo-lucidos-fix')\n\
         fatal: a branch named 'lucidos-claude-code-repo-lucidos-fix' already exists"
    ));
    assert!(branch_name_is_taken(
        "fatal: 'lucidos-codex-repo-lucidos-fix' is already used by worktree at \
         '/ws/.lucidos/worktrees/thread-401a2d19'"
    ));
    assert!(branch_name_is_taken(
        "Preparing worktree (new branch 'lucidos-claude-code-repo-lucidos-fix')\n\
         fatal: cannot lock ref 'refs/heads/lucidos-claude-code-repo-lucidos-fix': \
         reference already exists"
    ));
    assert!(branch_name_is_taken(
        "fatal: cannot lock ref 'refs/heads/lucidos-claude-code-repo-lucidos-fix': \
         Unable to create '/repo/.git/refs/heads/lucidos-claude-code-repo-lucidos-fix.lock': \
         File exists."
    ));
    assert!(!branch_name_is_taken(
        "fatal: '/ws/.lucidos/worktrees/thread-401a2d19' already exists"
    ));
    assert!(!branch_name_is_taken(
        "fatal: invalid reference: origin/main"
    ));
    assert!(!branch_name_is_taken(""));
}

struct TestLegacyMatcher(&'static [&'static str]);

impl LegacyBranchMatcher for TestLegacyMatcher {
    fn is_legacy_branch(&self, branch: &str) -> bool {
        self.0.iter().any(|p| branch.starts_with(p))
    }
}

fn test_registry() -> TestLegacyMatcher {
    TestLegacyMatcher(&["legacy-agent/"])
}

#[test]
fn recognises_both_the_current_and_legacy_prefixes() {
    let registry = test_registry();
    assert!(is_coding_agent_branch(
        "lucidos-stub-alpha-repo-lucidos-fix",
        &registry,
    ));
    assert!(is_coding_agent_branch(
        "lucidos-stub-beta-app-habit-tracker-x",
        &registry,
    ));
    assert!(is_coding_agent_branch(
        "legacy-agent/20260804-141257-e96461",
        &registry,
    ));
    assert!(is_coding_agent_branch(
        "legacy-agent/app/habit-tracker/x",
        &registry,
    ));
    assert!(!is_coding_agent_branch("main", &registry));
    assert!(!is_coding_agent_branch(
        "feature/lucidos-integration",
        &registry,
    ));
    assert!(!is_coding_agent_branch("merge-tmp/abc", &registry));
    assert!(!is_coding_agent_branch("e2e-test/abc", &registry));
}

#[test]
fn a_lane_branch_names_its_batch() {
    let registry = test_registry();
    let batch = Uuid::new_v4();
    let branch = lane_branch(batch);
    assert!(is_lane_branch(&branch));
    assert_eq!(lane_branch_batch(&branch), Some(batch));
    assert!(!is_coding_agent_branch(&branch, &registry));
    assert!(!is_lane_branch("lane/not-a-batch"));
    assert!(!is_lane_branch("main"));
}
