use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use lucidos_gateway_constants::{
    HEADER_RESTORE_GENERATION as GENERATION, NO_RESTORE_GENERATION, RESTORE_GENERATION_CHANGED,
};

use super::{error::ApiError, AppState};
use crate::core::subprocess_origin::{subprocess_origin, SubprocessOrigin};

pub(super) use crate::api_shared::request_caller::{browser_shaped, CALLER_KIND};

/// INVARIANT: A restore runs with the engine stopped. So a credential this engine
/// process minted belongs to the current generation, and no page can forge one.
/// A verified origin token is such a credential. `driver_routes` check another in
/// their handlers.
fn requires_generation(
    headers: &HeaderMap,
    route: &str,
    local: bool,
    driver_routes: &[&str],
) -> bool {
    // A verified subprocess can also carry a local token on an unsandboxed install.
    // Its explicit generation still belongs to the session that sent the request.
    if matches!(
        subprocess_origin(headers),
        SubprocessOrigin::Subprocess { .. }
    ) {
        return headers.contains_key(GENERATION);
    }
    if driver_routes.contains(&route) {
        return false;
    }
    if matches!(route, "/devices/register" | "/devices/hand-over") {
        return false;
    }
    let kind = headers.get(CALLER_KIND).and_then(|v| v.to_str().ok());
    let browser = browser_shaped(headers) || (local && kind == Some("browser"));
    let forwarded = headers.contains_key("x-forwarded-prefix");
    if local && !browser && (kind == Some("local-process") || (kind.is_none() && !forwarded)) {
        return false;
    }
    if !browser
        && (!forwarded || (local && kind == Some("external")))
        && matches!(
            route,
            "/webhooks/:id/deliver" | "/proxy/:name" | "/proxy/:name/" | "/proxy/:name/*path"
        )
    {
        return false;
    }
    true
}

fn matches_generation(headers: &HeaderMap, current: Option<uuid::Uuid>) -> bool {
    let mut values = headers.get_all(GENERATION).iter();
    let Some(value) = values.next() else {
        return current.is_none();
    };
    if values.next().is_some() {
        return false;
    }
    let Ok(value) = value.to_str() else {
        return false;
    };
    match current {
        None => value == NO_RESTORE_GENERATION,
        Some(current) => uuid::Uuid::parse_str(value).is_ok_and(|got| got == current),
    }
}

pub(super) async fn enforce(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let driver_routes = state.engine.agent_registry().mutating_gate_exempt_routes();
    enforce_with_pool(
        State((state.pool, state.socket_tickets, driver_routes)),
        request,
        next,
    )
    .await
}

