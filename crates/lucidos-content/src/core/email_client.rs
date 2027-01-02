//! INVARIANT: EmailClient (SMTP/IMAP) implementation, split out of email.rs.
use super::*;

/// INVARIANT: Hard wall-clock bound for one SMTP send (connect + handshake + auth + data).
/// lettre's async transport enforces its own 60s default only on the TCP
/// connect; every later phase is unbounded, so without this outer bound a
/// server that accepts the connection and stalls hangs the send forever.
/// Generous because the budget also covers the DATA upload of multi-MB
/// attachments on slow uplinks — common failures (unreachable route, refused
/// auth) surface much earlier on their own. The frontend's email-send request
/// timeout (`EMAIL_SEND_TIMEOUT_MS` in
/// `crates/lucidos-app/src/api/client/settings.ts`) must stay ABOVE this value
/// PLUS the 30s OAuth-refresh bound that precedes the send (`bounded_http_client`
/// in `core/oauth.rs`) so the engine's specific error reaches the user instead
/// of a generic client-side "request timed out".
const SMTP_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(80);

pub(super) const IMAP_OP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

fn imap_op_timed_out(account: &EmailAccount, op: &str) -> BoxError {
    format!(
        "IMAP {} via {}:{} did not complete within {}s — the server may be stalled, \
         or the message is too large for the current connection",
        op,
        account.imap_host,
        account.imap_port,
        IMAP_OP_TIMEOUT.as_secs()
    )
    .into()
}

/// INVARIANT: The full-message fetch. It MUST stay a `BODY.PEEK[]` fetch: per RFC 3501
/// §6.4.5, a plain `RFC822` or `BODY[]` fetch sets `\Seen` on the user's real
/// mailbox, so reading a message would mark it read.
const FULL_MESSAGE_FETCH: &str = "(UID BODY.PEEK[])";

async fn fetch_raw_message(
    account: &EmailAccount,
    uid: u32,
    folder: Option<&str>,
    oauth_access_token: Option<&str>,
) -> Result<Vec<u8>, BoxError> {
    let folder = folder.unwrap_or("INBOX");

    let mut session = imap_connect(account, oauth_access_token).await?;
    session.examine(folder).await?;

    let fetches: Vec<_> = session
        .uid_fetch(uid.to_string(), FULL_MESSAGE_FETCH)
        .await?
        .try_collect()
        .await?;

    // INVARIANT: Best-effort teardown: a `?` would discard the successful read above
    // when the server drops the connection instead of replying to LOGOUT
    // (rust.md cleanup).
    let _ = session.logout().await;

    let fetch = fetches
        .first()
        .ok_or_else(|| format!("No message found with UID {}", uid))?;
    Ok(fetch.body().unwrap_or_default().to_vec())
}

impl EmailClient {
    pub async fn read_emails(
        account: &EmailAccount,
        folder: Option<&str>,
        limit: Option<u32>,
        search: Option<&str>,
        since: Option<&str>,
        oauth_access_token: Option<&str>,
    ) -> Result<Vec<EmailSummary>, BoxError> {
        tokio::time::timeout(
            IMAP_OP_TIMEOUT,
            Self::read_emails_unbounded(account, folder, limit, search, since, oauth_access_token),
        )
        .await
        .map_err(|_| imap_op_timed_out(account, "read"))?
    }

