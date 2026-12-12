mod channel;
mod version;

pub use channel::{Channel, CustomName, InstallShape, BETA_FEED_URL, NIGHTLY_FEED_URL};
pub use version::{is_upgrade, is_valid_version, ORDERED_VERSIONS};

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use url::{Host, Position, Url};

pub const GATEWAY_STATUS_PATH: &str = "/~/api/v1/control/gateway/status";

pub const RELEASE_CHECK_PATH: &str = "/~/api/v1/control/release-check";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateAddress(Url);

pub const RULE: &str =
    "the update address must be a latest.json URL over https, or http to localhost, 127.0.0.1 or [::1]";

impl UpdateAddress {
    pub fn parse(raw: &str) -> Result<Option<Self>, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(None);
        }
        let url = Url::parse(raw).map_err(|e| format!("{RULE} (not an absolute URL, {e})"))?;
        match transport_fault(&url) {
            None => Ok(Some(Self(url))),
            Some(why) => Err(format!("{RULE} ({why}): {}", url_for_diagnostics(&url))),
        }
    }

    pub fn url(&self) -> &Url {
        &self.0
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Display for UpdateAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub const BUNDLE_RULE: &str =
    "an update bundle must download over https, or http to localhost, 127.0.0.1 or [::1]";

pub fn check_bundle_url(url: &Url) -> Result<(), String> {
    match transport_fault(url) {
        None => Ok(()),
        Some(why) => Err(format!(
            "{BUNDLE_RULE} ({why}): {}",
            url_for_diagnostics(url)
        )),
    }
}

/// Describe the destination without userinfo, query parameters, or fragments.
pub fn url_for_diagnostics(url: &Url) -> String {
    if !url.has_host() {
        return format!("{}:", url.scheme());
    }
    format!(
        "{}{}",
        &url[..Position::BeforeUsername],
        &url[Position::BeforeHost..Position::AfterPath]
    )
}

fn transport_fault(url: &Url) -> Option<String> {
    if !url.username().is_empty() || url.password().is_some() {
        return Some("it carries credentials".to_string());
    }
    let Some(host) = url.host() else {
        return Some("it has no host".to_string());
    };
    match url.scheme() {
        "https" => None,
        "http" if is_loopback_name(&host) => None,
        "http" => Some("plain http goes only to a loopback address".to_string()),
        other => Some(format!("scheme {other} is not allowed")),
    }
}

fn is_loopback_name(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(name) => *name == "localhost",
        Host::Ipv4(ip) => *ip == Ipv4Addr::LOCALHOST,
        Host::Ipv6(ip) => *ip == Ipv6Addr::LOCALHOST,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepted(raw: &str) -> String {
        UpdateAddress::parse(raw)
            .unwrap_or_else(|e| panic!("{raw} refused: {e}"))
            .unwrap_or_else(|| panic!("{raw} read as unset"))
            .to_string()
    }

    fn refused(raw: &str) -> String {
        match UpdateAddress::parse(raw) {
            Err(e) => e,
            Ok(v) => panic!("{raw} accepted as {v:?}"),
        }
    }

    #[test]
    fn empty_and_blank_mean_the_default() {
        assert_eq!(UpdateAddress::parse("").unwrap(), None);
        assert_eq!(UpdateAddress::parse("  \n").unwrap(), None);
    }

    #[test]
    fn https_anywhere_is_accepted() {
        assert_eq!(
            accepted("https://example.com/releases/latest.json"),
            "https://example.com/releases/latest.json"
        );
        assert_eq!(
            accepted("  https://example.com:8443/x/latest.json?v=1  "),
            "https://example.com:8443/x/latest.json?v=1"
        );
    }

    #[test]
    fn http_to_each_loopback_name_is_accepted() {
        for raw in [
            "http://localhost:5173/api/v1/data/artifacts/releases/rc/latest.json",
            "http://LOCALHOST/latest.json",
            "http://127.0.0.1:5173/latest.json",
            "http://[::1]:5173/latest.json",
        ] {
            accepted(raw);
        }
    }

    #[test]
    fn http_to_any_other_host_is_refused() {
        for raw in [
            "http://example.com/latest.json",
            "http://localhost.evil.com/latest.json",
            "http://evil.com.localhost/latest.json",
            "http://localhost./latest.json",
            "http://127.0.0.2/latest.json",
            "http://192.168.1.10/latest.json",
            "http://[::2]/latest.json",
            "http://0.0.0.0/latest.json",
        ] {
            assert!(refused(raw).contains("loopback"), "{raw}");
        }
    }

    #[test]
    fn credentials_are_refused() {
        for raw in [
            "https://user@example.com/latest.json",
            "https://user:pw@example.com/latest.json",
            "http://user@localhost/latest.json",
            "http://localhost@evil.com/latest.json",
        ] {
            assert!(refused(raw).contains("credentials"), "{raw}");
        }
    }

    #[test]
    fn other_schemes_are_refused() {
        for raw in [
            "file:///tmp/latest.json",
            "ftp://example.com/latest.json",
            "javascript:alert(1)",
            "data:application/json,{}",
        ] {
            refused(raw);
        }
    }

    #[test]
    fn bare_and_relative_paths_are_refused() {
        for raw in [
            "/tmp/releases/rc/latest.json",
            "releases/rc/latest.json",
            "./latest.json",
            "latest.json",
            "localhost:5173/latest.json",
        ] {
            refused(raw);
        }
    }

    #[test]
    fn the_error_names_the_rule() {
        assert!(refused("http://example.com/latest.json").starts_with(RULE));
    }

    #[test]
    fn address_and_bundle_urls_follow_the_same_transport_rule() {
        for (origin, fault) in [
            ("https://example.com", None),
            ("http://localhost:5173", None),
            ("http://127.0.0.1:5173", None),
            ("http://[::1]:5173", None),
            ("http://example.com", Some("loopback")),
            ("http://127.0.0.2", Some("loopback")),
            ("http://[::2]", Some("loopback")),
            ("https://user@example.com", Some("credentials")),
            ("https://:password@example.com", Some("credentials")),
            ("http://user:password@localhost", Some("credentials")),
            ("ftp://example.com", Some("scheme")),
        ] {
            let address = format!("{origin}/latest.json");
            let bundle = Url::parse(&format!("{origin}/Lucidos.app.tar.gz")).unwrap();
            let address = UpdateAddress::parse(&address);
            let download = check_bundle_url(&bundle);
            if let Some(reason) = fault {
                let address = address.unwrap_err();
                let download = download.unwrap_err();
                assert!(address.starts_with(RULE) && address.contains(reason));
                assert!(download.starts_with(BUNDLE_RULE) && download.contains(reason));
            } else {
                assert!(address.unwrap().is_some(), "{origin}");
                assert_eq!(download, Ok(()), "{origin}");
            }
        }
        assert!(check_bundle_url(&Url::parse("file:///tmp/Lucidos.app.tar.gz").unwrap()).is_err());
    }

    #[test]
    fn bundle_and_feed_errors_omit_credentials() {
        let username = "sample-login";
        let password = "sample-password";
        let destination = "example.com:8443/releases/file";
        let raw = format!("https://{username}:{password}@{destination}");
        let url = Url::parse(&raw).unwrap();

        for error in [check_bundle_url(&url).unwrap_err(), refused(&raw)] {
            assert!(error.contains("credentials"), "{error}");
            assert!(error.contains(destination), "{error}");
            assert!(!error.contains(username), "{error}");
            assert!(!error.contains(password), "{error}");
        }
    }

    #[test]
    fn malformed_address_errors_omit_the_unparsed_input() {
        let error = refused("https://sample-login:sample-password@example.com:invalid/latest.json");
        assert!(error.contains("invalid port"), "{error}");
        assert!(!error.contains("sample-login"), "{error}");
        assert!(!error.contains("sample-password"), "{error}");
    }
}

#[cfg(test)]
mod channel_tests;
