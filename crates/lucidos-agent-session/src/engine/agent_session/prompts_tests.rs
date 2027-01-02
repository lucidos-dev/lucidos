use super::*;
use crate::engine::cache_ttl::CacheLifetime;
use crate::engine::ports::chat::WakeDuty;
use crate::engine::thread_events::WakeMode;

fn backends() -> [Option<AgentPromptRules>; 3] {
    [
        None,
        Some(AgentPromptRules {
            question_tool: None,
            extra: "\n\nDEFAULT DRIVER".into(),
            needs_slash_commands_rule: false,
        }),
        Some(AgentPromptRules {
            question_tool: Some("`ask_user_question` tool"),
            extra: "\n\nOTHER DRIVER".into(),
            needs_slash_commands_rule: true,
        }),
    ]
}

#[test]
fn shared_rules_and_driver_specific_question_contract_reach_every_flavor() {
    for rules in backends() {
        let swapped = rules.as_ref().is_some_and(|r| r.question_tool.is_some());
        for (flavor, prompt) in coding_agent_prompt_fixtures(rules.clone()) {
            for required in [
                "never see your reasoning",
                "![alt](artifacts/",
                "permission",
                "what and why",
                "lucidos terminal suggest --command",
                "lucidos successor --help",
                "rg -n",
                "100 lines",
                "NEVER POST TO THE LUCIDOS ENGINE API AS THE USER",
                "direct `/api/v1` calls",
                "NEVER GO IDLE OR OUTSOURCE EVENTS",
                "lucidos await-event",
                "never outsource work or event-watching to the user",
                "Never tell the user to reply when a Lucidos event happens",
                "<!-- read:yes -->",
                "<!-- read:no -->",
                "SUB-THREAD READ DECISION",
            ] {
                assert!(prompt.contains(required), "{flavor}: missing {required}");
            }
            assert_eq!(prompt.contains(SLASH_COMMANDS_RULE), swapped);
            if let Some(driver) = &rules {
                assert!(prompt.contains(driver.extra.as_ref()));
            }
            if flavor == "conflict_resolution" {
                assert!(prompt.contains("git commit --no-edit"));
                assert!(prompt.contains("summar"));
                assert!(!prompt.contains(COMMIT_CADENCE_RULE));
                continue;
            }
            for required in [
                COMMIT_CADENCE_RULE,
                "auto-commits",
                "<!-- commit:",
                "no sibling",
                "Other",
                "never to confirm finished work",
                "(canceled)",
                "plan approval",
                "unresolved error",
                "design, analysis, audit",
                "ready change",
                "parent",
                "lucidos data write",
                "artifacts/<date>-<slug>.md",
                "silent failure",
                "security",
                "data exposure",
                "data loss",
                "final report",
                "lucidos background-task --help",
                "240s",
                "pkill",
                "killall",
                "lucidos-engine",
                "Never run `exit`",
            ] {
                assert!(prompt.contains(required), "{flavor}: missing {required}");
            }
            assert_eq!(prompt.contains("`AskUserQuestion`"), !swapped);
            assert_eq!(prompt.contains("[quiet: <reply>]"), !swapped);
            assert_eq!(prompt.contains("`ask_user_question` tool"), swapped);
            assert!(!prompt.contains("request_user_input"));
            assert!(!prompt.contains("git status"));
            assert!(!prompt.contains("lucidos request-read"));
        }
    }
}

