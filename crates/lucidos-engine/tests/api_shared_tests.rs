//! Integration tests for `lucidos_engine::api_shared` (relocated from inline
//! `#[cfg(test)]` modules under the Wave D `lucidos-engine` headroom budget).

mod browser_origin_tests {
    use axum::http::{HeaderMap, HeaderName, HeaderValue};
    use lucidos_engine::api_shared::browser_origin::{
        browser_request_allowed, is_public_app_asset, origin_authority_matches_host,
    };

    fn hm(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    #[test]
    fn a_client_with_no_fetch_metadata_is_not_a_browser_and_passes() {
        assert!(browser_request_allowed(&HeaderMap::new()));
        assert!(browser_request_allowed(&hm(&[("user-agent", "curl/8.0")])));
    }

    #[test]
    fn our_own_page_passes() {
        let h = hm(&[
            ("host", "localhost:5251"),
            ("origin", "http://localhost:5251"),
            ("sec-fetch-site", "same-origin"),
        ]);
        assert!(browser_request_allowed(&h));
    }

    #[test]
    fn a_top_level_navigation_passes() {
        assert!(browser_request_allowed(&hm(&[("sec-fetch-site", "none")])));
    }

    #[test]
    fn an_app_in_its_own_tab_passes() {
        let h = hm(&[
            ("host", "localhost:5173"),
            ("origin", "https://localhost:5173"),
            ("referer", "https://localhost:5173/app/habit-tracker/"),
            ("sec-fetch-site", "same-origin"),
        ]);
        assert!(browser_request_allowed(&h));
    }

    #[test]
    fn a_foreign_page_is_refused() {
        let h = hm(&[
            ("host", "localhost:5251"),
            ("origin", "https://evil.example"),
            ("sec-fetch-site", "cross-site"),
        ]);
        assert!(!browser_request_allowed(&h));
    }

    #[test]
    fn another_port_on_this_machine_is_refused() {
        let h = hm(&[
            ("host", "localhost:5173"),
            ("origin", "http://localhost:5252"),
            ("sec-fetch-site", "same-site"),
        ]);
        assert!(!browser_request_allowed(&h));
    }

    #[test]
    fn fetch_metadata_wins_over_a_mismatched_origin() {
        let h = hm(&[
            ("host", "127.0.0.1:51811"),
            ("origin", "https://localhost:5251"),
            ("sec-fetch-site", "same-origin"),
        ]);
        assert!(browser_request_allowed(&h));
    }

    #[test]
    fn http2_same_origin_passes_with_no_host_header() {
        let h = hm(&[
            ("origin", "https://localhost:5174"),
            ("sec-fetch-site", "same-origin"),
        ]);
        assert!(browser_request_allowed(&h));
    }

    #[test]
    fn a_handshake_direct_to_the_engine_is_judged_by_its_origin() {
        let ours = hm(&[
            ("host", "localhost:5173"),
            ("origin", "https://localhost:5173"),
            ("connection", "keep-alive, Upgrade"),
            ("upgrade", "websocket"),
        ]);
        assert!(browser_request_allowed(&ours));

        let another_port = hm(&[
            ("host", "localhost:5173"),
            ("origin", "http://localhost:5252"),
            ("connection", "keep-alive, Upgrade"),
            ("upgrade", "websocket"),
        ]);
        assert!(!browser_request_allowed(&another_port));
    }

    #[test]
    fn a_handshake_behind_the_gateway_is_not_this_gates_to_judge() {
        let wrong_authority = hm(&[
            ("host", "127.0.0.1:5173"),
            ("origin", "https://localhost:5251"),
        ]);
        assert!(!browser_request_allowed(&wrong_authority));

        let judged_already = hm(&[("host", "127.0.0.1:5173")]);
        assert!(browser_request_allowed(&judged_already));
    }

    #[test]
    fn a_legacy_browser_falls_back_to_origin_against_host() {
        let same = hm(&[
            ("host", "localhost:5173"),
            ("origin", "http://localhost:5173"),
        ]);
        assert!(browser_request_allowed(&same));

        let foreign = hm(&[
            ("host", "localhost:5173"),
            ("origin", "https://evil.example"),
        ]);
        assert!(!browser_request_allowed(&foreign));

        let hostless = hm(&[("origin", "https://evil.example")]);
        assert!(!browser_request_allowed(&hostless));
    }

    #[test]
    fn a_default_port_is_filled_in_before_comparing() {
        assert!(origin_authority_matches_host(
            "https://localhost",
            "localhost:443"
        ));
        assert!(origin_authority_matches_host(
            "https://localhost",
            "localhost"
        ));
        assert!(origin_authority_matches_host(
            "http://LOCALHOST:80",
            "localhost:80"
        ));
        assert!(!origin_authority_matches_host(
            "https://localhost",
            "localhost:444"
        ));
    }

    #[test]
    fn a_portless_host_matches_the_default_port_and_no_other() {
        assert!(!origin_authority_matches_host(
            "https://name.ts.net:10000",
            "name.ts.net"
        ));
        assert!(origin_authority_matches_host(
            "https://name.ts.net",
            "name.ts.net"
        ));
        assert!(origin_authority_matches_host(
            "https://name.ts.net:443",
            "name.ts.net"
        ));
        assert!(!origin_authority_matches_host(
            "http://name.ts.net",
            "name.ts.net"
        ));
        assert!(!origin_authority_matches_host(
            "http://name.ts.net:443",
            "name.ts.net"
        ));
    }

    #[test]
    fn an_app_frames_own_subresources_are_exempt() {
        for path in [
            "/sdk.js",
            "/sdk-prefs.js",
            "/sdk-iframe.css",
            "/sdk-iframe-audio.js",
            "/fonts/fira-code.css",
        ] {
            assert!(is_public_app_asset(path), "{path}");
            assert!(
                is_public_app_asset(&format!("/api/v1{path}")),
                "/api/v1{path}"
            );
        }
    }

    #[test]
    fn nothing_carrying_workspace_data_is_exempt() {
        for path in [
            "/threads/list",
            "/data",
            "/preferences",
            "/credentials",
            "/events/emit",
            "/sdk.js.map",
            "/fonts",
        ] {
            assert!(!is_public_app_asset(path), "{path}");
        }
    }
}

mod internal_faults_tests {
    use axum::extract::Request;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use lucidos_engine::api_shared::internal_faults::{external, is_own_fault, observe};
    use lucidos_engine::internal_faults::FaultKind;

