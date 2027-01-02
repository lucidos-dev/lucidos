//! INVARIANT: Token revocation at sign-out (RFC 7009), best effort.
//!
//! A sign-out forgets the tokens first and revokes after, so a gateway that
//! cannot be reached never keeps the user signed in.

use super::discovery::{discover, DiscoveryAttempts};
use super::token_endpoint::{excerpt, http_client};
use super::{GatewayOrigin, GrantedTokens};

pub struct EndedSignIn {
    pub issuer: String,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
}

impl EndedSignIn {
    pub fn unkept(issuer: &GatewayOrigin, tokens: &GrantedTokens) -> Self {
        Self {
            issuer: issuer.to_string(),
            access_token: Some(tokens.access_token.clone()),
            refresh_token: tokens.refresh_token.clone(),
        }
    }

    /// INVARIANT: The unkept grant's tokens that the stored sign-in does not hold. A
    /// gateway may reuse the access token or echo the refresh token.
    pub(super) fn unheld(self, held: &[Option<&str>]) -> Self {
        Self {
            issuer: self.issuer,
            access_token: crate::llm::renewal::unheld(self.access_token, held),
            refresh_token: crate::llm::renewal::unheld(self.refresh_token, held),
        }
    }
}

pub async fn revoke(ended: EndedSignIn) {
    if ended.access_token.is_none() && ended.refresh_token.is_none() {
        return;
    }
    let Ok(origin) = GatewayOrigin::parse(&ended.issuer) else {
        return;
    };
    let endpoint = match discover(&origin, DiscoveryAttempts::WithinRecoveryWindow).await {
        Ok(endpoints) => endpoints.revocation,
        Err(e) => {
            crate::log_legacy!("[ClaudeGateway] Could not revoke the sign-in at {origin}: {e}");
            return;
        }
    };
    let Some(endpoint) = endpoint else {
        return;
    };
    if let Some(access_token) = &ended.access_token {
        post(&endpoint, &[("token", access_token.as_str())]).await;
    }
    if let Some(refresh_token) = &ended.refresh_token {
        post(
            &endpoint,
            &[
                ("token", refresh_token.as_str()),
                ("token_type_hint", "refresh_token"),
            ],
        )
        .await;
    }
}

async fn post(endpoint: &str, form: &[(&str, &str)]) {
    match http_client().post(endpoint).form(form).send().await {
        Ok(resp) if resp.status().is_success() => {}
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            crate::log_legacy!(
                "[ClaudeGateway] {endpoint} answered {status} to a revocation: {}",
                excerpt(&body)
            );
        }
        Err(e) => crate::log_legacy!("[ClaudeGateway] Could not reach {endpoint} to revoke: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::claude_gateway::mock_gateway::MockGateway;

    fn ended(gateway: &MockGateway, refresh_token: Option<&str>) -> EndedSignIn {
        EndedSignIn {
            issuer: gateway.origin.to_string(),
            access_token: Some("gw-access".into()),
            refresh_token: refresh_token.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn sign_out_revokes_the_bearer_then_the_refresh_token() {
        let gateway = MockGateway::start().await;
        revoke(ended(&gateway, Some("gw-refresh"))).await;
        let revoked: Vec<_> = gateway
            .seen()
            .into_iter()
            .filter(|s| s.path == "/oauth/revoke")
            .collect();
        assert_eq!(revoked.len(), 2);
        assert_eq!(revoked[0].form["token"], "gw-access");
        assert!(!revoked[0].form.contains_key("token_type_hint"));
        assert_eq!(revoked[1].form["token"], "gw-refresh");
        assert_eq!(revoked[1].form["token_type_hint"], "refresh_token");
        assert!(revoked.iter().all(|s| !s.form.contains_key("client_id")
            && s.user_agent
                .as_deref()
                .is_some_and(|ua| ua.starts_with("Lucidos/"))));
    }

    #[tokio::test]
    async fn no_refresh_token_revokes_the_bearer_alone() {
        let gateway = MockGateway::start().await;
        revoke(ended(&gateway, None)).await;
        assert_eq!(
            gateway
                .paths()
                .iter()
                .filter(|p| *p == "/oauth/revoke")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn an_unreachable_gateway_is_only_logged() {
        revoke(EndedSignIn {
            issuer: "http://127.0.0.1:9".into(),
            access_token: Some("gw-access".into()),
            refresh_token: None,
        })
        .await;
    }
}
