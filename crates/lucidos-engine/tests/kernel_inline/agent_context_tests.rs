pub use super::*;

mod tests {
    use super::*;
    use crate::test_support::{setup_test_db, teardown_test_db};

    #[tokio::test]
    async fn a_device_with_no_row_is_named_by_its_short_id() {
        let (pool, db_name) = setup_test_db().await;
        let lines = build_device_lines(&pool, Some("0a1b2c3d-gone")).await;
        assert_eq!(lines, ["- id: 0a1b2c3d-gone", "- label: device-0a1b2c3d"]);
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn context_loads_registered_device_and_effective_user_preferences() {
        let (pool, db_name) = setup_test_db().await;
        crate::test_support::seed_device(
            &pool,
            "device-ios",
            Some("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) Version/18.0 Mobile/15E148 Safari/604.1"),
            Some("Ios pwa"),
        )
        .await;
        crate::test_support::seed_preference(&pool, prefs::THEME_MODE.key(), "dark")
            .await
            .unwrap();
        crate::test_support::seed_preference_for_device(
            &pool,
            prefs::THEME_MODE.key(),
            "light",
            "device-ios",
        )
        .await
        .unwrap();
        crate::test_support::seed_preference_for_device(
            &pool,
            prefs::UI_SCALE.key(),
            "125",
            "device-ios",
        )
        .await
        .unwrap();
        PreferenceStore::set_silent(
            &pool,
            prefs::BACKUP_LAST_RUN.key(),
            r#"{"status":"secret"}"#,
        )
        .await
        .unwrap();

        let device_context = build_user_device_preferences_context(&pool, Some("device-ios")).await;
        let context = device_context.render();

        assert!(context.contains("- id: device-ios"));
        assert!(context.contains("- label: Ios pwa"));
        assert!(context.contains("- theme-mode: light"));
        assert!(context.contains("- ui-scale: 125"));
        assert!(context.contains("Safari") || context.contains("iOS"));
        assert!(!context.contains(prefs::BACKUP_LAST_RUN.key()));
        assert!(!context.contains("secret"));
        assert!(
            context.contains("- Ios pwa (id device-ios): Safari/604.1 on iOS; seen just now"),
            "the known devices list names the device: {context}"
        );
        let compact = SentDeviceContexts::default()
            .block_for_format(
                Uuid::new_v4(),
                None,
                &[],
                &device_context,
                DeviceContextFormat::Compact,
            )
            .unwrap();
        assert!(
            compact.text.contains("Device: Ios pwa (iOS)"),
            "{}",
            compact.text
        );
        assert!(compact.text.contains("theme-mode=light; ui-scale=125"));
        assert!(!compact.text.contains("device-ios"));
        assert!(!compact.text.contains("secret"));

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn terminal_preference_is_present_by_default_and_changes_the_fingerprint() {
        let (pool, db_name) = setup_test_db().await;
        let before = build_user_device_preferences_context(&pool, None).await;
        let default = prefs::TERMINAL_ENABLED.resolve(None);
        assert!(before
            .render()
            .contains(&format!("- terminal_enabled: {default}")));

        crate::test_support::seed_preference(
            &pool,
            prefs::TERMINAL_ENABLED.key(),
            &(!default).to_string(),
        )
        .await
        .unwrap();
        let after = build_user_device_preferences_context(&pool, None).await;
        assert!(after
            .render()
            .contains(&format!("- terminal_enabled: {}", !default)));
        assert_ne!(before.fingerprint(), after.fingerprint());

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn context_names_the_effective_theme_with_the_device_override_winning() {
        let (pool, db_name) = setup_test_db().await;
        crate::test_support::seed_preference(&pool, prefs::THEME.key(), "minimal")
            .await
            .unwrap();
        crate::test_support::seed_preference_for_device(
            &pool,
            prefs::THEME.key(),
            "mono",
            "device-ios",
        )
        .await
        .unwrap();

        let on_device = build_user_device_preferences_context(&pool, Some("device-ios"))
            .await
            .render();
        assert!(on_device.contains("- theme: mono"), "{on_device}");
        assert!(!on_device.contains("- theme: minimal"), "{on_device}");

        let global = build_user_device_preferences_context(&pool, None)
            .await
            .render();
        assert!(global.contains("- theme: minimal"), "{global}");

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[test]
    fn the_theme_line_sits_beside_the_theme_mode_line() {
        let prefs = HashMap::from([
            (prefs::THEME_MODE.key().to_string(), "dark".to_string()),
            (prefs::THEME.key().to_string(), "nord".to_string()),
            (
                prefs::FONT_FAMILY.key().to_string(),
                prefs::THEME.key().to_string(),
            ),
        ]);
        assert_eq!(
            format_preference_lines(&prefs),
            [
                "- theme-mode: dark".to_string(),
                "- theme: nord".to_string(),
                "- font-family: theme".to_string(),
                terminal_preference_line(&prefs),
            ]
        );
    }

    #[test]
    fn the_closing_guidance_tells_apps_to_respect_the_theme() {
        let context = DeviceContext {
            preference_lines: vec!["- theme: nord".to_string()],
            ..Default::default()
        }
        .render();
        assert!(
            context
                .contains("Apps should respect the theme mode, theme, font, UI scale and motion"),
            "{context}"
        );
    }

    #[test]
    fn only_a_user_input_with_an_origin_gets_a_fresh_block() {
        use crate::engine::{AgentInputKind, AgentUserInput};
        let origin = Uuid::new_v4();
        let input = |origin_event_id, kind| AgentUserInput {
            text: "go on".into(),
            images: None,
            origin_event_id,
            kind,
            completion: None,
        };
        assert_eq!(
            input(Some(origin), AgentInputKind::User).user_origin(),
            Some(origin)
        );
        assert_eq!(
            input(None, AgentInputKind::User).user_origin(),
            None,
            "auto-harden and apply prompts have no user behind them"
        );
        assert_eq!(
            input(Some(origin), AgentInputKind::ReentryFromEngine).user_origin(),
            None,
            "a finished child thread is not a user action"
        );
    }

    #[test]
    fn a_routed_continue_renders_like_a_user_input() {
        use crate::engine::{AgentInputKind, AgentUserInput};
        let requested = Uuid::new_v4();
        let input = AgentUserInput::continuation("Continue".into(), requested);
        assert_eq!(input.kind, AgentInputKind::Continuation);
        assert_eq!(input.user_origin(), Some(requested));
        assert!(input.kind.writes_prompt_sent());
    }

    #[test]
    fn a_known_device_line_carries_id_label_details_and_freshness() {
        let laptop = SeenDevice {
            id: "laptop".into(),
            label: "My MacBook".into(),
            details: Some("Chrome/149.0.0.0 on macOS".into()),
            seen_secs_ago: 5,
            visible_now: true,
        };
        assert_eq!(
            format_known_device(&laptop),
            "- My MacBook (id laptop): Chrome/149.0.0.0 on macOS; seen just now; Lucidos visible now"
        );
        let phone = SeenDevice {
            id: "phone".into(),
            label: "device-phone".into(),
            details: None,
            seen_secs_ago: 2 * 3600 + 5,
            visible_now: false,
        };
        assert_eq!(
            format_known_device(&phone),
            "- device-phone (id phone): seen 2 h ago"
        );
    }

    #[test]
    fn ages_read_in_the_largest_whole_unit() {
        assert_eq!(format_age(59), "just now");
        assert_eq!(format_age(60), "1 min ago");
        assert_eq!(format_age(3599), "59 min ago");
        assert_eq!(format_age(86_399), "23 h ago");
        assert_eq!(format_age(86_400), "1 day ago");
        assert_eq!(format_age(3 * 86_400), "3 days ago");
    }

    #[test]
    fn the_block_names_the_last_used_device_and_lists_known_devices() {
        let context = DeviceContext {
            device_lines: vec!["- id: device-ios".to_string()],
            known_devices: vec![macbook()],
            has_device_id: true,
            ..Default::default()
        }
        .render();
        assert!(
            context.contains("Last used device (when this context was built):\n- id: device-ios"),
            "{context}"
        );
        assert!(context.contains("Known devices"), "{context}");
        assert!(context.contains("- My MacBook (id laptop)"), "{context}");
        assert!(!context.contains("request device"), "{context}");
    }

    #[test]
    fn a_turn_with_no_device_still_lists_known_devices() {
        let context = DeviceContext {
            known_devices: vec![macbook()],
            ..Default::default()
        }
        .render();
        assert!(
            context.contains("Last used device: unavailable"),
            "{context}"
        );
        assert!(context.contains("- My MacBook (id laptop)"), "{context}");
    }

    #[test]
    fn context_block_includes_device_and_effective_user_preferences() {
        let context = DeviceContext {
            device_lines: vec![
                "- id: device-ios".to_string(),
                "- label: Ios pwa".to_string(),
                "- details: Safari/604.1 on iOS".to_string(),
            ],
            preference_lines: vec![
                "- theme-mode: light".to_string(),
                "- ui-scale: 125".to_string(),
            ],
            has_device_id: true,
            ..Default::default()
        }
        .render();

        assert!(context.contains("[USER DEVICE & PREFERENCES]"));
        assert!(context.contains("- id: device-ios"));
        assert!(context.contains("- label: Ios pwa"));
        assert!(context.contains("- theme-mode: light"));
        assert!(context.contains("- ui-scale: 125"));
        assert!(context.contains("Safari"));
        assert!(context.contains("Effective preferences for this device"));
    }

    #[test]
    fn preference_lines_filter_non_allowlisted_preferences() {
        let prefs = HashMap::from([
            (prefs::THEME_MODE.key().to_string(), "light".to_string()),
            (prefs::UI_SCALE.key().to_string(), "125".to_string()),
            (prefs::LANGUAGE.key().to_string(), "".to_string()),
            (
                prefs::BACKUP_LAST_RUN.key().to_string(),
                r#"{"status":"secret"}"#.to_string(),
            ),
        ]);

        let lines = format_preference_lines(&prefs);
        let context = lines.join("\n");

        assert!(context.contains("- theme-mode: light"));
        assert!(context.contains("- ui-scale: 125"));
        assert!(!context.contains(prefs::LANGUAGE.key()));
        assert!(!context.contains(prefs::BACKUP_LAST_RUN.key()));
        assert!(!context.contains("secret"));
    }

    #[test]
    fn context_is_empty_when_no_device_or_safe_preferences_exist() {
        assert_eq!(DeviceContext::default().render(), "");
    }

    #[test]
    fn split_device_label_details_uses_first_line_as_label() {
        let (label, details) = split_device_label_details("Ios pwa\nSafari/604.1 on iOS");

        assert_eq!(label, "Ios pwa");
        assert_eq!(details.as_deref(), Some("Safari/604.1 on iOS"));
    }

    #[test]
    fn device_from_event_row_reads_injected_prompt_origin() {
        let row = EventRow::new(
            "PromptInjected",
            serde_json::json!({
                "origin": {
                    "device_id": "device-ios",
                    "label": "Ios pwa"
                }
            }),
        );

        assert_eq!(
            device_from_event_row(&row).as_deref(),
            Some("device-ios"),
            "an older row's stored name is ignored; the id is what counts"
        );
    }

    #[test]
    fn prefix_helper_adds_context_before_user_text() {
        let text = prepend_user_device_preferences_context(
            "[USER DEVICE & PREFERENCES]\n- theme-mode: light\n[END USER DEVICE & PREFERENCES]",
            "Build the app.",
        );

        assert!(text.starts_with("[USER DEVICE & PREFERENCES]"));
        assert!(text.ends_with("Build the app."));
    }

    fn macbook() -> SeenDevice {
        SeenDevice {
            id: "laptop".into(),
            label: "My MacBook".into(),
            details: Some("Chrome/149.0.0.0 on macOS".into()),
            seen_secs_ago: 5,
            visible_now: true,
        }
    }

    fn phone() -> SeenDevice {
        SeenDevice {
            id: "phone".into(),
            label: "My iPhone".into(),
            details: None,
            seen_secs_ago: 7200,
            visible_now: false,
        }
    }

    fn dark_on_laptop() -> DeviceContext {
        DeviceContext {
            device_lines: vec!["- id: laptop".into(), "- label: My MacBook".into()],
            known_devices: vec![macbook(), phone()],
            preference_lines: vec!["- theme-mode: dark".into()],
            has_device_id: true,
        }
    }

    #[test]
    fn compact_context_sends_only_two_lines_of_relevant_facts() {
        let laptop = macbook();
        let context = DeviceContext {
            device_lines: vec![
                format!("- id: {}", laptop.id),
                format!("- label: {}", laptop.label),
                format!("- details: {}", laptop.details.unwrap()),
            ],
            preference_lines: vec![
                "- timezone: Etc/UTC".into(),
                "- language: English".into(),
                "- theme-mode: dark".into(),
                "- theme: mono".into(),
                "- ui-scale: 125".into(),
                "- push_notifications: true".into(),
                "- chat_model: test-model".into(),
                "- terminal_enabled: true".into(),
            ],
            ..dark_on_laptop()
        };
        let sent = SentDeviceContexts::default();
        let thread = Uuid::new_v4();
        let compact = sent
            .block_for_format(thread, None, &[], &context, DeviceContextFormat::Compact)
            .unwrap();
        assert!(compact.text.len() <= 200, "{}", compact.text);
        assert_eq!(
            compact.text,
            "[USER DEVICE & PREFERENCES] Device: My MacBook (macOS)\n\
             Preferences: timezone=Etc/UTC; language=English; theme-mode=dark; ui-scale=125; terminal_enabled=true"
        );
        let full = sent.block_for(thread, None, &[], &context).unwrap();
        assert_eq!(full.text, context.render());
        assert!(full.text.contains("Known devices"));
        assert!(full.text.contains("- chat_model: test-model"));
    }

    #[test]
    fn compact_deduplication_ignores_hidden_changes_but_resends_visible_ones() {
        let sent = SentDeviceContexts::default();
        let thread = Uuid::new_v4();
        let compact = |context: &DeviceContext| {
            sent.block_for_format(
                thread,
                Some(FIRST),
                &[],
                context,
                DeviceContextFormat::Compact,
            )
        };
        let mut context = dark_on_laptop();
        context
            .device_lines
            .push("- details: Chrome/149 on macOS".into());
        sent.record(thread, FIRST, compact(&context).unwrap().fingerprint);

        context.device_lines[0] = "- id: new-id".into();
        context.device_lines[2] = "- details: Firefox/150 on macOS".into();
        context.known_devices.clear();
        context
            .preference_lines
            .push("- chat_model: test-model".into());
        assert!(compact(&context).is_none());
        assert!(sent.block_for(thread, Some(FIRST), &[], &context).is_some());

        for (lines, index, value) in [
            (true, 1, "- label: Other laptop"),
            (true, 2, "- details: Firefox/150 on Linux"),
            (false, 0, "- theme-mode: light"),
        ] {
            let mut changed = context.clone();
            if lines {
                changed.device_lines[index] = value.into();
            } else {
                changed.preference_lines[index] = value.into();
            }
            assert!(compact(&changed).is_some(), "{value}");
        }
    }

    #[test]
    fn compact_context_has_no_block_when_only_full_facts_are_known() {
        let context = DeviceContext {
            known_devices: vec![macbook()],
            preference_lines: vec!["- chat_model: test-model".into()],
            ..Default::default()
        };
        assert!(SentDeviceContexts::default()
            .block_for_format(
                Uuid::new_v4(),
                None,
                &[],
                &context,
                DeviceContextFormat::Compact
            )
            .is_none());
    }

    #[test]
    fn a_fingerprint_ignores_ages_visibility_and_list_order() {
        let before = dark_on_laptop();
        let mut later = dark_on_laptop();
        later.known_devices = vec![
            SeenDevice {
                seen_secs_ago: 9000,
                ..phone()
            },
            SeenDevice {
                seen_secs_ago: 3600,
                visible_now: false,
                ..macbook()
            },
        ];
        assert_ne!(before.render(), later.render(), "the wording does move");
        assert_eq!(before.fingerprint(), later.fingerprint());
    }

    #[test]
    fn a_fingerprint_moves_with_every_fact_the_agent_acts_on() {
        let base = dark_on_laptop().fingerprint();
        let changed: [(&str, DeviceContext); 7] = [
            (
                "last used device",
                DeviceContext {
                    device_lines: vec!["- id: phone".into(), "- label: My iPhone".into()],
                    ..dark_on_laptop()
                },
            ),
            (
                "a preference",
                DeviceContext {
                    preference_lines: vec!["- theme-mode: light".into()],
                    ..dark_on_laptop()
                },
            ),
            (
                "device-vs-global header",
                DeviceContext {
                    has_device_id: false,
                    ..dark_on_laptop()
                },
            ),
            (
                "a known device label",
                DeviceContext {
                    known_devices: vec![
                        SeenDevice {
                            label: "Work MacBook".into(),
                            ..macbook()
                        },
                        phone(),
                    ],
                    ..dark_on_laptop()
                },
            ),
            (
                "a known device's details",
                DeviceContext {
                    known_devices: vec![
                        SeenDevice {
                            details: Some("Safari on macOS".into()),
                            ..macbook()
                        },
                        phone(),
                    ],
                    ..dark_on_laptop()
                },
            ),
            (
                "a device appearing",
                DeviceContext {
                    known_devices: vec![
                        macbook(),
                        phone(),
                        SeenDevice {
                            id: "tablet".into(),
                            ..phone()
                        },
                    ],
                    ..dark_on_laptop()
                },
            ),
            (
                "a device leaving",
                DeviceContext {
                    known_devices: vec![macbook()],
                    ..dark_on_laptop()
                },
            ),
        ];
        for (what, context) in changed {
            assert_ne!(context.fingerprint(), base, "{what} must re-send the block");
        }
    }

    const FIRST: &str = "session-1";

    #[test]
    fn a_new_conversation_always_gets_the_block() {
        let sent = SentDeviceContexts::default();
        let thread = Uuid::new_v4();
        let context = dark_on_laptop();
        let block = sent
            .block_for(thread, None, &[], &context)
            .expect("fresh thread");
        sent.record(thread, FIRST, block.fingerprint);

        assert!(
            sent.block_for(thread, None, &[], &context).is_some(),
            "no id yet"
        );
        assert!(
            sent.block_for(thread, Some("session-2"), &[], &context)
                .is_some(),
            "another conversation holds nothing"
        );
    }

    #[test]
    fn an_unchanged_block_is_not_sent_again_to_the_same_conversation() {
        let sent = SentDeviceContexts::default();
        let thread = Uuid::new_v4();
        let context = dark_on_laptop();
        let block = sent.block_for(thread, Some(FIRST), &[], &context).unwrap();
        assert!(block.text.starts_with("[USER DEVICE & PREFERENCES]"));
        assert!(
            sent.block_for(thread, Some(FIRST), &[], &context).is_some(),
            "nothing counts as sent until the agent has read it"
        );
        sent.record(thread, FIRST, block.fingerprint);

        assert!(sent.block_for(thread, Some(FIRST), &[], &context).is_none());
        let mut aged = dark_on_laptop();
        aged.known_devices[0].seen_secs_ago = 600;
        assert!(sent.block_for(thread, Some(FIRST), &[], &aged).is_none());
        assert!(
            sent.block_for(Uuid::new_v4(), Some(FIRST), &[], &context)
                .is_some(),
            "another thread has its own memory"
        );
    }

    #[test]
    fn a_changed_block_is_sent_again_and_replaces_the_remembered_one() {
        let sent = SentDeviceContexts::default();
        let thread = Uuid::new_v4();
        sent.record(thread, FIRST, dark_on_laptop().fingerprint());
        let light = DeviceContext {
            preference_lines: vec!["- theme-mode: light".into()],
            ..dark_on_laptop()
        };

        let block = sent
            .block_for(thread, Some(FIRST), &[], &light)
            .expect("changed");
        assert!(block.text.contains("- theme-mode: light"));
        sent.record(thread, FIRST, block.fingerprint);
        assert!(sent.block_for(thread, Some(FIRST), &[], &light).is_none());
        assert!(
            sent.block_for(thread, Some(FIRST), &[], &dark_on_laptop())
                .is_some(),
            "going back is a change too"
        );
    }

    #[test]
    fn compaction_makes_the_next_message_carry_the_block_again() {
        let sent = SentDeviceContexts::default();
        let thread = Uuid::new_v4();
        let context = dark_on_laptop();
        sent.record(thread, FIRST, context.fingerprint());
        assert!(sent.block_for(thread, Some(FIRST), &[], &context).is_none());

        sent.forget(thread);
        assert!(sent.block_for(thread, Some(FIRST), &[], &context).is_some());
    }

    #[test]
    fn a_differing_unread_block_makes_the_next_message_carry_its_own() {
        let sent = SentDeviceContexts::default();
        let thread = Uuid::new_v4();
        let context = dark_on_laptop();
        sent.record(thread, FIRST, context.fingerprint());
        let light = DeviceContext {
            preference_lines: vec!["- theme-mode: light".into()],
            ..dark_on_laptop()
        };

        let queued = [light.fingerprint()];
        assert!(sent
            .block_for(thread, Some(FIRST), &queued, &context)
            .is_some());
        let equal = [context.fingerprint()];
        assert!(sent
            .block_for(thread, Some(FIRST), &equal, &context)
            .is_none());
    }

    #[test]
    fn an_empty_context_has_no_block_to_send() {
        let sent = SentDeviceContexts::default();
        assert!(sent
            .block_for(Uuid::new_v4(), Some(FIRST), &[], &DeviceContext::default())
            .is_none());
    }
}