    #[tokio::test]
    async fn internal_faults_middleware_records_only_our_response_and_preserves_bodies() {
        use tower::ServiceExt;
        let root = tempfile::tempdir().unwrap();
        let inbox = lucidos_diagnostic_log::fault::Inbox::new(root.path());
        let app = axum::Router::new()
            .route(
                "/upstream",
                axum::routing::get(|| async {
                    external((StatusCode::INTERNAL_SERVER_ERROR, "upstream").into_response())
                }),
            )
            .route(
                "/ours",
                axum::routing::get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "ours") }),
            )
            .layer(axum::middleware::from_fn_with_state(inbox.clone(), observe));
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/upstream")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(inbox.pending().unwrap().is_empty());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/ours")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            axum::body::to_bytes(response.into_body(), 100)
                .await
                .unwrap(),
            "ours"
        );
        let pending = inbox.pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, FaultKind::Own5xx);
    }

    #[test]
    fn internal_faults_exclude_provider_network_rate_limit_and_readiness() {
        assert!(is_own_fault(
            &StatusCode::INTERNAL_SERVER_ERROR.into_response()
        ));
        for status in [
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
            StatusCode::TOO_MANY_REQUESTS,
        ] {
            assert!(!is_own_fault(&external(status.into_response())));
        }
        for status in [
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::BAD_REQUEST,
        ] {
            assert!(!is_own_fault(&status.into_response()));
        }
    }
}

mod socket_ticket_tests {
    use axum::http::Uri;
    use lucidos_engine::api_shared::socket_ticket::{
        header_agrees, ticket_in, SocketTarget, SocketTickets,
    };
    use lucidos_engine::core::subprocess_origin::{HEADER_DEVICE_ID, QUERY_SOCKET_TICKET};
    use uuid::Uuid;

    const PHONE: &str = "owners-phone";

    fn call(thread_id: Uuid) -> SocketTarget {
        SocketTarget::Call { thread_id }
    }

    #[test]
    fn a_ticket_spends_once_on_its_own_socket() {
        let tickets = SocketTickets::new();
        let home = Uuid::new_v4();
        let ticket = tickets.mint(PHONE, call(home), None).expect("a ticket");
        assert_eq!(
            tickets.redeem(&ticket, call(home), None).as_deref(),
            Some(PHONE)
        );
        assert_eq!(
            tickets.redeem(&ticket, call(home), None),
            None,
            "a ticket spends once"
        );
    }

    #[test]
    fn a_ticket_for_another_socket_is_refused_and_spent() {
        let tickets = SocketTickets::new();
        let home = Uuid::new_v4();
        let ticket = tickets.mint(PHONE, call(home), None).expect("a ticket");
        assert_eq!(tickets.redeem(&ticket, call(Uuid::new_v4()), None), None);
        assert_eq!(tickets.redeem(&ticket, call(home), None), None);
    }

