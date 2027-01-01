use std::net::IpAddr;
use std::sync::LazyLock;

use tokio::sync::{Mutex, MutexGuard};

use crate::core::{EmailAccountInfo, EmailStore};

/// INVARIANT: Whoever stores a mail password, or moves the servers it goes to,
/// holds this across its read and its write. One engine owns a workspace
/// database.
static MAIL_SERVERS_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

pub async fn hold_mail_servers() -> MutexGuard<'static, ()> {
    MAIL_SERVERS_LOCK.lock().await
}

#[derive(PartialEq)]
pub struct MailDestination<'a> {
    pub imap_host: &'a str,
    pub imap_port: i32,
    pub smtp_host: &'a str,
    pub smtp_port: i32,
    pub username: &'a str,
    pub use_tls: bool,
}

impl<'a> MailDestination<'a> {
    pub fn of(account: &'a EmailAccountInfo) -> Self {
        Self {
            imap_host: &account.imap_host,
            imap_port: account.imap_port,
            smtp_host: &account.smtp_host,
            smtp_port: account.smtp_port,
            username: &account.username,
            use_tls: account.use_tls,
        }
    }

    /// INVARIANT: The owner reads these values before typing a password, so no
    /// value may pose as another server or run into the next row.
    pub fn malformed(&self) -> Option<String> {
        let hosts = [("imap_host", self.imap_host), ("smtp_host", self.smtp_host)];
        if let Some((field, host)) = hosts.into_iter().find(|(_, host)| !is_host(host)) {
            return Some(format!(
                "{field} '{host}' is not a host name. Pass the plain name, such as \
                 mail.example.com, or an IP address. Write a non-ASCII name in its xn-- form."
            ));
        }
        let ports = [("imap_port", self.imap_port), ("smtp_port", self.smtp_port)];
        if let Some((field, port)) = ports
            .into_iter()
            .find(|(_, port)| !PORTS.contains(&i64::from(*port)))
        {
            return Some(bad_port(field, port));
        }
        self.username
            .chars()
            .any(char::is_control)
            .then(|| "username contains a control character.".to_string())
    }
}

const PORTS: std::ops::RangeInclusive<i64> = 1..=65535;

fn bad_port(field: &str, value: impl std::fmt::Display) -> String {
    format!("{field} must be a whole number from 1 to 65535, not {value}.")
}

pub fn requested_port(args: &serde_json::Value, field: &str) -> Result<Option<i32>, String> {
    match &args[field] {
        serde_json::Value::Null => Ok(None),
        value => value
            .as_i64()
            .filter(|port| PORTS.contains(port))
            .map(|port| Some(port as i32))
            .ok_or_else(|| bad_port(field, value)),
    }
}

fn is_host(host: &str) -> bool {
    let is_label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    host.parse::<IpAddr>().is_ok()
        || host.len() <= 253
            && host
                .strip_suffix('.')
                .unwrap_or(host)
                .split('.')
                .all(is_label)
}

pub fn is_plain_address(address: &str) -> bool {
    address.parse::<lettre::Address>().is_ok()
        && !address.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// INVARIANT: A mail password is stored only when the account's servers equal
/// the ones the owner saw. The caller holds [`hold_mail_servers`].
pub async fn unseen_servers_refusal(
    pool: &sqlx::PgPool,
    account_name: &str,
    shown: Option<MailDestination<'_>>,
) -> Result<Option<String>, sqlx::Error> {
    let Some(shown) = shown else {
        return Ok(Some(
            "mail_destination is required for a mail password: the servers the user was shown."
                .to_string(),
        ));
    };
    let Some(account) = EmailStore::get_info(pool, account_name).await? else {
        return Ok(Some(format!(
            "There is no email account named '{account_name}'. Set it up first, then save its password."
        )));
    };
    Ok((MailDestination::of(&account) != shown).then(|| {
        "The mail servers changed while this was open. Check them and save again.".to_string()
    }))
}

/// INVARIANT: A saved mail password or linked OAuth token never follows an
/// agent-initiated server, username, or TLS downgrade change. Only the owner
/// moves mail authentication in Settings.
pub fn secret_redirect_refusal(
    existing: &crate::core::EmailAccount,
    to: &MailDestination<'_>,
) -> Option<String> {
    let holds = if existing.oauth_account_id.is_some() {
        "a linked OAuth account"
    } else if existing.password.is_on_file() {
        "a saved password"
    } else {
        return None;
    };
    let changed = destination_changes(existing, to);
    if changed.is_empty() {
        return None;
    }
    Some(format!(
        "email account '{}' holds {holds}, and this change ({}) would send it to a new destination. \
         Not changed. Ask the user to edit the account's server settings themselves in Settings → Accounts.",
        existing.name,
        changed.join(", ")
    ))
}

pub fn destination_changes(
    existing: &crate::core::EmailAccount,
    to: &MailDestination<'_>,
) -> Vec<&'static str> {
    let same_host = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
    [
        (!same_host(&existing.imap_host, to.imap_host)).then_some("IMAP host"),
        (existing.imap_port != to.imap_port).then_some("IMAP port"),
        (!same_host(&existing.smtp_host, to.smtp_host)).then_some("SMTP host"),
        (existing.smtp_port != to.smtp_port).then_some("SMTP port"),
        (existing.username.trim() != to.username.trim()).then_some("username"),
        (existing.use_tls && !to.use_tls).then_some("TLS"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::{is_host, is_plain_address};

    #[test]
    fn hosts_are_plain_names_or_addresses() {
        for host in [
            "imap.example.com",
            "localhost",
            "mail_1.example.com",
            "xn--bcher-kva.example",
            "mail.example.com.",
            "127.0.0.1",
            "::1",
        ] {
            assert!(is_host(host), "{host}");
        }
        for host in [
            "",
            ".",
            " imap.example.com",
            "imap.example.com ",
            "imap.example.com/x",
            "user@imap.example.com",
            "-imap.example.com",
            "imap.ex\u{0430}mple.com",
            "imap.example.com\u{202e}",
        ] {
            assert!(!is_host(host), "{host:?}");
        }
    }

    #[test]
    fn an_address_is_only_the_address() {
        assert!(is_plain_address("name@example.com"));
        for address in ["name", "Name <name@example.com>", "\"a b\"@example.com"] {
            assert!(!is_plain_address(address), "{address}");
        }
    }
}