#[test]
fn source_and_apply_instructions_stay_on_their_own_worktrees() {
    let _: fn(&str) -> bool = crate::engine::git_ops::is_plan_file;
    for (flavor, prompt) in coding_agent_prompt_fixtures(None) {
        let source = matches!(flavor, "worktree" | "recovery");
        let app = flavor.starts_with("app_worktree");
        let external = flavor.starts_with("external_repo");
        for rule in [
            "implementation-plan",
            "planned approve",
            "planned mark --simple",
            "git_ops::is_plan_file",
            "ALREADY_HARDENED",
            "memory files",
            "./scripts/e2e.sh",
            "never comment on restart status",
            "pending Apply",
        ] {
            assert_eq!(prompt.contains(rule), source, "{flavor}: {rule}");
        }
        assert_eq!(prompt.contains("lucidos build-slot -- "), external);
        assert_eq!(prompt.contains("git branch -m <new-name>"), external);
        assert_eq!(prompt.contains("Open questions block Apply"), source || app);
        assert_eq!(prompt.contains("Never push"), source || app);
        assert_eq!(
            prompt.contains(RESTART_NOT_REJECTION_RULE),
            flavor.ends_with("recovery")
        );
        assert_eq!(
            prompt.contains(crate::engine::copyable_text::COPYABLE_TEXT),
            app
        );
        assert_eq!(
            prompt.contains(crate::engine::user_facing_links::USER_FACING_LINKS),
            app
        );
        assert_eq!(
            prompt.contains(crate::engine::copyable_text::COPYABLE_TEXT_COMPACT),
            !app
        );
        assert_eq!(
            prompt.contains(crate::engine::user_facing_links::USER_FACING_LINKS_COMPACT),
            !app
        );
        assert!(!prompt.contains("files_require_restart"));
        if source || app {
            assert!(prompt.contains("/cpa"));
        }
        if external {
            assert!(prompt.contains("Acme"));
            assert!(!prompt.contains("/harden"));
            assert!(!prompt.contains("scripts/web-dev.sh"));
        }
    }
}

