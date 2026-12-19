pub use super::*;

mod tests {
    use super::*;

    const TAILNET: &str = "100.64.0.1";

    fn hm(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                axum::http::HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    #[test]
    fn the_local_token_switch_changes_only_the_origin() {
        let off = local_process_origin_under(false, Some("lucidos-cli".into()));
        let on = local_process_origin_under(true, Some("lucidos-cli".into()));
        assert_eq!(
            off,
            MessageOrigin::UnattestedCaller {
                mode: ActorMode::Engine,
                user_agent: Some("lucidos-cli".into()),
                claimed_device_id: None,
                claimed_local_token: true,
                claimed_workspace: None,
                claimed_thread_id: None,
            }
        );
        assert_eq!(
            on,
            MessageOrigin::Api {
                user_agent: Some("lucidos-cli".into()),
                mode: ActorMode::Engine,
                source_thread_id: None,
                emitting_trigger_id: None,
            }
        );
        assert_eq!(off.mode(), on.mode());
    }

    #[test]
    fn the_local_token_does_not_prove_the_owner_today() {
        assert!(matches!(
            local_process_origin(None),
            MessageOrigin::UnattestedCaller { .. }
        ));
    }

    #[test]
    fn the_local_token_names_a_local_process() {
        let h = hm(&[(local_token::HEADER_LOCAL_TOKEN, "local-secret")]);
        assert!(carries_local_token(&h, Some("local-secret")));
        assert!(!carries_local_token(&h, Some("other-secret")));
    }

    #[test]
    fn nobody_is_local_without_both_a_secret_and_a_header() {
        let with = hm(&[(local_token::HEADER_LOCAL_TOKEN, "local-secret")]);
        let without = hm(&[]);
        assert!(!carries_local_token(&with, None));
        assert!(!carries_local_token(&without, Some("local-secret")));
        assert!(!carries_local_token(&without, None));
        let blank = hm(&[(local_token::HEADER_LOCAL_TOKEN, "   ")]);
        assert!(!carries_local_token(&blank, Some("local-secret")));
    }

    #[test]
    fn the_hook_socket_token_never_names_a_local_process() {
        let h = hm(&[(local_token::HEADER_HOOK_SOCKET_TOKEN, "hook-secret")]);
        assert!(!carries_local_token(&h, Some("hook-secret")));
    }

    #[test]
    fn every_loopback_name_is_admitted_on_any_port() {
        for authority in [
            "127.0.0.1",
            "127.0.0.1:5251",
            "127.8.9.10:80",
            "localhost",
            "localhost:5173",
            "LocalHost:5173",
            "[::1]",
            "[::FFFF:127.0.0.1]",
            "[::1]:5251",
            "[::ffff:127.0.0.1]:5251",
        ] {
            assert!(is_loopback_authority(authority), "{authority} must pass");
        }
    }

    #[test]
    fn a_look_alike_name_is_refused() {
        for authority in [
            "rebind.example",
            "rebind.example:5251",
            "localhost.attacker.example",
            "127.0.0.1.attacker.example",
            "attacker-localhost",
            "app.localhost:5251",
            "a.b.localhost",
            "localhost.",
            ".localhost",
            "a..localhost",
            "0.0.0.0:5251",
            "[::]:5251",
            "192.168.1.10:5251",
            TAILNET,
            "user@localhost",
            "",
            "local host",
        ] {
            assert!(!is_loopback_authority(authority), "{authority} must fail");
        }
    }
}
