use super::*;
use crate::api::gateway_stamp::test_support::stamped_device_headers;
use crate::core::subprocess_origin::{
    init_agent_origin_secret, mint_agent_origin_token, HEADER_AGENT_ORIGIN_TOKEN, HEADER_DEVICE_ID,
};

fn agent() -> HeaderMap {
    init_agent_origin_secret("raw-grant-test-secret".to_string());
    let token = mint_agent_origin_token(Some(Uuid::new_v4()), 0, None).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_AGENT_ORIGIN_TOKEN, token.parse().unwrap());
    headers
}

fn typed_device() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_DEVICE_ID, "owner-phone".parse().unwrap());
    headers
}

#[test]
fn an_agent_is_refused() {
    let refusal = require_owner_to_revoke(&agent()).expect_err("an agent never passes");
    assert_eq!(refusal.status, StatusCode::FORBIDDEN);
    assert!(
        refusal.message.contains("An agent cannot"),
        "{}",
        refusal.message
    );
}

#[test]
fn an_unattested_caller_is_refused() {
    let refusal =
        require_owner_to_revoke(&typed_device()).expect_err("an unattested caller never passes");
    assert_eq!(refusal.status, StatusCode::FORBIDDEN);
}

#[test]
fn the_owner_passes() {
    require_owner_to_revoke(&stamped_device_headers("owner-phone"))
        .unwrap_or_else(|e| panic!("owner refused: {}", e.message));
}
