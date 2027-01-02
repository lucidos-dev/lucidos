//! Routes the diagnostic log query through the control router, and pins
//! where startup opens the log sink.

use crate::server::GatewayState;
use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use axum::response::Response;
use lucidos_diagnostic_log::query::{QueryResult, Source, SourceStatus};
use lucidos_gateway_base::diagnostic_log::dir_for;
use lucidos_gateway_base::diagnostic_log::test_fixtures::{write, write_client};
use tower::ServiceExt as _;

async fn request(state: &GatewayState, params: &str, token: Option<&str>) -> Response {
    let mut request = Request::get(format!("/~/api/v1/control/diagnostic-log?{params}"));
    if let Some(token) = token {
        request = request.header(lucidos_gateway_base::auth::HEADER_LOCAL_TOKEN, token);
    }
    crate::server::gateway_router(state.clone())
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn diagnostic_log_requires_the_local_token_and_refuses_a_path() {
    let root = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(root.path().into()));
    for token in [None, Some("wrong-token")] {
        assert_eq!(
            request(&state, "source=all", token).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let token = Some(state.local_token());
    assert_eq!(
        request(&state, "path=/tmp/log", token).await.status(),
        StatusCode::BAD_REQUEST
    );
    write(&dir_for(state.app_data()), "gateway evidence");
    let response = request(&state, "source=gateway", token).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    let answer: QueryResult = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(answer.sources[&Source::Gateway], SourceStatus::Ok);
    assert_eq!(answer.lines[0].msg, "gateway evidence");
}

#[tokio::test]
async fn diagnostic_log_keeps_gateway_evidence_through_team_and_pairing_changes() {
    let root = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(root.path().into()))
        .with_desktop_client_for_tests();
    for name in ["Owner", "Member"] {
        state
            .record(|directory| directory.add_user(name))
            .unwrap()
            .unwrap();
    }
    write(&dir_for(state.app_data()), "retained gateway evidence");
    write_client(state.app_data());

    async fn answer(state: &GatewayState) -> QueryResult {
        let response = request(state, "source=all", Some(state.local_token())).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let answer: QueryResult = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(answer.sources[&Source::Gateway], SourceStatus::Ok);
        assert!(answer
            .lines
            .iter()
            .any(|line| line.msg == "retained gateway evidence"));
        answer
    }

    let team = answer(&state).await;
    assert_eq!(team.sources[&Source::Client], SourceStatus::TeamGateway);
    assert!(team
        .lines
        .iter()
        .all(|line| line.source == Some(Source::Gateway)));

    let member = state.directory().users.pop().unwrap();
    state
        .record(|directory| directory.remove_user(&member.id))
        .unwrap()
        .unwrap();
    let personal = answer(&state).await;
    assert_eq!(personal.sources[&Source::Client], SourceStatus::Ok);
    assert!(personal
        .lines
        .iter()
        .any(|line| { line.source == Some(Source::Client) && line.msg == "relaunch marker" }));

    let pairings = state.paired_gateways();
    let secret = pairings
        .mint_secret(
            None,
            Default::default(),
            crate::pairing::Minter::LocalProcess,
        )
        .unwrap();
    let crate::gateway_protocol::GatewayRedemption::Paired { pairing_id, .. } = pairings
        .redeem(&secret, None, crate::pairing::OwnerGate::NoDevicePaired)
        .unwrap()
    else {
        panic!("the incoming gateway should be paired");
    };
    assert!(state.directory().relayed.is_empty());
    let paired = answer(&state).await;
    assert_eq!(paired.sources[&Source::Client], SourceStatus::TeamGateway);
    assert!(paired
        .lines
        .iter()
        .all(|line| line.source == Some(Source::Gateway)));
    assert!(pairings.unpair(&pairing_id).unwrap());
    assert_eq!(
        answer(&state).await.sources[&Source::Client],
        SourceStatus::Ok
    );
}

#[test]
fn startup_claims_the_gateway_before_opening_its_sink() {
    let source = include_str!("server.rs");
    let run = &source[source.find("pub async fn run(").unwrap()..];
    let claim = run.find("claim_data_dir(&app_data").unwrap();
    let start = run
        .find("lucidos_gateway_base::diagnostic_log::start(&app_data)?;")
        .unwrap();
    let registry = run.find("let registry_path").unwrap();
    assert!(claim < start && start < registry);
}