#[test]
fn app_worktrees_keep_the_app_knowhow_and_manifest() {
    let fresh = app_worktree_system_prompt("dev", "habit-tracker", r#"{"name":"Habit Tracker"}"#);
    assert!(fresh.contains("Habit Tracker"));
    for prompt in [
        fresh,
        app_worktree_recovery_system_prompt("dev", "habit-tracker"),
    ] {
        for required in [
            "dev",
            "`habit-tracker`",
            "data/apps/habit-tracker/",
            "AppUiRefreshRequested",
            "lucidos knowhow list",
            "lucidos knowhow read system-knowhow/building-an-app",
            "system-knowhow/js-sdk",
            "native SDK/CSS controls as shipped",
            "check markup, styles, and rendered output",
        ] {
            assert!(prompt.contains(required), "missing {required}");
        }
    }
}

#[test]
fn a_hidden_notes_session_never_relies_on_a_summary() {
    use crate::runtime::NotesVisibility;
    for (_, prompt) in coding_agent_prompt_fixtures(None) {
        assert_eq!(
            with_notes_visibility(prompt.clone(), NotesVisibility::Shown),
            prompt
        );
        assert!(prompt.contains(NOTES_REACH_USER_SENTENCE));
        let hidden = with_notes_visibility(prompt, NotesVisibility::Hidden);
        assert!(hidden.contains(NOTES_HIDDEN_SENTENCE));
        assert!(!hidden.contains(NOTES_REACH_USER_SENTENCE));
        assert!(hidden.contains("question card"));
    }
}

#[test]
fn lane_system_prompt_keeps_the_landing_merges_and_asks_for_judgment() {
    let prompt = lane_thread_system_prompt();
    for rule in [
        "pauses the batch",
        "unreachable model",
        "question tool",
        "Never rebase",
        "/harden",
        "landing merge",
        "git merge --no-ff",
        "git commit --no-edit",
    ] {
        assert!(prompt.contains(rule));
    }
}

#[test]
fn the_integrated_section_names_the_parent_and_requires_a_checked_hand_up() {
    let rule = integrated_rule(Some("Fix the drawer"));
    for required in [
        "integrated into your parent thread \"Fix the drawer\"",
        "`/harden`",
        "harden-gates.sh integration-check --",
        "exact checked commit",
        "proposes nothing",
        "If it answers `standalone`",
        "`lucidos wake-parent yes --decision`",
    ] {
        assert!(rule.contains(required), "missing {required}");
    }
    for title in [None, Some("  ")] {
        assert!(integrated_rule(title).contains("integrated into your parent thread."));
    }
}

#[test]
fn a_sub_thread_is_told_its_read_rule_by_wake_duty() {
    for mode in [WakeMode::Wake, WakeMode::WakeWhenAllDone] {
        let section = sub_thread_rules(WakeDuty::Declared(mode));
        for needle in [
            "SUB-THREAD READ DECISION: ",
            "A routine result",
            "is a no",
            "a failure, a gap the user must know about",
            "Your parent asks the user for any approval.",
            "A turn the user opens in this thread is answered as usual.",
        ] {
            assert!(section.contains(needle), "{mode:?}: missing {needle}");
        }
        assert!(!section.contains("WAKE DECISION"));
    }
    let decide = sub_thread_rules(WakeDuty::Decide);
    assert!(decide.starts_with(WAKE_DECISION_RULE));
    assert!(decide.contains("SUB-THREAD READ DECISION, only when you wake your parent: "));
    let filed = sub_thread_rules(WakeDuty::Declared(WakeMode::NoWake));
    for needle in [
        "SUB-THREAD READ DECISION: ",
        "It wakes nobody.",
        "Your brief says who reads the result, and your parent's latest message on that wins.",
        "When the result is for your parent",
        "nothing found, nothing useful",
        "When the user waits for this answer or reads this thread, or no reader is named, decide \
         as usual.",
        "say yes for a failure, a gap the user must know about",
        "A check that could not run is a failure.",
        "A turn the user opens in this thread is answered as usual.",
    ] {
        assert!(filed.contains(needle), "no-wake: missing {needle}");
    }
    assert!(!filed.contains("WAKE DECISION"));
    assert!(!filed.contains("clears an earlier yes"));
    assert_eq!(sub_thread_rules(WakeDuty::NoParent), "");
}

#[tokio::test]
async fn the_section_follows_the_wake_mode_the_spawn_declared() {
    use crate::engine::event_bus::{BusEvent, EventBus};
    use crate::engine::thread_events::{ActorMode, EventChannel, EventMeta, ThreadEvent};
    use crate::test_support::{setup_test_db, teardown_test_db};
    use uuid::Uuid;

    let (pool, db_name) = setup_test_db().await;
    let (bus, _rx) = EventBus::new(pool.clone());
    let parent = Uuid::new_v4();
    let spawn = |thread_id: Uuid, parent: Option<Uuid>, wake_mode: Option<WakeMode>| {
        bus.emit(BusEvent::Thread {
            thread_id,
            event: ThreadEvent::MessageReceived {
                provider: None,
                reaction_event_id: None,
                voice_session_id: None,
                wake_mode,
                text: "work".into(),
                user_image_hashes: vec![],
                device_id: None,
                image_description: None,
                parent_thread_id: parent,
                spawning_event_id: None,
                mode: ActorMode::Agent,
                model: None,
                reasoning_effort: None,
                origin: None,
            },
            meta: EventMeta {
                channel: Some(EventChannel::Chat),
                ..EventMeta::NONE
            },
        })
    };
    let (woken, filed, undeclared) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    spawn(parent, None, None).await.unwrap();
    spawn(woken, Some(parent), Some(WakeMode::Wake))
        .await
        .unwrap();
    spawn(filed, Some(parent), Some(WakeMode::NoWake))
        .await
        .unwrap();
    spawn(undeclared, Some(parent), None).await.unwrap();
    assert!(sub_thread_section(&pool, woken)
        .await
        .contains("SUB-THREAD READ DECISION: "));
    assert!(sub_thread_section(&pool, filed)
        .await
        .contains("Your brief says who reads the result"));
    assert_eq!(sub_thread_section(&pool, parent).await, "");
    assert!(sub_thread_section(&pool, undeclared)
        .await
        .contains("only when you wake your parent"));
    pool.close().await;
    teardown_test_db(&db_name).await;
}

#[test]
fn two_sessions_in_one_workspace_share_only_the_appended_prompt() {
    let workspace_sections = ["\n\nLITERACY", "\n\nMEMORY", "\n\nWIDGETS"];
    for (flavor, base) in all_prompt_flavors() {
        for extra_rules in backends() {
            let session = |branch, base_ref, sub_thread_section, cache_ttl, read_only_review| {
                spawn_prompts(SpawnPromptInputs {
                    flavor: base.clone(),
                    capabilities: crate::runtime::AgentCapabilities {
                        supports_cache_keep_alive: true,
                        ..Default::default()
                    },
                    extra_rules: extra_rules.clone(),
                    workspace_sections: &workspace_sections,
                    branch,
                    base_ref,
                    repo_id: Some("3f9c1b2e"),
                    app_id: flavor
                        .starts_with("app_worktree")
                        .then_some("habit-tracker"),
                    sub_thread_section,
                    cache_ttl,
                    read_only_review,
                    reactions_enabled: false,
                })
            };
            let (one, first) = session("lucidos-one", None, "", CacheTtl::Unknown, false);
            let (two, second) = session(
                "lucidos-two",
                Some("origin/release"),
                WAKE_DECISION_RULE,
                CacheTtl::Reported(CacheLifetime::OneHour),
                false,
            );
            assert_eq!(one, two, "{flavor}");
            assert!(!one.contains("lucidos-one"));
            assert!(one.ends_with("\n\nLITERACY\n\nMEMORY\n\nWIDGETS"));
            let first = first.render().text;
            let second = second.render().text;
            assert!(first.contains("BRANCH: Your worktree is on branch `lucidos-one`."));
            assert!(!first.contains("WAKE DECISION"));
            assert!(!first.contains("PROMPT CACHE:"));
            assert!(second.contains("`lucidos-two`, based on origin/release."));
            assert!(second.contains("WAKE DECISION"));
            assert!(second.contains(CacheLifetime::OneHour.blocking_cap_words()));
            if flavor.starts_with("app_worktree") {
                assert!(first.contains("apps/habit-tracker/"));
                assert!(!first.contains("repo:"));
            } else {
                assert!(first.contains("[Path](repo:3f9c1b2e:file#lucidos-one:<path>)"));
                assert!(second.contains("[Path](repo:3f9c1b2e:file#lucidos-two:<path>)"));
            }
            let (review, context) = session(
                "review",
                None,
                "SUB-THREAD READ DECISION",
                CacheTtl::Unknown,
                true,
            );
            assert!(!review.contains("<!-- read:"));
            assert!(!review.contains("NEVER GO IDLE OR OUTSOURCE EVENTS"));
            assert!(!context.render().text.contains("SUB-THREAD READ DECISION"));
        }
    }
}

#[test]
fn only_a_known_supported_cache_adds_a_session_hint() {
    assert!(prompt_cache_section(CacheTtl::Unknown, true).is_empty());
    for lifetime in CacheLifetime::ALL {
        for ttl in [CacheTtl::Reported(lifetime), CacheTtl::Requested(lifetime)] {
            assert!(prompt_cache_section(ttl, false).is_empty());
            let hint = prompt_cache_section(ttl, true);
            assert!(hint.contains(lifetime.lifetime_words()));
            assert!(hint.contains(lifetime.blocking_cap_words()));
        }
    }
}

#[test]
fn reactions_prompt_line_is_gated_on_reactions_enabled() {
    let base = worktree_system_prompt("dev");
    let off = append_driver_prompt_rules(base.clone(), None, false, false, false);
    let on = append_driver_prompt_rules(base, None, false, false, true);
    assert!(!off.contains("lucidos react"));
    assert!(on.contains("lucidos react"));
}

#[test]
fn the_fake_claude_code_reads_the_same_session_context_markers() {
    let fake = include_str!("../../../../lucidos-app/e2e/fake-claude-code/claude.mjs");
    assert!(fake.contains(&format!("'{}'", SESSION_CONTEXT_END.replace('\n', "\\n"))));
    assert!(fake.contains(&format!("/{BRANCH_SECTION_LEAD} `")));
    let mut context = SessionContext::default();
    context.push(&branch_section("demo", None));
    context.push("  \n");
    assert_eq!(context.render().text, "SESSION CONTEXT:\n\nBRANCH: Your worktree is on branch `demo`.\n\n---\nEnd of session context.");
}
