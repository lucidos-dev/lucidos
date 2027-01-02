use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthType {
    ApiKey,
    Bearer,
    Basic,
    Password,
    OauthClient,
    EmailPassword,
    /// INVARIANT: A shared secret with no transport role. Every other variant says how a
    /// value is SENT; this one is never sent. A webhook signing secret is the
    /// first, and it is only ever fed to an HMAC.
    Secret,
    OnepasswordServiceAccount,
    Unknown,
}

impl AuthType {
    pub fn parse(s: &str) -> Self {
        match s {
            "api_key" => Self::ApiKey,
            "bearer" => Self::Bearer,
            "basic" => Self::Basic,
            "password" => Self::Password,
            "oauth_client" => Self::OauthClient,
            "email_password" => Self::EmailPassword,
            "secret" => Self::Secret,
            "onepassword_service_account" => Self::OnepasswordServiceAccount,
            _ => Self::Unknown,
        }
    }

    /// INVARIANT: Every variant. The requestable ones, in this order, are the
    /// `request_credential` enum, so append rather than insert: moving a value
    /// rewrites a cached prompt segment. Rust cannot enumerate a plain enum, so
    /// `all_lists_every_variant` reads the declaration back to catch an
    /// omission.
    pub const ALL: &'static [Self] = &[
        Self::ApiKey,
        Self::Bearer,
        Self::Basic,
        Self::Password,
        Self::OauthClient,
        Self::EmailPassword,
        Self::Secret,
        Self::OnepasswordServiceAccount,
        Self::Unknown,
    ];

    pub fn agent_requestable(self) -> bool {
        match self {
            Self::ApiKey
            | Self::Bearer
            | Self::Basic
            | Self::Password
            | Self::OauthClient
            | Self::Secret => true,
            // INVARIANT: `configure_email` owns email_password, building a JSON value the
            // credential modal has no fields for. `Unknown` is what a row from
            // a newer engine parses to, never something to ask a user for. The
            // agent never asks for the token that reads the user's vaults.
            Self::EmailPassword | Self::OnepasswordServiceAccount | Self::Unknown => false,
        }
    }

    /// INVARIANT: Whether a value of this type may reach a subprocess, a request header
    /// or the proxy. An `oauth_client` blob is read only by the OAuth flow,
    /// and a service account token only by the `op` child.
    pub fn is_injectable(self) -> bool {
        !matches!(self, Self::OauthClient | Self::OnepasswordServiceAccount)
    }

    /// INVARIANT: The only types a by-URL lookup may attach to a request. A type
    /// outside this list, one from a newer engine included, is never sent.
    pub const SENT_BY_URL: &'static [Self] =
        &[Self::ApiKey, Self::Bearer, Self::Basic, Self::Password];

    pub fn sent_by_url_values() -> Vec<String> {
        Self::SENT_BY_URL.iter().map(Self::to_string).collect()
    }

    pub fn secret_json_key(self) -> Option<&'static str> {
        match self {
            Self::Password => Some("password"),
            Self::OauthClient => Some("client_secret"),
            _ => None,
        }
    }

    pub fn agent_requestable_values() -> Vec<String> {
        Self::ALL
            .iter()
            .filter(|t| t.agent_requestable())
            .map(Self::to_string)
            .collect()
    }
}

impl fmt::Display for AuthType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::ApiKey => "api_key",
            Self::Bearer => "bearer",
            Self::Basic => "basic",
            Self::Password => "password",
            Self::OauthClient => "oauth_client",
            Self::EmailPassword => "email_password",
            Self::Secret => "secret",
            Self::OnepasswordServiceAccount => "onepassword_service_account",
            Self::Unknown => "unknown",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialMetadata {
    pub auth_type: AuthType,
    #[serde(default)]
    pub base_urls: Vec<String>,
    pub auth_header: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_var_name: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_lists_every_variant() {
        let body = include_str!("credentials.rs")
            .split_once("pub enum AuthType {")
            .expect("the enum is declared in this file")
            .1
            .split_once('}')
            .expect("its declaration closes")
            .0;
        let mut declared: Vec<&str> = body
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("//") && !line.starts_with('#'))
            .map(|line| line.trim_end_matches(','))
            .collect();
        declared.sort_unstable();

        let mut listed: Vec<String> = AuthType::ALL.iter().map(|t| format!("{t:?}")).collect();
        listed.sort();
        assert_eq!(
            listed, declared,
            "AuthType::ALL must hold every declared variant. A missing one is \
             offered by no agent-facing surface, and a stale one names nothing"
        );

        for auth_type in AuthType::ALL {
            assert_eq!(
                AuthType::parse(&auth_type.to_string()),
                *auth_type,
                "every listed variant round-trips through its wire spelling"
            );
        }
    }
}