async fn enforce_with_pool(
    State((pool, tickets, driver_routes)): State<(
        sqlx::PgPool,
        super::socket_ticket::SocketTickets,
        Vec<&'static str>,
    )>,
    request: Request,
    next: Next,
) -> Response {
    let Some(matched) = request.extensions().get::<MatchedPath>() else {
        return next.run(request).await;
    };
    let route = super::mutating_gate::mounted_route(matched.as_str());
    if !super::mutating_gate::request_mutates(request.method(), route)
        || !requires_generation(
            request.headers(),
            route,
            super::local_auth::is_local_process(request.headers()),
            &driver_routes,
        )
    {
        return next.run(request).await;
    }
    let boundary = match crate::core::snapshot::boundary::read(&pool).await {
        Ok(boundary) => boundary,
        Err(error) => return ApiError::db(error).into_response(),
    };
    let generation = boundary.map(|b| b.restore_id);
    let socket = super::mutating_gate::MUTATING_SOCKET_ROUTES.contains(&route);
    let ticket_matches = socket
        && super::socket_ticket::ticket_in(request.uri())
            .and_then(|ticket| tickets.peek_device(&ticket, generation))
            .is_some();
    let admitted = if socket {
        ticket_matches
            && (!request.headers().contains_key(GENERATION)
                || matches_generation(request.headers(), generation))
    } else {
        matches_generation(request.headers(), generation)
    };
    if !admitted {
        return ApiError::new(
            StatusCode::CONFLICT,
            "Workspace restored; review retained intent before submitting again.",
        )
        .with_reason(RESTORE_GENERATION_CHANGED)
        .into_response();
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn durable_boundary_fences_before_handler_without_waiting_for_hello() {
        use axum::{
            body::Body,
            http::Method,
            routing::{get, post},
            Router,
        };
        use tower::ServiceExt;
        let (pool, db) = crate::test_support::setup_test_db().await;
        let generation = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO snapshot_restore_boundary (singleton, restore_id, snapshot, restored_at, event_sequence) VALUES (TRUE, $1, 'fixture', NOW(), 0)")
            .bind(generation).execute(&pool).await.unwrap();
        let tickets = crate::api::socket_ticket::SocketTickets::new();
        let router = Router::new()
            .route("/chat/stream", post(|| async { StatusCode::ACCEPTED }))
            .route("/voice", get(|| async { StatusCode::ACCEPTED }))
            .route("/threads/list", get(|| async { StatusCode::ACCEPTED }))
            .layer(axum::middleware::from_fn_with_state(
                (pool.clone(), tickets.clone(), Vec::new()),
                enforce_with_pool,
            ));
        for (method, path, header, expected) in [
            (Method::POST, "/chat/stream", None, StatusCode::CONFLICT),
            (
                Method::POST,
                "/chat/stream",
                Some("none".to_string()),
                StatusCode::CONFLICT,
            ),
            (
                Method::POST,
                "/chat/stream",
                Some(uuid::Uuid::new_v4().to_string()),
                StatusCode::CONFLICT,
            ),
            (
                Method::POST,
                "/chat/stream",
                Some(generation.to_string()),
                StatusCode::ACCEPTED,
            ),
            (Method::GET, "/voice", None, StatusCode::CONFLICT),
            (Method::GET, "/threads/list", None, StatusCode::ACCEPTED),
        ] {
            let mut request = Request::builder().method(method).uri(path);
            if let Some(header) = header {
                request = request.header(GENERATION, header);
            }
            let response = router
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{path}");
        }
        let home = uuid::Uuid::new_v4();
        let old = tickets
            .mint(
                "fixture-device",
                crate::api::socket_ticket::SocketTarget::Call { thread_id: home },
                None,
            )
            .unwrap();
        let current = tickets
            .mint(
                "fixture-device",
                crate::api::socket_ticket::SocketTarget::Call { thread_id: home },
                Some(generation),
            )
            .unwrap();
        for (ticket, explicit, expected) in [
            (&old, None, StatusCode::CONFLICT),
            (&current, None, StatusCode::ACCEPTED),
            (&current, Some("none".to_string()), StatusCode::CONFLICT),
            (&current, Some(generation.to_string()), StatusCode::ACCEPTED),
        ] {
            let mut request = Request::builder()
                .uri(format!("/voice?ticket={ticket}"))
                .header(
                    crate::core::subprocess_origin::HEADER_DEVICE_ID,
                    "fixture-device",
                );
            if let Some(value) = explicit {
                request = request.header(GENERATION, value);
            }
            assert_eq!(
                router
                    .clone()
                    .oneshot(request.body(Body::empty()).unwrap())
                    .await
                    .unwrap()
                    .status(),
                expected
            );
        }
        let identity_only = Request::builder()
            .uri("/voice")
            .header(GENERATION, generation.to_string())
            .header(
                crate::core::subprocess_origin::HEADER_DEVICE_ID,
                "fixture-device",
            )
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            router
                .clone()
                .oneshot(identity_only)
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT,
            "a device id and the right header, with no ticket, never admits a socket"
        );
        pool.close().await;
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/chat/stream")
                    .header(GENERATION, generation.to_string())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        crate::test_support::teardown_test_db(&db).await;
    }

    #[test]
    fn restored_workspace_requires_exact_single_generation() {
        let generation = uuid::Uuid::new_v4();
        let mut headers = HeaderMap::new();
        assert!(!matches_generation(&headers, Some(generation)));
        headers.insert(GENERATION, "none".parse().unwrap());
        assert!(matches_generation(&headers, None));
        assert!(!matches_generation(&headers, Some(generation)));
        headers.insert(GENERATION, generation.to_string().parse().unwrap());
        assert!(matches_generation(&headers, Some(generation)));
        assert!(!matches_generation(&headers, Some(uuid::Uuid::new_v4())));
        assert!(!matches_generation(&headers, None));
        headers.append(GENERATION, generation.to_string().parse().unwrap());
        assert!(!matches_generation(&headers, Some(generation)));
    }

    #[test]
    fn gateway_token_does_not_exempt_browser_or_body_identity_routes() {
        let mut headers = HeaderMap::new();
        headers.insert(CALLER_KIND, "browser".parse().unwrap());
        for route in [
            "/chat/stream",
            "/threads/:thread_id/follow-up",
            "/internal/client-log",
            "/notification/read",
            "/voice",
            "/proxy/:name",
        ] {
            assert!(requires_generation(&headers, route, true, &[]), "{route}");
        }
        headers.insert(CALLER_KIND, "local-process".parse().unwrap());
        assert!(!requires_generation(&headers, "/chat/stream", true, &[]));
        assert!(requires_generation(&headers, "/chat/stream", false, &[]));
        headers.remove(CALLER_KIND);
        headers.insert("x-forwarded-prefix", "/workspace/".parse().unwrap());
        assert!(requires_generation(&headers, "/chat/stream", true, &[]));
        assert!(requires_generation(&headers, "/proxy/:name", true, &[]));
        headers.insert(CALLER_KIND, "external".parse().unwrap());
        assert!(!requires_generation(&headers, "/proxy/:name", true, &[]));
        assert!(requires_generation(&headers, "/chat/stream", true, &[]));
        headers.insert(
            crate::core::subprocess_origin::HEADER_DEVICE_ID,
            "device".parse().unwrap(),
        );
        assert!(requires_generation(&headers, "/chat/stream", true, &[]));
    }

    #[test]
    fn a_driver_route_is_exempt_only_by_its_exact_route() {
        let mut headers = HeaderMap::new();
        headers.insert("sec-fetch-mode", "cors".parse().unwrap());
        let driver_routes = ["/coding-agents/example/call"];
        for (route, required) in [
            ("/coding-agents/example/call", false),
            ("/coding-agents/example/call/other", true),
            ("/chat/stream", true),
        ] {
            assert_eq!(
                requires_generation(&headers, route, false, &driver_routes),
                required,
                "{route}"
            );
        }
    }

    #[test]
    fn a_stamped_subprocess_still_needs_its_generation_with_a_local_token() {
        use crate::core::subprocess_origin::{
            init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN,
        };

        init_agent_origin_secret("test-origin-secret".into());
        let token = mint_agent_origin_token(Some(uuid::Uuid::new_v4()), 0, None).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(HEADER_AGENT_ORIGIN_TOKEN, token.parse().unwrap());
        headers.insert(GENERATION, NO_RESTORE_GENERATION.parse().unwrap());
        assert!(requires_generation(
            &headers,
            "/internal/ask-user-question",
            true,
            &[]
        ));
        assert!(!matches_generation(&headers, Some(uuid::Uuid::new_v4())));

        headers.remove(GENERATION);
        assert!(!requires_generation(&headers, "/chat/stream", false, &[]));
        headers.insert(GENERATION, NO_RESTORE_GENERATION.parse().unwrap());

        headers.remove(HEADER_AGENT_ORIGIN_TOKEN);
        assert!(!requires_generation(
            &headers,
            "/internal/ask-user-question",
            true,
            &[]
        ));
    }
}