    #[test]
    fn a_ticket_for_a_call_never_opens_a_terminal_on_the_same_thread() {
        let tickets = SocketTickets::new();
        let thread_id = Uuid::new_v4();
        let ticket = tickets
            .mint(PHONE, call(thread_id), None)
            .expect("a ticket");
        let terminal = SocketTarget::Terminal {
            thread_id,
            terminal_id: Uuid::new_v4(),
        };
        assert_eq!(tickets.redeem(&ticket, terminal, None), None);
    }

    #[test]
    fn a_terminal_ticket_names_its_terminal() {
        let tickets = SocketTickets::new();
        let thread_id = Uuid::new_v4();
        let terminal_id = Uuid::new_v4();
        let target = SocketTarget::Terminal {
            thread_id,
            terminal_id,
        };
        let stale = tickets.mint(PHONE, target, None).expect("a ticket");
        let other = SocketTarget::Terminal {
            thread_id,
            terminal_id: Uuid::new_v4(),
        };
        assert_eq!(tickets.redeem(&stale, other, None), None);
        let ticket = tickets.mint(PHONE, target, None).expect("a ticket");
        assert_eq!(
            tickets.redeem(&ticket, target, None).as_deref(),
            Some(PHONE)
        );
    }

    #[test]
    fn a_peek_names_the_device_without_spending() {
        let tickets = SocketTickets::new();
        let home = Uuid::new_v4();
        let ticket = tickets.mint(PHONE, call(home), None).expect("a ticket");
        assert_eq!(tickets.peek_device(&ticket, None).as_deref(), Some(PHONE));
        assert_eq!(tickets.peek_device("not-a-ticket", None), None);
        assert_eq!(
            tickets.redeem(&ticket, call(home), None).as_deref(),
            Some(PHONE)
        );
        assert_eq!(
            tickets.peek_device(&ticket, None),
            None,
            "a spent ticket names nobody"
        );
    }

    #[test]
    fn generation_changes_refuse_old_tickets_even_with_the_same_device() {
        let tickets = SocketTickets::new();
        let home = Uuid::new_v4();
        let restored = Some(Uuid::new_v4());
        let old = tickets.mint(PHONE, call(home), None).unwrap();
        assert_eq!(tickets.peek_device(&old, restored), None);
        assert_eq!(tickets.redeem(&old, call(home), restored), None);
        assert_eq!(tickets.redeem(&old, call(home), None), None);
        let current = tickets.mint(PHONE, call(home), restored).unwrap();
        assert_eq!(
            tickets.peek_device(&current, restored).as_deref(),
            Some(PHONE)
        );
        assert_eq!(tickets.peek_device(&current, None), None);
        assert_eq!(tickets.peek_device(&current, Some(Uuid::new_v4())), None);
        assert_eq!(
            tickets.redeem(&current, call(home), restored).as_deref(),
            Some(PHONE)
        );
    }

    #[test]
    fn the_ticket_is_read_from_its_query_parameter() {
        let uri: Uri = format!("/api/v1/voice?thread_id=x&{QUERY_SOCKET_TICKET}=abc")
            .parse()
            .expect("a valid URI");
        assert_eq!(ticket_in(&uri).as_deref(), Some("abc"));
        let bare: Uri = "/api/v1/voice?thread_id=x".parse().expect("a valid URI");
        assert_eq!(ticket_in(&bare), None);
    }

    #[test]
    fn a_header_naming_another_device_disagrees() {
        let mut headers = axum::http::HeaderMap::new();
        assert!(
            header_agrees(&headers, PHONE),
            "no header defers to the ticket"
        );
        headers.insert(HEADER_DEVICE_ID, PHONE.parse().unwrap());
        assert!(header_agrees(&headers, PHONE));
        assert!(!header_agrees(&headers, "owners-laptop"));
    }
}

mod request_caller_tests {
    use axum::http::header::HeaderName;
    use axum::http::{HeaderMap, Method};
    use lucidos_engine::api_shared::request_caller::{
        classify_caller, CallerClass, ShareableMethod, CALLER_KIND,
    };
    use lucidos_engine::app_reach_policy::APP_ID_HEADER;
    use lucidos_engine::core::subprocess_origin::{
        event_hook_origin_env_vars, init_agent_origin_secret, mint_agent_origin_token,
        HEADER_AGENT_ORIGIN_TOKEN, HEADER_DEVICE_ID,
    };
    use uuid::Uuid;