    async fn read_emails_unbounded(
        account: &EmailAccount,
        folder: Option<&str>,
        limit: Option<u32>,
        search: Option<&str>,
        since: Option<&str>,
        oauth_access_token: Option<&str>,
    ) -> Result<Vec<EmailSummary>, BoxError> {
        let folder = folder.unwrap_or("INBOX");
        let limit = limit.unwrap_or(20);

        // INVARIANT: Both raw IMAP fragments reach `uid_search` verbatim, which does not
        // validate them. Refuse a line break BEFORE connecting so an injected
        // second command can never reach the mailbox. See
        // `reject_imap_line_break`. (`folder` needs no check: `examine` runs
        // async-imap's own `validate_str`.)
        if let Some(search) = search {
            reject_imap_line_break("search", search)?;
        }
        if let Some(since) = since {
            reject_imap_line_break("since", since)?;
        }

        let mut session = imap_connect(account, oauth_access_token).await?;
        session.examine(folder).await?;

        let non_ascii_search = search.filter(|s| !s.is_ascii());
        let imap_search = if let Some(original) = non_ascii_search {
            let sanitized = sanitize_search_query(original);
            crate::log_legacy!(@Email, "Non-ASCII detected in search, sanitized: {:?} → {:?}", original, &sanitized);
            sanitized
        } else {
            search.map(|s| s.to_string()).unwrap_or_default()
        };

        let query = build_imap_query(
            if imap_search.is_empty() {
                None
            } else {
                Some(&imap_search)
            },
            since,
        );

        crate::log_legacy!(@Email, "IMAP search: {} in {}", query, folder);

        let uids = session.uid_search(&query).await?;
        let mut uid_list: Vec<u32> = uids.into_iter().collect();
        uid_list.sort_unstable();
        uid_list.reverse();

        if uid_list.is_empty() {
            // INVARIANT: Best-effort teardown: a `?` would discard a successful read
            // when the server drops the connection instead of replying to
            // LOGOUT (rust.md cleanup).
            let _ = session.logout().await;
            return Ok(Vec::new());
        }

        let fetch_limit = if non_ascii_search.is_some() {
            (limit * 3).max(60)
        } else {
            limit
        };
        uid_list.truncate(fetch_limit as usize);

        let uid_set = uid_list
            .iter()
            .map(|u| u.to_string())
            .collect::<Vec<_>>()
            .join(",");

        // INVARIANT: PEEK is mandatory here too: a plain `BODY[...]` sets `\Seen` (RFC 3501).
        let fetch_stream = session
            .uid_fetch(&uid_set, "(UID BODY.PEEK[HEADER] BODY.PEEK[TEXT]<0.500>)")
            .await?;
        let fetches: Vec<_> = fetch_stream.try_collect().await?;

        let parser = mail_parser::MessageParser::default();
        let mut summaries = Vec::new();

        for fetch in &fetches {
            let uid = match fetch.uid {
                Some(u) => u,
                None => continue,
            };

            let header_bytes = fetch.header().unwrap_or_default();
            let text_bytes = fetch.text().unwrap_or_default();
            let mut combined = Vec::with_capacity(header_bytes.len() + text_bytes.len());
            combined.extend_from_slice(header_bytes);
            combined.extend_from_slice(text_bytes);

            let parsed = parser.parse(&combined);

            let (message_id, from, subject, date, preview) = match &parsed {
                Some(msg) => {
                    let message_id = msg.message_id().unwrap_or("").to_string();
                    let from = format_address(msg.from());
                    let subject = msg.subject().unwrap_or("(no subject)").to_string();
                    let date = msg.date().map(|d| d.to_rfc3339()).unwrap_or_default();

                    let preview = msg
                        .body_text(0)
                        .map(|t| t.to_string())
                        .or_else(|| msg.body_html(0).map(|h| strip_html_tags(&h)))
                        .unwrap_or_default();

                    let preview = if preview.chars().count() > 200 {
                        let mut truncated: String = preview.chars().take(200).collect();
                        truncated.push_str("...");
                        truncated
                    } else {
                        preview
                    };

                    (message_id, from, subject, date, preview)
                }
                None => (
                    String::new(),
                    String::new(),
                    "(unparseable)".to_string(),
                    String::new(),
                    String::new(),
                ),
            };

            summaries.push(EmailSummary {
                uid,
                message_id,
                from,
                subject,
                date,
                preview,
            });
        }

        // INVARIANT: Best-effort teardown: a `?` would discard the successful read above
        // when the server drops the connection instead of replying to LOGOUT
        // (rust.md cleanup).
        let _ = session.logout().await;

        summaries.sort_by(|a, b| b.uid.cmp(&a.uid));

        if let Some(original_search) = non_ascii_search {
            let before = summaries.len();
            summaries.retain(|email| matches_search_filter(email, original_search));
            summaries.truncate(limit as usize);
            crate::log_legacy!(
                @Email,
                "Non-ASCII client-side filter: {} → {} results",
                before,
                summaries.len()
            );
        }

        Ok(summaries)
    }

    pub async fn read_email(
        account: &EmailAccount,
        uid: u32,
        folder: Option<&str>,
        oauth_access_token: Option<&str>,
    ) -> Result<EmailMessage, BoxError> {
        tokio::time::timeout(
            IMAP_OP_TIMEOUT,
            Self::read_email_unbounded(account, uid, folder, oauth_access_token),
        )
        .await
        .map_err(|_| imap_op_timed_out(account, "read"))?
    }

