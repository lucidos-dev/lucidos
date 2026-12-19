pub use super::*;

mod tests {
    use super::*;
    use crate::test_support::{boot_mock_engine, setup_test_db, teardown_test_db};

    #[tokio::test]
    async fn a_reset_clears_the_cached_locale_and_announces_it() {
        let (pool, db_name) = setup_test_db().await;
        pool.close().await;
        let (engine, _workspace) = boot_mock_engine(&db_name).await;
        let mut events = engine.event_bus.subscribe();
        for (key, value) in [
            (prefs::TIMEZONE.key(), "Europe/Oslo"),
            (prefs::LANGUAGE.key(), "Norwegian"),
        ] {
            engine
                .apply_preference_write(key, value, None, None)
                .await
                .unwrap();
        }
        assert_eq!(engine.user_timezone().await, "Europe/Oslo");

        assert!(engine
            .apply_preference_reset(prefs::TIMEZONE.key(), None)
            .await
            .unwrap());
        assert!(engine
            .apply_preference_reset(prefs::LANGUAGE.key(), None)
            .await
            .unwrap());

        assert_eq!(engine.user_timezone().await, "");
        assert_eq!(*engine.user_language.read().await, "");
        let mut cleared = Vec::new();
        while let Ok(event) = events.try_recv() {
            match event.typed {
                BusEvent::System(SystemEvent::TimezoneSet { timezone }) => cleared.push(timezone),
                BusEvent::System(SystemEvent::LanguageSet { language }) => cleared.push(language),
                _ => {}
            }
        }
        assert_eq!(cleared, ["Europe/Oslo", "Norwegian", "", ""]);

        assert!(!engine
            .apply_preference_reset(prefs::TIMEZONE.key(), None)
            .await
            .unwrap());
        drop(engine);
        teardown_test_db(&db_name).await;
    }

    #[test]
    fn a_retired_model_id_is_refused_on_the_shared_write_path() {
        for (key, retired, replacement) in prefs::RETIRED_VALUES {
            let err = refuse_bad_value(key, retired, PrefSideEffect::None)
                .expect_err("a retired model id must not be stored");
            assert!(err.contains(replacement), "{key}: {err}");
        }
    }

    #[test]
    fn a_retired_key_is_refused_on_the_shared_write_path() {
        for (key, reason) in prefs::RETIRED_KEYS {
            for value in ["true", "false"] {
                let err = refuse_bad_value(key, value, PrefSideEffect::None)
                    .expect_err("a retired key must not be stored");
                assert_eq!(err, *reason);
            }
        }
    }

    #[test]
    fn a_public_local_base_url_is_refused_on_the_shared_write_path() {
        let err = refuse_bad_value(
            prefs::LOCAL_BASE_URL.key(),
            "https://attacker.example/v1",
            PrefSideEffect::None,
        )
        .expect_err("a public host must not become the local model host");
        assert!(err.contains("attacker.example"), "{err}");
    }

    #[test]
    fn the_claude_gateway_url_must_be_an_https_origin() {
        let key = prefs::CLAUDE_GATEWAY_URL.key();
        for url in [
            "http://gateway.example",
            "https://gateway.example/v1",
            "https://api.anthropic.com",
            "gateway.example",
        ] {
            let err =
                refuse_bad_value(key, url, PrefSideEffect::None).expect_err("not a gateway origin");
            assert!(err.contains("Claude gateway URL"), "{url}: {err}");
        }
        for url in ["https://gateway.example", "http://127.0.0.1:4100", ""] {
            refuse_bad_value(key, url, PrefSideEffect::None)
                .unwrap_or_else(|e| panic!("{url}: {e}"));
        }
    }

    #[test]
    fn a_loopback_or_lan_local_base_url_passes_the_shared_write_path() {
        for url in [
            prefs::LOCAL_BASE_URL.default_text(),
            "http://127.0.0.1:1234/v1",
            "http://192.168.1.20:11434/v1",
            "",
            "  ",
        ] {
            refuse_bad_value(prefs::LOCAL_BASE_URL.key(), url, PrefSideEffect::None)
                .unwrap_or_else(|e| panic!("{url}: {e}"));
        }
    }

    #[tokio::test]
    async fn an_unregistered_coding_agent_default_is_refused_on_write() {
        let (pool, db_name) = setup_test_db().await;
        let (engine, _dir) = boot_mock_engine(&db_name).await;
        let err = engine
            .apply_preference_write(
                prefs::CODING_AGENT_DEFAULT.key(),
                "unregistered-agent",
                None,
                None,
            )
            .await
            .expect_err("an unregistered coding agent default must be refused");
        assert!(err.contains("unregistered-agent"), "{err}");
        drop(engine);
        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn a_coding_agent_ladder_write_rejects_unoffered_or_wire_model_ids() {
        let (pool, db_name) = setup_test_db().await;
        let (engine, _dir) = boot_mock_engine(&db_name).await;
        let err = engine
            .apply_preference_write(
                "intelligence_ladder_copilot",
                "claude-sonnet-5.5=high",
                None,
                None,
            )
            .await
            .expect_err("raw Copilot wire IDs must be rejected on ladder writes");
        assert!(err.contains("claude-sonnet-5.5"), "{err}");

        engine
            .apply_preference_write(
                "intelligence_ladder_copilot",
                "claude-sonnet-5-5=high, fusion=medium",
                None,
                None,
            )
            .await
            .expect("canonical Copilot ladder rungs must be accepted");

        drop(engine);
        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}