    const HEADER_FORWARDED_PREFIX: &str = "x-forwarded-prefix";

    fn headers_with(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        map
    }

    fn init_origin_secret() {
        init_agent_origin_secret("request-caller-test-secret".to_string());
    }

    #[test]
    fn direct_engine_socket_calls_classify_as_gateway() {
        assert_eq!(
            classify_caller(&HeaderMap::new(), true),
            CallerClass::Gateway
        );

        let restart_intent = headers_with(&[
            (HEADER_DEVICE_ID, "device-1"),
            (lucidos_gateway_stamp::HEADER_GATEWAY_STAMP, "v1.1.sig"),
        ]);
        assert_eq!(classify_caller(&restart_intent, true), CallerClass::Gateway);
    }

    #[test]
    fn gateway_synthetic_device_unread_classifies_as_gateway_not_app_client() {
        let headers = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "browser"),
            (HEADER_DEVICE_ID, "device-1"),
            (lucidos_gateway_stamp::HEADER_GATEWAY_STAMP, "v1.1.sig"),
        ]);
        assert_eq!(classify_caller(&headers, true), CallerClass::Gateway);
    }

    #[test]
    fn gateway_proxied_browser_and_app_iframe_classify_as_app_client() {
        let browser = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "browser"),
            ("user-agent", "Mozilla/5.0"),
        ]);
        assert_eq!(classify_caller(&browser, true), CallerClass::AppClient);

        let iframe = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "browser"),
            (APP_ID_HEADER, "habit-tracker"),
        ]);
        assert_eq!(classify_caller(&iframe, true), CallerClass::AppClient);
    }

    #[test]
    fn gateway_proxied_local_process_distinguishes_cli_diagnostic_and_workspace_calls() {
        let cli = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "local-process"),
        ]);
        assert_eq!(classify_caller(&cli, true), CallerClass::CodingAgentOrCli);

        let diagnostic = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "local-process"),
            (lucidos_gateway_stamp::HEADER_DIAGNOSTIC_ORIGIN, "gateway"),
        ]);
        assert_eq!(classify_caller(&diagnostic, true), CallerClass::Gateway);

        let cross_workspace = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "local-process"),
            (lucidos_gateway_stamp::HEADER_CALLER_WORKSPACE, "other-ws"),
        ]);
        assert_eq!(classify_caller(&cross_workspace, true), CallerClass::Other);
    }

    #[test]
    fn gateway_hook_socket_and_external_proxy_classify_as_other() {
        let webhook = headers_with(&[(
            lucidos_local_token::HEADER_HOOK_SOCKET_TOKEN,
            "hook-secret-token",
        )]);
        assert_eq!(classify_caller(&webhook, true), CallerClass::Other);

        let external = headers_with(&[
            (HEADER_FORWARDED_PREFIX, "/dev/"),
            (CALLER_KIND, "external"),
        ]);
        assert_eq!(classify_caller(&external, true), CallerClass::Other);
    }

    #[test]
    fn verified_subprocess_tokens_classify_agent_and_trigger_regardless_of_transport() {
        init_origin_secret();
        let thread_id = Uuid::new_v4();

        let agent_token = mint_agent_origin_token(Some(thread_id), 0, None).expect("agent token");
        let agent_headers = headers_with(&[(HEADER_AGENT_ORIGIN_TOKEN, &agent_token)]);
        assert_eq!(
            classify_caller(&agent_headers, false),
            CallerClass::CodingAgentOrCli
        );
        assert_eq!(
            classify_caller(&agent_headers, true),
            CallerClass::CodingAgentOrCli
        );

        let trigger_token = mint_agent_origin_token(Some(thread_id), 1, Some("daily-digest"))
            .expect("trigger token");
        let trigger_headers = headers_with(&[(HEADER_AGENT_ORIGIN_TOKEN, &trigger_token)]);
        assert_eq!(
            classify_caller(&trigger_headers, false),
            CallerClass::Trigger
        );
        assert_eq!(
            classify_caller(&trigger_headers, true),
            CallerClass::Trigger
        );

        let (_, hook_token) = event_hook_origin_env_vars(1, "on-deploy")
            .into_iter()
            .next()
            .expect("event hook token");
        let hook_headers = headers_with(&[(HEADER_AGENT_ORIGIN_TOKEN, &hook_token)]);
        assert_eq!(classify_caller(&hook_headers, false), CallerClass::Trigger);
    }

    #[test]
    fn shareable_method_maps_standard_methods_and_hides_custom_ones() {
        assert_eq!(
            ShareableMethod::from_method(&Method::GET).to_string(),
            "GET"
        );
        assert_eq!(
            ShareableMethod::from_method(&Method::POST).to_string(),
            "POST"
        );
        let custom = Method::from_bytes(b"SECRETVERB").unwrap();
        assert_eq!(ShareableMethod::from_method(&custom).to_string(), "OTHER");
    }
}