    async fn read_email_unbounded(
        account: &EmailAccount,
        uid: u32,
        folder: Option<&str>,
        oauth_access_token: Option<&str>,
    ) -> Result<EmailMessage, BoxError> {
        let raw = fetch_raw_message(account, uid, folder, oauth_access_token).await?;
        let parser = mail_parser::MessageParser::default();
        let parsed = parser.parse(&raw).ok_or("Failed to parse email message")?;

        let message_id = parsed.message_id().unwrap_or("").to_string();
        let from = format_address(parsed.from());
        let to = format_address(parsed.to());
        let cc = format_address(parsed.cc());
        let subject = parsed.subject().unwrap_or("(no subject)").to_string();
        let date = parsed.date().map(|d| d.to_rfc3339()).unwrap_or_default();

        let body = parsed
            .body_text(0)
            .map(|t| t.to_string())
            .or_else(|| parsed.body_html(0).map(|h| strip_html_tags(&h)))
            .unwrap_or_default();

        let attachments = extract_attachment_info(&parsed);

        Ok(EmailMessage {
            uid,
            message_id,
            from,
            to,
            cc,
            subject,
            date,
            body,
            attachments,
        })
    }

    pub async fn fetch_attachment(
        account: &EmailAccount,
        uid: u32,
        attachment_index: usize,
        folder: Option<&str>,
        oauth_access_token: Option<&str>,
    ) -> Result<(String, String, Vec<u8>), BoxError> {
        tokio::time::timeout(
            IMAP_OP_TIMEOUT,
            Self::fetch_attachment_unbounded(
                account,
                uid,
                attachment_index,
                folder,
                oauth_access_token,
            ),
        )
        .await
        .map_err(|_| imap_op_timed_out(account, "attachment fetch"))?
    }

