//! The confirmed HTTPS address, in the one spelling a secret may be sent to.

/// An address whose text names one repository on one host, with nothing for two
/// parsers to read differently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HttpsAddress(String);

impl HttpsAddress {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        let (host, path) = raw.strip_prefix("https://")?.split_once('/')?;
        let parsed = url::Url::parse(raw).ok()?;
        // URL serialization folds DNS case and omits the default port.
        let authority = &parsed[url::Position::BeforeHost..url::Position::AfterPort];
        let explicit_default = parsed.port().is_none()
            && host
                .strip_suffix(":443")
                .is_some_and(|h| h.eq_ignore_ascii_case(authority));
        if host.contains(['@', '%', '\\'])
            || !(host.eq_ignore_ascii_case(authority) || explicit_default)
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return None;
        }
        let path = path.strip_suffix('/').unwrap_or(path);
        let plain = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        };
        path.split('/')
            .all(plain)
            .then(|| Self(format!("https://{host}/{path}")))
    }

    /// The address without a slash at its end.
    pub(super) fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unambiguous_address_can_receive_a_secret() {
        for (raw, kept) in [
            ("https://host/repo", "https://host/repo"),
            ("https://host/repo/", "https://host/repo"),
            (
                "https://Host.Example.org/a/b.git",
                "https://Host.Example.org/a/b.git",
            ),
            ("https://host:443/repo", "https://host:443/repo"),
            ("https://host:8443/repo", "https://host:8443/repo"),
            ("https://[::1]:443/repo", "https://[::1]:443/repo"),
        ] {
            assert_eq!(HttpsAddress::parse(raw).unwrap().as_str(), kept);
        }
        for raw in [
            "http://host/repo",
            "https://host",
            "https://host/",
            "https://host:/repo",
            "https://host\t/repo",
            "https://127.1/repo",
            "https://name@host/repo",
            "https://host/a%2Fb",
            "https://host/a//b",
            "https://host/a/../b",
            "https://host/repo?other",
            "https://host/repo#other",
            "https://host/a\\b",
            "https://host/a\"b",
        ] {
            assert!(HttpsAddress::parse(raw).is_none(), "{raw}");
        }
    }
}
