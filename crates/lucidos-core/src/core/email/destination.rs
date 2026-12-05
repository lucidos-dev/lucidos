pub struct MailDestination<'a> {
    pub imap_host: &'a str,
    pub imap_port: i32,
    pub smtp_host: &'a str,
    pub smtp_port: i32,
    pub username: &'a str,
    pub use_tls: bool,
}

/// INVARIANT: A saved mail password or linked OAuth token never follows an
/// agent-initiated server, username, or TLS downgrade change. Only the owner
/// moves mail authentication in Settings.
pub fn secret_redirect_refusal(
    existing: &crate::core::EmailAccount,
    to: MailDestination<'_>,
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
        "Error: email account '{}' holds {holds}, and this change ({}) would send it to a new destination. \
         Not changed. Ask the user to edit the account's server settings themselves in Settings → Accounts.",
        existing.name,
        changed.join(", ")
    ))
}

pub fn destination_changes(
    existing: &crate::core::EmailAccount,
    to: MailDestination<'_>,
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