    async fn fetch_attachment_unbounded(
        account: &EmailAccount,
        uid: u32,
        attachment_index: usize,
        folder: Option<&str>,
        oauth_access_token: Option<&str>,
    ) -> Result<(String, String, Vec<u8>), BoxError> {
        use mail_parser::MimeHeaders;

        let raw = fetch_raw_message(account, uid, folder, oauth_access_token).await?;
        let parser = mail_parser::MessageParser::default();
        let parsed = parser.parse(&raw).ok_or("Failed to parse email message")?;

        let part = parsed
            .attachment(attachment_index)
            .ok_or_else(|| format!("No attachment at index {}", attachment_index))?;

        let filename = part
            .attachment_name()
            .map(|s| s.to_string())
            .unwrap_or_else(|| fallback_attachment_name(part));

        let ct: Option<&mail_parser::ContentType<'_>> = part.content_type();
        let mime_type = mime_type_from_content_type(ct);

        let data = part.contents().to_vec();

        Ok((filename, mime_type, data))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_email(
        account: &EmailAccount,
        to: &str,
        subject: &str,
        body: &str,
        cc: Option<&str>,
        bcc: Option<&str>,
        in_reply_to: Option<&str>,
        oauth_access_token: Option<&str>,
        attachments: &[EmailAttachment],
    ) -> Result<String, BoxError> {
        Self::send_email_with_timeout(
            account,
            to,
            subject,
            body,
            cc,
            bcc,
            in_reply_to,
            oauth_access_token,
            attachments,
            SMTP_SEND_TIMEOUT,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_message(
        from: &str,
        to: &str,
        subject: &str,
        body: &str,
        cc: Option<&str>,
        bcc: Option<&str>,
        in_reply_to: Option<&str>,
        attachments: &[EmailAttachment],
    ) -> Result<lettre::Message, BoxError> {
        use lettre::message::Mailbox;

        let from_mailbox: Mailbox = from
            .parse()
            .map_err(|e| format!("Invalid from address '{}': {}", from, e))?;

        let mut builder = lettre::Message::builder()
            .from(from_mailbox)
            .subject(subject);

        for addr in to.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let mailbox: Mailbox = addr
                .parse()
                .map_err(|e| format!("Invalid to address '{}': {}", addr, e))?;
            builder = builder.to(mailbox);
        }

        if let Some(cc_str) = cc {
            for addr in cc_str
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                let mailbox: Mailbox = addr
                    .parse()
                    .map_err(|e| format!("Invalid cc address '{}': {}", addr, e))?;
                builder = builder.cc(mailbox);
            }
        }

        if let Some(bcc_str) = bcc {
            for addr in bcc_str
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                let mailbox: Mailbox = addr
                    .parse()
                    .map_err(|e| format!("Invalid bcc address '{}': {}", addr, e))?;
                builder = builder.bcc(mailbox);
            }
        }

        let parent = in_reply_to.map(super::mailbox::normalized_id);
        if let Some(parent) = parent.filter(|id| !id.is_empty()) {
            let parent = format!("<{parent}>");
            builder = builder.in_reply_to(parent.clone()).references(parent);
        }

        let text_part = lettre::message::SinglePart::builder()
            .header(
                lettre::message::header::ContentType::parse("text/plain; charset=utf-8").unwrap(),
            )
            .body(body.to_string());

        if attachments.is_empty() {
            Ok(builder.singlepart(text_part)?)
        } else {
            let mut multipart = lettre::message::MultiPart::mixed().singlepart(text_part);

            for att in attachments {
                let content_type = lettre::message::header::ContentType::parse(&att.mime_type)
                    .or_else(|_| {
                        lettre::message::header::ContentType::parse("application/octet-stream")
                    })
                    .expect("fallback content type should always parse");
                let attachment_part = lettre::message::Attachment::new(att.filename.clone())
                    .body(att.data.clone(), content_type);
                multipart = multipart.singlepart(attachment_part);
            }

            Ok(builder.multipart(multipart)?)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn send_email_with_timeout(
        account: &EmailAccount,
        to: &str,
        subject: &str,
        body: &str,
        cc: Option<&str>,
        bcc: Option<&str>,
        in_reply_to: Option<&str>,
        oauth_access_token: Option<&str>,
        attachments: &[EmailAttachment],
        send_timeout: std::time::Duration,
    ) -> Result<String, BoxError> {
        use lettre::transport::smtp::authentication::{Credentials, Mechanism};
        use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};

        let message = Self::build_message(
            &account.email_address,
            to,
            subject,
            body,
            cc,
            bcc,
            in_reply_to,
            attachments,
        )?;

        let message_id = message
            .headers()
            .get_raw("Message-ID")
            .map(|v| v.to_string())
            .unwrap_or_default();

        let (creds, auth_mechanisms) = if let Some(token) = oauth_access_token {
            (
                Credentials::new(account.username.clone(), token.to_string()),
                Some(vec![Mechanism::Xoauth2]),
            )
        } else {
            (
                Credentials::new(
                    account.username.clone(),
                    account.password.to_sign_in(&account.name)?.to_string(),
                ),
                None,
            )
        };

        let transport = if account.smtp_port == 465 {
            let mut tb = AsyncSmtpTransport::<Tokio1Executor>::relay(&account.smtp_host)?
                .port(account.smtp_port as u16)
                .credentials(creds);
            if let Some(mechs) = auth_mechanisms {
                tb = tb.authentication(mechs);
            }
            tb.build()
        } else if account.use_tls {
            let mut tb = AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&account.smtp_host)?
                .port(account.smtp_port as u16)
                .credentials(creds);
            if let Some(mechs) = auth_mechanisms {
                tb = tb.authentication(mechs);
            }
            tb.build()
        } else {
            let mut tb =
                AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&account.smtp_host)
                    .port(account.smtp_port as u16)
                    .credentials(creds);
            if let Some(mechs) = auth_mechanisms {
                tb = tb.authentication(mechs);
            }
            tb.build()
        };

        // INVARIANT: Outer wall-clock bound — see `SMTP_SEND_TIMEOUT`'s doc for why the
        // transport can't be trusted to time out on its own.
        tokio::time::timeout(send_timeout, transport.send(message))
            .await
            .map_err(|_| {
                format!(
                    "SMTP send via {}:{} timed out after {}s — the server did not respond \
                     (network may block outbound SMTP, or the server is stalled)",
                    account.smtp_host,
                    account.smtp_port,
                    send_timeout.as_secs()
                )
            })??;

        let auth_method = if oauth_access_token.is_some() {
            "XOAUTH2"
        } else {
            "password"
        };
        crate::log_legacy!(@Email, "Email sent to {} via {} ({})", to, account.smtp_host, auth_method);

        Ok(message_id)
    }
}