mod local_auth_enforce_tests {
    use axum::http::StatusCode;
    use lucidos_engine::api_shared::local_auth::enforce;

    const MOUNTS: &[&str] = &[
        "/api/v1/threads/list",
        "/app/habit-tracker/",
        "/data/artifacts/notes.md",
        "/",
    ];

    fn gated() -> axum::Router {
        axum::Router::new()
            .fallback(|| async { StatusCode::IM_A_TEAPOT })
            .layer(axum::middleware::from_fn(enforce))
    }

    async fn call(path: &str, hdrs: &[(&str, &str)]) -> StatusCode {
        use tower::ServiceExt as _;
        let mut builder = axum::extract::Request::builder().uri(path);
        for (k, v) in hdrs {
            builder = builder.header(*k, *v);
        }
        gated()
            .oneshot(builder.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn a_loopback_caller_needs_no_credential() {
        for path in MOUNTS {
            assert_eq!(
                call(path, &[]).await,
                StatusCode::IM_A_TEAPOT,
                "{path} must stay open on a loopback bind"
            );
        }
    }

    #[tokio::test]
    async fn the_door_streams_a_body_instead_of_collecting_it() {
        use futures::StreamExt as _;

        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let stream = futures::stream::once(async { Ok::<_, std::io::Error>("first") }).chain(
            futures::stream::once(async move {
                let _ = released.await;
                Ok::<_, std::io::Error>("second")
            }),
        );
        let body = std::sync::Arc::new(std::sync::Mutex::new(Some(axum::body::Body::from_stream(
            stream,
        ))));
        let router = axum::Router::new()
            .fallback(|| async move { StatusCode::IM_A_TEAPOT })
            .route(
                "/api/v1/events",
                axum::routing::get(move || {
                    let body = body.clone();
                    async move {
                        let body = body.lock().unwrap().take().expect("one request only");
                        axum::response::Response::new(body)
                    }
                }),
            )
            .layer(axum::middleware::from_fn(enforce));

        use tower::ServiceExt as _;
        let response = router
            .oneshot(
                axum::extract::Request::builder()
                    .uri("/api/v1/events")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let mut chunks = response.into_body().into_data_stream();
        let first = tokio::time::timeout(std::time::Duration::from_secs(5), chunks.next())
            .await
            .expect("the first chunk must arrive before the stream ends")
            .expect("a chunk")
            .expect("no error");
        assert_eq!(first.as_ref(), b"first");

        let _ = release.send(());
        let second = chunks.next().await.expect("a chunk").expect("no error");
        assert_eq!(second.as_ref(), b"second");
    }

    const REBOUND: &[(&str, &str)] = &[
        ("host", "rebind.example:5251"),
        ("sec-fetch-site", "same-origin"),
    ];

    #[tokio::test]
    async fn a_loopback_engine_refuses_a_rebound_page_on_every_mount() {
        for path in MOUNTS.iter().chain(&["/api/v1/devices/register"]) {
            assert_eq!(
                call(path, REBOUND).await,
                StatusCode::MISDIRECTED_REQUEST,
                "{path} must refuse a foreign Host on a loopback bind"
            );
        }
    }

    #[tokio::test]
    async fn a_loopback_engine_admits_every_loopback_caller() {
        for host in [
            "127.0.0.1:5251",
            "localhost:5251",
            "[::1]:5251",
            "localhost",
        ] {
            for path in MOUNTS {
                assert_eq!(
                    call(path, &[("host", host)]).await,
                    StatusCode::IM_A_TEAPOT,
                    "{host} must reach {path}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_second_host_header_cannot_smuggle_a_foreign_name() {
        let hdrs = &[("host", "localhost:5251"), ("host", "rebind.example:5251")];
        assert_eq!(call("/", hdrs).await, StatusCode::MISDIRECTED_REQUEST);
    }

    #[tokio::test]
    async fn a_foreign_uri_authority_is_refused_beside_a_loopback_host() {
        let uri = "http://rebind.example:5251/api/v1/threads/list";
        assert_eq!(
            call(uri, &[("host", "127.0.0.1:5251")]).await,
            StatusCode::MISDIRECTED_REQUEST
        );
        let loopback_uri = "http://127.0.0.1:5251/api/v1/threads/list";
        assert_eq!(call(loopback_uri, &[]).await, StatusCode::IM_A_TEAPOT);
    }
}
